//! Things happening at the worst moment: while an upload ends, while Drive is
//! answering, or after its answer got lost.

use super::*;
use crate::ports::StagedFile;
use std::sync::Mutex as M;
use std::sync::atomic::AtomicBool;

impl World {
    async fn put_new(&self, dir: NodeId, name: &str, text: &str) -> NodeId {
        let node = self.fs().create(dir, name).await.unwrap().attr.id;
        self.fs().hold(node);
        if !text.is_empty() {
            self.fs().write(node, 0, text.as_bytes()).unwrap();
        }
        self.fs().release(node).unwrap();
        node
    }
    async fn save(&self, name: &str, text: &str) {
        let node = self.node(name).await;
        self.open(node, true).await;
        if !text.is_empty() {
            self.fs().write(node, 0, text.as_bytes()).unwrap();
        }
        self.fs().release(node).unwrap();
    }
    fn live(&self) -> Vec<(String, String, String)> {
        let mut f = self.drive.live_files();
        f.sort();
        f
    }
}

/// The adapter reads nothing of an empty file.
#[tokio::test]
async fn an_empty_new_file_uploads() {
    let w = world(Duration::from_secs(60));
    let docs = w.docs().await;
    w.put_new(docs, "empty.txt", "").await;
    let mut last = Vec::new();
    for _ in 0..5 {
        last = w.fs().upload_pending(Uploads::All).await;
    }
    assert!(
        last.is_empty(),
        "still failing: {last:?} staged {} {:?}",
        w.staging.count(),
        w.state.waiting()
    );
}

#[tokio::test]
async fn emptying_a_file_is_an_ordinary_edit() {
    let w = world(Duration::from_secs(60));
    w.save("a.txt", "").await;
    let mut last = Vec::new();
    for _ in 0..5 {
        last = w.fs().upload_pending(Uploads::All).await;
    }
    assert!(
        last.is_empty() && w.live().len() == 1,
        "{last:?} {:?}",
        w.live()
    );
}

/// Runs `hook` at the first `put`: while an ended upload is copied to the cache.
#[derive(Default)]
struct HookCache {
    inner: InMemoryBlocks,
    hook: M<Option<Box<dyn FnOnce() + Send>>>,
    full: AtomicBool,
}
impl BlockCache for HookCache {
    fn get(&self, k: &BlockKey) -> Result<Option<Vec<u8>>, PortError> {
        self.inner.get(k)
    }
    fn put(&self, k: &BlockKey, d: &[u8]) -> Result<(), PortError> {
        if self.full.load(Ordering::Relaxed) {
            return Err(PortError::new("No space left on device"));
        }
        let hook = self.hook.lock().unwrap().take();
        if let Some(h) = hook {
            h()
        }
        self.inner.put(k, d)
    }
    fn contains(&self, k: &BlockKey, len: u64) -> bool {
        self.inner.contains(k, len)
    }
    fn pin(&self, f: &[(DriveItemId, String)]) {
        self.inner.pin(f)
    }
    fn forget(&self, f: &DriveItemId, v: &str) {
        self.inner.forget(f, v)
    }
    fn usage(&self) -> u64 {
        self.inner.usage()
    }
    fn clear_except(&self, k: &[(DriveItemId, String)]) -> Result<u64, PortError> {
        self.inner.clear_except(k)
    }
}
type HFs = StreamingDrive<
    'static,
    FakeAuth,
    InMemoryCredentials,
    FakeDrive,
    HookCache,
    InMemorySettings,
    InMemoryStaging,
>;
fn hooked() -> (
    &'static World,
    &'static HookCache,
    impl Fn() -> HFs + Copy + Send + 'static,
) {
    let w: &'static World = Box::leak(Box::new(world(Duration::from_secs(60))));
    let c: &'static HookCache = Box::leak(Box::default());
    (w, c, move || {
        StreamingDrive::new(
            &w.tokens,
            &w.drive,
            c,
            &w.settings,
            &w.staging,
            &w.state,
            &w.account,
            "conflict".into(),
        )
    })
}
fn finish<T>(f: impl Future<Output = T>) -> T {
    let mut f = std::pin::pin!(f);
    let mut cx = std::task::Context::from_waker(std::task::Waker::noop());
    loop {
        if let std::task::Poll::Ready(v) = f.as_mut().poll(&mut cx) {
            return v;
        }
    }
}

