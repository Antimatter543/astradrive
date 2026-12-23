//! The index: the metadata of every item in an account's Drive kept on this
//! computer (`ports::DriveIndex`), so streamed folders open without asking
//! Drive, also offline and right after a restart.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, SystemTime};

use astradrive_domain::{Account, AccountId, Drive, DriveItem, DriveItemId, ItemKind};

use crate::ports::{
    AccessToken, Authenticator, ChangedItems, CredentialStore, DriveAccountInfo, DriveIndex,
    DriveService, FileReader, ItemChange, LocalChange, PortError, QueuedChange, UploadTarget,
};

use super::queue::Pending;
use super::version_of;
use crate::{AppError, TokenProvider};

/// The whole Drive is listed again this often, a safety net for anything
/// the change feed missed.
pub const REBUILD_INTERVAL: Duration = Duration::from_secs(24 * 60 * 60);

/// Ids asked for when fewer than this are left.
const SPARE_IDS: usize = 400;

/// What an index update changed.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct IndexUpdate {
    /// Everything was listed again: any folder may have changed.
    pub rebuilt: bool,
    /// Folders whose content changed.
    pub folders: Vec<DriveItemId>,
    /// The list of shared drives may have changed.
    pub drives_changed: bool,
}

/// Brings an account's index up to date: lists the whole Drive the first
/// time (and every `REBUILD_INTERVAL`), then reads only the change feed.
pub struct UpdateIndex<'a, A, C, D, I> {
    tokens: &'a TokenProvider<A, C>,
    drive: &'a IndexedDrive<D, I>,
}

impl<'a, A, C, D, I> UpdateIndex<'a, A, C, D, I>
where
    A: Authenticator,
    C: CredentialStore,
    D: DriveService,
    I: DriveIndex,
{
    pub fn new(tokens: &'a TokenProvider<A, C>, drive: &'a IndexedDrive<D, I>) -> Self {
        Self { tokens, drive }
    }

    pub async fn execute(&self, account: &Account) -> Result<IndexUpdate, AppError> {
        let result = self.update(account).await;
        if self.tokens.refused(account, &result) {
            return self.update(account).await;
        }
        result
    }

    async fn update(&self, account: &Account) -> Result<IndexUpdate, AppError> {
        let (drive, index, _) = self.drive.inner();
        self.drive.pending().confirmed.clear();
        let status = index.status(&account.id).map_err(AppError::Storage)?;
        let token = self.tokens.access_token(account).await?;
        self.keep_spare_ids(&token, account).await?;
        // A build time in the future (clock changed) also rebuilds.
        let current = status.filter(|s| s.built.elapsed().is_ok_and(|age| age < REBUILD_INTERVAL));
        let Some(status) = current else {
            self.rebuild(&token, account).await?;
            return Ok(IndexUpdate {
                rebuilt: true,
                ..IndexUpdate::default()
            });
        };
        let changed = drive
            .changed_items(&token, &status.cursor)
            .await
            .map_err(AppError::Drive)?;
        if changed.drives_changed {
            let drives = drive.drives(&token).await.map_err(AppError::Drive)?;
            index
                .set_drives(&account.id, &drives)
                .map_err(AppError::Storage)?;
        }
        // Held until applied, so no change made here gets in between.
        let pending = self.drive.pending();
        let all = changed.changes.len();
        let changes: Vec<ItemChange> = changed
            .changes
            .into_iter()
            .filter(|change| !pending.confirmed.contains_key(change.id()))
            .map(|change| pending.project(change))
            .collect();
        // Those passed over are read again next time.
        let cursor = (changes.len() == all).then_some(changed.cursor.as_str());
        let folders = index
            .apply(&account.id, &changes, cursor)
            .map_err(AppError::Storage)?;
        drop(pending);
        Ok(IndexUpdate {
            rebuilt: false,
            folders,
            drives_changed: changed.drives_changed,
        })
    }

    /// For folders created without internet.
    async fn keep_spare_ids(&self, token: &AccessToken, account: &Account) -> Result<(), AppError> {
        let (drive, index, _) = self.drive.inner();
        if index.spare_ids(&account.id).map_err(AppError::Storage)? < SPARE_IDS {
            let ids = drive.new_ids(token).await.map_err(AppError::Drive)?;
            index
                .add_spare_ids(&account.id, &ids)
                .map_err(AppError::Storage)?;
        }
        Ok(())
    }

    async fn rebuild(&self, token: &AccessToken, account: &Account) -> Result<(), AppError> {
        let (drive, index, _) = self.drive.inner();
        // The feed position is taken first, so what changes while listing
        // is read from the feed afterwards.
        let cursor = drive.changes_cursor(token).await.map_err(AppError::Drive)?;
        let drives = drive.drives(token).await.map_err(AppError::Drive)?;
        let mut items: HashMap<DriveItemId, DriveItem> = HashMap::new();
        for root in &drives {
            let inside = drive.items_in(token, root).await;
            let inside = inside.map_err(AppError::Drive)?.into_iter();
            items.extend(inside.map(|item| (item.id.clone(), item)));
        }
        let pending = self.drive.pending();
        for (id, confirmed) in &pending.confirmed {
            match confirmed {
                ItemChange::Changed(item) => items.insert(id.clone(), item.clone()),
                ItemChange::Removed(_) => items.remove(id),
            };
        }
        let queued: HashSet<&DriveItemId> = pending.queue.iter().map(|q| &q.id).collect();
        for id in queued {
            let in_drive = items
                .remove(id)
                .map_or_else(|| ItemChange::Removed(id.clone()), ItemChange::Changed);
            if let ItemChange::Changed(item) = pending.project(in_drive) {
                items.insert(id.clone(), item);
            }
        }
        let items: Vec<DriveItem> = items.into_values().collect();
        index
            .rebuild(&account.id, &drives, &items, &cursor, SystemTime::now())
            .map_err(AppError::Storage)
    }
}

