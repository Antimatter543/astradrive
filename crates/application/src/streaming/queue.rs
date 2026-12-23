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
//!   rename does not move back what was moved elsewhere, and a file edited
//!   elsewhere is not trashed.
//! - One that Drive refuses is undone here, and told.
//! - Those that depend on each other are sent in order, others side by side.
//! - A folder is trashed once what is in it is uploaded, so the trash has it.

use std::collections::{HashMap, HashSet};

use astradrive_domain::{Account, Capabilities, DriveItem, DriveItemId, ItemKind};

use super::{IndexUpdate, IndexedDrive, StreamState, version_of};
use crate::ports::{
    AccessToken, Authenticator, CredentialStore, DriveIndex, DriveService, ItemChange, LocalChange,
    PortError, QueuedChange,
};
use crate::{AppError, TokenProvider};

/// What an account's index is ahead of Drive with.
#[derive(Default)]
pub(super) struct Pending {
    pub(super) queue: Vec<QueuedChange>,
    /// `seq` of those being sent.
    sending: HashSet<i64>,
    /// What was trashed since the mount started, to bring it back.
    pub(super) trashed: HashMap<DriveItemId, DriveItem>,
    /// Versions that came from this computer, not from elsewhere.
    pub(super) ours: HashSet<(DriveItemId, String)>,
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
    pub(super) fn project(&self, in_drive: ItemChange) -> ItemChange {
        let id = in_drive.id().clone();
        let mut changes = self.queue.iter().filter(|q| q.id == id).peekable();
        if changes.peek().is_none() {
            return in_drive;
        }
        let (mut item, mut there) = self.known(in_drive);
        for queued in changes {
            make(&id, &queued.change, &mut item, &mut there);
        }
        shown(id, item, there)
    }

    /// How an item is after one more change to it, given how it is here.
    pub(super) fn with(&self, change: &LocalChange, before: ItemChange) -> ItemChange {
        let id = before.id().clone();
        let (mut item, mut there) = self.known(before);
        make(&id, change, &mut item, &mut there);
        shown(id, item, there)
    }

    fn known(&self, item: ItemChange) -> (Option<DriveItem>, bool) {
        match item {
            ItemChange::Changed(item) => (Some(item), true),
            ItemChange::Removed(id) => (self.trashed.get(&id).cloned(), false),
        }
    }

    /// The first change that does not depend on one before it. Folders for
    /// which `holds_unsent` are trashed later, and so are those trashed after
    /// them: they may have been around them.
    fn next(&self, holds_unsent: impl Fn(&DriveItemId) -> bool) -> Option<&QueuedChange> {
        let mut held = false;
        self.queue.iter().enumerate().find_map(|(n, queued)| {
            if queued.folder && matches!(queued.change, LocalChange::Trash { .. }) {
                held = held || holds_unsent(&queued.id);
                if held {
                    return None;
                }
            }
            let ready = !self.sending.contains(&queued.seq)
                && !self.queue[..n].iter().any(|e| waits_for(queued, e));
            ready.then_some(queued)
        })
    }

    pub(super) fn creates(&self, folder: &DriveItemId) -> bool {
        let is_it = |q: &QueuedChange| {
            q.id == *folder && matches!(q.change, LocalChange::CreateFolder { .. })
        };
        self.queue.iter().any(is_it)
    }

    fn trashes(&self, id: &DriveItemId) -> bool {
        self.queue
            .iter()
            .any(|q| q.id == *id && matches!(q.change, LocalChange::Trash { .. }))
    }
}

fn shown(id: DriveItemId, item: Option<DriveItem>, there: bool) -> ItemChange {
    match item {
        Some(item) if there => ItemChange::Changed(item),
        _ => ItemChange::Removed(id),
    }
}

