//! FUSE filesystem for streaming: translates kernel requests into calls on a
//! [`StreamBackend`], each answered from a task on the Tokio runtime so a slow
//! download or upload never holds up other requests.

use std::collections::HashMap;
use std::ffi::OsStr;
use std::future::Future;
use std::io;
use std::os::unix::fs::MetadataExt;
use std::path::Path;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};

use astradrive_application::streaming::{
    Entry, FileStatus, NodeAttr, NodeId, NodeKind, StreamError,
};
use astradrive_domain::StorageQuota;
use fuser::{
    BsdFileFlags, Config, Errno, FileAttr, FileHandle, FileType, Filesystem, FopenFlags,
    Generation, INodeNo, InitFlags, KernelConfig, LockOwner, MountOption, OpenFlags, RenameFlags,
    ReplyAttr, ReplyCreate, ReplyData, ReplyDirectory, ReplyEmpty, ReplyEntry, ReplyOpen,
    ReplyStatfs, ReplyWrite, ReplyXattr, Request, TimeOrNow, WriteFlags,
};

/// How long the kernel may reuse attributes and names before asking again.
const TTL: Duration = Duration::from_secs(1);
/// How long unmounting waits for files just closed to be saved.
const CLOSE_TIMEOUT: Duration = Duration::from_secs(30);
const BLOCK_SIZE: u32 = 4096;
const O_ACCMODE: i32 = 0o3;
const O_TRUNC: i32 = 0o1000;

/// What the filesystem needs from the application.
pub trait StreamBackend: Send + Sync + 'static {
    fn attr(&self, id: NodeId) -> Option<NodeAttr>;
    fn list(&self, dir: NodeId) -> impl Future<Output = Result<Vec<Entry>, StreamError>> + Send;
    fn lookup(
        &self,
        dir: NodeId,
        name: &str,
    ) -> impl Future<Output = Result<Option<Entry>, StreamError>> + Send;
    fn read(
        &self,
        id: NodeId,
        offset: u64,
        size: u32,
    ) -> impl Future<Output = Result<Vec<u8>, StreamError>> + Send;
    /// Called once such a read is answered, to get ready for the next one.
    fn read_ahead(&self, id: NodeId, offset: u64, size: u32) -> impl Future<Output = ()> + Send;
    fn create(
        &self,
        dir: NodeId,
        name: &str,
    ) -> impl Future<Output = Result<Entry, StreamError>> + Send;
    fn open_write(
        &self,
        id: NodeId,
        truncate: bool,
    ) -> impl Future<Output = Result<(), StreamError>> + Send;
    fn write(&self, id: NodeId, offset: u64, data: &[u8]) -> Result<u32, StreamError>;
    fn set_len(&self, id: NodeId, len: u64)
    -> impl Future<Output = Result<(), StreamError>> + Send;
    /// The date a program gives a file.
    fn set_modified(&self, id: NodeId, date: SystemTime) -> Result<(), StreamError>;
    /// A program closed a file it had open for writing.
    fn close_write(&self, id: NodeId) -> Result<(), StreamError>;
    /// Makes what was written so far survive a power cut.
    fn sync(&self, id: NodeId) -> Result<(), StreamError>;
    /// What to tell file managers about a file. Must not wait for Drive.
    fn status(&self, id: NodeId) -> Option<FileStatus>;
    fn mkdir(
        &self,
        dir: NodeId,
        name: &str,
    ) -> impl Future<Output = Result<Entry, StreamError>> + Send;
    fn unlink(
        &self,
        dir: NodeId,
        name: &str,
    ) -> impl Future<Output = Result<(), StreamError>> + Send;
    fn rmdir(
        &self,
        dir: NodeId,
        name: &str,
    ) -> impl Future<Output = Result<(), StreamError>> + Send;
    fn rename(
        &self,
        dir: NodeId,
        name: &str,
        new_dir: NodeId,
        new_name: &str,
    ) -> impl Future<Output = Result<(), StreamError>> + Send;
    /// For `df` and file managers' free-space display.
    fn quota(&self) -> impl Future<Output = Option<StorageQuota>> + Send;
    /// Called when a request fails unexpectedly, for logs.
    fn report(&self, error: &StreamError);
}

/// Owner of every file and folder: whoever owns the mount point.
#[derive(Clone, Copy)]
struct Owner {
    uid: u32,
    gid: u32,
}

