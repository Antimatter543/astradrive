//! Changes to folders and names, made here first and in Drive later.
//!
//! Creating a folder, renaming, moving, trashing and restoring are queued on
//! disk and show at once, so they never wait for Drive and work without
//! internet. What the index holds is therefore always *what Drive has, with
//! the queued changes made to it*: everything Drive says goes through
//! [`Pending::project`] before it is recorded.
//!
//! Rules when sending them:
//! - Each looks at what Drive has by then, so repeating one whose answer got
//!   lost does nothing, and what was changed elsewhere meanwhile stays: a
//!   rename does not move back what was moved elsewhere, a file edited
//!   elsewhere is not trashed, nor is a folder removed that is not empty.
//! - One that Drive refuses is undone here, and told. A folder that what was
//!   undone is in again is not trashed either.
//! - Those that depend on each other are sent in order, others side by side.
//! - A folder is trashed once what is in it is uploaded, so the trash has it.

use std::collections::{HashMap, HashSet};
use std::time::SystemTime;

use astradrive_domain::{Account, Capabilities, DriveItem, DriveItemId, ItemKind};

use super::{IndexUpdate, IndexedDrive, StreamState, content_of, version_of};
use crate::ports::{
    AccessToken, Authenticator, CredentialStore, DriveService, Happened, ItemChange, LocalChange,
    Place, PortError, QueuedChange, Trashed, What,
};
use crate::{AppError, TokenProvider};

/// What an account's index is ahead of Drive with.
#[derive(Default)]
pub(super) struct Pending {
    pub(super) queue: Vec<QueuedChange>,
    /// `seq` of those being sent.
    sending: HashSet<i64>,
    /// How items last looked that are trashed, or may be in Drive, to bring
    /// them back.
    pub(super) last_seen: HashMap<DriveItemId, DriveItem>,
    /// Versions that came from this computer, not from elsewhere.
    ours: HashMap<DriveItemId, HashSet<String>>,
    /// What Drive confirmed to have changed for this computer since the last
    /// index update began. What Drive was answering meanwhile may be older.
    pub(super) confirmed: HashMap<DriveItemId, ItemChange>,
}

impl Pending {
    pub(super) fn new(queue: Vec<QueuedChange>) -> Self {
        Self {
            queue,
            ..Self::default()
        }
    }

    /// How an item is with the queued changes made to it, given how it is in
    /// Drive.
    pub(super) fn project(&mut self, in_drive: ItemChange) -> ItemChange {
        let id = in_drive.id().clone();
        if !self.queue.iter().any(|q| q.id == id) {
            return in_drive;
        }
        let (mut item, mut there) = match in_drive {
            ItemChange::Changed(item) => (Some(item), true),
            ItemChange::Removed(_) => (self.last_seen.get(&id).cloned(), false),
        };
        for queued in self.queue.iter().filter(|q| q.id == id) {
            make(queued, &mut item, &mut there);
        }
        self.shown(id, item, there)
    }

    fn shown(&mut self, id: DriveItemId, item: Option<DriveItem>, there: bool) -> ItemChange {
        match item {
            Some(item) if there => ItemChange::Changed(item),
            Some(item) => {
                self.last_seen.insert(id.clone(), item);
                ItemChange::Removed(id)
            }
            None => ItemChange::Removed(id),
        }
    }

    /// Whether how an item is in Drive came from this computer, whose answer
    /// may still be on its way.
    pub(super) fn is_ours(&self, now: &ItemChange) -> bool {
        let ItemChange::Changed(item) = now else {
            return false;
        };
        let ours = self.ours.get(&item.id);
        item.kind != ItemKind::Folder && ours.is_some_and(|ours| ours.contains(&version_of(item)))
    }

    /// Notes how an item is in Drive after a change from here. Returns how it
    /// is to be shown.
    pub(super) fn confirm(&mut self, now: ItemChange) -> ItemChange {
        if let ItemChange::Changed(item) = &now {
            let ours = self.ours.entry(item.id.clone()).or_default();
            ours.insert(version_of(item));
        }
        self.found(now)
    }

