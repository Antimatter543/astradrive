use std::time::SystemTime;

use astradrive_domain::{AccountId, DriveItem, DriveItemId, ItemKind};

use super::PortError;

/// Where something was done.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Place {
    /// On this computer, and it reached Drive.
    Here,
    /// Anywhere else, and it reached this computer.
    Drive,
}

/// Which version of a file changed in two places is wanted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Keep {
    /// The one saved on this computer.
    Mine,
    Drives,
    Both,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum What {
    Added,
    Edited,
    Renamed,
    Moved,
    Deleted,
    Restored,
    /// Saved in another folder than its own, which is gone or read-only.
    SavedElsewhere,
    /// Drive did not accept a change, which was undone.
    Refused(String),
    /// Edited here while it changed in Drive. What happened to the copy with
    /// the edit, told under the name of the file.
    Conflict {
        /// The file it is a copy of.
        with: DriveItemId,
        /// `None` until the user decides.
        kept: Option<Keep>,
    },
}

/// Something that happened to a file or folder.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Happened {
    pub id: DriveItemId,
    pub name: String,
    pub is_folder: bool,
    /// The folder it is in, or was.
    pub folder: Option<DriveItemId>,
    pub place: Place,
    pub what: What,
}

impl Happened {
    pub fn to(item: &DriveItem, place: Place, what: What) -> Self {
        Self {
            id: item.id.clone(),
            name: item.name.clone(),
            is_folder: item.kind == ItemKind::Folder,
            folder: item.parents.first().cloned(),
            place,
            what,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Activity {
    /// Grows with each one.
    pub seq: i64,
    pub at: SystemTime,
    pub happened: Happened,
}

/// The latest that happened in each account's Drive.
pub trait ActivityLog: Send + Sync {
    /// Edits to a file that was edited shortly before count as one. What
    /// deciding about a conflict did in Drive is left out when it comes back
    /// from there.
    fn add(
        &self,
        account: &AccountId,
        happened: &[Happened],
        at: SystemTime,
    ) -> Result<(), PortError>;

    /// Newest first.
    fn recent(&self, account: &AccountId, limit: usize) -> Result<Vec<Activity>, PortError>;

    /// Those not decided yet, however old, newest first.
    fn conflicts(&self, account: &AccountId) -> Result<Vec<Activity>, PortError>;

    fn decide(
        &self,
        account: &AccountId,
        conflict: i64,
        kept: Keep,
        at: SystemTime,
    ) -> Result<(), PortError>;
}
