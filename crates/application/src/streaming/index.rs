//! The index: the metadata of every item in an account's Drive kept on this
//! computer (`ports::DriveIndex`), so streamed folders open without asking
//! Drive, also offline and right after a restart.

use std::collections::{HashMap, HashSet};
use std::slice;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, SystemTime};

use astradrive_domain::{Account, AccountId, Drive, DriveItem, DriveItemId, ItemKind};

use crate::ports::{
    AccessToken, Authenticator, CredentialStore, DriveIndex, DriveService, FileReader, Happened,
    IndexStatus, ItemChange, Place, PortError, UploadTarget, What,
};

use super::queue::Pending;
use super::{content_of, version_of};
use crate::{AppError, TokenProvider};

/// The whole Drive is listed again this often, a safety net for anything
/// the change feed missed.
pub const REBUILD_INTERVAL: Duration = Duration::from_secs(24 * 60 * 60);

/// Ids asked for when fewer than this are left.
const SPARE_IDS: usize = 1000;

/// What an index update changed.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct IndexUpdate {
    /// Everything was listed again: any folder may have changed.
    pub rebuilt: bool,
    /// Folders whose content changed.
    pub folders: Vec<DriveItemId>,
    /// The list of shared drives may have changed.
    pub drives_changed: bool,
    /// What was done elsewhere, for the user to see.
    pub elsewhere: Vec<Happened>,
}

/// Brings an account's index up to date: lists the whole Drive the first
/// time (and every `REBUILD_INTERVAL`), then reads only the change feed.
pub struct UpdateIndex<'a, A, C, D> {
    tokens: &'a TokenProvider<A, C>,
    drive: &'a IndexedDrive<D>,
}