impl Owner {
    fn file_attr(self, attr: &NodeAttr) -> FileAttr {
        let (kind, perm, nlink) = match attr.kind {
            // The desktop trash must be private to its owner.
            NodeKind::Dir if attr.private => (FileType::Directory, 0o700, 2),
            NodeKind::Dir => (FileType::Directory, 0o755, 2),
            // Someone else's file, only shared for reading.
            NodeKind::File if attr.read_only => (FileType::RegularFile, 0o444, 1),
            NodeKind::File => (FileType::RegularFile, 0o644, 1),
        };
        FileAttr {
            ino: INodeNo(attr.id),
            size: attr.size,
            blocks: attr.size.div_ceil(512),
            atime: attr.modified,
            mtime: attr.modified,
            ctime: attr.modified,
            crtime: attr.modified,
            kind,
            perm,
            nlink,
            uid: self.uid,
            gid: self.gid,
            rdev: 0,
            blksize: BLOCK_SIZE,
            flags: 0,
        }
    }
}

fn errno<B: StreamBackend>(backend: &B, error: &StreamError) -> Errno {
    match error {
        StreamError::NotFound => Errno::ENOENT,
        StreamError::NotPermitted => Errno::EACCES,
        StreamError::NotEmpty => Errno::ENOTEMPTY,
        StreamError::IsDir => Errno::EISDIR,
        StreamError::NotDir => Errno::ENOTDIR,
        StreamError::Failed(_) => {
            backend.report(error);
            Errno::EIO
        }
    }
}

fn utf8(name: &OsStr) -> Result<String, Errno> {
    name.to_str().map(str::to_owned).ok_or(Errno::EINVAL)
}

/// Handles only tell whether the file was opened for writing.
const READING: FileHandle = FileHandle(0);
const WRITING: FileHandle = FileHandle(1);

/// Extended attributes with a file's status: `user.astradrive.state`,
/// `.pinned` and `.id`.
const XATTR_PREFIX: &str = "user.astradrive.";

struct StreamFs<B> {
    backend: Arc<B>,
    runtime: tokio::runtime::Handle,
    owner: Owner,
    listings: Listings,
    /// How many files are being closed.
    closing: Arc<AtomicUsize>,
}

/// What each open folder had in it when its listing began: read in several
/// requests, it must not skip any because others are deleted meanwhile.
type Listings = Arc<Mutex<HashMap<FileHandle, Arc<Vec<Entry>>>>>;

impl<B: StreamBackend> StreamFs<B> {
    /// Runs `task` on the runtime; it answers the request itself.
    fn spawn<F>(&self, task: impl FnOnce(Arc<B>, Owner) -> F)
    where
        F: Future<Output = ()> + Send + 'static,
    {
        self.runtime.spawn(task(self.backend.clone(), self.owner));
    }

    /// The same for what takes long on this computer's disk, apart so other
    /// requests go on meanwhile.
    fn spawn_blocking(&self, task: impl FnOnce(&B) + Send + 'static) {
        let backend = self.backend.clone();
        self.runtime.spawn_blocking(move || task(&backend));
    }
}

impl<B: StreamBackend> Filesystem for StreamFs<B> {
    /// What the kernel may do differently, if it can (since Linux 5.12).
    fn init(&mut self, _req: &Request, config: &mut KernelConfig) -> io::Result<()> {
        for flag in [
            // Opening to replace all of a file says so. Else it is opened to
            // be edited first, for which its old content would be downloaded.
            InitFlags::FUSE_ATOMIC_O_TRUNC,
            // Nothing here has set-user-ID bits or capabilities a write would
            // have to take away. Else the kernel asks before each write.
            InitFlags::FUSE_HANDLE_KILLPRIV_V2,
        ] {
            let _ = config.add_capabilities(flag);
        }
        Ok(())
    }

    fn lookup(&self, _req: &Request, parent: INodeNo, name: &OsStr, reply: ReplyEntry) {
        let name = match utf8(name) {
            Ok(name) => name,
            Err(e) => return reply.error(e),
        };
        self.spawn(|backend, owner| async move {
            match backend.lookup(parent.0, &name).await {
                Ok(Some(entry)) => reply.entry(&TTL, &owner.file_attr(&entry.attr), Generation(0)),
                Ok(None) => reply.error(Errno::ENOENT),
                Err(e) => reply.error(errno(&*backend, &e)),
            }
        });
    }

