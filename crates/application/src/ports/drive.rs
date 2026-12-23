use std::collections::HashMap;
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

    /// The folder's children if known without asking Drive (e.g. from an
    /// index); then no access token is needed, so they show offline too.
    fn known_children(&self, _folder: &DriveItemId) -> Option<Vec<DriveItem>> {
        None
    }

    /// The drives, if known without asking Drive, as `known_children`.
    fn known_drives(&self) -> Option<Vec<Drive>> {
        None
    }

    /// An item, if known without asking Drive, as `known_children`.
    fn known_item(&self, _id: &DriveItemId) -> Option<DriveItem> {
        None
    }

    /// An id for a new item, if one was kept.
    fn known_new_id(&self) -> Option<DriveItemId> {
        None
    }

    /// Whether creating folders, moving, trashing and restoring can be done
    /// here at once and later in Drive: they are when given an empty token.
    fn queues_changes(&self) -> bool {
        false
    }

    /// Trashes an item that may be in Drive, though no answer said so, once
    /// that is known; also after a restart, where changes are queued.
    fn trash_if_there(&self, _id: &DriveItemId) -> Result<(), PortError> {
        Ok(())
    }

    /// Tells that an earlier upload of `item` had worked after all.
    fn arrived(&self, _item: &DriveItem) {}

    /// Whether a folder was created here but not in Drive yet.
    fn awaits_creation(&self, _folder: &DriveItemId) -> bool {
        false
    }

    /// Local names recorded for items in `folder`, where there is an index
    /// (see `DriveIndex::local_names`).
    fn local_names(&self, _folder: &DriveItemId) -> HashMap<DriveItemId, String> {
        HashMap::new()
    }

    /// Records them, where there is an index (see `DriveIndex::set_local_names`).
    fn set_local_names(&self, _folder: &DriveItemId, _names: &HashMap<DriveItemId, String>) {}

    /// Items directly inside a folder, excluding trashed ones.
    fn children(
        &self,
        token: &AccessToken,
        folder: &DriveItemId,
    ) -> impl Future<Output = Result<Vec<DriveItem>, PortError>> + Send;

    fn item(
        &self,
        token: &AccessToken,
        id: &DriveItemId,
    ) -> impl Future<Output = Result<DriveItem, PortError>> + Send;

    /// As [`item`](Self::item), and whether it is in the trash.
    fn item_and_trashed(
        &self,
        token: &AccessToken,
        id: &DriveItemId,
    ) -> impl Future<Output = Result<(DriveItem, bool), PortError>> + Send;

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

    /// Moves an item from one folder to another and/or renames it.
    fn move_item(
        &self,
        token: &AccessToken,
        id: &DriveItemId,
        from: &DriveItemId,
        to: &DriveItemId,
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