/// Drive for a streamed account: listings come from the index once it is
/// built. So do folders, names and what is trashed: changing them is recorded
/// there and queued (see `queue.rs`). The rest goes to Drive.
pub struct IndexedDrive<D, I> {
    drive: D,
    index: Arc<I>,
    account: AccountId,
    pending: Mutex<Pending>,
}

impl<D: DriveService, I: DriveIndex> IndexedDrive<D, I> {
    /// Fails if what was queued before cannot be read.
    pub fn new(drive: D, index: Arc<I>, account: AccountId) -> Result<Self, PortError> {
        let queued = index.queued(&account)?;
        Ok(Self {
            drive,
            index,
            account,
            pending: Mutex::new(Pending::new(queued)),
        })
    }

    /// As after a restart.
    #[cfg(test)]
    pub(super) fn restarted(self) -> Self {
        Self::new(self.drive, self.index, self.account).unwrap()
    }

    pub(super) fn pending(&self) -> MutexGuard<'_, Pending> {
        self.pending.lock().expect("pending changes poisoned")
    }

    pub(super) fn inner(&self) -> (&D, &I, &AccountId) {
        (&self.drive, &self.index, &self.account)
    }

    fn ready(&self) -> bool {
        matches!(self.index.status(&self.account), Ok(Some(_)))
    }

    /// Changes an item here, and later in Drive. Returns how it is now;
    /// `None` if it is to be changed in Drive right away, with `token`.
    fn change(
        &self,
        token: &AccessToken,
        id: &DriveItemId,
        change: impl FnOnce(Option<&DriveItem>) -> Option<LocalChange>,
    ) -> Result<Option<ItemChange>, PortError> {
        if !token.secret().is_empty() || !self.ready() {
            return Ok(None);
        }
        self.queue(id, change)
    }

    /// `None` if `change` is, or else how the item is now.
    fn queue(
        &self,
        id: &DriveItemId,
        change: impl FnOnce(Option<&DriveItem>) -> Option<LocalChange>,
    ) -> Result<Option<ItemChange>, PortError> {
        let mut pending = self.pending();
        let before = self.index.item(&self.account, id)?;
        let Some(change) = change(before.as_ref()) else {
            return Ok(None);
        };
        if let (LocalChange::Trash { .. }, Some(item)) = (&change, &before) {
            pending.trashed.insert(id.clone(), item.clone());
        }
        let before = before.map_or_else(|| ItemChange::Removed(id.clone()), ItemChange::Changed);
        let now = pending.with(&change, before);
        let folder = match (&now, pending.trashed.get(id)) {
            (ItemChange::Changed(item), _) | (_, Some(item)) => item.kind == ItemKind::Folder,
            _ => false,
        };
        let mut queued = QueuedChange {
            seq: 0,
            id: id.clone(),
            folder,
            change,
        };
        queued.seq = self.index.queue(&self.account, &queued, &now)?;
        pending.queue.push(queued);
        Ok(Some(now))
    }

    /// Records how an item is in Drive now, after a change from here; `seq`
    /// is of the queued change that did it, if any. Should this fail, the
    /// change feed corrects the index with its next update.
    pub(super) fn confirm(
        &self,
        pending: &mut Pending,
        now: ItemChange,
        seq: Option<i64>,
    ) -> Vec<DriveItemId> {
        if let ItemChange::Changed(item) = &now {
            pending.ours.insert((item.id.clone(), version_of(item)));
        }
        pending.confirmed.insert(now.id().clone(), now.clone());
        let shown = pending.project(now);
        let recorded = match seq {
            Some(seq) => self.index.settle(&self.account, seq, &shown),
            None if self.ready() => self.index.apply(&self.account, &[shown], None),
            None => return Vec::new(),
        };
        recorded.unwrap_or_default()
    }

    fn record(&self, now: ItemChange) {
        self.confirm(&mut self.pending(), now, None);
    }
}