    fn getattr(&self, _req: &Request, ino: INodeNo, _fh: Option<FileHandle>, reply: ReplyAttr) {
        match self.backend.attr(ino.0) {
            Some(attr) => reply.attr(&TTL, &self.owner.file_attr(&attr)),
            None => reply.error(Errno::ENOENT),
        }
    }

    fn setattr(
        &self,
        _req: &Request,
        ino: INodeNo,
        _mode: Option<u32>,
        _uid: Option<u32>,
        _gid: Option<u32>,
        size: Option<u64>,
        _atime: Option<TimeOrNow>,
        mtime: Option<TimeOrNow>,
        _ctime: Option<SystemTime>,
        _fh: Option<FileHandle>,
        _crtime: Option<SystemTime>,
        _chgtime: Option<SystemTime>,
        _bkuptime: Option<SystemTime>,
        _flags: Option<BsdFileFlags>,
        reply: ReplyAttr,
    ) {
        // Owners and modes are not kept in Drive.
        self.spawn(|backend, owner| async move {
            if let Some(size) = size
                && let Err(e) = backend.set_len(ino.0, size).await
            {
                return reply.error(errno(&*backend, &e));
            }
            let date = mtime.map(|time| match time {
                TimeOrNow::SpecificTime(date) => date,
                TimeOrNow::Now => SystemTime::now(),
            });
            if let Some(date) = date
                && let Err(e) = backend.set_modified(ino.0, date)
            {
                return reply.error(errno(&*backend, &e));
            }
            match backend.attr(ino.0) {
                Some(attr) => reply.attr(&TTL, &owner.file_attr(&attr)),
                None => reply.error(Errno::ENOENT),
            }
        });
    }

    fn open(&self, _req: &Request, ino: INodeNo, flags: OpenFlags, reply: ReplyOpen) {
        let truncate = flags.0 & O_TRUNC != 0;
        let writing = truncate || flags.0 & O_ACCMODE != 0;
        self.spawn(|backend, _| async move {
            match backend.attr(ino.0) {
                None => return reply.error(Errno::ENOENT),
                Some(attr) if attr.kind == NodeKind::Dir => return reply.error(Errno::EISDIR),
                Some(_) => {}
            }
            if writing && let Err(e) = backend.open_write(ino.0, truncate).await {
                return reply.error(errno(&*backend, &e));
            }
            let handle = if writing { WRITING } else { READING };
            reply.opened(handle, FopenFlags::empty());
        });
    }

    fn read(
        &self,
        _req: &Request,
        ino: INodeNo,
        _fh: FileHandle,
        offset: u64,
        size: u32,
        _flags: OpenFlags,
        _lock_owner: Option<LockOwner>,
        reply: ReplyData,
    ) {
        self.spawn(|backend, _| async move {
            match backend.read(ino.0, offset, size).await {
                Ok(data) => reply.data(&data),
                Err(e) => return reply.error(errno(&*backend, &e)),
            }
            backend.read_ahead(ino.0, offset, size).await;
        });
    }

    fn write(
        &self,
        _req: &Request,
        ino: INodeNo,
        _fh: FileHandle,
        offset: u64,
        data: &[u8],
        _write_flags: WriteFlags,
        _flags: OpenFlags,
        _lock_owner: Option<LockOwner>,
        reply: ReplyWrite,
    ) {
        // Local and fast: answered right away, keeping writes in order.
        match self.backend.write(ino.0, offset, data) {
            Ok(written) => reply.written(written),
            Err(e) => reply.error(errno(&*self.backend, &e)),
        }
    }

    /// Closing never fails nor waits for the upload: what was written is safe
    /// on this computer, and uploaded once the connection allows.
    fn flush(
        &self,
        _req: &Request,
        _ino: INodeNo,
        _fh: FileHandle,
        _lock_owner: LockOwner,
        reply: ReplyEmpty,
    ) {
        reply.ok();
    }

