use std::collections::HashMap;
use std::time::SystemTime;

use astradrive_domain::{AccountId, Drive, DriveItem, DriveItemId};

use super::{ItemChange, PortError};

/// Where an account's index stands.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IndexStatus {
    /// Change feed position the index is up to date with.
    pub cursor: String,
    /// When the whole Drive was last listed into it.
    pub built: SystemTime,
}

/// What is to happen to an item in Drive, done here already.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LocalChange {
    /// The item is a new folder.
    CreateFolder { parent: DriveItemId, name: String },
    /// What is `None` stays as it is in Drive, whatever that is by then.
    Move {
        to: Option<DriveItemId>,
        name: Option<String>,
    },
    /// Someone else's item is taken out of My Drive instead. `versions`: what
    /// a file may hold; if it holds something else by then, it was edited
    /// elsewhere and stays. Empty: whatever it holds.
    Trash { versions: Vec<String> },
    /// A folder that was empty: trashed if it still is.
    RemoveFolder,
    /// Out of the trash, or back into My Drive.
    Restore,
}

/// A change made on this computer that waits to be made in Drive.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QueuedChange {
    /// Grows with each change of any account.
    pub seq: i64,
    pub id: DriveItemId,
    /// The folder it was in here before.
    pub from: Option<DriveItemId>,
    /// Whether it is a folder itself.
    pub folder: bool,
    pub change: LocalChange,
}

/// A local copy of the metadata of every item in an account's Drive (no
/// content), so its folders can be listed without asking Drive. Kept up to
/// date from Drive's change feed and by what this computer changes there.
pub trait DriveIndex: Send + Sync {
    /// `None` until the whole Drive was listed into it once.
    fn status(&self, account: &AccountId) -> Result<Option<IndexStatus>, PortError>;

    /// Replaces everything known about the account.
    fn rebuild(
        &self,
        account: &AccountId,
        drives: &[Drive],
        items: &[DriveItem],
        cursor: &str,
        built: SystemTime,
    ) -> Result<(), PortError>;

    /// Records changed and removed items, and the feed position reached
    /// (`None` for changes made here, ahead of the feed). Returns the folders
    /// whose content changed: old and new parents of what changed.
    fn apply(
        &self,
        account: &AccountId,
        changes: &[ItemChange],
        cursor: Option<&str>,
    ) -> Result<Vec<DriveItemId>, PortError>;

    fn set_drives(&self, account: &AccountId, drives: &[Drive]) -> Result<(), PortError>;

    /// My Drive first, then shared drives, as `DriveService::drives`.
    fn drives(&self, account: &AccountId) -> Result<Vec<Drive>, PortError>;

    /// `None` if it is not (or no longer) in Drive. Drives' root folders are
    /// not items: see [`drives`](Self::drives).
    fn item(&self, account: &AccountId, id: &DriveItemId) -> Result<Option<DriveItem>, PortError>;

    fn children(
        &self,
        account: &AccountId,
        folder: &DriveItemId,
    ) -> Result<Vec<DriveItem>, PortError>;

    /// The local names recorded for items in `folder` (see `set_local_names`).
    fn local_names(
        &self,
        account: &AccountId,
        folder: &DriveItemId,
    ) -> Result<HashMap<DriveItemId, String>, PortError>;

    /// Records the local names a mount shows in `folder` where numbering
    /// alone would not tell them (same-name siblings), replacing those
    /// recorded before, so they stay the same after a restart and every
    /// process names those items alike. Kept across rebuilds. It may skip
    /// recording while the index is busy (rebuilding): callers record again
    /// whenever what they show differs from what is recorded.
    fn set_local_names(
        &self,
        account: &AccountId,
        folder: &DriveItemId,
        names: &HashMap<DriveItemId, String>,
    ) -> Result<(), PortError>;

    /// Changes waiting to be made in Drive, oldest first.
    fn queued(&self, account: &AccountId) -> Result<Vec<QueuedChange>, PortError>;

    /// Adds a change to them (its `seq` is ignored) and records how the item
    /// is `now`: both or neither, and on disk when this returns. Returns its
    /// `seq`.
    fn queue(
        &self,
        account: &AccountId,
        change: &QueuedChange,
        now: &ItemChange,
    ) -> Result<i64, PortError>;

    /// Takes a change off them, records how the item is `now`, and returns
    /// what [`apply`](Self::apply) does.
    fn settle(
        &self,
        account: &AccountId,
        seq: i64,
        now: &ItemChange,
    ) -> Result<Vec<DriveItemId>, PortError>;

    /// Keeps ids for items created while Drive cannot be asked for them.
    fn add_spare_ids(&self, account: &AccountId, ids: &[DriveItemId]) -> Result<(), PortError>;

    fn spare_ids(&self, account: &AccountId) -> Result<usize, PortError>;

    /// One of them, never given again.
    fn take_spare_id(&self, account: &AccountId) -> Result<Option<DriveItemId>, PortError>;

    /// Deletes the account's index (when the account is removed), except for
    /// what waits to be made in Drive.
    fn forget(&self, account: &AccountId) -> Result<(), PortError>;
}