    /// Like `confirm`, for how it was found in Drive, whoever did that.
    pub(super) fn found(&mut self, now: ItemChange) -> ItemChange {
        self.confirmed.insert(now.id().clone(), now.clone());
        self.project(now)
    }

    /// The first change that can be sent now. `around`: the folders around
    /// one, and itself.
    fn next(
        &self,
        uploads: &Uploading,
        around: impl Fn(&DriveItemId) -> HashSet<DriveItemId>,
    ) -> Option<&QueuedChange> {
        self.queue.iter().enumerate().find_map(|(n, queued)| {
            let (before, after) = (&self.queue[..n], &self.queue[n + 1..]);
            // Then what is in it may wait for that, and so for this.
            let comes_back =
                |q: &QueuedChange| q.id == queued.id && q.change == LocalChange::Restore;
            let waits = self.sending.contains(&queued.seq)
                // The older of two answers could be taken for the newer.
                || uploads.items.contains(&queued.id)
                || before.iter().any(|e| waits_for(queued, e))
                || match queued.change {
                    _ if after.iter().any(comes_back) => false,
                    LocalChange::Trash { .. } => uploads.around.contains(&queued.id),
                    // What was in it has to be out of it first, also what
                    // is still being uploaded into it, or trashed once it is.
                    LocalChange::RemoveFolder => {
                        let was_in_it = |q: &QueuedChange| q.from.as_ref() == Some(&queued.id);
                        uploads.any
                            || uploads.around.contains(&queued.id)
                            || self.queue.iter().any(was_in_it)
                    }
                    _ => false,
                }
                // Until then it may be in a trashed folder.
                || queued.needs().is_some_and(|needed| {
                    before.iter().any(moves_folder) && {
                        let around = around(needed);
                        let mut moves = before.iter().filter(|q| moves_folder(q));
                        moves.any(|q| around.contains(&q.id))
                    }
                });
            (!waits).then_some(queued)
        })
    }

    /// The change that takes an item away here, if that is the last one.
    fn discarded(&self, id: &DriveItemId) -> Option<(usize, &QueuedChange)> {
        let mut changes = self.queue.iter().enumerate().rev();
        changes
            .find(|(_, q)| q.id == *id)
            .filter(|(_, q)| discards(q))
    }
}

fn discards(queued: &QueuedChange) -> bool {
    matches!(
        queued.change,
        LocalChange::Trash { .. } | LocalChange::RemoveFolder
    )
}

fn moves_folder(queued: &QueuedChange) -> bool {
    queued.folder && matches!(queued.change, LocalChange::Move { to: Some(_), .. })
}

/// Makes a change to an item; `there`: not in the trash or gone.
fn make(queued: &QueuedChange, item: &mut Option<DriveItem>, there: &mut bool) {
    match &queued.change {
        LocalChange::CreateFolder { parent, name } => {
            if item.is_none() {
                *item = Some(DriveItem {
                    id: queued.id.clone(),
                    name: name.clone(),
                    kind: ItemKind::Folder,
                    modified: SystemTime::now(),
                    parents: vec![parent.clone()],
                    capabilities: Capabilities::default(),
                });
                *there = true;
            }
        }
        LocalChange::Move { to, name } => {
            if let Some(item) = item {
                if let Some(to) = to
                    && !item.parents.contains(to)
                {
                    let from = item
                        .parents
                        .iter()
                        .position(|p| Some(p) == queued.from.as_ref());
                    match from {
                        Some(at) => item.parents[at] = to.clone(),
                        None => item.parents = vec![to.clone()],
                    }
                }
                if let Some(name) = name {
                    item.name.clone_from(name);
                }
            }
        }
        LocalChange::Trash { .. } | LocalChange::RemoveFolder => *there = false,
        LocalChange::Restore => *there = true,
    }
}

/// Whether `later` can only be sent once `earlier` is done.
fn waits_for(later: &QueuedChange, earlier: &QueuedChange) -> bool {
    earlier.id == later.id
        || later.needs() == Some(&earlier.id)
        // Folders moved into each other's subfolders keep their order, and
        // what was moved out of a folder must be out before it is trashed.
        || (moves_folder(later) && moves_folder(earlier))
        || (later.folder
            && matches!(later.change, LocalChange::Trash { .. })
            && !discards(earlier))
        // Moved into it, and from there to the trash once it is uploaded.
        || (later.change == LocalChange::RemoveFolder && earlier.needs() == Some(&later.id))
        // What was in a restored folder may have been moved out of it.
        || (earlier.folder && earlier.change == LocalChange::Restore)
}

