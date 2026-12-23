//! Block cache for streamed files, on disk under the XDG cache directory.
//!
//! Layout: `<root>/<file id>/<version>/<block index>`. Reading a block
//! refreshes its modification time, which eviction uses to drop what was
//! used least recently once the cache grows past its limit.

use std::collections::HashSet;
use std::fs;
use std::io::{self, ErrorKind};
use std::ops::Range;
use std::os::unix::fs::FileExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::{Duration, SystemTime};

use astradrive_application::ports::{BlockCache, BlockKey, PortError};
use astradrive_domain::DriveItemId;

/// How exactly the last use of each block is known.
const USED_PRECISION: Duration = Duration::from_secs(60);

pub struct DiskBlockCache {
    root: PathBuf,
    limit: AtomicU64,
    /// Bytes on disk, kept up to date without rescanning. Not counted yet
    /// until told what is `pinned`, before which nothing is evicted.
    used: AtomicU64,
    /// Only one eviction at a time.
    evicting: Mutex<()>,
    /// `<file>/<version>` folders of files available offline: never evicted.
    /// `None` until told: then nothing is, as it could be one of them.
    pinned: Mutex<Option<HashSet<PathBuf>>>,
    /// Bytes of pinned blocks, as of the last eviction scan. They do not
    /// count toward the limit.
    pinned_bytes: AtomicU64,
    /// Blocks written, to name temporary files.
    written: AtomicU64,
}

/// File ids and versions become path components: keep only safe characters.
fn component(value: &str) -> String {
    let safe: String = value
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect();
    if safe.is_empty() { "_".into() } else { safe }
}

fn error(path: &Path, e: io::Error) -> PortError {
    PortError::new(format!("{}: {e}", path.display()))
}

/// Every block file under `root`, with its size and last use.
fn blocks(root: &Path) -> Vec<(SystemTime, u64, PathBuf)> {
    let mut found = Vec::new();
    let mut pending = vec![root.to_owned()];
    while let Some(dir) = pending.pop() {
        let Ok(entries) = fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let Ok(meta) = entry.metadata() else { continue };
            if meta.is_dir() {
                pending.push(entry.path());
            } else if meta.is_file() {
                let used = meta.modified().unwrap_or(SystemTime::UNIX_EPOCH);
                found.push((used, meta.len(), entry.path()));
            }
        }
    }
    found
}

impl DiskBlockCache {
    /// `limit` is in bytes; the cache is trimmed to 90% of it when exceeded.
    pub fn open(root: impl Into<PathBuf>, limit: u64) -> Result<Self, PortError> {
        let root = root.into();
        fs::create_dir_all(&root).map_err(|e| error(&root, e))?;
        Ok(Self {
            root,
            limit: AtomicU64::new(limit),
            used: AtomicU64::new(0),
            evicting: Mutex::new(()),
            pinned: Mutex::default(),
            pinned_bytes: AtomicU64::new(0),
            written: AtomicU64::new(0),
        })
    }

    pub fn limit(&self) -> u64 {
        self.limit.load(Ordering::Relaxed)
    }

    /// Takes effect at once: lowering it evicts right away.
    pub fn set_limit(&self, limit: u64) {
        self.limit.store(limit, Ordering::Relaxed);
        self.evict();
    }

    pub fn used(&self) -> u64 {
        self.used.load(Ordering::Relaxed)
    }

    fn path(&self, key: &BlockKey) -> PathBuf {
        self.version_dir(&key.file, &key.version)
            .join(key.index.to_string())
    }

    fn version_dir(&self, file: &DriveItemId, version: &str) -> PathBuf {
        self.root
            .join(component(file.as_str()))
            .join(component(version))
    }

    /// Bytes that count toward the limit.
    fn evictable(&self) -> u64 {
        self.used()
            .saturating_sub(self.pinned_bytes.load(Ordering::Relaxed))
    }

    fn evict(&self) {
        // One already running is enough.
        if let Ok(evicting) = self.evicting.try_lock() {
            self.evict_now(&evicting);
        }
    }