#[tokio::test]
async fn renaming_as_the_upload_ends_is_kept() {
    let (w, c, fs) = hooked();
    let docs = w.docs().await;
    w.put_new(docs, "one.txt", "new").await;
    *c.hook.lock().unwrap() = Some(Box::new(move || {
        finish(fs().rename(docs, "one.txt", docs, "two.txt")).unwrap()
    }));
    for _ in 0..3 {
        fs().upload_pending(Uploads::All).await;
    }
    assert!(
        w.live().iter().any(|f| f.1 == "two.txt"),
        "rename lost: {:?}",
        w.live()
    );
}

#[tokio::test]
async fn saving_through_a_file_whose_upload_ends_is_kept() {
    let (w, c, fs) = hooked();
    let docs = w.docs().await;
    w.put_new(docs, "draft", "second").await;
    *c.hook.lock().unwrap() = Some(Box::new(move || {
        finish(fs().rename(docs, "draft", docs, "a.txt")).unwrap()
    }));
    for _ in 0..3 {
        fs().upload_pending(Uploads::All).await;
    }
    assert_eq!(
        w.drive.content("a").as_deref(),
        Some("second"),
        "{:?} waiting {:?}",
        w.live(),
        w.state.waiting()
    );
}

#[tokio::test]
async fn deleting_as_the_upload_ends_is_kept() {
    let (w, c, fs) = hooked();
    let docs = w.docs().await;
    w.put_new(docs, "one.txt", "new").await;
    *c.hook.lock().unwrap() = Some(Box::new(move || {
        finish(fs().unlink(docs, "one.txt")).unwrap()
    }));
    for _ in 0..3 {
        fs().upload_pending(Uploads::All).await;
    }
    assert!(
        !w.live().iter().any(|f| f.1 == "one.txt"),
        "deleted file is back: {:?}",
        w.live()
    );
}

/// Drive sends what a file is now, not the version asked for.
#[tokio::test]
async fn a_read_never_mixes_two_versions() {
    let w = world(Duration::from_secs(60));
    let a = w.node("a.txt").await;
    w.fs().read(a, 0, 4).await.unwrap();
    w.drive.set_content("a", "ABCDEFGHIJKLMNOPQRST"); // same size, not listed again yet
    assert!(w.fs().read(a, 4, 16).await.is_err(), "it changed meanwhile");
    w.state.table().invalidate_all();
    let a = w.node("a.txt").await;
    assert_eq!(w.read_all(a).await, "ABCDEFGHIJKLMNOPQRST");
}

#[tokio::test]
async fn a_damaged_copy_is_never_edited_and_uploaded() {
    let w = world(Duration::from_secs(60));
    let a = w.node("a.txt").await;
    w.fs().read(a, 0, 4).await.unwrap();
    w.drive.set_content("a", "ABCDEFGHIJKLMNOPQRST");
    let _ = w.fs().read(a, 8, 12).await;
    w.drive.set_content("a", "0123456789abcdefghij"); // undone / earlier revision restored
    w.state.table().invalidate_all();
    let a = w.node("a.txt").await;
    w.open(a, false).await;
    w.fs().write(a, 0, b"#").unwrap(); // one byte changed
    w.fs().release(a).unwrap();
    let r = w.fs().upload_pending(Uploads::All).await;
    assert_eq!(
        w.drive.content("a").as_deref(),
        Some("#123456789abcdefghij"),
        "{r:?} {:?}",
        w.live()
    );
}

#[tokio::test]
async fn an_older_change_feed_does_not_undo_a_save() {
    let w = IndexWorld::new();
    w.update().await.unwrap();
    let save = async |text: &str| {
        let a = w.node(&["My Drive", "Docs", "a.txt"]).await;
        w.fs().hold(a);
        w.fs().open_write(a, true).await.unwrap();
        w.fs().write(a, 0, text.as_bytes()).unwrap();
        w.fs().release(a).unwrap();
        w.fs().upload_pending(Uploads::All).await
    };
    save("save 1").await;
    w.fake().feed_lag.store(50, Ordering::Relaxed);
    let (u, _) = tokio::join!(w.update(), save("save 2"));
    u.unwrap();
    w.fake().feed_lag.store(0, Ordering::Relaxed);
    let shown = w.read(&["My Drive", "Docs", "a.txt"]).await;
    save("save 3").await;
    let files = w.fake().live_files();
    assert!(
        shown == "save 2" && files.len() == 1,
        "shown after save 2: {shown:?}; after save 3: {files:?}"
    );
}

