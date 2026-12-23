use std::time::{Duration, SystemTime};

use astradrive_domain::DriveItemId;
use astradrive_domain::local_name::is_ignored;

use super::PortError;

/// Where a staged file's content goes once uploaded.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StagedTarget {
    /// A new version of this Drive file, which was at `base_version` (its MD5)
    /// when editing began.
    Existing {
        id: DriveItemId,
        base_version: String,
    },
    /// A new file in this Drive folder.
    New {
        parent: DriveItemId,
        /// The id reserved for it, once uploading it was tried.
        id: Option<DriveItemId>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StagedFile {
    /// Unique, and stable across restarts.
    pub key: String,
    /// Name in Drive.
    pub name: String,
    pub target: StagedTarget,
    /// The last change here.
    pub modified: SystemTime,
    /// The date a program gave it after that, as when copying a file with its
    /// date.
    pub dated: Option<SystemTime>,
    /// MD5 of the last content sent whole to Drive without knowing yet
    /// whether it arrived.
    pub sent: Option<String>,
    /// Whether the programs writing it are done. If not, a crash left it cut
    /// off or half rewritten.
    pub complete: bool,
    /// Moved to the trash here: once uploaded, so the trash has all of it, it
    /// is trashed in Drive.
    pub trashed: bool,
}

impl StagedFile {
    /// Its date, as exactly as Drive keeps it: were it to change once
    /// uploaded, editors would take that for a change by someone else.
    pub fn date(&self) -> SystemTime {
        let date = self.dated.unwrap_or(self.modified);
        let since = date.duration_since(SystemTime::UNIX_EPOCH);
        let millis = since.unwrap_or_default().as_millis();
        SystemTime::UNIX_EPOCH + Duration::from_millis(u64::try_from(millis).unwrap_or(0))
    }

    /// Never uploaded: a temporary file of some program. Not if Drive has a
    /// file of such a name, which can be edited like any other.
    pub fn stays_here(&self) -> bool {
        matches!(self.target, StagedTarget::New { .. }) && is_ignored(&self.name)
    }
}

/// Local content of streamed files being written, kept until it is safely
/// in Drive. Survives restarts, so nothing written is lost if uploading fails.
pub trait StagingArea: Sync {
    /// Starts an empty staged file.
    fn create(&self, file: &StagedFile) -> Result<(), PortError>;

    /// Starts empty content that is not in [`list`](Self::list) until
    /// [`update`](Self::update) saves its details: a copy of a file opened
    /// for writing holds no change yet, and may still be incomplete.
    fn prepare(&self, key: &str) -> Result<(), PortError>;

    /// Saves the details (name, target) of a staged file. From then on it is
    /// a change to upload, also after a restart.
    fn update(&self, file: &StagedFile) -> Result<(), PortError>;

    /// Makes the content written so far survive a power cut.
    fn sync(&self, key: &str) -> Result<(), PortError>;

    /// Forgets a staged file's details, keeping its content: everything in it
    /// is in Drive, but a program still has it open.
    fn settle(&self, key: &str) -> Result<(), PortError>;

    /// Removes content without details left from a crash.
    fn remove_leftovers(&self) -> Result<(), PortError>;

    /// Everything staged, e.g. left from before a restart.
    fn list(&self) -> Result<Vec<StagedFile>, PortError>;

    fn len(&self, key: &str) -> Result<u64, PortError>;

    fn read_at(&self, key: &str, offset: u64, size: usize) -> Result<Vec<u8>, PortError>;

    fn write_at(&self, key: &str, offset: u64, data: &[u8]) -> Result<(), PortError>;

    fn set_len(&self, key: &str, len: u64) -> Result<(), PortError>;

    fn remove(&self, key: &str) -> Result<(), PortError>;
}
