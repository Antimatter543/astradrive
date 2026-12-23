//! Streaming: an account's whole Drive shown as a folder tree whose file
//! contents are fetched only when read, in blocks kept in a cache.
//!
//! This is the logic behind the virtual filesystem; the FUSE adapter only
//! translates kernel requests into these calls. Writes (see `write.rs`) go
//! to a staging area first and are uploaded when the file is closed.
//!
//! Same-name siblings are numbered (`report (2).txt`), and each keeps the
//! name it is shown under while that name still fits (`assign_names`),
//! so siblings joining or leaving never give a path to another file: a
//! program saving by path would otherwise write into that other file. The
//! names numbering alone would not tell are recorded in the index
//! (`DriveService::set_local_names`), so they stay after a restart and
//! `Offline` resolves paths the same way.

mod index;
mod queue;
mod status;
mod trash_dir;
mod upload;
mod write;

#[cfg(test)]
mod tests;

use std::collections::{HashMap, HashSet, VecDeque};
use std::ops::Range;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant, SystemTime};

use astradrive_domain::local_name::{assign_names, google_doc_shortcut, local_name};
use astradrive_domain::{Account, DriveItem, DriveItemId, DriveKind, ItemKind};
use md5::{Digest, Md5};

use crate::ports::{
    AccessToken, Authenticator, BlockCache, BlockKey, CredentialStore, DriveService, PortError,
    SettingsRepository, StagedFile, StagedTarget, StagingArea,
};
use crate::{AppError, TokenProvider};

pub use index::{IndexUpdate, IndexedDrive, REBUILD_INTERVAL, UpdateIndex};
pub use queue::{SendChanges, Sent, Undone};
pub use status::{FileState, FileStatus, Pinned};
pub use upload::{ReadyUpload, UploadOutcome, Uploads};

/// Files written here that are not in Drive yet.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Waiting {
    pub files: usize,
    /// Names of those whose upload failed other than for being offline.
    pub failed: Vec<String>,
}

/// Where a file that is not in Drive yet stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum UploadState {
    Sending,
    Failed,
    Waiting,
}

/// A file written here that is not in Drive yet.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Unsent {
    pub name: String,
    pub state: UploadState,
    pub sent: u64,
    pub size: u64,
}

/// Identifies a node for the lifetime of a mount (the FUSE inode number).
pub type NodeId = u64;

/// The account folder itself.
pub const ROOT: NodeId = 1;