    fn evict_now(&self, _evicting: &MutexGuard<'_, ()>) {
        let Some(pinned) = self.pinned.lock().ok().and_then(|p| p.clone()) else {
            return;
        };
        let is_pinned = |path: &Path| path.parent().is_some_and(|dir| pinned.contains(dir));
        let mut all = blocks(&self.root);
        // Recounted: another handle (e.g. clearing from the app) may have
        // removed blocks meanwhile.
        self.used
            .store(all.iter().map(|(_, size, _)| size).sum(), Ordering::Relaxed);
        let pinned_bytes = all
            .iter()
            .filter(|(_, _, p)| is_pinned(p))
            .map(|(_, size, _)| size)
            .sum();
        self.pinned_bytes.store(pinned_bytes, Ordering::Relaxed);
        if self.evictable() <= self.limit() {
            return;
        }
        let target = self.limit() / 10 * 9;
        all.retain(|(_, _, path)| !is_pinned(path));
        all.sort();
        for (_, size, path) in all {
            if self.evictable() <= target {
                break;
            }
            if fs::remove_file(&path).is_ok() {
                self.used.fetch_sub(size, Ordering::Relaxed);
                // Drop now-empty version and file folders; failure just means not empty.
                for dir in path.ancestors().skip(1).take(2) {
                    let _ = fs::remove_dir(dir);
                }
            }
        }
    }
}

impl BlockCache for DiskBlockCache {
    fn read(
        &self,
        key: &BlockKey,
        len: u64,
        part: Range<u64>,
    ) -> Result<Option<Vec<u8>>, PortError> {
        let path = self.path(key);
        let read = || -> io::Result<Option<Vec<u8>>> {
            let file = fs::File::open(&path)?;
            let meta = file.metadata()?;
            if meta.len() != len {
                return Ok(None);
            }
            let size = part.end.saturating_sub(part.start);
            let mut data = vec![0; usize::try_from(size).unwrap_or(0)];
            file.read_exact_at(&mut data, part.start)?;
            // Mark as recently used; a failure only makes eviction less precise.
            let used = meta.modified().ok().and_then(|at| at.elapsed().ok());
            if used.is_none_or(|ago| ago > USED_PRECISION) {
                let _ = file.set_modified(SystemTime::now());
            }
            Ok(Some(data))
        };
        match read() {
            Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
            read => read.map_err(|e| error(&path, e)),
        }
    }

    fn put(&self, key: &BlockKey, data: &[u8]) -> Result<(), PortError> {
        let path = self.path(key);
        let dir = path.parent().expect("block paths have a parent");
        fs::create_dir_all(dir).map_err(|e| error(dir, e))?;
        let previous = fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
        // Written aside, then renamed: a crash never leaves a cut-off block.
        // Under a name of its own: two requests may store the same block.
        let n = self.written.fetch_add(1, Ordering::Relaxed);
        let tmp = path.with_extension(format!("{}-{n}.tmp", std::process::id()));
        let stored = fs::write(&tmp, data).and_then(|()| fs::rename(&tmp, &path));
        if let Err(e) = stored {
            let _ = fs::remove_file(&tmp);
            return Err(error(&path, e));
        }
        self.used
            .fetch_sub(previous.min(self.used()), Ordering::Relaxed);
        self.used.fetch_add(data.len() as u64, Ordering::Relaxed);
        if self.evictable() > self.limit() {
            self.evict();
        }
        Ok(())
    }

    fn usage(&self) -> u64 {
        let used = blocks(&self.root).iter().map(|(_, size, _)| size).sum();
        self.used.store(used, Ordering::Relaxed);
        used
    }

    fn clear_except(&self, keep: &[(DriveItemId, String)]) -> Result<u64, PortError> {
        let keep: HashSet<PathBuf> = keep
            .iter()
            .map(|(file, version)| self.version_dir(file, version))
            .collect();
        let mut freed = 0;
        for (_, size, path) in blocks(&self.root) {
            if path.parent().is_some_and(|dir| keep.contains(dir)) {
                continue;
            }
            match fs::remove_file(&path) {
                Ok(()) => {
                    freed += size;
                    for dir in path.ancestors().skip(1).take(2) {
                        let _ = fs::remove_dir(dir);
                    }
                }
                // Gone already (evicted meanwhile): fine.
                Err(e) if e.kind() == ErrorKind::NotFound => {}
                Err(e) => return Err(error(&path, e)),
            }
        }
        self.used
            .fetch_sub(freed.min(self.used()), Ordering::Relaxed);
        Ok(freed)
    }

