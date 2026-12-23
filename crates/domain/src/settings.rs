use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

use crate::{AccountId, DriveItemId};

/// User preferences for syncing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Settings {
    /// Folder holding one subfolder per account. Always absolute.
    pub sync_root: PathBuf,
    /// Names of the folders, inside each account folder, for My Drive and for
    /// shared drives. Chosen (translated) once, so a later language change
    /// does not move the user's files.
    pub my_drive_folder: String,
    pub shared_drives_folder: String,
    /// How often background sync checks Drive for changes, in seconds.
    pub poll_interval_secs: u64,
    /// Desktop notifications about conflicts and problems.
    pub notifications: bool,
    /// Streamed files and folders kept on disk in full, per account.
    pub offline: BTreeMap<AccountId, BTreeSet<DriveItemId>>,
    /// Bytes the cache of streamed files may use (offline items not counted).
    pub cache_limit: u64,
}

impl Settings {
    pub const DEFAULT_POLL_INTERVAL_SECS: u64 = 20;
    pub const DEFAULT_CACHE_LIMIT: u64 = 5 << 30;
    /// Below this, streaming would keep fetching the same blocks again.
    pub const MIN_CACHE_LIMIT: u64 = 256 << 20;

    pub fn offline_items(&self, account: &AccountId) -> impl Iterator<Item = &DriveItemId> {
        self.offline.get(account).into_iter().flatten()
    }

    /// Local folder of an account: `<sync root>/<email>`.
    pub fn account_dir(&self, account: &crate::Account) -> PathBuf {
        self.sync_root.join(account.folder_name())
    }
}