/// Makes `change` to an item; `there`: not in the trash or gone.
fn make(id: &DriveItemId, change: &LocalChange, item: &mut Option<DriveItem>, there: &mut bool) {
    match change {
        LocalChange::CreateFolder { parent, name } => {
            if item.is_none() {
                *item = Some(DriveItem {
                    id: id.clone(),
                    name: name.clone(),
                    kind: ItemKind::Folder,
                    modified: std::time::SystemTime::now(),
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
                    item.parents = vec![to.clone()];
                }
                if let Some(name) = name {
                    item.name.clone_from(name);
                }
            }
        }
        LocalChange::Trash { .. } | LocalChange::RemoveFromMyDrive { .. } => *there = false,
        LocalChange::Restore => *there = true,
    }
}

/// Whether `later` can only be sent once `earlier` is done.
fn waits_for(later: &QueuedChange, earlier: &QueuedChange) -> bool {
    let into = match &later.change {
        LocalChange::CreateFolder { parent, .. } => Some(parent),
        LocalChange::Move { to, .. } => to.as_ref(),
        _ => None,
    };
    let moves =
        |q: &QueuedChange| q.folder && matches!(&q.change, LocalChange::Move { to: Some(_), .. });
    let trashes = |q: &QueuedChange| matches!(q.change, LocalChange::Trash { .. });
    earlier.id == later.id
        || into == Some(&earlier.id)
        // Folders moved into each other's subfolders keep their order, and
        // what was moved out of a folder must be out before it is trashed.
        || (moves(later) && moves(earlier))
        || (later.folder && trashes(later) && !trashes(earlier))
        // What was in a restored folder may have been moved out of it.
        || (earlier.folder && earlier.change == LocalChange::Restore)
}

/// A change that could not be made in Drive, and was undone here.
#[derive(Debug)]
pub struct Undone {
    pub name: String,
    pub error: AppError,
}

/// Makes an account's queued changes in Drive.
pub struct SendChanges<'a, A, C, D, I> {
    tokens: &'a TokenProvider<A, C>,
    drive: &'a IndexedDrive<D, I>,
    state: &'a StreamState,
}

impl<'a, A, C, D, I> SendChanges<'a, A, C, D, I>
where
    A: Authenticator,
    C: CredentialStore,
    D: DriveService,
    I: DriveIndex,
{
    pub fn new(
        tokens: &'a TokenProvider<A, C>,
        drive: &'a IndexedDrive<D, I>,
        state: &'a StreamState,
    ) -> Self {
        Self {
            tokens,
            drive,
            state,
        }
    }

    /// Sends one change, and returns what it undid, if Drive refused it.
    /// `None` if there is none, or those left wait for one being sent or for
    /// an upload. After an error (no connection) it is still queued. Several
    /// may run at once. The index should be up to date with Drive.
    pub async fn next(&self, account: &Account) -> Option<Result<Option<Undone>, AppError>> {
        let unsent = self.state.unsent();
        let queued = {
            let mut pending = self.drive.pending();
            let holds_unsent =
                |folder: &DriveItemId| unsent.iter().any(|at| self.drive.is_inside(at, folder));
            let queued = pending.next(holds_unsent)?.clone();
            pending.sending.insert(queued.seq);
            queued
        };
        let mut result = self.send(account, &queued).await;
        if self.tokens.refused(account, &result) {
            result = self.send(account, &queued).await;
        }
        if result.is_err() {
            self.drive.pending().sending.remove(&queued.seq);
        }
        Some(result)
    }

    async fn send(
        &self,
        account: &Account,
        queued: &QueuedChange,
    ) -> Result<Option<Undone>, AppError> {
        let token = self.tokens.access_token(account).await?;
        let error = match self.drive.perform(&token, queued).await {
            Ok(now) => return Ok(self.settle(queued, now, None)),
            Err(e) if e.is_unreachable() || e.is_unauthorized() => return Err(AppError::Drive(e)),
            Err(e) => AppError::Drive(e),
        };
        // Refused: shown as it is in Drive again.
        let now = match self
            .drive
            .inner()
            .0
            .item_and_trashed(&token, &queued.id)
            .await
        {
            Ok((item, false)) => ItemChange::Changed(item),
            Err(e) if e.is_unreachable() || e.is_unauthorized() => return Err(AppError::Drive(e)),
            Ok((_, true)) | Err(_) => ItemChange::Removed(queued.id.clone()),
        };
        Ok(self.settle(queued, now, Some(error)))
    }

    fn settle(
        &self,
        queued: &QueuedChange,
        now: ItemChange,
        error: Option<AppError>,
    ) -> Option<Undone> {
        let undone = error.map(|error| Undone {
            name: match (&queued.change, &now) {
                (LocalChange::CreateFolder { name, .. }, _) => name.clone(),
                (_, ItemChange::Changed(item)) => item.name.clone(),
                (LocalChange::Move { name, .. }, _) => name.clone().unwrap_or_default(),
                _ => String::new(),
            },
            error,
        });
        let mut pending = self.drive.pending();
        pending.queue.retain(|q| q.seq != queued.seq);
        pending.sending.remove(&queued.seq);
        let folders = self.drive.confirm(&mut pending, now, Some(queued.seq));
        drop(pending);
        self.state.index_changed(&IndexUpdate {
            folders,
            ..IndexUpdate::default()
        });
        undone
    }
}