    fn contains(&self, key: &BlockKey, len: u64) -> bool {
        fs::metadata(self.path(key)).is_ok_and(|m| m.is_file() && m.len() == len)
    }

    fn forget(&self, file: &DriveItemId, version: &str) {
        let dir = self.version_dir(file, version);
        let size: u64 = blocks(&dir).iter().map(|(_, size, _)| size).sum();
        if fs::remove_dir_all(&dir).is_ok() {
            self.used
                .fetch_sub(size.min(self.used()), Ordering::Relaxed);
        }
    }

    fn pin(&self, files: &[(DriveItemId, String)]) {
        let dirs = files
            .iter()
            .map(|(file, version)| self.version_dir(file, version))
            .collect();
        // Not while an eviction runs that does not know of these yet.
        let evicting = self.evicting.lock().unwrap_or_else(PoisonError::into_inner);
        if let Ok(mut pinned) = self.pinned.lock() {
            *pinned = Some(dirs);
        }
        // Recount what is pinned, and trim if unpinning left too much.
        self.evict_now(&evicting);
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use astradrive_domain::DriveItemId;

    use super::*;

    fn has(cache: &DiskBlockCache, key: &BlockKey) -> bool {
        cache.path(key).is_file()
    }

    #[test]
    fn a_cut_off_block_is_not_there() {
        let dir = tempfile::tempdir().unwrap();
        let cache = DiskBlockCache::open(dir.path(), 1 << 20).unwrap();
        cache.put(&key("a", 0), b"whole").unwrap();
        assert!(cache.contains(&key("a", 0), 5));
        fs::write(cache.path(&key("a", 0)), b"").unwrap();
        assert!(!cache.contains(&key("a", 0), 5));
    }

    #[test]
    fn two_requests_may_store_the_same_block_at_once() {
        let dir = tempfile::tempdir().unwrap();
        let cache = DiskBlockCache::open(dir.path(), 1 << 20).unwrap();
        let store = || (0..200).all(|i| cache.put(&key("a", i), b"block").is_ok());
        std::thread::scope(|s| {
            let workers = [s.spawn(store), s.spawn(store)];
            assert!(workers.into_iter().all(|w| w.join().unwrap()));
        });
        let left = blocks(dir.path());
        assert!(left.iter().all(|(_, _, p)| p.extension().is_none()));
    }

    fn key(file: &str, index: u64) -> BlockKey {
        BlockKey {
            file: DriveItemId::new(file),
            version: "md5".into(),
            index,
        }
    }

    #[test]
    fn stores_and_returns_blocks() {
        let dir = tempfile::tempdir().unwrap();
        let cache = DiskBlockCache::open(dir.path(), 1 << 20).unwrap();

        let read = |len, part| cache.read(&key("a", 0), len, part).unwrap();
        assert_eq!(read(5, 0..5), None);
        cache.put(&key("a", 0), b"hello").unwrap();
        assert_eq!(read(5, 0..5).as_deref(), Some(&b"hello"[..]));
        assert_eq!(read(5, 1..3).as_deref(), Some(&b"el"[..]));
        assert_eq!(read(6, 1..3), None, "cut off");
        assert_eq!(cache.used(), 5);

        // Reopening finds what is on disk, once told what to keep.
        let reopened = DiskBlockCache::open(dir.path(), 1 << 20).unwrap();
        reopened.pin(&[]);
        assert_eq!(reopened.used(), 5);
    }

    #[test]
    fn evicts_least_recently_used_blocks_past_the_limit() {
        let dir = tempfile::tempdir().unwrap();
        let cache = DiskBlockCache::open(dir.path(), 100).unwrap();
        cache.pin(&[]);
        for (name, minutes) in [("old", 20), ("used", 10)] {
            cache.put(&key(name, 0), &[0; 40]).unwrap();
            let file = fs::File::open(cache.path(&key(name, 0))).unwrap();
            let used = SystemTime::now() - Duration::from_secs(60 * minutes);
            file.set_modified(used).unwrap();
        }
        // Reading "old" makes it the most recently used.
        cache.read(&key("old", 0), 40, 0..1).unwrap();

        cache.put(&key("new", 0), &[0; 40]).unwrap();

        assert!(cache.used() <= 90, "{}", cache.used());
        assert!(!has(&cache, &key("used", 0)));
        assert!(has(&cache, &key("old", 0)) && has(&cache, &key("new", 0)));
    }

    #[test]
    fn pinned_files_are_never_evicted_and_do_not_count() {
        let dir = tempfile::tempdir().unwrap();
        let cache = DiskBlockCache::open(dir.path(), 100).unwrap();
        cache.put(&key("offline", 0), &[0; 80]).unwrap();
        cache.pin(&[(DriveItemId::new("offline"), "md5".into())]);
        std::thread::sleep(Duration::from_millis(20));

        // 80 pinned + 90 more is past the limit only if pinned counted.
        cache.put(&key("a", 0), &[0; 45]).unwrap();
        cache.put(&key("b", 0), &[0; 45]).unwrap();
        assert!(has(&cache, &key("a", 0)) && has(&cache, &key("b", 0)));

        cache.put(&key("c", 0), &[0; 45]).unwrap();
        assert!(has(&cache, &key("offline", 0)), "pinned blocks stay");
        assert!(!has(&cache, &key("a", 0)), "oldest unpinned block goes");

        // Unpinned, it is an ordinary (old) block again.
        cache.pin(&[]);
        assert!(!has(&cache, &key("offline", 0)));
    }

    #[test]
    fn offline_files_survive_a_restart_until_they_are_pinned_again() {
        let dir = tempfile::tempdir().unwrap();
        let cache = DiskBlockCache::open(dir.path(), 100).unwrap();
        cache.pin(&[(DriveItemId::new("offline"), "md5".into())]);
        for index in 0..10 {
            cache.put(&key("offline", index), &[0; 80]).unwrap();
        }
        drop(cache);

        let restarted = DiskBlockCache::open(dir.path(), 100).unwrap();
        restarted.put(&key("browsed", 0), &[0; 1]).unwrap();

        assert!((0..10).all(|i| has(&restarted, &key("offline", i))));
    }

    #[test]
    fn forgets_one_version_of_a_file() {
        let dir = tempfile::tempdir().unwrap();
        let cache = DiskBlockCache::open(dir.path(), 100).unwrap();
        cache.put(&key("a", 0), &[0; 40]).unwrap();
        cache.put(&key("b", 0), &[0; 40]).unwrap();

        cache.forget(&DriveItemId::new("a"), "md5");

        assert!(!has(&cache, &key("a", 0)));
        assert!(has(&cache, &key("b", 0)));
        assert_eq!(cache.used(), 40);
    }

    #[test]
    fn clears_all_but_the_kept_files_and_follows_a_new_limit() {
        let dir = tempfile::tempdir().unwrap();
        let cache = DiskBlockCache::open(dir.path(), 1000).unwrap();
        cache.put(&key("keep", 0), &[0; 10]).unwrap();
        cache.put(&key("drop", 0), &[0; 20]).unwrap();
        cache.put(&key("drop", 1), &[0; 30]).unwrap();
        assert_eq!(cache.usage(), 60);

        let freed = cache
            .clear_except(&[(DriveItemId::new("keep"), "md5".into())])
            .unwrap();

        assert_eq!(freed, 50);
        assert_eq!(cache.usage(), 10);
        assert!(has(&cache, &key("keep", 0)));

        cache.put(&key("x", 0), &[0; 40]).unwrap();
        cache.pin(&[]);
        cache.set_limit(30);
        assert!(cache.usage() <= 30, "{}", cache.usage());
    }

    #[test]
    fn keys_cannot_escape_the_cache_folder() {
        let dir = tempfile::tempdir().unwrap();
        let cache = DiskBlockCache::open(dir.path().join("cache"), 1 << 20).unwrap();
        let evil = BlockKey {
            file: DriveItemId::new("../../etc"),
            version: "../x".into(),
            index: 0,
        };
        cache.put(&evil, b"x").unwrap();
        assert!(cache.path(&evil).starts_with(dir.path().join("cache")));
        assert!(!dir.path().join("etc").exists());
    }
}
