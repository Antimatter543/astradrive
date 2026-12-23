use std::future::Future;

use astradrive_domain::{Account, Drive, DriveItem, DriveItemId, StorageQuota, TrashedItem};

use std::time::SystemTime;

use super::{AccessToken, PortError};

/// Account details as reported by Google Drive.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DriveAccountInfo {
    pub account: Account,
    pub quota: StorageQuota,
}

/// One entry of Drive's change feed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ItemChange {
    /// Created or changed: how it is now.
    Changed(DriveItem),
    /// Trashed, deleted, or no longer accessible. What was in a trashed
    /// folder is `Changed` instead (unchanged, under that folder), so a
    /// restored folder comes back with its content.
    Removed(DriveItemId),
}

impl ItemChange {
    pub fn id(&self) -> &DriveItemId {
        match self {
            Self::Changed(item) => &item.id,
            Self::Removed(id) => id,
        }
    }
}

/// What changed since a change feed position.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChangedItems {
    pub changes: Vec<ItemChange>,
    /// A shared drive was added, renamed or removed.
    pub drives_changed: bool,
    /// Where to continue reading next time.
    pub cursor: String,
}

/// Where uploaded content goes.
#[derive(Debug, Clone, Copy)]
pub enum UploadTarget<'a> {
    New {
        /// From [`DriveService::new_ids`].
        id: &'a DriveItemId,
        parent: &'a DriveItemId,
        name: &'a str,
    },
    /// New content for an existing file (kept as a new version in Drive).
    Existing(&'a DriveItemId),
}

/// Content being uploaded.
pub trait FileReader: Send {
    /// Fills `buf` as far as possible; returns 0 at the end of the file.
    fn read(&mut self, buf: &mut [u8]) -> impl Future<Output = Result<usize, PortError>> + Send;
}

/// Whether an item is in the trash.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Trashed {
    No,
    Itself,
    /// With a folder it is in. Drive says so for some seconds more after that
    /// folder was restored, or the item moved out of it.
    WithFolder,
}

/// Google Drive API.
pub trait DriveService: Sync {
    fn account_info(
        &self,
        token: &AccessToken,
    ) -> impl Future<Output = Result<DriveAccountInfo, PortError>> + Send;

    /// My Drive first, then the shared drives the account can access.
    fn drives(
        &self,
        token: &AccessToken,
    ) -> impl Future<Output = Result<Vec<Drive>, PortError>> + Send;

    /// Items directly inside a folder, excluding trashed ones.
    fn children(
        &self,
        token: &AccessToken,
        folder: &DriveItemId,
    ) -> impl Future<Output = Result<Vec<DriveItem>, PortError>> + Send;

    /// How an item is, also in the trash.
    fn look(
        &self,
        token: &AccessToken,
        id: &DriveItemId,
    ) -> impl Future<Output = Result<(DriveItem, Trashed), PortError>> + Send;

    /// The current position in the change feed.
    fn changes_cursor(
        &self,
        token: &AccessToken,
    ) -> impl Future<Output = Result<String, PortError>> + Send;

    /// What changed since `cursor` (from `changes_cursor`), item by item.
    fn changed_items(
        &self,
        token: &AccessToken,
        cursor: &str,
    ) -> impl Future<Output = Result<ChangedItems, PortError>> + Send;

    /// Every item in a drive, at any depth, excluding trashed ones. For My
    /// Drive it may include items shared with the user that are elsewhere.
    fn items_in(
        &self,
        token: &AccessToken,
        drive: &Drive,
    ) -> impl Future<Output = Result<Vec<DriveItem>, PortError>> + Send;

    /// `id` is from [`new_ids`](Self::new_ids).
    fn create_folder(
        &self,
        token: &AccessToken,
        id: &DriveItemId,
        parent: &DriveItemId,
        name: &str,
    ) -> impl Future<Output = Result<DriveItem, PortError>> + Send;

    /// Ids for files and folders to be created. Drive never creates two files with the
    /// same id, so a creation whose answer got lost can be told from one that
    /// never happened.
    fn new_ids(
        &self,
        token: &AccessToken,
    ) -> impl Future<Output = Result<Vec<DriveItemId>, PortError>> + Send;

    /// Uploads `size` bytes from `content`; Drive records `modified` as the
    /// file's modification time.
    fn upload<R: FileReader>(
        &self,
        token: &AccessToken,
        target: UploadTarget<'_>,
        size: u64,
        modified: SystemTime,
        content: &mut R,
    ) -> impl Future<Output = Result<DriveItem, PortError>> + Send;

    /// Renames an item and, if `to` is given, moves it there out of `from`
    /// (`None`: it is in no folder of the user's). What is moved out of a
    /// trashed folder is not in the trash any more.
    fn move_item(
        &self,
        token: &AccessToken,
        id: &DriveItemId,
        from: Option<&DriveItemId>,
        to: Option<&DriveItemId>,
        name: &str,
    ) -> impl Future<Output = Result<DriveItem, PortError>> + Send;

    /// Moves an item to the trash, from which it can be restored for 30 days.
    /// AstraDrive never deletes anything permanently.
    fn trash(
        &self,
        token: &AccessToken,
        id: &DriveItemId,
    ) -> impl Future<Output = Result<(), PortError>> + Send;

    /// Takes an item someone else owns out of the user's My Drive.
    fn remove_from_my_drive(
        &self,
        token: &AccessToken,
        id: &DriveItemId,
        parent: &DriveItemId,
    ) -> impl Future<Output = Result<(), PortError>> + Send;

    /// Items the user trashed themselves; what was inside a trashed folder
    /// is not listed separately (restoring the folder brings it back).
    fn trashed_items(
        &self,
        token: &AccessToken,
    ) -> impl Future<Output = Result<Vec<TrashedItem>, PortError>> + Send;

    /// Takes an item (and everything inside it) out of the trash, back where it was.
    fn restore(
        &self,
        token: &AccessToken,
        id: &DriveItemId,
    ) -> impl Future<Output = Result<DriveItem, PortError>> + Send;

    /// Up to `len` bytes of a file's content from `offset`; fewer at the end.
    fn download_range(
        &self,
        token: &AccessToken,
        id: &DriveItemId,
        offset: u64,
        len: u64,
    ) -> impl Future<Output = Result<Vec<u8>, PortError>> + Send;
}