/// What the change queue has to know of uploads.
struct Uploading {
    /// Folders with files in them that are not uploaded yet.
    around: HashSet<DriveItemId>,
    /// The files in Drive being uploaded to.
    items: HashSet<DriveItemId>,
    /// Whether any is, or may already be in Drive.
    any: bool,
}

/// What sending a change did.
#[derive(Debug, Default)]
pub struct Sent {
    /// `None` if nothing was left to do, or something else was done elsewhere.
    pub done: Option<Happened>,
    pub undone: Vec<Undone>,
}

/// A change that could not be made in Drive, and was undone here.
#[derive(Debug)]
pub struct Undone {
    pub id: DriveItemId,
    pub name: String,
    pub error: AppError,
}

/// Makes an account's queued changes in Drive.
pub struct SendChanges<'a, A, C, D> {
    tokens: &'a TokenProvider<A, C>,
    drive: &'a IndexedDrive<D>,
    state: &'a StreamState,
}

impl<'a, A, C, D> SendChanges<'a, A, C, D>
where
    A: Authenticator,
    C: CredentialStore,
    D: DriveService,
{
    pub fn new(
        tokens: &'a TokenProvider<A, C>,
        drive: &'a IndexedDrive<D>,
        state: &'a StreamState,
    ) -> Self {
        Self {
            tokens,
            drive,
            state,
        }
    }

    /// Sends one change; what was undone comes back if Drive refused it.
    /// `None` if there is none, or those left wait for one being sent or for
    /// an upload. After an error (no connection) it is still queued. Several
    /// may run at once. The index should be up to date with Drive.
    pub async fn next(&self, account: &Account) -> Option<Result<Sent, AppError>> {
        let queued = {
            // Both locked, so no upload of the same item begins in between.
            let table = self.state.table();
            let mut pending = self.drive.pending();
            if pending.queue.is_empty() {
                return None;
            }
            let (unsent, any) = table.on_their_way();
            let uploads = Uploading {
                around: self.drive.around(&pending, unsent),
                items: table.uploading.values().flatten().cloned().collect(),
                any,
            };
            let around = |folder: &DriveItemId| self.drive.around(&pending, [folder.clone()]);
            let queued = pending.next(&uploads, around)?.clone();
            pending.sending.insert(queued.seq);
            queued
        };
        let mut result = self.send(account, &queued).await;
        if self.tokens.refused(account, &result) {
            result = self.send(account, &queued).await;
        }
        self.drive.pending().sending.remove(&queued.seq);
        Some(result)
    }

    async fn send(&self, account: &Account, queued: &QueuedChange) -> Result<Sent, AppError> {
        let token = self.tokens.access_token(account).await?;
        let error = match self.drive.perform(&token, queued).await {
            Ok(now) => {
                let done = self.happened(queued, &now);
                self.settle(queued, now)?;
                return Ok(Sent {
                    done,
                    undone: Vec::new(),
                });
            }
            Err(e) if e.is_unreachable() || e.is_unauthorized() => return Err(AppError::Drive(e)),
            Err(e) => AppError::Drive(e),
        };
        // Refused: shown as it is in Drive again. If that is not known, the
        // change is tried again later.
        let now = self.look(&token, &queued.id).await?;
        let mut undone = Vec::new();
        if let ItemChange::Changed(item) = &now {
            undone = self.keep_folders_around(&token, item).await?;
        }
        let name = match (&queued.change, &now) {
            (LocalChange::CreateFolder { name, .. }, _) => name.clone(),
            (_, ItemChange::Changed(item)) => item.name.clone(),
            (LocalChange::Move { name, .. }, _) => name.clone().unwrap_or_default(),
            _ => String::new(),
        };
        self.settle(queued, now)?;
        undone.push(Undone {
            id: queued.id.clone(),
            name,
            error,
        });
        Ok(Sent { done: None, undone })
    }

    fn happened(&self, queued: &QueuedChange, now: &ItemChange) -> Option<Happened> {
        let what = match (&queued.change, now) {
            (LocalChange::CreateFolder { .. }, ItemChange::Changed(_)) => What::Added,
            (LocalChange::Move { to, .. }, ItemChange::Changed(_)) => match to {
                Some(to) if queued.from.as_ref() != Some(to) => What::Moved,
                _ => What::Renamed,
            },
            (LocalChange::Restore, ItemChange::Changed(_)) => What::Restored,
            (LocalChange::Trash { .. } | LocalChange::RemoveFolder, ItemChange::Removed(id)) => {
                let pending = self.drive.pending();
                let item = pending.last_seen.get(id)?;
                return Some(Happened::to(item, Place::Here, What::Deleted));
            }
            _ => return None,
        };
        match now {
            ItemChange::Changed(item) => Some(Happened::to(item, Place::Here, what)),
            ItemChange::Removed(_) => None,
        }
    }

    /// Undoes trashing the folders `item` is still in, though it was moved out
    /// of them here: it was not to go with them.
    async fn keep_folders_around(
        &self,
        token: &AccessToken,
        item: &DriveItem,
    ) -> Result<Vec<Undone>, AppError> {
        let folders: Vec<QueuedChange> = {
            let pending = self.drive.pending();
            let around = self.drive.around(&pending, item.parents.clone());
            let trashed = pending.queue.iter();
            trashed
                .filter(|q| discards(q) && around.contains(&q.id))
                .cloned()
                .collect()
        };
        let mut undone = Vec::new();
        for folder in folders {
            let now = self.look(token, &folder.id).await?;
            if let ItemChange::Changed(folder) = &now {
                undone.push(Undone {
                    id: folder.id.clone(),
                    name: folder.name.clone(),
                    error: AppError::Drive(PortError::new(format!("“{}” is in it", item.name))),
                });
            }
            self.settle(&folder, now)?;
        }
        Ok(undone)
    }

    async fn look(&self, token: &AccessToken, id: &DriveItemId) -> Result<ItemChange, AppError> {
        match self.drive.look(token, id).await {
            Ok((item, Trashed::No)) => Ok(ItemChange::Changed(item)),
            Ok(_) => Ok(ItemChange::Removed(id.clone())),
            Err(e) if e.is_not_found() => Ok(ItemChange::Removed(id.clone())),
            Err(e) => Err(AppError::Drive(e)),
        }
    }

    /// Takes a change off the queue; the item is `now` like that in Drive.
    /// If that cannot be saved, it stays queued.
    fn settle(&self, queued: &QueuedChange, now: ItemChange) -> Result<(), AppError> {
        let folders = {
            let mut pending = self.drive.pending();
            self.drive
                .take_off(&mut pending, queued.seq, |pending| pending.confirm(now))
                .map_err(AppError::Storage)?
        };
        self.state.index_changed(&IndexUpdate {
            folders,
            ..IndexUpdate::default()
        });
        Ok(())
    }
}