/// Where the local names of shared drives are recorded in the index, in place
/// of a folder id (never a Drive id: those have no colon).
pub(crate) const SHARED_DRIVES_NAMES: &str = ":shared-drives";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NodeKind {
    Dir,
    File,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NodeAttr {
    pub id: NodeId,
    pub kind: NodeKind,
    pub size: u64,
    pub modified: SystemTime,
    /// Only the owner may enter it (the desktop trash requires that).
    pub private: bool,
    /// Someone else's file the user may only read.
    pub read_only: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    pub name: String,
    pub attr: NodeAttr,
}

/// Why a filesystem request failed; the FUSE adapter turns it into an errno.
#[derive(Debug)]
pub enum StreamError {
    NotFound,
    /// The item exists but the user may not do that (e.g. editing a Google
    /// Doc's shortcut, deleting someone else's file in a shared drive).
    NotPermitted,
    NotEmpty,
    IsDir,
    NotDir,
    Failed(AppError),
}

impl From<AppError> for StreamError {
    fn from(error: AppError) -> Self {
        Self::Failed(error)
    }
}

#[derive(Debug, Clone, Copy)]
pub struct StreamConfig {
    /// How long a folder listing is trusted before asking Drive again. An
    /// older one is still shown at once, and refreshed in the background.
    pub listing_ttl: Duration,
    /// Content is fetched and cached in blocks of this many bytes.
    pub block_size: u64,
    /// While a file is read sequentially, a missing block is fetched together
    /// with the next ones, up to this many, in a single request.
    pub readahead_blocks: u64,
    /// New files are uploaded once unchanged for this long, not on every
    /// close: programs often close a file more than once while creating it,
    /// and save through a temporary file they rename over the original.
    pub new_file_quiet: Duration,
    /// A file still open is uploaded only once unchanged for this long, not
    /// halfway through being written.
    pub open_quiet: Duration,
    /// After a failed upload, wait this long before retrying.
    pub retry_backoff: Duration,
    /// The same when there was no connection at all.
    pub offline_backoff: Duration,
    /// What Drive has of a file is looked at again when transferring its
    /// content takes longer than this: it may change meanwhile.
    pub recheck_after: Duration,
}

impl Default for StreamConfig {
    fn default() -> Self {
        Self {
            listing_ttl: Duration::from_secs(30),
            block_size: 1 << 20,
            readahead_blocks: 8,
            new_file_quiet: Duration::from_secs(2),
            open_quiet: Duration::from_secs(10),
            retry_backoff: Duration::from_secs(60),
            offline_backoff: Duration::from_secs(15),
            recheck_after: Duration::from_secs(5),
        }
    }
}

#[derive(Debug, Clone)]
enum Content {
    /// The account folder: My Drive and, if any, the shared drives folder.
    Root,
    SharedDrives,
    Folder(DriveItemId),
    File {
        id: DriveItemId,
        size: u64,
        version: String,
        /// Whether the user may change it.
        editable: bool,
    },
    /// A Google Doc, shown as its generated `.html` shortcut.
    Shortcut {
        id: DriveItemId,
        bytes: Vec<u8>,
    },
    /// Content held in the staging area (being edited, or not uploaded yet).
    Staged(String),
    /// A folder that exists only on this computer: the desktop trash
    /// (`.Trash-<uid>` with `files/` and `info/`), see `trash_dir.rs`.
    Local(LocalDir),
    /// A desktop trash description (`info/*.trashinfo`), kept in memory.
    TrashInfo(Vec<u8>),
    /// Something moved to the desktop trash, i.e. to the Drive trash.
    Trashed {
        id: DriveItemId,
        dir: bool,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LocalDir {
    Trash,
    TrashFiles,
    TrashInfo,
    /// An empty folder some trash implementations create in `files/` before
    /// renaming the trashed folder over it.
    Placeholder,
}

#[derive(Debug, Clone)]
struct Node {
    content: Content,
    modified: SystemTime,
}

/// A staged file, as this mount knows it.
#[derive(Debug, Clone)]
struct Staging {
    file: StagedFile,
    len: u64,
    /// Bumped by every write; the content is uploaded when it differs from
    /// `uploaded`, so writes during an upload are not lost.
    generation: u64,
    uploaded: u64,
    /// Last write, for `new_file_quiet`.
    changed: Instant,
    /// Set after a failed upload, for `retry_backoff`.
    retry_after: Option<Instant>,
    /// Whether the last upload failed for a reason other than being offline.
    failed: bool,
    /// Uploads that failed in a row.
    attempts: u32,
    /// Whether the staging area has its details, so it is uploaded after a
    /// restart. Not while it is only a copy of what is in Drive.
    saved: bool,
    /// An edit found after a crash that was not completely written: it must
    /// not replace the file, which is shown as it is in Drive meanwhile.
    interrupted: bool,
    /// What to tell once it is uploaded.
    outcome: UploadOutcome,
    /// How much of it the current upload has read.
    sent: u64,
}

impl Staging {
    fn new(file: StagedFile, len: u64) -> Self {
        Self {
            file,
            len,
            generation: 0,
            uploaded: 0,
            changed: Instant::now(),
            retry_after: None,
            failed: false,
            attempts: 0,
            saved: false,
            interrupted: false,
            outcome: UploadOutcome::default(),
            sent: 0,
        }
    }

    /// The folder a new file goes to, or the edited file itself.
    fn place(&self) -> &DriveItemId {
        match &self.file.target {
            StagedTarget::New { parent, .. } => parent,
            StagedTarget::Existing { id, .. } => id,
        }
    }

    /// Counts a change. Before it is made: an upload ending just then must
    /// not take the content for uploaded.
    fn touch(&mut self) {
        self.generation += 1;
        self.changed = Instant::now();
        self.file.modified = SystemTime::now();
        self.file.dated = None;
    }

    fn dirty(&self) -> bool {
        self.generation != self.uploaded
    }
}

#[derive(Default)]
struct Table {
    nodes: HashMap<NodeId, Node>,
    /// (parent, what the child is) → node, so a node keeps its id when its
    /// folder is listed again, even if it was renamed. See `place`.
    by_key: HashMap<(NodeId, String), NodeId>,
    /// The other way round.
    places: HashMap<NodeId, (NodeId, String)>,
    /// The name each node was last shown under, which it keeps while it
    /// still fits (also once its folder's listing is forgotten).
    shown: HashMap<NodeId, String>,
    listings: HashMap<NodeId, Listing>,
    /// Folders to list in the background (see `refresh_next`): stale ones
    /// shown first, then those listed ahead of being opened.
    refresh: VecDeque<NodeId>,
    /// Bumped whenever listings are forgotten, so a background listing that
    /// started before a change here is not stored over it.
    epoch: u64,
    /// What was last read of each file without a gap, to recognize sequential
    /// reads.
    runs: HashMap<NodeId, Range<u64>>,
    staged: HashMap<String, Staging>,
    /// Drive files being edited → their staging key.
    staged_by_drive: HashMap<DriveItemId, String>,
    /// How many times each file is open for writing. Its staged content must
    /// stay while it is, even once uploaded.
    writers: HashMap<NodeId, usize>,
    /// Uploads in flight: staging key → the Drive file it updates, if any.
    /// Kept apart from `staged`, as a staged file can be deleted or replaced
    /// while it uploads.
    uploading: HashMap<String, Option<DriveItemId>>,
    /// Folders new files can go to, and when that was asked.
    usable_folders: HashMap<DriveItemId, Instant>,
    /// Ids for the next new files.
    reserved_ids: Vec<DriveItemId>,
    /// When each file read was last seen at the version shown.
    checked: HashMap<DriveItemId, Instant>,
    /// Children that exist only on this computer, per folder.
    local_children: HashMap<NodeId, Vec<(String, NodeId)>>,
    next: NodeId,
}

/// Children of a listed folder, with their names.
#[derive(Debug, Clone)]
struct Listing {
    at: Instant,
    /// By name.
    children: Arc<Vec<(String, NodeId)>>,
    /// Whether its subfolders were queued to be listed ahead.
    expanded: bool,
}

impl Table {
    /// The [`place`](Staging::place) of each file that is not uploaded yet,
    /// without those Drive refused: when it takes them is not known.
    /// And whether any is being uploaded, or may already be in Drive, where it
    /// was when that began.
    fn on_their_way(&self) -> (Vec<DriveItemId>, bool) {
        let staged = self.staged.values();
        let expected = staged.filter(|s| s.dirty() && !s.failed && !s.file.stays_here());
        let (mut places, mut begun) = (Vec::new(), !self.uploading.is_empty());
        for staging in expected {
            places.push(staging.place().clone());
            begun |= matches!(staging.file.target, StagedTarget::New { id: Some(_), .. });
        }
        (places, begun)
    }

    fn attr(&self, id: NodeId) -> Option<NodeAttr> {
        let node = self.nodes.get(&id)?;
        let private = matches!(node.content, Content::Local(_));
        let read_only = matches!(
            node.content,
            Content::File {
                editable: false,
                ..
            }
        );
        let (kind, size, modified) = match &node.content {
            Content::Root | Content::SharedDrives | Content::Folder(_) | Content::Local(_) => {
                (NodeKind::Dir, 0, node.modified)
            }
            Content::TrashInfo(bytes) => (NodeKind::File, bytes.len() as u64, node.modified),
            Content::Trashed { dir: true, .. } => (NodeKind::Dir, 0, node.modified),
            Content::Trashed { dir: false, .. } => (NodeKind::File, 0, node.modified),
            Content::File { size, .. } => (NodeKind::File, *size, node.modified),
            Content::Shortcut { bytes, .. } => (NodeKind::File, bytes.len() as u64, node.modified),
            Content::Staged(key) => {
                let staging = self.staged.get(key)?;
                (NodeKind::File, staging.len, staging.file.date())
            }
        };
        Some(NodeAttr {
            id,
            kind,
            size,
            modified,
            private,
            read_only,
        })
    }

    fn content(&self, id: NodeId) -> Option<Content> {
        self.nodes.get(&id).map(|n| n.content.clone())
    }

    /// The node for `key` under `dir`, created if new.
    fn node_for(&mut self, dir: NodeId, key: String) -> NodeId {
        if let Some(id) = self.by_key.get(&(dir, key.clone())) {
            return *id;
        }
        let id = self.next;
        self.next += 1;
        self.place(id, dir, key);
        id
    }

    /// Makes `node` the child `key` of `dir`, and of no other folder.
    fn place(&mut self, node: NodeId, dir: NodeId, key: String) {
        self.unplace(node);
        if let Some(other) = self.by_key.insert((dir, key.clone()), node) {
            self.places.remove(&other);
        }
        self.places.insert(node, (dir, key));
    }

    fn unplace(&mut self, node: NodeId) {
        if let Some(place) = self.places.remove(&node) {
            self.by_key.remove(&place);
        }
    }

    /// The folder `node` is in, if any.
    fn dir_of(&self, node: NodeId) -> Option<NodeId> {
        self.places.get(&node).map(|(dir, _)| *dir)
    }

    /// Lets the folder `node` is in be listed again.
    fn invalidate_around(&mut self, node: NodeId) {
        if let Some(dir) = self.dir_of(node) {
            self.invalidate(dir);
        }
    }

    /// The nodes showing a staged file, if it was listed.
    fn nodes_of_staged(&self, key: &str) -> Vec<NodeId> {
        self.nodes
            .iter()
            .filter(|(_, node)| matches!(&node.content, Content::Staged(k) if k == key))
            .map(|(id, _)| *id)
            .collect()
    }

    /// Keeps the tree in step after the staged file `key` got another target
    /// than `before`: its nodes stay, now as the child it is.
    fn retargeted(&mut self, key: &str, before: &StagedTarget) {
        let Some(after) = self.staged.get(key).map(|s| s.file.target.clone()) else {
            return;
        };
        let child = |target: &StagedTarget| match target {
            StagedTarget::Existing { id, .. } => id.to_string(),
            StagedTarget::New { .. } => format!("staged:{key}"),
        };
        let (old, new) = (child(before), child(&after));
        if old == new {
            return;
        }
        if let StagedTarget::Existing { id, .. } = before
            && self.staged_by_drive.get(id).is_some_and(|k| k == key)
        {
            self.staged_by_drive.remove(id);
        }
        if let StagedTarget::Existing { id, .. } = &after {
            self.staged_by_drive.insert(id.clone(), key.to_owned());
        }
        for node in self.nodes_of_staged(key) {
            self.shown.remove(&node);
            if let Some(dir) = self.dir_of(node) {
                self.place(node, dir, new.clone());
                self.invalidate(dir);
            }
        }
    }

    /// Whether a program has this staged file open for writing.
    fn is_open(&self, key: &str) -> bool {
        let mut open = self.writers.keys().filter_map(|node| self.nodes.get(node));
        open.any(|node| matches!(&node.content, Content::Staged(k) if k == key))
    }

    /// Forgets a folder listing, so the next request asks Drive again.
    fn invalidate(&mut self, dir: NodeId) {
        self.listings.remove(&dir);
        self.epoch += 1;
    }

    /// Shows `node` as `name` in a folder, if it is listed, in place of
    /// another of that name.
    fn list_child(&mut self, dir: NodeId, name: &str, node: NodeId) {
        self.epoch += 1;
        self.shown.insert(node, name.to_owned());
        if let Some(listing) = self.listings.get_mut(&dir) {
            let children = Arc::make_mut(&mut listing.children);
            match children.binary_search_by(|(n, _)| n.as_str().cmp(name)) {
                Ok(at) => children[at].1 = node,
                Err(at) => children.insert(at, (name.to_owned(), node)),
            }
        }
    }

    fn unlist_child(&mut self, dir: NodeId, node: NodeId) {
        self.epoch += 1;
        if let Some(listing) = self.listings.get_mut(&dir) {
            Arc::make_mut(&mut listing.children).retain(|(_, n)| *n != node);
        }
    }

    fn invalidate_all(&mut self) {
        self.listings.clear();
        self.epoch += 1;
    }

    /// Queues `dir` to be listed in the background; `urgent` ones go first.
    fn queue_refresh(&mut self, dir: NodeId, urgent: bool) {
        let queued = self.refresh.iter().position(|d| *d == dir);
        match (queued, urgent) {
            (Some(at), true) => {
                self.refresh.remove(at);
                self.refresh.push_front(dir);
            }
            (Some(_), false) => {}
            (None, true) => self.refresh.push_front(dir),
            (None, false) => self.refresh.push_back(dir),
        }
    }

    /// A folder's listing, even if stale (then queued to be refreshed). The
    /// first time it is shown, its subfolders not listed yet are queued, so
    /// they open at once.
    fn shown_listing(&mut self, dir: NodeId, ttl: Duration) -> Option<Arc<Vec<(String, NodeId)>>> {
        let listing = self.listings.get_mut(&dir)?;
        let stale = listing.at.elapsed() >= ttl;
        let expand = !std::mem::replace(&mut listing.expanded, true);
        let children = listing.children.clone();
        if stale {
            self.queue_refresh(dir, true);
        }
        if expand {
            for (_, id) in children.iter() {
                let folder = self.nodes.get(id).is_some_and(|n| {
                    matches!(n.content, Content::Folder(_) | Content::SharedDrives)
                });
                if folder && !self.listings.contains_key(id) {
                    self.queue_refresh(*id, false);
                }
            }
        }
        Some(children)
    }
}

/// Locked until a download is done; then why it failed, if it did.
type Downloaded = Arc<tokio::sync::Mutex<Option<AppError>>>;

/// Blocks downloaded that could not be cached, as on a full disk: programs
/// read a few at a time, and would download them again each time.
struct Uncached {
    /// The first of them.
    from: BlockKey,
    data: Vec<u8>,
}

/// Blocks of a file being downloaded.
struct Fetching {
    file: DriveItemId,
    blocks: Range<u64>,
    done: Downloaded,
}

/// Dropped once the blocks are here, or will not come.
struct FetchClaim<'a> {
    state: &'a StreamState,
    result: tokio::sync::OwnedMutexGuard<Option<AppError>>,
    done: Downloaded,
}

impl Drop for FetchClaim<'_> {
    fn drop(&mut self) {
        if let Ok(mut fetching) = self.state.fetching.lock() {
            fetching.retain(|f| !Arc::ptr_eq(&f.done, &self.done));
        }
    }
}

/// What a mount remembers between requests. Shared by all of them.
pub struct StreamState {
    config: StreamConfig,
    /// Shown as the modification time of folders Drive gives none for.
    mounted_at: SystemTime,
    table: Mutex<Table>,
    /// Held while the details of a staged file change, on disk and in
    /// `table`. Taken before `table`, never after.
    details: Mutex<()>,
    offline_items: Mutex<status::OfflineItems>,
    fetching: Mutex<Vec<Fetching>>,
    uncached: Mutex<Option<Uncached>>,
}

impl StreamState {
    pub fn new(config: StreamConfig) -> Self {
        let mounted_at = SystemTime::now();
        let mut table = Table {
            next: ROOT + 1,
            ..Table::default()
        };
        table.nodes.insert(
            ROOT,
            Node {
                content: Content::Root,
                modified: mounted_at,
            },
        );
        Self {
            config,
            mounted_at,
            table: Mutex::new(table),
            details: Mutex::default(),
            offline_items: Mutex::default(),
            fetching: Mutex::default(),
            uncached: Mutex::default(),
        }
    }

    fn table(&self) -> std::sync::MutexGuard<'_, Table> {
        self.table.lock().expect("stream table poisoned")
    }

    fn details(&self) -> std::sync::MutexGuard<'_, ()> {
        self.details.lock().expect("staged details poisoned")
    }

    /// Lets uploads that failed be tried again at once, e.g. because the
    /// connection is back.
    pub fn retry_now(&self) {
        for staging in self.table().staged.values_mut() {
            staging.retry_after = None;
            staging.attempts = 0;
        }
    }

    /// Whether a program has a file open for writing.
    pub fn writing(&self) -> bool {
        !self.table().writers.is_empty()
    }

    /// Takes on downloading `blocks`; or, if another request is downloading
    /// the first of them, what is locked until it is done.
    fn start_fetching(
        &self,
        file: &DriveItemId,
        blocks: Range<u64>,
    ) -> Result<FetchClaim<'_>, Downloaded> {
        let mut fetching = self.fetching.lock().unwrap_or_else(PoisonError::into_inner);
        let covers = |f: &&Fetching| f.file == *file && f.blocks.contains(&blocks.start);
        if let Some(other) = fetching.iter().find(covers) {
            return Err(other.done.clone());
        }
        let done = Downloaded::default();
        let claim = FetchClaim {
            state: self,
            result: done.clone().try_lock_owned().expect("nobody else has it"),
            done: done.clone(),
        };
        fetching.push(Fetching {
            file: file.clone(),
            blocks,
            done,
        });
        Ok(claim)
    }

    /// Part of a block that could not be cached, if it is still here.
    fn uncached(&self, key: &BlockKey, block_size: u64, part: &Range<u64>) -> Option<Vec<u8>> {
        let uncached = self.uncached.lock().ok()?;
        let Uncached { from, data } = uncached.as_ref()?;
        if (&from.file, &from.version) != (&key.file, &key.version) {
            return None;
        }
        let start = key.index.checked_sub(from.index)? * block_size;
        let end = usize::try_from(start + part.end).ok()?;
        let start = usize::try_from(start + part.start).ok()?;
        data.get(start..end).map(<[u8]>::to_vec)
    }

    /// Whether there is or may soon be something to upload.
    pub fn may_upload(&self) -> bool {
        let table = self.table();
        let mut staged = table.staged.values();
        !table.writers.is_empty() || staged.any(|s| s.dirty() && !s.file.stays_here())
    }

    /// What was written here and is not in Drive yet, leaving out files that
    /// never go there (temporary ones).
    pub fn waiting(&self) -> Waiting {
        let mut waiting = Waiting::default();
        for staging in self.table().staged.values() {
            if staging.dirty() && !staging.file.stays_here() {
                waiting.files += 1;
                if staging.failed {
                    waiting.failed.push(staging.file.name.clone());
                }
            }
        }
        waiting
    }

    /// The first `limit` files that are not uploaded yet, those being sent
    /// first.
    pub fn unsent_files(&self, limit: usize) -> Vec<Unsent> {
        let mut files: Vec<_> = {
            let table = self.table();
            let staged = table.staged.values();
            let unsent = staged.filter(|s| s.dirty() && !s.file.stays_here());
            unsent
                .map(|s| Unsent {
                    name: s.file.name.clone(),
                    state: match table.uploading.contains_key(&s.file.key) {
                        true => UploadState::Sending,
                        false if s.failed => UploadState::Failed,
                        false => UploadState::Waiting,
                    },
                    sent: s.sent,
                    size: s.len,
                })
                .collect()
        };
        files.sort_by(|a, b| (a.state, &a.name).cmp(&(b.state, &b.name)));
        files.truncate(limit);
        files
    }

    /// The [`place`](Staging::place) of each file that is not uploaded yet.
    fn unsent(&self) -> HashSet<DriveItemId> {
        let table = self.table();
        let staged = table.staged.values();
        staged
            .filter(|s| s.dirty() && !s.file.stays_here())
            .map(|s| s.place().clone())
            .collect()
    }

    /// Forgets the listings an index update made out of date, so they are
    /// listed again (from the index) when next asked for.
    pub fn index_changed(&self, update: &IndexUpdate) {
        let mut table = self.table();
        if update.rebuilt {
            table.invalidate_all();
            return;
        }
        let stale: Vec<NodeId> = table
            .nodes
            .iter()
            .filter(|(_, node)| match &node.content {
                Content::Folder(id) => update.folders.contains(id),
                Content::Root | Content::SharedDrives => update.drives_changed,
                _ => false,
            })
            .map(|(id, _)| *id)
            .collect();
        for dir in stale {
            table.invalidate(dir);
        }
    }
}