    fn release(
        &self,
        _req: &Request,
        ino: INodeNo,
        fh: FileHandle,
        _flags: OpenFlags,
        _lock_owner: Option<LockOwner>,
        _flush: bool,
        reply: ReplyEmpty,
    ) {
        if fh != WRITING {
            return reply.ok();
        }
        // Saves the content for good, which for a large file takes a while.
        self.closing.fetch_add(1, Ordering::SeqCst);
        let closing = self.closing.clone();
        self.spawn_blocking(move |backend| {
            match backend.close_write(ino.0) {
                Ok(()) => reply.ok(),
                Err(e) => reply.error(errno(backend, &e)),
            }
            closing.fetch_sub(1, Ordering::SeqCst);
        });
    }

    /// The status of a file, for file managers: `getfattr -n <name>`. Not
    /// listed (`listxattr`), so copying a file elsewhere does not copy it.
    fn getxattr(&self, _req: &Request, ino: INodeNo, name: &OsStr, size: u32, reply: ReplyXattr) {
        let name = name.to_str().and_then(|n| n.strip_prefix(XATTR_PREFIX));
        let Some(name) = name.map(str::to_owned) else {
            return reply.error(Errno::NO_XATTR);
        };
        // Looks on disk for how much of the file is there.
        self.spawn_blocking(move |backend| {
            let value = backend.status(ino.0).and_then(|s| match name.as_str() {
                "state" => Some(s.state.as_str().to_owned()),
                "pinned" => Some(s.pinned.as_str().to_owned()),
                "id" => s.id.map(|id| id.to_string()),
                _ => None,
            });
            let Some(value) = value else {
                return reply.error(Errno::NO_XATTR);
            };
            match u32::try_from(value.len()) {
                Ok(len) if size == 0 => reply.size(len),
                Ok(len) if len <= size => reply.data(value.as_bytes()),
                _ => reply.error(Errno::ERANGE),
            }
        });
    }

    fn fsync(
        &self,
        _req: &Request,
        ino: INodeNo,
        _fh: FileHandle,
        _datasync: bool,
        reply: ReplyEmpty,
    ) {
        self.spawn_blocking(move |backend| match backend.sync(ino.0) {
            Ok(()) => reply.ok(),
            Err(e) => reply.error(errno(backend, &e)),
        });
    }

    fn create(
        &self,
        _req: &Request,
        parent: INodeNo,
        name: &OsStr,
        _mode: u32,
        _umask: u32,
        _flags: i32,
        reply: ReplyCreate,
    ) {
        let name = match utf8(name) {
            Ok(name) => name,
            Err(e) => return reply.error(e),
        };
        self.spawn(|backend, owner| async move {
            match backend.create(parent.0, &name).await {
                Ok(entry) => reply.created(
                    &TTL,
                    &owner.file_attr(&entry.attr),
                    Generation(0),
                    WRITING,
                    FopenFlags::empty(),
                ),
                Err(e) => reply.error(errno(&*backend, &e)),
            }
        });
    }

    fn mkdir(
        &self,
        _req: &Request,
        parent: INodeNo,
        name: &OsStr,
        _mode: u32,
        _umask: u32,
        reply: ReplyEntry,
    ) {
        let name = match utf8(name) {
            Ok(name) => name,
            Err(e) => return reply.error(e),
        };
        self.spawn(|backend, owner| async move {
            match backend.mkdir(parent.0, &name).await {
                Ok(entry) => reply.entry(&TTL, &owner.file_attr(&entry.attr), Generation(0)),
                Err(e) => reply.error(errno(&*backend, &e)),
            }
        });
    }

    fn unlink(&self, _req: &Request, parent: INodeNo, name: &OsStr, reply: ReplyEmpty) {
        let name = match utf8(name) {
            Ok(name) => name,
            Err(e) => return reply.error(e),
        };
        self.spawn(|backend, _| async move {
            match backend.unlink(parent.0, &name).await {
                Ok(()) => reply.ok(),
                Err(e) => reply.error(errno(&*backend, &e)),
            }
        });
    }

    fn rmdir(&self, _req: &Request, parent: INodeNo, name: &OsStr, reply: ReplyEmpty) {
        let name = match utf8(name) {
            Ok(name) => name,
            Err(e) => return reply.error(e),
        };
        self.spawn(|backend, _| async move {
            match backend.rmdir(parent.0, &name).await {
                Ok(()) => reply.ok(),
                Err(e) => reply.error(errno(&*backend, &e)),
            }
        });
    }