impl<'a, A, C, D> UpdateIndex<'a, A, C, D>
where
    A: Authenticator,
    C: CredentialStore,
    D: DriveService,
{
    pub fn new(tokens: &'a TokenProvider<A, C>, drive: &'a IndexedDrive<D>) -> Self {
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
        let (index, _) = self.drive.index();
        self.drive.pending().confirmed.clear();
        let status = index.status(&account.id).map_err(AppError::Storage)?;
        let token = self.tokens.access_token(account).await?;
        self.keep_spare_ids(&token, account).await?;
        // A build time in the future (clock changed) also rebuilds.
        let fresh = |s: &IndexStatus| s.built.elapsed().is_ok_and(|age| age < REBUILD_INTERVAL);
        if status.as_ref().is_some_and(fresh) {
            return self.read_feed(&token, account, status.as_ref()).await;
        }
        // Read first, as only the feed tells what was done while this
        // computer was off. What it cannot tell, the rebuild finds anyway.
        let elsewhere = match self.read_feed(&token, account, status.as_ref()).await {
            Ok(update) => update.elsewhere,
            Err(e) if e.is_unreachable() => return Err(e),
            Err(_) => Vec::new(),
        };
        self.rebuild(&token, account).await?;
        self.drive.changed();
        Ok(IndexUpdate {
            rebuilt: true,
            elsewhere,
            ..IndexUpdate::default()
        })
    }

    /// Applies what changed since `status`.
    async fn read_feed(
        &self,
        token: &AccessToken,
        account: &Account,
        status: Option<&IndexStatus>,
    ) -> Result<IndexUpdate, AppError> {
        let (drive, (index, _)) = (self.drive.google(), self.drive.index());
        let Some(status) = status else {
            return Ok(IndexUpdate::default());
        };
        let changed = drive
            .changed_items(token, &status.cursor)
            .await
            .map_err(AppError::Drive)?;
        if changed.drives_changed {
            let drives = drive.drives(token).await.map_err(AppError::Drive)?;
            index
                .set_drives(&account.id, &drives)
                .map_err(AppError::Storage)?;
        }
        if changed.changes.is_empty() && !changed.drives_changed && changed.cursor == status.cursor
        {
            return Ok(IndexUpdate::default());
        }
        // Held until applied, so no change made here gets in between.
        let mut pending = self.drive.pending();
        let all = changed.changes.len();
        let mut changes = changed.changes;
        changes.retain(|change| !pending.confirmed.contains_key(change.id()));
        let changes: Vec<_> = changes.into_iter().map(|c| pending.project(c)).collect();
        // Those passed over are read again next time.
        let cursor = (changes.len() == all).then_some(changed.cursor.as_str());
        // How each was shown here before.
        let before = changes.iter().map(|change| {
            let item = index.item(&account.id, change.id())?;
            Ok(item.filter(|item| self.is_shown(&pending, item)))
        });
        let before: Vec<_> = before
            .collect::<Result<_, _>>()
            .map_err(AppError::Storage)?;
        let folders = index
            .apply(&account.id, &changes, cursor)
            .map_err(AppError::Storage)?;
        let changes = before.into_iter().zip(changes);
        let elsewhere = changes
            .filter(|(_, now)| !pending.is_ours(now))
            .filter_map(|(before, now)| self.happened(&pending, before, now))
            .collect();
        drop(pending);
        self.drive.changed();
        Ok(IndexUpdate {
            rebuilt: false,
            folders,
            drives_changed: changed.drives_changed,
            elsewhere,
        })
    }

    /// Whether an item is somewhere in the folders shown here.
    fn is_shown(&self, pending: &Pending, item: &DriveItem) -> bool {
        content_of(item).is_some()
            && item
                .parents
                .first()
                .is_some_and(|f| self.drive.is_in_a_drive(pending, f))
    }

    /// What a change done elsewhere means to the user, if anything: not that
    /// something is gone with its folder. `before`: if it was shown.
    fn happened(
        &self,
        pending: &Pending,
        before: Option<DriveItem>,
        now: ItemChange,
    ) -> Option<Happened> {
        let now = match now {
            ItemChange::Changed(item) => item,
            ItemChange::Removed(_) => {
                let gone = before.filter(|item| self.is_shown(pending, item))?;
                return Some(Happened::to(&gone, Place::Drive, What::Deleted));
            }
        };
        if !self.is_shown(pending, &now) {
            return None;
        }
        let what = match before {
            None => What::Added,
            Some(before) if before.parents != now.parents => What::Moved,
            Some(before) if before.name != now.name => What::Renamed,
            Some(before)
                if now.kind != ItemKind::Folder && version_of(&before) != version_of(&now) =>
            {
                What::Edited
            }
            Some(_) => return None,
        };
        Some(Happened::to(&now, Place::Drive, what))
    }

    /// For folders created without internet.
    async fn keep_spare_ids(&self, token: &AccessToken, account: &Account) -> Result<(), AppError> {
        let (drive, (index, _)) = (self.drive.google(), self.drive.index());
        if index.spare_ids(&account.id).map_err(AppError::Storage)? < SPARE_IDS {
            let ids = drive.new_ids(token).await.map_err(AppError::Drive)?;
            index
                .add_spare_ids(&account.id, &ids)
                .map_err(AppError::Storage)?;
        }
        Ok(())
    }

    async fn rebuild(&self, token: &AccessToken, account: &Account) -> Result<(), AppError> {
        let (drive, (index, _)) = (self.drive.google(), self.drive.index());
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
        let mut pending = self.drive.pending();
        for (id, confirmed) in &pending.confirmed {
            match confirmed {
                ItemChange::Changed(item) => items.insert(id.clone(), item.clone()),
                ItemChange::Removed(_) => items.remove(id),
            };
        }
        let queued: HashSet<_> = pending.queue.iter().map(|q| q.id.clone()).collect();
        for id in queued {
            let in_drive = items
                .remove(&id)
                .map_or_else(|| ItemChange::Removed(id.clone()), ItemChange::Changed);
            if let ItemChange::Changed(item) = pending.project(in_drive) {
                items.insert(id, item);
            }
        }
        let items: Vec<DriveItem> = items.into_values().collect();
        index
            .rebuild(&account.id, &drives, &items, &cursor, SystemTime::now())
            .map_err(AppError::Storage)
    }
}

/// Drive as a mount sees it: listings come from the index once it is built.
/// So do folders, names and what is trashed: changing them is recorded there
/// and queued (see `queue.rs`). Until then, and for the rest, there is
/// [`google`](Self::google).
pub struct IndexedDrive<D> {
    google: D,
    index: Arc<dyn DriveIndex>,
    account: AccountId,
    pending: Mutex<Pending>,
    changes: AtomicU64,
}