impl<D: DriveService> IndexedDrive<D> {
    /// How many changes are not in Drive yet.
    pub fn queued(&self) -> usize {
        self.pending().queue.len()
    }

    /// Whether a change to an item is being sent.
    pub(super) fn is_sending(&self, id: &DriveItemId) -> bool {
        let pending = self.pending();
        let mut queue = pending.queue.iter();
        queue.any(|q| q.id == *id && pending.sending.contains(&q.seq))
    }

    /// Which of these files and folders are not in Drive yet, or still in its
    /// trash, as far as they or a folder around them were created, restored or
    /// moved here.
    pub(super) fn not_there_yet(
        &self,
        items: impl IntoIterator<Item = DriveItemId>,
    ) -> HashSet<DriveItemId> {
        let pending = self.pending();
        let changes = pending.queue.iter();
        let coming: HashSet<_> = changes
            .filter(|q| {
                moves_folder(q)
                    || matches!(
                        q.change,
                        LocalChange::CreateFolder { .. } | LocalChange::Restore
                    )
            })
            .map(|q| q.id.clone())
            .collect();
        if coming.is_empty() {
            return coming;
        }
        items
            .into_iter()
            .filter(|item| !self.around(&pending, [item.clone()]).is_disjoint(&coming))
            .collect()
    }