    fn rename(
        &self,
        _req: &Request,
        parent: INodeNo,
        name: &OsStr,
        newparent: INodeNo,
        newname: &OsStr,
        flags: RenameFlags,
        reply: ReplyEmpty,
    ) {
        // RENAME_NOREPLACE / RENAME_EXCHANGE are not supported.
        if !flags.is_empty() {
            return reply.error(Errno::EINVAL);
        }
        let (name, newname) = match (utf8(name), utf8(newname)) {
            (Ok(a), Ok(b)) => (a, b),
            (Err(e), _) | (_, Err(e)) => return reply.error(e),
        };
        self.spawn(|backend, _| async move {
            match backend.rename(parent.0, &name, newparent.0, &newname).await {
                Ok(()) => reply.ok(),
                Err(e) => reply.error(errno(&*backend, &e)),
            }
        });
    }

    fn opendir(&self, _req: &Request, _ino: INodeNo, _flags: OpenFlags, reply: ReplyOpen) {
        static OPENED: AtomicU64 = AtomicU64::new(0);
        let handle = FileHandle(OPENED.fetch_add(1, Ordering::Relaxed));
        reply.opened(handle, FopenFlags::empty());
    }

    fn releasedir(
        &self,
        _req: &Request,
        _ino: INodeNo,
        fh: FileHandle,
        _flags: OpenFlags,
        reply: ReplyEmpty,
    ) {
        if let Ok(mut listings) = self.listings.lock() {
            listings.remove(&fh);
        }
        reply.ok();
    }

    fn readdir(
        &self,
        _req: &Request,
        ino: INodeNo,
        fh: FileHandle,
        offset: u64,
        mut reply: ReplyDirectory,
    ) {
        let listings = self.listings.clone();
        self.spawn(|backend, _| async move {
            let begun = listings.lock().ok().and_then(|l| l.get(&fh).cloned());
            let entries = match begun.filter(|_| offset > 0) {
                Some(entries) => entries,
                None => match backend.list(ino.0).await {
                    Ok(entries) => Arc::new(entries),
                    Err(e) => return reply.error(errno(&*backend, &e)),
                },
            };
            if offset == 0
                && let Ok(mut listings) = listings.lock()
            {
                listings.insert(fh, entries.clone());
            }
            // "." and ".." first; offsets let the kernel resume a listing.
            let dots = [
                (ino.0, FileType::Directory, "."),
                (ino.0, FileType::Directory, ".."),
            ];
            let all = dots.into_iter().chain(entries.iter().map(|e| {
                let kind = match e.attr.kind {
                    NodeKind::Dir => FileType::Directory,
                    NodeKind::File => FileType::RegularFile,
                };
                (e.attr.id, kind, e.name.as_str())
            }));
            for (index, (id, kind, name)) in all
                .enumerate()
                .skip(usize::try_from(offset).unwrap_or(usize::MAX))
            {
                if reply.add(INodeNo(id), index as u64 + 1, kind, name) {
                    break; // Buffer full; the kernel asks for the rest.
                }
            }
            reply.ok();
        });
    }

    fn statfs(&self, _req: &Request, _ino: INodeNo, reply: ReplyStatfs) {
        self.spawn(|backend, _| async move {
            let (total, free) = match backend.quota().await {
                Some(StorageQuota {
                    usage,
                    limit: Some(limit),
                }) => (limit, limit.saturating_sub(usage)),
                // Unlimited or unknown: report plenty, so copies are not refused.
                _ => (u64::MAX / 2, u64::MAX / 4),
            };
            let block = u64::from(BLOCK_SIZE);
            reply.statfs(
                total / block,
                free / block,
                free / block,
                0,
                0,
                BLOCK_SIZE,
                255,
                BLOCK_SIZE,
            );
        });
    }
}

/// A mounted filesystem. Dropping it unmounts, once the files just closed are
/// saved (`close` does not wait for that): one cut off here would be taken for
/// half written later.
pub struct Mount {
    session: Option<fuser::BackgroundSession>,
    closing: Arc<AtomicUsize>,
}

impl Drop for Mount {
    fn drop(&mut self) {
        drop(self.session.take());
        let begun = Instant::now();
        while self.closing.load(Ordering::SeqCst) > 0 && begun.elapsed() < CLOSE_TIMEOUT {
            std::thread::sleep(Duration::from_millis(10));
        }
    }
}