/// One request against a mounted account.
pub struct StreamingDrive<'a, A, C, D> {
    tokens: &'a TokenProvider<A, C>,
    drive: &'a IndexedDrive<D>,
    cache: &'a dyn BlockCache,
    settings: &'a dyn SettingsRepository,
    staging: &'a dyn StagingArea,
    state: &'a StreamState,
    account: &'a Account,
    /// Gives what is inserted in the names of conflict copies.
    conflict_label: &'a (dyn Fn() -> String + Sync),
}

impl<'a, A, C, D> StreamingDrive<'a, A, C, D>
where
    A: Authenticator,
    C: CredentialStore,
    D: DriveService,
{
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        tokens: &'a TokenProvider<A, C>,
        drive: &'a IndexedDrive<D>,
        cache: &'a dyn BlockCache,
        settings: &'a dyn SettingsRepository,
        staging: &'a dyn StagingArea,
        state: &'a StreamState,
        account: &'a Account,
        conflict_label: &'a (dyn Fn() -> String + Sync),
    ) -> Self {
        Self {
            tokens,
            drive,
            cache,
            settings,
            staging,
            state,
            account,
            conflict_label,
        }
    }

    /// `None` for ids this mount never handed out.
    pub fn attr(&self, id: NodeId) -> Option<NodeAttr> {
        self.state.table().attr(id)
    }

    pub async fn list(&self, dir: NodeId) -> Result<Vec<Entry>, StreamError> {
        let children = self.children(dir).await?;
        let table = self.state.table();
        let local = table.local_children.get(&dir).into_iter().flatten();
        let entry = |(name, id): &(String, NodeId)| {
            Some(Entry {
                name: name.clone(),
                attr: table.attr(*id)?,
            })
        };
        Ok(children.iter().chain(local).filter_map(entry).collect())
    }

    pub async fn lookup(&self, dir: NodeId, name: &str) -> Result<Option<Entry>, StreamError> {
        let children = self.children(dir).await?;
        let table = self.state.table();
        let found = match children.binary_search_by(|(n, _)| n.as_str().cmp(name)) {
            Ok(at) => Some(children[at].1),
            Err(_) => {
                let mut local = table.local_children.get(&dir).into_iter().flatten();
                local.find(|(n, _)| n == name).map(|(_, id)| *id)
            }
        };
        Ok(found.and_then(|id| {
            Some(Entry {
                name: name.to_owned(),
                attr: table.attr(id)?,
            })
        }))
    }

    /// What is in a folder, apart from what is only on this computer.
    async fn children(&self, dir: NodeId) -> Result<Arc<Vec<(String, NodeId)>>, StreamError> {
        let ttl = self.state.config.listing_ttl;
        let shown = {
            let mut table = self.state.table();
            if matches!(table.content(dir), Some(Content::Local(_))) {
                drop(table);
                self.forget_restored(dir);
                return Ok(Arc::default());
            }
            (table.shown_listing(dir, ttl), table.epoch)
        };
        let (shown, epoch) = shown;
        if let Some(children) = shown {
            return Ok(children);
        }
        let fetched = self.fetch_children(dir).await?;
        let (children, record) = {
            let mut table = self.state.table();
            let record = self.store_listing(&mut table, dir, fetched);
            let children = table.shown_listing(dir, ttl);
            if table.epoch != epoch {
                // Something changed here meanwhile: listed again next time.
                table.listings.remove(&dir);
            }
            (children, record)
        };
        self.record_names(record);
        Ok(children.unwrap_or_default())
    }

    /// Up to `size` bytes from `offset`, fetching only the blocks not cached yet.
    pub async fn read(&self, node: NodeId, offset: u64, size: u32) -> Result<Vec<u8>, StreamError> {
        let content = self.state.table().content(node);
        match content {
            Some(Content::Shortcut { bytes, .. }) => {
                let start = usize::try_from(offset)
                    .unwrap_or(usize::MAX)
                    .min(bytes.len());
                let end = start.saturating_add(size as usize).min(bytes.len());
                Ok(bytes[start..end].to_vec())
            }
            Some(Content::TrashInfo(bytes)) => {
                let start = usize::try_from(offset)
                    .unwrap_or(usize::MAX)
                    .min(bytes.len());
                let end = start.saturating_add(size as usize).min(bytes.len());
                Ok(bytes[start..end].to_vec())
            }
            // Its content is in the Drive trash.
            Some(Content::Trashed { .. }) => Ok(Vec::new()),
            Some(Content::Staged(key)) => Ok(self
                .staging
                .read_at(&key, offset, size as usize)
                .map_err(AppError::Storage)?),
            Some(Content::File {
                id,
                size: file_size,
                version,
                ..
            }) => {
                let config = self.state.config;
                let end = offset.saturating_add(u64::from(size)).min(file_size);
                let sequential = {
                    let mut table = self.state.table();
                    let run = table.runs.entry(node).or_default();
                    // The kernel sends several requests at once, which may
                    // swap places on the way here.
                    let follows = offset.abs_diff(run.end) <= 2 * u64::from(size);
                    if run.is_empty() || !follows {
                        *run = offset..end;
                        false
                    } else {
                        run.end = run.end.max(end);
                        true
                    }
                };
                let ahead = if sequential {
                    config.readahead_blocks.max(1)
                } else {
                    1
                };
                Ok(self
                    .read_range(&id, &version, file_size, offset, end, ahead)
                    .await?)
            }
            Some(_) => Err(StreamError::IsDir),
            None => Err(StreamError::NotFound),
        }
    }

    /// After a [`read`](Self::read) at `offset`: if the file is being read from
    /// start to end, gets what comes next before it is asked for. Two requests'
    /// worth, so one is on its way while the other arrives. Once per block.
    pub async fn read_ahead(&self, node: NodeId, offset: u64, size: u32) {
        let StreamConfig {
            block_size,
            readahead_blocks: ahead,
            ..
        } = self.state.config;
        if offset % block_size >= u64::from(size) {
            return;
        }
        let (id, size, version) = {
            let table = self.state.table();
            let run = table.runs.get(&node);
            let long = run.is_some_and(|run| run.end - run.start >= ahead * block_size / 2);
            match table.nodes.get(&node).map(|n| &n.content) {
                Some(Content::File {
                    id, size, version, ..
                }) if long => (id.clone(), *size, version.clone()),
                _ => return,
            }
        };
        let next = offset / block_size + 1;
        let blocks = next..(next + 2 * ahead).min(size.div_ceil(block_size));
        for index in blocks {
            let key = BlockKey {
                file: id.clone(),
                version: version.clone(),
                index,
            };
            let len = (size - index * block_size).min(block_size);
            if self.cache.contains(&key, len) {
                continue;
            }
            if let Ok(_mine) = self.state.start_fetching(&id, index..index + ahead) {
                // Should it fail, whoever reads it asks again.
                let _ = self.fetch(&id, &version, index, size, ahead).await;
                return;
            }
        }
    }

    /// Bytes `offset..end` of a Drive file, block by block.
    async fn read_range(
        &self,
        id: &DriveItemId,
        version: &str,
        file_size: u64,
        offset: u64,
        end: u64,
        ahead: u64,
    ) -> Result<Vec<u8>, AppError> {
        let end = end.min(file_size);
        if offset >= end {
            return Ok(Vec::new());
        }
        let block_size = self.state.config.block_size;
        let mut out = Vec::with_capacity(usize::try_from(end - offset).unwrap_or(0));
        for index in offset / block_size..=(end - 1) / block_size {
            let start = index * block_size;
            let key = BlockKey {
                file: id.clone(),
                version: version.to_owned(),
                index,
            };
            let len = (file_size - start).min(block_size);
            let part = offset.max(start) - start..end.min(start + block_size) - start;
            loop {
                let cached = self.cache.read(&key, len, part.clone());
                let cached = cached.map_err(AppError::Storage)?;
                let cached = cached.or_else(|| self.state.uncached(&key, block_size, &part));
                if let Some(data) = cached {
                    out.extend(data);
                    break;
                }
                // The kernel reads ahead, with several requests at once.
                let mut mine = match self.state.start_fetching(id, index..index + ahead) {
                    Ok(mine) => mine,
                    // It would fail alike, after another timeout.
                    Err(other) => match &*other.lock().await {
                        Some(e) => return Err(e.clone()),
                        None => continue,
                    },
                };
                let block = self.fetch(id, version, index, file_size, ahead).await;
                *mine.result = block.as_ref().err().cloned();
                let block = block?;
                let part = usize::try_from(part.start).unwrap_or(0)
                    ..usize::try_from(part.end).unwrap_or(0);
                out.extend_from_slice(&block[part]);
                break;
            }
        }
        Ok(out)
    }

    /// Gets block `index` from Drive, together with the following blocks,
    /// `ahead` in all (fewer at the end of the file), and caches them.
    async fn fetch(
        &self,
        id: &DriveItemId,
        version: &str,
        index: u64,
        file_size: u64,
        ahead: u64,
    ) -> Result<Vec<u8>, AppError> {
        let block_size = self.state.config.block_size;
        let key = |index| BlockKey {
            file: id.clone(),
            version: version.to_owned(),
            index,
        };
        let expected = |index: u64| file_size.saturating_sub(index * block_size).min(block_size);
        let last = file_size.saturating_sub(1) / block_size;
        let count = ahead.min(last.saturating_sub(index) + 1);
        let token = self.tokens.access_token(self.account).await?;
        let data = self
            .drive
            .google()
            .download_range(&token, id, index * block_size, count * block_size)
            .await
            .map_err(AppError::Drive)?;
        let wanted: u64 = (index..index + count).map(expected).sum();
        if data.len() as u64 != wanted {
            return Err(AppError::Drive(PortError::new(
                "file changed while being read",
            )));
        }
        // Drive sends what the file is now, not the version asked about.
        let whole = index == 0 && count == last + 1;
        let current = if whole && is_md5(version) {
            md5_of(&data) == version
        } else {
            self.is_current(&token, id, version).await
        };
        if !current {
            self.cache.forget(id, version);
            return Err(AppError::Drive(PortError::new(
                "file changed while being read",
            )));
        }
        let block_len = usize::try_from(block_size).unwrap_or(usize::MAX);
        let mut chunks = data.chunks(block_len).zip(index..);
        let cached = chunks.all(|(chunk, index)| self.cache.put(&key(index), chunk).is_ok());
        let block = data[..block_len.min(data.len())].to_vec();
        if let Ok(mut uncached) = self.state.uncached.lock() {
            let from = key(index);
            *uncached = (!cached).then_some(Uncached { from, data });
        }
        Ok(block)
    }

    /// Whether a file is still at `version` in Drive. Not asked every time,
    /// and taken for granted if Drive does not answer.
    async fn is_current(&self, token: &AccessToken, id: &DriveItemId, version: &str) -> bool {
        let checked = self.state.table().checked.get(id).copied();
        if checked.is_some_and(|at| at.elapsed() < self.state.config.recheck_after) {
            return true;
        }
        match self.drive.google().look(token, id).await {
            Ok((item, _)) if version_of(&item) != version => false,
            Ok(_) => {
                let mut table = self.state.table();
                table.checked.insert(id.clone(), Instant::now());
                true
            }
            Err(_) => true,
        }
    }

    /// Lists the next folder waiting to be listed in the background, if any
    /// (`false` once none is left). One that became fresh meanwhile is
    /// skipped; if listing fails (e.g. offline), the stale listing is kept
    /// and trusted for another `listing_ttl` before trying again.
    pub async fn refresh_next(&self) -> bool {
        let (dir, epoch) = {
            let mut table = self.state.table();
            let Some(dir) = table.refresh.pop_front() else {
                return false;
            };
            let ttl = self.state.config.listing_ttl;
            let fresh = table
                .listings
                .get(&dir)
                .is_some_and(|l| l.at.elapsed() < ttl);
            if fresh {
                return true;
            }
            (dir, table.epoch)
        };
        let fetched = self.fetch_children(dir).await;
        let record = {
            let mut table = self.state.table();
            match fetched {
                Ok(fetched) if table.epoch == epoch => self.store_listing(&mut table, dir, fetched),
                // Something changed here meanwhile; the next request lists it again.
                Ok(_) => None,
                Err(_) => {
                    if let Some(listing) = table.listings.get_mut(&dir) {
                        listing.at = Instant::now();
                    }
                    None
                }
            }
        };
        self.record_names(record);
        true
    }

    /// Whether folders are waiting to be listed in the background.
    pub fn refresh_pending(&self) -> bool {
        !self.state.table().refresh.is_empty()
    }

    /// A folder's children in Drive, not numbered yet.
    async fn fetch_children(&self, dir: NodeId) -> Result<Fetched, StreamError> {
        let content = self
            .state
            .table()
            .content(dir)
            .ok_or(StreamError::NotFound)?;
        let mut children: Vec<Child> = Vec::new();
        match content {
            Content::Root => {
                let settings = self.settings.load().map_err(AppError::Storage)?;
                let drives = self.drives().await?;
                for drive in &drives {
                    if drive.kind == DriveKind::MyDrive {
                        children.push((
                            "my-drive".into(),
                            settings.my_drive_folder.clone(),
                            Content::Folder(drive.root.clone()),
                            self.state.mounted_at,
                        ));
                    }
                }
                if drives
                    .iter()
                    .any(|d| matches!(d.kind, DriveKind::Shared { .. }))
                {
                    children.push((
                        "shared-drives".into(),
                        settings.shared_drives_folder.clone(),
                        Content::SharedDrives,
                        self.state.mounted_at,
                    ));
                }
            }
            Content::SharedDrives => {
                let drives = self.drives().await?;
                let shared: Vec<(DriveItemId, String)> = drives
                    .into_iter()
                    .filter_map(|d| match d.kind {
                        DriveKind::Shared { name } => Some((d.root, name)),
                        DriveKind::MyDrive => None,
                    })
                    .collect();
                for (id, name) in shared {
                    children.push((
                        id.to_string(),
                        local_name(&name, &ItemKind::Folder),
                        Content::Folder(id),
                        self.state.mounted_at,
                    ));
                }
                let names_at = DriveItemId::new(SHARED_DRIVES_NAMES);
                return Ok(Fetched {
                    children,
                    recorded: self.drive.local_names(&names_at),
                    names_at: Some(names_at),
                });
            }
            Content::Folder(folder) => {
                let items = match self.drive.known_children(&folder) {
                    Some(items) => items,
                    None => {
                        let token = self.tokens.access_token(self.account).await?;
                        self.drive
                            .google()
                            .children(&token, &folder)
                            .await
                            .map_err(AppError::Drive)?
                    }
                };
                let shown: Vec<DriveItem> = items
                    .into_iter()
                    .filter(|i| content_of(i).is_some())
                    .collect();
                for item in shown {
                    let content = content_of(&item).expect("filtered above");
                    children.push((
                        item.id.to_string(),
                        local_name(&item.name, &item.kind),
                        content,
                        item.modified,
                    ));
                }
                return Ok(Fetched {
                    children,
                    recorded: self.drive.local_names(&folder),
                    names_at: Some(folder),
                });
            }
            _ => return Err(StreamError::NotDir),
        }
        // The account folder: its two entries are never numbered.
        Ok(Fetched {
            children,
            names_at: None,
            recorded: HashMap::new(),
        })
    }

    /// Records the names `store_listing` says are not recorded yet.
    fn record_names(&self, record: Option<(DriveItemId, HashMap<DriveItemId, String>)>) {
        if let Some((folder, names)) = record {
            self.drive.set_local_names(&folder, &names);
        }
    }

    /// Known ones (from the index) need no token: they are shown offline
    /// even when it cannot be renewed.
    async fn drives(&self) -> Result<Vec<astradrive_domain::Drive>, StreamError> {
        if let Some(drives) = self.drive.known_drives() {
            return Ok(drives);
        }
        let token = self.tokens.access_token(self.account).await?;
        Ok(self.drive.drives(&token).await.map_err(AppError::Drive)?)
    }

    /// Records `dir`'s children, keeping the nodes of those listed before
    /// and the names they were shown under. Returns the names to record in
    /// the index, when they differ from those recorded there.
    fn store_listing(
        &self,
        table: &mut Table,
        dir: NodeId,
        fetched: Fetched,
    ) -> Option<(DriveItemId, HashMap<DriveItemId, String>)> {
        let Fetched {
            mut children,
            names_at,
            recorded,
        } = fetched;
        let folder_id = match table.content(dir) {
            Some(Content::Folder(folder)) => Some(folder),
            _ => None,
        };
        // New files that reached Drive though its answer did not reach here:
        // shown once, as what is staged. Those in the trash are not shown.
        let arrived: HashSet<String> = table
            .staged
            .values()
            .filter_map(|s| match &s.file.target {
                StagedTarget::New { id, .. } => id.as_ref().map(ToString::to_string),
                StagedTarget::Existing { id, .. } => s.file.trashed.then(|| id.to_string()),
            })
            .collect();
        children.retain(|(key, ..)| !arrived.contains(key));
        // New files not uploaded yet (or never: editors' temporary files).
        let pending: Vec<(String, String)> = table
            .staged
            .values()
            .filter(|s| {
                let parent = match &s.file.target {
                    StagedTarget::New { parent, .. } => Some(parent),
                    StagedTarget::Existing { .. } => None,
                };
                !s.file.trashed && parent.is_some() && parent == folder_id.as_ref()
            })
            .map(|s| (s.file.key.clone(), s.file.name.clone()))
            .collect();
        let mut record = None;
        let mut names: Vec<String> = children.iter().map(|c| c.1.clone()).collect();
        if let Some(names_at) = names_at {
            let items: Vec<(DriveItemId, String)> = children
                .iter()
                .map(|(key, name, ..)| (DriveItemId::new(key.as_str()), name.clone()))
                .collect();
            // They were here first: a file of the same name that appears in
            // Drive meanwhile gets a number, and saving again saves to them.
            let waiting: HashMap<DriveItemId, String> = pending
                .iter()
                .map(|(key, name)| (DriveItemId::new(format!("staged:{key}")), name.clone()))
                .collect();
            let all = items.iter().map(|(id, name)| (id, name)).chain(&waiting);
            let mut assigned = assign_names(all.map(|(id, n)| (id, n.clone())), |id| {
                if let Some(name) = waiting.get(id) {
                    return Some(name.clone());
                }
                table
                    .by_key
                    .get(&(dir, id.to_string()))
                    .and_then(|node| table.shown.get(node))
                    .or_else(|| recorded.get(id))
                    .filter(|name| !waiting.values().any(|w| w == *name))
                    .cloned()
            });
            assigned.retain(|id, _| !waiting.contains_key(id));
            names = items.iter().map(|(id, _)| assigned[id].clone()).collect();
            let wanted = names_to_record(&items, &assigned);
            if wanted != recorded {
                record = Some((names_at, wanted));
            }
        }
        let mut listing = Vec::with_capacity(children.len());
        for ((key, _, mut content, modified), name) in children.into_iter().zip(names) {
            let id = table.node_for(dir, key);
            table.shown.insert(id, name.clone());
            // A file being edited shows its staged content, not Drive's.
            if let Content::File { id: drive_id, .. } = &content
                && let Some(staged) = table.staged_by_drive.get(drive_id)
            {
                content = Content::Staged(staged.clone());
            }
            table.nodes.insert(id, Node { content, modified });
            listing.push((name, id));
        }
        for (key, name) in pending {
            let id = table.node_for(dir, format!("staged:{key}"));
            table.nodes.insert(
                id,
                Node {
                    content: Content::Staged(key),
                    modified: self.state.mounted_at,
                },
            );
            listing.push((name, id));
        }
        listing.sort();
        table.listings.insert(
            dir,
            Listing {
                at: Instant::now(),
                children: listing.into(),
                expanded: false,
            },
        );
        record
    }
}