    /// Tells that `version` of a file is this computer's, in Drive or on its
    /// way there: deleting it here means that one, too.
    pub(super) fn add_ours(&self, id: &DriveItemId, version: String) {
        let mut pending = self.pending();
        pending.ours.entry(id.clone()).or_default().insert(version);
    }

    /// Changes an item here, and later in Drive: it is on disk when this
    /// returns. `from`: the folder it is in, if the caller knows it better
    /// than the index. Returns how it is now; `None` if it is gone.
    pub(super) fn queue(
        &self,
        id: &DriveItemId,
        from: Option<&DriveItemId>,
        mut change: LocalChange,
    ) -> Result<Option<DriveItem>, PortError> {
        let (index, account) = self.index();
        let mut pending = self.pending();
        let mut item = index.item(account, id)?;
        let mut there = item.is_some();
        if item.is_none() {
            item = pending.last_seen.get(id).cloned();
        }
        if let LocalChange::Trash { versions } = &mut change
            && !versions.is_empty()
        {
            versions.extend(pending.ours.get(id).into_iter().flatten().cloned());
        }
        let from = from.or_else(|| item.as_ref()?.parents.first()).cloned();
        let mut queued = QueuedChange {
            seq: 0,
            id: id.clone(),
            from,
            folder: false,
            change,
        };
        make(&queued, &mut item, &mut there);
        queued.folder = item.as_ref().is_some_and(|i| i.kind == ItemKind::Folder);
        let now = pending.shown(id.clone(), item, there);
        queued.seq = index.queue(account, &queued, &now)?;
        self.changed();
        pending.queue.push(queued);
        Ok(match now {
            ItemChange::Changed(item) => Some(item),
            ItemChange::Removed(_) => None,
        })
    }

    /// Takes an item out of the trash; `None` if it was not trashed here. What
    /// was inside a folder is still in the index, which only lost the folder.
    pub(super) fn restore(&self, id: &DriveItemId) -> Result<Option<DriveItem>, PortError> {
        {
            let mut pending = self.pending();
            let Some(item) = pending.last_seen.get(id).cloned() else {
                return Ok(None);
            };
            // Not even trashed in Drive yet: then it does not have to be.
            let discarded = pending.discarded(id).map(|(_, q)| q.seq);
            if let Some(seq) = discarded.filter(|seq| !pending.sending.contains(seq)) {
                let there = ItemChange::Changed(item.clone());
                self.take_off(&mut pending, seq, |_| there)?;
                return Ok(Some(item));
            }
        }
        self.queue(id, None, LocalChange::Restore)
    }

    /// Takes a change off the queue and records how the item is `shown` then:
    /// both or neither. Returns the folders whose content changed.
    fn take_off(
        &self,
        pending: &mut Pending,
        seq: i64,
        shown: impl FnOnce(&mut Pending) -> ItemChange,
    ) -> Result<Vec<DriveItemId>, PortError> {
        let (index, account) = self.index();
        let Some(at) = pending.queue.iter().position(|q| q.seq == seq) else {
            return Ok(Vec::new());
        };
        let queued = pending.queue.remove(at);
        let shown = shown(pending);
        let settled = index.settle(account, seq, &shown);
        self.changed();
        if settled.is_err() {
            pending.queue.insert(at, queued);
        }
        settled
    }

    /// Makes a change in Drive without queueing it, before there is an index.
    /// Returns as [`queue`](Self::queue) does.
    pub(super) async fn change_now(
        &self,
        token: &AccessToken,
        id: &DriveItemId,
        from: Option<&DriveItemId>,
        change: LocalChange,
    ) -> Result<Option<DriveItem>, PortError> {
        let change = QueuedChange {
            seq: 0,
            id: id.clone(),
            from: from.cloned(),
            folder: false,
            change,
        };
        let now = self.perform(token, &change).await?;
        self.record(now.clone());
        Ok(match now {
            ItemChange::Changed(item) => Some(item),
            ItemChange::Removed(_) => None,
        })
    }