#[tokio::test]
async fn listing_all_of_drive_does_not_undo_what_was_done_meanwhile() {
    let w = IndexWorld::new();
    w.update().await.unwrap();
    w.index()
        .set_built(&w.account.id, SystemTime::now() - REBUILD_INTERVAL);
    let docs = w.node(&["My Drive", "Docs"]).await;
    w.fake().feed_lag.store(50, Ordering::Relaxed);
    let (u, _) = tokio::join!(w.update(), async {
        tokio::task::yield_now().await;
        w.fs().mkdir(docs, "New folder").await.unwrap();
        w.fs().unlink(docs, "a.txt").await.unwrap();
    });
    assert!(u.unwrap().rebuilt);
    let names = w.names(&["My Drive", "Docs"]).await;
    assert!(
        names.contains(&"New folder".into()) && !names.contains(&"a.txt".into()),
        "{names:?}"
    );
}

#[tokio::test]
async fn deleting_a_new_file_whose_answer_got_lost_deletes_it_in_drive_too() {
    let w = world(Duration::from_secs(60));
    let docs = w.docs().await;
    w.put_new(docs, "secret.txt", "x").await;
    w.drive.lose_answers.store(1, Ordering::Relaxed);
    w.fs().upload_pending(Uploads::All).await;
    w.fs().unlink(docs, "secret.txt").await.unwrap();
    // Not forgotten when it cannot be deleted right away.
    w.drive.expired.store(true, Ordering::Relaxed);
    w.fs().upload_pending(Uploads::All).await;
    w.drive.expired.store(false, Ordering::Relaxed);
    for _ in 0..3 {
        w.fs().upload_pending(Uploads::All).await;
    }
    assert!(
        !w.live().iter().any(|f| f.1 == "secret.txt"),
        "back: {:?} waiting {:?}",
        w.live(),
        w.state.waiting()
    );
}

#[tokio::test]
async fn saving_again_during_an_upload_is_no_failure() {
    let w = world(Duration::from_secs(60));
    w.save("a.txt", "a long first save").await;
    w.drive.slow_sessions.store(true, Ordering::Relaxed);
    let fs = w.fs();
    let (r, _) = tokio::join!(fs.upload_pending(Uploads::All), async {
        w.save("a.txt", "short").await
    });
    assert!(
        r.iter().all(|(_, r)| r.is_ok()),
        "{r:?} waiting {:?}",
        w.state.waiting()
    );
}

/// Up to the last piece: Drive has no way to replace a file only if unchanged.
#[tokio::test]
async fn a_change_in_drive_during_a_long_upload_is_kept() {
    let w = world(Duration::from_secs(60));
    w.save("a.txt", "mine").await;
    w.drive.next_session_lag.store(20, Ordering::Relaxed);
    let fs = w.fs();
    let (r, _) = tokio::join!(fs.upload_pending(Uploads::All), async {
        for _ in 0..5 {
            tokio::task::yield_now().await;
        }
        w.drive.set_content("a", "theirs");
    });
    assert!(
        w.live().iter().any(|f| f.2 == "theirs"),
        "{r:?} {:?}",
        w.live()
    );
}

#[tokio::test]
async fn a_full_disk_does_not_keep_files_from_being_read() {
    let (w, c, fs) = hooked();
    let a = w.node("a.txt").await;
    c.full.store(true, Ordering::Relaxed);
    let r = fs().read(a, 0, 20).await;
    assert!(r.is_ok(), "{r:?}");
}

/// The sync folder is not moved then: a second mount over the same staging
/// area would upload the file half written.
#[tokio::test]
async fn tells_whether_a_file_is_being_written() {
    let w = world(Duration::from_secs(60));
    let docs = w.docs().await;
    assert!(!w.state.writing());
    let node = w.fs().create(docs, "video.mkv").await.unwrap().attr.id;
    w.fs().hold(node);
    assert!(w.state.writing());
    w.fs().release(node).unwrap();
    assert!(!w.state.writing());
}