impl<D: DriveService> IndexedDrive<D> {
    /// Fails if what was queued before cannot be read.
    pub fn new(
        google: D,
        index: Arc<dyn DriveIndex>,
        account: AccountId,
    ) -> Result<Self, PortError> {
        let mut pending = Pending::new(index.queued(&account)?);
        for queued in &pending.queue {
            if let Some(item) = index.item(&account, &queued.id)? {
                pending.last_seen.insert(item.id.clone(), item);
            }
        }
        Ok(Self {
            google,
            index,
            account,
            pending: Mutex::new(pending),
            changes: AtomicU64::new(0),
        })
    }

    /// As after a restart.
    #[cfg(test)]
    pub(super) fn restarted(self) -> Self {
        Self::new(self.google, self.index, self.account).unwrap()
    }

    /// Differs once anything in the index did.
    pub fn changes(&self) -> u64 {
        self.changes.load(Ordering::Relaxed)
    }

    pub(super) fn changed(&self) {
        self.changes.fetch_add(1, Ordering::Relaxed);
    }

    pub(super) fn google(&self) -> &D {
        &self.google
    }

    pub(super) fn pending(&self) -> MutexGuard<'_, Pending> {
        self.pending.lock().expect("pending changes poisoned")
    }

    pub(super) fn index(&self) -> (&dyn DriveIndex, &AccountId) {
        (&*self.index, &self.account)
    }

    /// Whether the index is built.
    pub(super) fn ready(&self) -> bool {
        matches!(self.index.status(&self.account), Ok(Some(_)))
    }

    /// My Drive first, then shared drives.
    pub(super) fn known_drives(&self) -> Option<Vec<Drive>> {
        let drives = self
            .ready()
            .then(|| self.index.drives(&self.account).ok())??;
        (!drives.is_empty()).then_some(drives)
    }

    pub(super) async fn drives(&self, token: &AccessToken) -> Result<Vec<Drive>, PortError> {
        match self.known_drives() {
            Some(drives) => Ok(drives),
            None => self.google.drives(token).await,
        }
    }

    pub(super) fn known_children(&self, folder: &DriveItemId) -> Option<Vec<DriveItem>> {
        self.ready()
            .then(|| self.index.children(&self.account, folder).ok())?
    }

    pub(super) fn known_item(&self, id: &DriveItemId) -> Option<DriveItem> {
        self.ready()
            .then(|| self.index.item(&self.account, id).ok())??
    }

    /// An id for a new item, if one was kept.
    pub(super) fn spare_id(&self) -> Option<DriveItemId> {
        self.index.take_spare_id(&self.account).ok()?
    }

    /// Unlike listings, recorded before the index is built too.
    pub(super) fn local_names(&self, folder: &DriveItemId) -> HashMap<DriveItemId, String> {
        self.index
            .local_names(&self.account, folder)
            .unwrap_or_default()
    }

    /// If recording fails, the mount records them with its next listing.
    pub(super) fn set_local_names(
        &self,
        folder: &DriveItemId,
        names: &HashMap<DriveItemId, String>,
    ) {
        let _ = self.index.set_local_names(&self.account, folder, names);
    }

    pub(super) async fn upload<R: FileReader>(
        &self,
        token: &AccessToken,
        target: UploadTarget<'_>,
        size: u64,
        modified: SystemTime,
        content: &mut R,
    ) -> Result<DriveItem, PortError> {
        let item = self
            .google
            .upload(token, target, size, modified, content)
            .await?;
        self.record(ItemChange::Changed(item.clone()));
        Ok(item)
    }

    /// Records how an item is in Drive now, after a change from here. Should
    /// this fail, the change feed corrects the index with its next update.
    pub(super) fn record(&self, now: ItemChange) {
        let mut pending = self.pending();
        let shown = pending.confirm(now);
        self.show(&shown);
    }

    /// Records how an item was found in Drive, changed by someone else.
    pub(super) fn record_found(&self, item: DriveItem) {
        let mut pending = self.pending();
        let shown = pending.found(ItemChange::Changed(item));
        self.show(&shown);
    }

    fn show(&self, now: &ItemChange) {
        if self.ready() {
            let _ = self.index.apply(&self.account, slice::from_ref(now), None);
            self.changed();
        }
    }
}

/// Tests ask the fake Drive behind it.
#[cfg(test)]
impl<D> std::ops::Deref for IndexedDrive<D> {
    type Target = D;

    fn deref(&self) -> &D {
        &self.google
    }
}