    /// Makes a change in Drive, and returns how the item is there then.
    async fn perform(
        &self,
        token: &AccessToken,
        queued: &QueuedChange,
    ) -> Result<ItemChange, PortError> {
        let (drive, id) = (self.google(), &queued.id);
        let removed = || ItemChange::Removed(id.clone());
        if let LocalChange::CreateFolder { parent, name } = &queued.change {
            let parent = match self.is_there(parent)? {
                true => parent.clone(),
                // Deleted elsewhere: what goes into the new folder is wanted.
                false => self.my_drive()?,
            };
            return match drive.create_folder(token, id, &parent, name).await {
                Ok(item) => Ok(ItemChange::Changed(item)),
                Err(e) if e.is_unreachable() || e.is_unauthorized() => Err(e),
                // Created before, and only the answer got lost?
                Err(e) => match self.look(token, id).await {
                    Ok((item, Trashed::No)) => Ok(ItemChange::Changed(item)),
                    // Where the folder around it was deleted elsewhere since.
                    Ok((item, Trashed::WithFolder)) if !item.parents.contains(&parent) => {
                        let out_of = item.parents.first();
                        let moved = drive.move_item(token, id, out_of, Some(&parent), name);
                        Ok(ItemChange::Changed(moved.await?))
                    }
                    Ok(_) => Ok(removed()),
                    Err(_) => Err(e),
                },
            };
        }
        let (item, trashed) = match self.look(token, id).await {
            // Deleted elsewhere, for good.
            Err(e) if e.is_not_found() => return Ok(removed()),
            found => found?,
        };
        match &queued.change {
            LocalChange::CreateFolder { .. } => unreachable!("above"),
            LocalChange::Move { to, name } => {
                let to = to.as_ref().filter(|to| !item.parents.contains(to));
                // What was deleted elsewhere stays so, unless only the folder
                // was that this takes it out of.
                if trashed == Trashed::Itself || (trashed == Trashed::WithFolder && to.is_none()) {
                    return Ok(removed());
                }
                let name = name.as_ref().unwrap_or(&item.name);
                if to.is_none() && *name == item.name {
                    return Ok(ItemChange::Changed(item));
                }
                if let Some(to) = to
                    && !self.takes_items(token, to).await?
                {
                    return Err(PortError::not_found("the folder it goes to is gone"));
                }
                let moved = drive.move_item(token, id, queued.out_of(&item), to, name);
                Ok(ItemChange::Changed(moved.await?))
            }
            LocalChange::Trash { .. } | LocalChange::RemoveFolder if trashed != Trashed::No => {
                Ok(removed())
            }
            LocalChange::Trash { versions }
                if !versions.is_empty() && !self.is_ours(&item, versions) =>
            {
                // Edited elsewhere after it was deleted here.
                Ok(ItemChange::Changed(item))
            }
            // Something was put there meanwhile. Not what was there, but is
            // not shown here.
            LocalChange::RemoveFolder
                if drive
                    .children(token, id)
                    .await?
                    .iter()
                    .any(|i| content_of(i).is_some()) =>
            {
                Ok(ItemChange::Changed(item))
            }
            LocalChange::Trash { .. } | LocalChange::RemoveFolder => {
                if item.capabilities.trash || !item.capabilities.remove_from_my_drive {
                    drive.trash(token, id).await?;
                } else if let Some(from) = queued.out_of(&item) {
                    // Someone else's.
                    drive.remove_from_my_drive(token, id, from).await?;
                }
                Ok(removed())
            }
            LocalChange::Restore => {
                let mut item = item;
                if trashed == Trashed::Itself {
                    item = drive.restore(token, id).await?;
                }
                if item.parents.is_empty() && queued.from.is_some() {
                    let back = queued.from.as_ref();
                    item = drive.move_item(token, id, None, back, &item.name).await?;
                }
                Ok(ItemChange::Changed(item))
            }
        }
    }