/// Mounts `backend` at `mountpoint` (an existing, empty folder). Requests are
/// answered on `runtime`.
pub fn mount<B: StreamBackend>(
    backend: Arc<B>,
    mountpoint: &Path,
    runtime: tokio::runtime::Handle,
) -> io::Result<Mount> {
    let owner = std::fs::metadata(mountpoint)?;
    let closing = Arc::<AtomicUsize>::default();
    let fs = StreamFs {
        backend,
        runtime,
        owner: Owner {
            uid: owner.uid(),
            gid: owner.gid(),
        },
        listings: Listings::default(),
        closing: closing.clone(),
    };
    let mut config = Config::default();
    config.mount_options = vec![
        MountOption::FSName("astradrive".into()),
        MountOption::Subtype("astradrive".into()),
        MountOption::DefaultPermissions,
        MountOption::NoSuid,
        MountOption::NoDev,
    ];
    let session = Some(fuser::spawn_mount(fs, mountpoint, &config)?);
    Ok(Mount { session, closing })
}

#[cfg(test)]
mod tests {
    use std::time::UNIX_EPOCH;

    use astradrive_application::streaming::ROOT;

    use super::*;

    const HELLO: NodeId = 2;

    /// A folder with one file, `hello.txt`, and those named after numbers.
    #[derive(Default)]
    struct OneFile {
        numbers: Mutex<Vec<u64>>,
        closed: AtomicUsize,
        /// How many times one was opened to replace all of it.
        replaced: AtomicUsize,
    }

    const CLOSE: Duration = Duration::from_millis(500);

    impl OneFile {
        fn hello() -> Entry {
            Entry {
                name: "hello.txt".into(),
                attr: NodeAttr {
                    id: HELLO,
                    kind: NodeKind::File,
                    size: 5,
                    modified: UNIX_EPOCH,
                    private: false,
                    read_only: false,
                },
            }
        }
    }

    impl StreamBackend for OneFile {
        fn attr(&self, id: NodeId) -> Option<NodeAttr> {
            match id {
                ROOT => Some(NodeAttr {
                    id: ROOT,
                    kind: NodeKind::Dir,
                    size: 0,
                    modified: UNIX_EPOCH,
                    private: false,
                    read_only: false,
                }),
                HELLO => Some(Self::hello().attr),
                _ => None,
            }
        }
        async fn list(&self, _: NodeId) -> Result<Vec<Entry>, StreamError> {
            let more = self.numbers.lock().unwrap().clone().into_iter();
            Ok(more
                .map(|n| {
                    let mut entry = Self::hello();
                    entry.name = n.to_string();
                    entry.attr.id = 100 + n;
                    entry
                })
                .chain([Self::hello()])
                .collect())
        }
        async fn lookup(&self, _: NodeId, name: &str) -> Result<Option<Entry>, StreamError> {
            if name == "hello.txt" {
                return Ok(Some(Self::hello()));
            }
            let known = |n: &u64| self.numbers.lock().unwrap().contains(n);
            Ok(name.parse().ok().filter(known).map(|_| Self::hello()))
        }
        async fn read(&self, _: NodeId, offset: u64, size: u32) -> Result<Vec<u8>, StreamError> {
            let data = b"hello";
            let start = usize::try_from(offset)
                .unwrap_or(usize::MAX)
                .min(data.len());
            let end = (start + size as usize).min(data.len());
            Ok(data[start..end].to_vec())
        }
        async fn read_ahead(&self, _: NodeId, _: u64, _: u32) {}
        async fn create(&self, _: NodeId, _: &str) -> Result<Entry, StreamError> {
            Err(StreamError::NotPermitted)
        }
        async fn open_write(&self, _: NodeId, truncate: bool) -> Result<(), StreamError> {
            self.replaced.fetch_add(truncate.into(), Ordering::SeqCst);
            Ok(())
        }
        fn write(&self, _: NodeId, _: u64, data: &[u8]) -> Result<u32, StreamError> {
            Ok(u32::try_from(data.len()).unwrap())
        }
        async fn set_len(&self, _: NodeId, _: u64) -> Result<(), StreamError> {
            Ok(())
        }
        fn set_modified(&self, _: NodeId, _: SystemTime) -> Result<(), StreamError> {
            Ok(())
        }
        /// As if the disk were slow.
        fn close_write(&self, _: NodeId) -> Result<(), StreamError> {
            std::thread::sleep(CLOSE);
            self.closed.fetch_add(1, Ordering::SeqCst);
            Ok(())
        }
        fn sync(&self, _: NodeId) -> Result<(), StreamError> {
            Ok(())
        }
        fn status(&self, _: NodeId) -> Option<FileStatus> {
            None
        }
        async fn mkdir(&self, _: NodeId, _: &str) -> Result<Entry, StreamError> {
            Err(StreamError::NotPermitted)
        }
        async fn unlink(&self, _: NodeId, name: &str) -> Result<(), StreamError> {
            self.numbers
                .lock()
                .unwrap()
                .retain(|n| n.to_string() != name);
            Ok(())
        }
        async fn rmdir(&self, _: NodeId, _: &str) -> Result<(), StreamError> {
            Err(StreamError::NotPermitted)
        }
        async fn rename(&self, _: NodeId, _: &str, _: NodeId, _: &str) -> Result<(), StreamError> {
            Err(StreamError::NotPermitted)
        }
        async fn quota(&self) -> Option<StorageQuota> {
            None
        }
        fn report(&self, _: &StreamError) {}
    }