#[tokio::test]
async fn a_token_drive_refuses_is_renewed() {
    let w = world(Duration::from_secs(60));
    w.save("a.txt", "mine").await; // gets the token
    w.tokens.access_token(&w.account).await.unwrap();
    // Suspended for an hour: Google no longer takes this token, only a newer one.
    w.drive.expired.store(true, Ordering::Relaxed);
    let mut r = Vec::new();
    for _ in 0..10 {
        r = w.fs().upload_pending(Uploads::All).await;
        if w.tokens.auth().refresh_count() > 1 {
            w.drive.expired.store(false, Ordering::Relaxed);
        }
    }
    assert_eq!(
        w.drive.content("a").as_deref(),
        Some("mine"),
        "refreshes {} {r:?} {:?}",
        w.tokens.auth().refresh_count(),
        w.state.waiting()
    );
}
struct SlowSync(InMemoryStaging);
impl StagingArea for SlowSync {
    fn create(&self, f: &StagedFile) -> Result<(), PortError> {
        self.0.create(f)
    }
    fn prepare(&self, k: &str) -> Result<(), PortError> {
        self.0.prepare(k)
    }
    fn update(&self, f: &StagedFile) -> Result<(), PortError> {
        self.0.update(f)
    }
    fn sync(&self, k: &str) -> Result<(), PortError> {
        std::thread::sleep(Duration::from_millis(1500));
        self.0.sync(k)
    }
    fn settle(&self, k: &str) -> Result<(), PortError> {
        self.0.settle(k)
    }
    fn remove_leftovers(&self) -> Result<(), PortError> {
        self.0.remove_leftovers()
    }
    fn list(&self) -> Result<Vec<StagedFile>, PortError> {
        self.0.list()
    }
    fn len(&self, k: &str) -> Result<u64, PortError> {
        self.0.len(k)
    }
    fn read_at(&self, k: &str, o: u64, s: usize) -> Result<Vec<u8>, PortError> {
        self.0.read_at(k, o, s)
    }
    fn write_at(&self, k: &str, o: u64, d: &[u8]) -> Result<(), PortError> {
        self.0.write_at(k, o, d)
    }
    fn set_len(&self, k: &str, l: u64) -> Result<(), PortError> {
        self.0.set_len(k, l)
    }
    fn remove(&self, k: &str) -> Result<(), PortError> {
        self.0.remove(k)
    }
}

#[tokio::test]
async fn closing_a_large_file_does_not_hold_up_writing_to_others() {
    let w: &'static World = Box::leak(Box::new(world(Duration::from_secs(60))));
    let s: &'static SlowSync = Box::leak(Box::new(SlowSync(InMemoryStaging::default())));
    let fs = move || {
        StreamingDrive::new(
            &w.tokens,
            &w.drive,
            &w.cache,
            &w.settings,
            s,
            &w.state,
            &w.account,
            "conflict".into(),
        )
    };
    let docs = w.docs().await;
    let big = fs().create(docs, "big.iso").await.unwrap().attr.id;
    fs().hold(big);
    fs().write(big, 0, b"x").unwrap();
    let a = w.node("a.txt").await;
    fs().hold(a);
    fs().open_write(a, false).await.unwrap();
    let closing = std::thread::spawn(move || fs().release(big).unwrap());
    std::thread::sleep(Duration::from_millis(100));
    let t = Instant::now();
    fs().write(a, 0, b"y").unwrap(); // on the FUSE session's only thread
    let took = t.elapsed();
    closing.join().unwrap();
    assert!(took < Duration::from_millis(500), "write took {took:?}");
}

/// Someone else's of the same name gets a number.
#[tokio::test]
async fn a_file_waiting_to_upload_keeps_its_name() {
    let mut w = world(Duration::from_secs(60));
    let docs = w.docs().await;
    w.put_new(docs, "notes.txt", "mine").await;
    w.drive = std::mem::replace(&mut w.drive, FakeDrive::new(w.account.clone())).with_content(
        "docs",
        "theirs",
        "notes.txt",
        "theirs",
    );
    w.state.table().invalidate_all();
    w.save("notes.txt", "mine, saved again").await;
    for _ in 0..3 {
        w.fs().upload_pending(Uploads::All).await;
    }
    assert_eq!(
        w.drive.content("theirs").as_deref(),
        Some("theirs"),
        "{:?}",
        w.live()
    );
}