/// A folder's child as Drive lists it: (key, name, content, modified). For
/// Drive items the key is their id and the name their local name, before
/// same-name siblings are numbered.
type Child = (String, String, Content, SystemTime);

/// A folder's children, and where the names kept for them are recorded.
struct Fetched {
    children: Vec<Child>,
    /// `None` for the account folder, whose entries are never numbered.
    names_at: Option<DriveItemId>,
    /// The names recorded there.
    recorded: HashMap<DriveItemId, String>,
}

/// The names to record for a folder: those shown numbered. Any other item
/// shows its local name as is, which is what it gets again from the recorded
/// ones (the others of its name are all recorded, with numbered names).
fn names_to_record(
    items: &[(DriveItemId, String)],
    assigned: &std::collections::BTreeMap<DriveItemId, String>,
) -> HashMap<DriveItemId, String> {
    items
        .iter()
        .filter(|(id, name)| assigned[id] != *name)
        .map(|(id, _)| (id.clone(), assigned[id].clone()))
        .collect()
}

/// Whether a version (see [`version_of`]) is the content's MD5.
pub(crate) fn is_md5(version: &str) -> bool {
    version.len() == 32
}

pub(crate) fn hex(hash: Md5) -> String {
    use std::fmt::Write;
    hash.finalize().iter().fold(String::new(), |mut hex, byte| {
        let _ = write!(hex, "{byte:02x}");
        hex
    })
}

fn md5_of(data: &[u8]) -> String {
    hex(Md5::new_with_prefix(data))
}

/// Drive's version of a file's content: its MD5, or else its modification time.
pub(crate) fn version_of(item: &DriveItem) -> String {
    match &item.kind {
        ItemKind::File { md5: Some(md5), .. } => md5.clone(),
        _ => {
            let nanos = item
                .modified
                .duration_since(SystemTime::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos();
            format!("t{nanos}")
        }
    }
}

/// How a Drive item appears in the tree; `None` for items not shown.
fn content_of(item: &DriveItem) -> Option<Content> {
    match &item.kind {
        ItemKind::Folder => Some(Content::Folder(item.id.clone())),
        ItemKind::File { size, .. } => Some(Content::File {
            id: item.id.clone(),
            size: *size,
            version: version_of(item),
            editable: item.capabilities.edit,
        }),
        ItemKind::GoogleDoc { url } => Some(Content::Shortcut {
            id: item.id.clone(),
            bytes: google_doc_shortcut(&item.name, url).into_bytes(),
        }),
        ItemKind::Shortcut | ItemKind::NotDownloadable => None,
    }
}