impl<D: DriveService, I: DriveIndex> DriveService for IndexedDrive<D, I> {
    async fn account_info(&self, token: &AccessToken) -> Result<DriveAccountInfo, PortError> {
        self.drive.account_info(token).await
    }

    fn known_drives(&self) -> Option<Vec<Drive>> {
        let drives = self
            .ready()
            .then(|| self.index.drives(&self.account).ok())??;
        (!drives.is_empty()).then_some(drives)
    }

    fn known_children(&self, folder: &DriveItemId) -> Option<Vec<DriveItem>> {
        self.ready()
            .then(|| self.index.children(&self.account, folder).ok())?
    }

    fn known_item(&self, id: &DriveItemId) -> Option<DriveItem> {
        self.ready()
            .then(|| self.index.item(&self.account, id).ok())??
    }

    fn known_new_id(&self) -> Option<DriveItemId> {
        self.index.take_spare_id(&self.account).ok()?
    }

    fn queues_changes(&self) -> bool {
        self.ready()
    }

    fn trash_if_there(&self, id: &DriveItemId) -> Result<(), PortError> {
        self.queue(id, |_| Some(LocalChange::Trash { version: None }))
            .map(|_| ())
    }

    fn arrived(&self, item: &DriveItem) {
        self.record(ItemChange::Changed(item.clone()));
    }

    fn awaits_creation(&self, folder: &DriveItemId) -> bool {
        self.pending().creates(folder)
    }

    /// Unlike listings, recorded before the index is built too.
    fn local_names(&self, folder: &DriveItemId) -> HashMap<DriveItemId, String> {
        self.index
            .local_names(&self.account, folder)
            .unwrap_or_default()
    }

    /// If recording fails, the mount records them with its next listing.
    fn set_local_names(&self, folder: &DriveItemId, names: &HashMap<DriveItemId, String>) {
        let _ = self.index.set_local_names(&self.account, folder, names);
    }

    async fn drives(&self, token: &AccessToken) -> Result<Vec<Drive>, PortError> {
        match self.known_drives() {
            Some(drives) => Ok(drives),
            None => self.drive.drives(token).await,
        }
    }

    async fn children(
        &self,
        token: &AccessToken,
        folder: &DriveItemId,
    ) -> Result<Vec<DriveItem>, PortError> {
        match self.known_children(folder) {
            Some(children) => Ok(children),
            None => self.drive.children(token, folder).await,
        }
    }

    /// Always from Drive: callers ask to check what is there now.
    async fn item(&self, token: &AccessToken, id: &DriveItemId) -> Result<DriveItem, PortError> {
        self.drive.item(token, id).await
    }

    async fn item_and_trashed(
        &self,
        token: &AccessToken,
        id: &DriveItemId,
    ) -> Result<(DriveItem, bool), PortError> {
        self.drive.item_and_trashed(token, id).await
    }

    async fn changes_cursor(&self, token: &AccessToken) -> Result<String, PortError> {
        self.drive.changes_cursor(token).await
    }