    fn is_mounted(dir: &Path) -> bool {
        let mounts = std::fs::read_to_string("/proc/self/mountinfo").unwrap_or_default();
        let dir = dir.to_string_lossy();
        mounts
            .lines()
            .any(|line| line.split(' ').nth(4) == Some(&*dir))
    }

    /// Needs FUSE (`fusermount3`).
    #[test]
    #[ignore = "needs FUSE; run with --ignored"]
    fn mounts_reads_and_unmounts() {
        let runtime = tokio::runtime::Runtime::new().unwrap();
        // In the home folder, like a real one.
        let home = std::env::var_os("HOME")
            .map(std::path::PathBuf::from)
            .unwrap();
        let dir = tempfile::tempdir_in(home).unwrap();

        let mounted = mount(
            Arc::new(OneFile::default()),
            dir.path(),
            runtime.handle().clone(),
        )
        .unwrap();
        assert!(is_mounted(dir.path()));
        let names: Vec<_> = std::fs::read_dir(dir.path())
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_eq!(names, ["hello.txt"]);
        assert_eq!(
            std::fs::read(dir.path().join("hello.txt")).unwrap(),
            b"hello"
        );

        drop(mounted);
        assert!(!is_mounted(dir.path()));
    }

    /// Needs FUSE (`fusermount3`).
    #[test]
    #[ignore = "needs FUSE; run with --ignored"]
    fn a_folder_is_listed_whole_while_its_files_are_deleted() {
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let home = std::env::var_os("HOME").map(std::path::PathBuf::from);
        let dir = tempfile::tempdir_in(home.unwrap()).unwrap();
        let files = OneFile {
            numbers: Mutex::new((0..3000).collect()),
            ..OneFile::default()
        };
        let _mounted = mount(Arc::new(files), dir.path(), runtime.handle().clone()).unwrap();

        // As `rm -r` does: far more than fit in one answer.
        for entry in std::fs::read_dir(dir.path()).unwrap() {
            let entry = entry.unwrap();
            if entry.file_name() != "hello.txt" {
                std::fs::remove_file(entry.path()).unwrap();
            }
        }

        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
    }
    /// Needs FUSE (`fusermount3`).
    #[test]
    #[ignore = "needs FUSE; run with --ignored"]
    fn closing_files_holds_up_nothing_but_unmounting() {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .build()
            .unwrap();
        let home = std::env::var_os("HOME").map(std::path::PathBuf::from);
        let dir = tempfile::tempdir_in(home.unwrap()).unwrap();
        let numbers = Mutex::new((0..3).collect());
        let files = Arc::new(OneFile {
            numbers,
            ..OneFile::default()
        });
        let mounted = mount(files.clone(), dir.path(), runtime.handle().clone()).unwrap();
        for name in ["0", "1", "2"] {
            std::fs::write(dir.path().join(name), "saved").unwrap();
        }
        // Told so right away: their old content need not be downloaded.
        assert_eq!(files.replaced.load(Ordering::SeqCst), 3);

        let begun = Instant::now();
        assert!(dir.path().join("hello.txt").exists());
        assert!(begun.elapsed() < CLOSE / 2);

        drop(mounted);
        assert_eq!(files.closed.load(Ordering::SeqCst), 3);
    }
}
