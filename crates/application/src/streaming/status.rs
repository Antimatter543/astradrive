//! What the mount tells file managers about each file (as extended attributes,
//! see the FUSE adapter), so they can show it.

use std::collections::BTreeSet;
use std::time::{Duration, Instant};

use astradrive_domain::DriveItemId;
use astradrive_domain::local_name::is_ignored;

use super::{Content, NodeId, StagedTarget, StreamingDrive};
use crate::ports::{
    Authenticator, BlockCache, BlockKey, CredentialStore, DriveService, SettingsRepository,
    StagingArea,
};

/// How long the offline items read from the settings are trusted: a file
/// manager asks about every file it shows.
const OFFLINE_ITEMS_TTL: Duration = Duration::from_secs(1);

/// The offline items of the account, and when they were read.
pub(super) type OfflineItems = Option<(Instant, BTreeSet<DriveItemId>)>;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FileState {
    /// In Drive only; downloaded when opened.
    Online,
    /// On this computer for now, until the cache needs the space.
    Cached,
    /// Kept on this computer.
    Offline,
    /// To be kept on this computer, but not all of it is yet.
    Downloading,
    /// Changed here, and not in Drive yet.
    Uploading,
    /// The same, and the last attempt was refused.
    Failed,
    /// Only on this computer: an editor's temporary file.
    Local,
}

impl FileState {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Online => "online",
            Self::Cached => "cached",
            Self::Offline => "offline",
            Self::Downloading => "downloading",
            Self::Uploading => "uploading",
            Self::Failed => "failed",
            Self::Local => "local",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Pinned {
    /// Made available offline itself.
    Itself,
    /// In a folder that is.
    Inside,
    No,
}

impl Pinned {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Itself => "itself",
            Self::Inside => "inside",
            Self::No => "no",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileStatus {
    pub state: FileState,
    pub pinned: Pinned,
    /// `None` for files not in Drive yet.
    pub id: Option<DriveItemId>,
}

impl<A, C, D, K, S, G> StreamingDrive<'_, A, C, D, K, S, G>
where
    A: Authenticator,
    C: CredentialStore,
    D: DriveService,
    K: BlockCache,
    S: SettingsRepository,
    G: StagingArea,
{
    /// `None` for what is not in Drive nor going there. Never waits for Drive.
    pub fn status(&self, node: NodeId) -> Option<FileStatus> {
        let content = self.state.table().content(node)?;
        let pinned = self.pinned(node);
        let kept = pinned != Pinned::No;
        let (state, id) = match content {
            Content::Folder(id) => (
                if kept {
                    FileState::Offline
                } else {
                    FileState::Online
                },
                Some(id),
            ),
            // Its shortcut is always here, but opens in the browser.
            Content::Shortcut { id, .. } => (FileState::Online, Some(id)),
            Content::File {
                id, size, version, ..
            } => {
                let state = match (self.is_cached(&id, &version, size), kept) {
                    (true, true) => FileState::Offline,
                    (true, false) => FileState::Cached,
                    (false, true) => FileState::Downloading,
                    (false, false) => FileState::Online,
                };
                (state, Some(id))
            }
            Content::Staged(key) => {
                let table = self.state.table();
                let staging = table.staged.get(&key)?;
                let id = match &staging.file.target {
                    StagedTarget::Existing { id, .. } => Some(id.clone()),
                    StagedTarget::New { .. } => None,
                };
                let state = if is_ignored(&staging.file.name) {
                    FileState::Local
                } else if staging.failed {
                    FileState::Failed
                } else if staging.dirty() {
                    FileState::Uploading
                } else if kept {
                    FileState::Offline
                } else {
                    FileState::Cached
                };
                (state, id)
            }
            _ => return None,
        };
        Some(FileStatus { state, pinned, id })
    }

    pub(super) fn is_cached(&self, id: &DriveItemId, version: &str, size: u64) -> bool {
        (0..size.div_ceil(self.state.config.block_size)).all(|index| {
            let block = BlockKey {
                file: id.clone(),
                version: version.to_owned(),
                index,
            };
            let block_size = self.state.config.block_size;
            self.cache
                .contains(&block, (size - index * block_size).min(block_size))
        })
    }

    fn pinned(&self, node: NodeId) -> Pinned {
        let offline = self.offline_items();
        if offline.is_empty() {
            return Pinned::No;
        }
        let table = self.state.table();
        let is_offline = |node| {
            match table.nodes.get(&node).map(|n| &n.content) {
            Some(Content::Folder(id) | Content::File { id, .. } | Content::Shortcut { id, .. }) => {
                offline.contains(id)
            }
            Some(Content::Staged(key)) => table.staged.get(key).is_some_and(|s| {
                matches!(&s.file.target, StagedTarget::Existing { id, .. } if offline.contains(id))
            }),
            _ => false,
        }
        };
        if is_offline(node) {
            return Pinned::Itself;
        }
        let mut seen = BTreeSet::from([node]);
        let mut above = vec![node];
        while let Some(node) = above.pop() {
            for dir in table.dirs_of(node) {
                if is_offline(dir) {
                    return Pinned::Inside;
                }
                if seen.insert(dir) {
                    above.push(dir);
                }
            }
        }
        Pinned::No
    }

    fn offline_items(&self) -> BTreeSet<DriveItemId> {
        let Ok(mut known) = self.state.offline_items.lock() else {
            return BTreeSet::new();
        };
        if let Some((at, items)) = &*known
            && at.elapsed() < OFFLINE_ITEMS_TTL
        {
            return items.clone();
        }
        let items: BTreeSet<DriveItemId> = self
            .settings
            .load()
            .map(|s| s.offline_items(&self.account.id).cloned().collect())
            .unwrap_or_default();
        *known = Some((Instant::now(), items.clone()));
        items
    }
}