    async fn changed_items(
        &self,
        token: &AccessToken,
        cursor: &str,
    ) -> Result<ChangedItems, PortError> {
        self.drive.changed_items(token, cursor).await
    }

    async fn items_in(
        &self,
        token: &AccessToken,
        drive: &Drive,
    ) -> Result<Vec<DriveItem>, PortError> {
        self.drive.items_in(token, drive).await
    }

    async fn create_folder(
        &self,
        token: &AccessToken,
        id: &DriveItemId,
        parent: &DriveItemId,
        name: &str,
    ) -> Result<DriveItem, PortError> {
        let (to, called) = (parent.clone(), name.to_owned());
        let create = LocalChange::CreateFolder {
            parent: to,
            name: called,
        };
        if let Some(ItemChange::Changed(item)) = self.change(token, id, |_| Some(create))? {
            return Ok(item);
        }
        let item = self.drive.create_folder(token, id, parent, name).await?;
        self.record(ItemChange::Changed(item.clone()));
        Ok(item)
    }

    async fn new_ids(&self, token: &AccessToken) -> Result<Vec<DriveItemId>, PortError> {
        self.drive.new_ids(token).await
    }

    async fn upload<R: FileReader>(
        &self,
        token: &AccessToken,
        target: UploadTarget<'_>,
        size: u64,
        modified: SystemTime,
        content: &mut R,
    ) -> Result<DriveItem, PortError> {
        let item = self
            .drive
            .upload(token, target, size, modified, content)
            .await?;
        self.record(ItemChange::Changed(item.clone()));
        Ok(item)
    }

    async fn move_item(
        &self,
        token: &AccessToken,
        id: &DriveItemId,
        from: &DriveItemId,
        to: &DriveItemId,
        name: &str,
    ) -> Result<DriveItem, PortError> {
        let changed = self.change(token, id, |item| {
            Some(LocalChange::Move {
                to: (from != to).then(|| to.clone()),
                name: (item?.name != name).then(|| name.to_owned()),
            })
        })?;
        if let Some(ItemChange::Changed(item)) = changed {
            return Ok(item);
        }
        let item = self.drive.move_item(token, id, from, to, name).await?;
        self.record(ItemChange::Changed(item.clone()));
        Ok(item)
    }

    async fn trash(&self, token: &AccessToken, id: &DriveItemId) -> Result<(), PortError> {
        let changed = self.change(token, id, |item| {
            let version = (item?.kind != ItemKind::Folder).then(|| item.map(version_of));
            Some(LocalChange::Trash {
                version: version.flatten(),
            })
        })?;
        if changed.is_none() {
            self.drive.trash(token, id).await?;
            self.record(ItemChange::Removed(id.clone()));
        }
        Ok(())
    }

    async fn remove_from_my_drive(
        &self,
        token: &AccessToken,
        id: &DriveItemId,
        parent: &DriveItemId,
    ) -> Result<(), PortError> {
        let changed = self.change(token, id, |item| {
            item.map(|_| LocalChange::RemoveFromMyDrive {
                parent: parent.clone(),
            })
        })?;
        if changed.is_none() {
            self.drive.remove_from_my_drive(token, id, parent).await?;
            self.record(ItemChange::Removed(id.clone()));
        }
        Ok(())
    }

    async fn trashed_items(
        &self,
        token: &AccessToken,
    ) -> Result<Vec<astradrive_domain::TrashedItem>, PortError> {
        self.drive.trashed_items(token).await
    }

    /// What was inside a restored folder is still in the index: trashing
    /// removes only the trashed item from it.
    async fn restore(&self, token: &AccessToken, id: &DriveItemId) -> Result<DriveItem, PortError> {
        let trashed = self.pending().trashed.contains_key(id);
        if trashed
            && let Some(ItemChange::Changed(item)) =
                self.change(token, id, |_| Some(LocalChange::Restore))?
        {
            return Ok(item);
        }
        let item = self.drive.restore(token, id).await?;
        self.record(ItemChange::Changed(item.clone()));
        Ok(item)
    }

    async fn download_range(
        &self,
        token: &AccessToken,
        id: &DriveItemId,
        offset: u64,
        len: u64,
    ) -> Result<Vec<u8>, PortError> {
        self.drive.download_range(token, id, offset, len).await
    }
}