    /// How an item is in Drive. Takes nothing for trashed of which Drive only
    /// has yet to notice that it is not any more.
    pub(super) async fn look(
        &self,
        token: &AccessToken,
        id: &DriveItemId,
    ) -> Result<(DriveItem, Trashed), PortError> {
        let (item, trashed) = self.google().look(token, id).await?;
        let mut above = item.parents.first().cloned();
        let mut at = trashed;
        while let Some(folder) = above.filter(|_| at == Trashed::WithFolder) {
            (above, at) = match self.google().look(token, &folder).await {
                Ok((folder, trashed)) => (folder.parents.into_iter().next(), trashed),
                // Out of sight: then Drive's word is all there is.
                Err(e) if e.is_not_found() => break,
                Err(e) => return Err(e),
            };
        }
        Ok(match at {
            Trashed::No => (item, Trashed::No),
            _ => (item, trashed),
        })
    }

    fn is_ours(&self, item: &DriveItem, versions: &[String]) -> bool {
        let version = version_of(item);
        let pending = self.pending();
        versions.contains(&version)
            || pending
                .ours
                .get(&item.id)
                .is_some_and(|ours| ours.contains(&version))
    }

    /// Whether something can be moved into a folder. Drive also accepts that
    /// for one in the trash, where it would be gone.
    async fn takes_items(
        &self,
        token: &AccessToken,
        folder: &DriveItemId,
    ) -> Result<bool, PortError> {
        let drives = self.drives(token).await?;
        if drives.iter().any(|d| d.root == *folder) {
            return Ok(true);
        }
        if !self.is_there(folder)? {
            return Ok(false);
        }
        match self.look(token, folder).await {
            Ok((_, trashed)) => Ok(trashed == Trashed::No),
            Err(e) if e.is_not_found() => Ok(false),
            Err(e) => Err(e),
        }
    }

    /// Whether a folder is in Drive and not in the trash, nor any above it,
    /// as far as the index knows. One that is only about to be trashed is.
    pub(super) fn is_there(&self, folder: &DriveItemId) -> Result<bool, PortError> {
        if self.known_drives().is_none() {
            return Ok(true);
        }
        Ok(self.is_in_a_drive(&self.pending(), folder))
    }

    pub(super) fn is_in_a_drive(&self, pending: &Pending, folder: &DriveItemId) -> bool {
        let around = self.around(pending, [folder.clone()]);
        let mut drives = self.known_drives().into_iter().flatten();
        drives.any(|d| around.contains(&d.root))
    }

    /// Items and all folders around them, up to the drives they are in, also
    /// through folders that are only about to be trashed.
    fn around(
        &self,
        pending: &Pending,
        items: impl IntoIterator<Item = DriveItemId>,
    ) -> HashSet<DriveItemId> {
        let (index, account) = self.index();
        let mut around = HashSet::new();
        for item in items {
            let mut at = Some(item);
            while let Some(id) = at.filter(|id| !around.contains(id)) {
                let known = index.item(account, &id).ok().flatten();
                at = match known {
                    Some(item) => item.parents.into_iter().next(),
                    None => pending.discarded(&id).and_then(|(_, q)| q.from.clone()),
                };
                around.insert(id);
            }
        }
        around
    }

    fn my_drive(&self) -> Result<DriveItemId, PortError> {
        let drives = self.known_drives().into_iter().flatten();
        drives
            .map(|drive| drive.root)
            .next()
            .ok_or_else(|| PortError::new("no My Drive"))
    }
}

impl QueuedChange {
    /// What must not be in the trash for this: the folder something goes to,
    /// or what gets another name.
    fn needs(&self) -> Option<&DriveItemId> {
        match &self.change {
            LocalChange::CreateFolder { parent, .. } => Some(parent),
            LocalChange::Move { to, .. } => to.as_ref().or(Some(&self.id)),
            _ => None,
        }
    }

    /// Which of the folders an item is in, in Drive, this takes it out of: the
    /// one it was in here, or another if it was moved elsewhere meanwhile.
    fn out_of<'i>(&self, item: &'i DriveItem) -> Option<&'i DriveItemId> {
        let same = |parent: &&DriveItemId| Some(*parent) == self.from.as_ref();
        item.parents.iter().find(same).or(item.parents.first())
    }
}