impl<D: DriveService, I: DriveIndex> IndexedDrive<D, I> {
    /// How many changes are not in Drive yet.
    pub fn queued(&self) -> usize {
        self.pending().queue.len()
    }

    /// Makes a change in Drive, and returns how the item is there then.
    async fn perform(
        &self,
        token: &AccessToken,
        queued: &QueuedChange,
    ) -> Result<ItemChange, PortError> {
        let (drive, id) = (self.inner().0, &queued.id);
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
                Err(e) => match drive.item_and_trashed(token, id).await {
                    Ok((item, false)) => Ok(ItemChange::Changed(item)),
                    Ok((_, true)) => Ok(removed()),
                    Err(_) => Err(e),
                },
            };
        }
        let (item, trashed) = match drive.item_and_trashed(token, id).await {
            // Deleted elsewhere, for good.
            Err(e) if e.is_not_found() => return Ok(removed()),
            found => found?,
        };
        match &queued.change {
            LocalChange::CreateFolder { .. } => unreachable!("above"),
            LocalChange::Move { .. } if trashed => Ok(removed()),
            LocalChange::Move { to, name } => {
                let from = item.parents.first();
                let to = to.as_ref().or(from);
                let (Some(from), Some(to)) = (from.or(to), to) else {
                    return Err(PortError::new("it is in no folder"));
                };
                let name = name.as_ref().unwrap_or(&item.name);
                if from == to && *name == item.name {
                    return Ok(ItemChange::Changed(item));
                }
                if from != to && !self.is_there(to)? {
                    return Err(PortError::new("the folder it was moved to is gone"));
                }
                let moved = drive.move_item(token, id, from, to, name).await?;
                Ok(ItemChange::Changed(moved))
            }
            LocalChange::Trash { .. } if trashed => Ok(removed()),
            LocalChange::Trash { version } => {
                let current = version_of(&item);
                let changed = version.as_ref().is_some_and(|v| *v != current);
                if changed && !self.pending().ours.contains(&(id.clone(), current)) {
                    // Edited elsewhere after it was deleted here.
                    return Ok(ItemChange::Changed(item));
                }
                drive.trash(token, id).await?;
                Ok(removed())
            }
            LocalChange::RemoveFromMyDrive { parent } => {
                if !trashed && item.parents.contains(parent) {
                    drive.remove_from_my_drive(token, id, parent).await?;
                }
                Ok(removed())
            }
            LocalChange::Restore if trashed => {
                Ok(ItemChange::Changed(drive.restore(token, id).await?))
            }
            LocalChange::Restore => Ok(ItemChange::Changed(item)),
        }
    }

    /// Whether a folder is in Drive and not in the trash, nor any above it,
    /// as far as the index knows. One that is only about to be trashed is.
    fn is_there(&self, folder: &DriveItemId) -> Result<bool, PortError> {
        let (_, index, account) = self.inner();
        let drives = index.drives(account)?;
        let mut at = folder.clone();
        // Bounded, in case of a loop.
        for _ in 0..256 {
            if drives.iter().any(|d| d.root == at) || self.pending().trashes(&at) {
                return Ok(true);
            }
            let parent = index.item(account, &at)?;
            match parent.and_then(|item| item.parents.into_iter().next()) {
                Some(parent) => at = parent,
                None => return Ok(false),
            }
        }
        Ok(false)
    }

    /// Whether `id` is `folder`, or in it at any depth.
    fn is_inside(&self, id: &DriveItemId, folder: &DriveItemId) -> bool {
        let (_, index, account) = self.inner();
        let mut at = Some(id.clone());
        // Bounded, in case of a loop.
        for _ in 0..256 {
            match at {
                Some(at) if at == *folder => return true,
                Some(id) => {
                    let item = index.item(account, &id).ok().flatten();
                    at = item.and_then(|item| item.parents.into_iter().next());
                }
                None => return false,
            }
        }
        false
    }

    fn my_drive(&self) -> Result<DriveItemId, PortError> {
        let (_, index, account) = self.inner();
        let drives = index.drives(account)?.into_iter();
        drives
            .map(|drive| drive.root)
            .next()
            .ok_or_else(|| PortError::new("no My Drive"))
    }
}
