use std::sync::Arc;
use std::sync::atomic::Ordering;

use super::*;
use crate::ports::DriveIndex;
use crate::use_cases::fakes::{
    FakeAuth, FakeDrive, InMemoryBlocks, InMemoryCredentials, InMemorySettings, account,
};
use crate::use_cases::fakes::{InMemoryIndex, InMemoryStaging};

type Fs<'a> = StreamingDrive<'a, FakeAuth, InMemoryCredentials, FakeDrive>;

struct World {
    account: Account,
    tokens: TokenProvider<FakeAuth, InMemoryCredentials>,
    drive: IndexedDrive<FakeDrive>,
    index: Arc<InMemoryIndex>,
    cache: InMemoryBlocks,
    settings: InMemorySettings,
    staging: InMemoryStaging,
    state: StreamState,
}

/// Its index is empty until the first `update`: what is shown comes from
/// Drive until then, and changes are made there right away.
fn world(listing_ttl: Duration) -> World {
    world_with(listing_ttl, |drive| drive)
}

/// With more in Drive.
fn world_with(listing_ttl: Duration, more: impl FnOnce(FakeDrive) -> FakeDrive) -> World {
    let account = account("1", "ana@x.com");
    let index: Arc<InMemoryIndex> = Arc::default();
    let drive = FakeDrive::new(account.clone())
        .with_folder("root", "docs", "Docs")
        .with_content("docs", "a", "a.txt", "0123456789abcdefghij")
        .with_item(
            "docs",
            "sheet",
            "Budget",
            ItemKind::GoogleDoc {
                url: "https://docs.google.com/spreadsheets/d/sheet".into(),
            },
        )
        .with_item("docs", "link", "link", ItemKind::Shortcut);
    World {
        tokens: TokenProvider::new(
            FakeAuth::default(),
            InMemoryCredentials::with_token("1", FakeAuth::REFRESH_TOKEN),
        ),
        drive: IndexedDrive::new(more(drive), index.clone(), account.id.clone()).unwrap(),
        index,
        account,
        cache: InMemoryBlocks::default(),
        settings: InMemorySettings::default(),
        staging: InMemoryStaging::default(),
        // Tiny blocks, so reads span several.
        state: StreamState::new(StreamConfig {
            listing_ttl,
            block_size: 8,
            readahead_blocks: 2,
            // Uploads happen as soon as asked, unless a test says otherwise.
            new_file_quiet: Duration::ZERO,
            open_quiet: Duration::ZERO,
            retry_backoff: Duration::ZERO,
            offline_backoff: Duration::ZERO,
            recheck_after: Duration::ZERO,
        }),
    }
}

impl World {
    fn fs(&self) -> Fs<'_> {
        StreamingDrive::new(
            &self.tokens,
            &self.drive,
            &self.cache,
            &self.settings,
            &self.staging,
            &self.state,
            &self.account,
            &|| "conflict".into(),
        )
    }

    async fn path(&self, path: &[&str]) -> Entry {
        let mut dir = ROOT;
        let mut entry = None;
        for name in path {
            let found = self
                .fs()
                .lookup(dir, name)
                .await
                .unwrap()
                .unwrap_or_else(|| panic!("{name}"));
            dir = found.attr.id;
            entry = Some(found);
        }
        entry.expect("non-empty path")
    }

    /// Lists everything queued for the background, as the mount's task does.
    async fn refresh(&self) {
        while self.fs().refresh_next().await {}
    }
}

fn names(entries: &[Entry]) -> Vec<&str> {
    entries.iter().map(|e| e.name.as_str()).collect()
}

#[tokio::test]
async fn shows_the_drive_without_downloading_anything() {
    let w = world(Duration::from_secs(60));

    assert_eq!(names(&w.fs().list(ROOT).await.unwrap()), ["My Drive"]);
    let docs = w.path(&["My Drive", "Docs"]).await;
    let entries = w.fs().list(docs.attr.id).await.unwrap();

    assert_eq!(names(&entries), ["Budget.html", "a.txt"]);
    assert_eq!(entries[1].attr.size, 20);
    assert_eq!(w.drive.range_calls.load(Ordering::Relaxed), 0);
}

#[tokio::test]
async fn reads_fetch_only_the_blocks_needed_and_only_once() {
    let w = world(Duration::from_secs(60));
    let a = w.path(&["My Drive", "Docs", "a.txt"]).await;

    // Bytes 6..10 span blocks 0 and 1.
    assert_eq!(w.fs().read(a.attr.id, 6, 4).await.unwrap(), b"6789");
    assert_eq!(w.drive.range_calls.load(Ordering::Relaxed), 2);

    assert_eq!(
        w.fs().read(a.attr.id, 0, 100).await.unwrap(),
        b"0123456789abcdefghij"
    );
    // Only the last block was new.
    assert_eq!(w.drive.range_calls.load(Ordering::Relaxed), 3);
    assert_eq!(w.fs().read(a.attr.id, 20, 5).await.unwrap(), b"");
}

#[tokio::test]
async fn sequential_reads_fetch_ahead_in_one_request() {
    let w = world(Duration::from_secs(60));
    let a = w.path(&["My Drive", "Docs", "a.txt"]).await;
    let calls = || w.drive.range_calls.load(Ordering::Relaxed);

    // The first read is not known to be sequential: one block.
    assert_eq!(w.fs().read(a.attr.id, 0, 4).await.unwrap(), b"0123");
    assert_eq!(calls(), 1);
    // Continuing where it ended: blocks 1 and 2 come in one request.
    assert_eq!(w.fs().read(a.attr.id, 4, 8).await.unwrap(), b"456789ab");
    assert_eq!(calls(), 2);
    assert_eq!(w.fs().read(a.attr.id, 12, 8).await.unwrap(), b"cdefghij");
    assert_eq!(calls(), 2, "already fetched ahead");
}

#[tokio::test]
async fn what_follows_is_got_while_a_file_is_read_from_start_to_end() {
    let w = world(Duration::from_secs(60));
    let a = w.path(&["My Drive", "Docs", "a.txt"]).await;
    let calls = || w.drive.range_calls.load(Ordering::Relaxed);

    // Reading here and there says nothing about what comes next.
    w.fs().read(a.attr.id, 16, 4).await.unwrap();
    w.fs().read_ahead(a.attr.id, 16, 4).await;
    w.fs().read(a.attr.id, 0, 4).await.unwrap();
    w.fs().read_ahead(a.attr.id, 0, 4).await;
    assert_eq!(calls(), 2);

    // From the start on: block 1 comes before it is asked for.
    w.fs().read(a.attr.id, 0, 8).await.unwrap();
    assert_eq!(calls(), 2, "block 0 is still there");
    w.fs().read_ahead(a.attr.id, 0, 8).await;
    assert_eq!(calls(), 3);
    assert_eq!(w.fs().read(a.attr.id, 8, 8).await.unwrap(), b"89abcdef");
    assert_eq!(calls(), 3, "already there");

    // Nothing comes after the end.
    w.fs().read_ahead(a.attr.id, 16, 8).await;
    assert_eq!(calls(), 3);
}

#[tokio::test]
async fn reads_of_the_same_blocks_at_once_download_them_once() {
    let w = world(Duration::from_secs(60));
    let a = w.path(&["My Drive", "Docs", "a.txt"]).await;
    w.fs().read(a.attr.id, 0, 4).await.unwrap();
    let before = w.drive.range_calls.load(Ordering::Relaxed);
    w.drive.jitter.store(7, Ordering::Relaxed);

    // As the kernel does while a file is read from start to end: the first
    // of these fetches blocks 1 and 2.
    let fs = w.fs();
    let (one, two, three) = tokio::join!(
        fs.read(a.attr.id, 4, 8),
        fs.read(a.attr.id, 12, 4),
        fs.read(a.attr.id, 16, 4),
    );

    assert_eq!(one.unwrap(), b"456789ab");
    assert_eq!(two.unwrap(), b"cdef");
    assert_eq!(three.unwrap(), b"ghij");
    assert_eq!(w.drive.range_calls.load(Ordering::Relaxed), before + 1);
    assert!(w.state.fetching.lock().unwrap().is_empty());
}

#[tokio::test]
async fn reads_waiting_for_the_same_blocks_fail_together() {
    let w = world(Duration::from_secs(60));
    let a = w.path(&["My Drive", "Docs", "a.txt"]).await;
    let fs = w.fs();
    fs.read(a.attr.id, 8, 1).await.unwrap(); // signed in
    let before = w.drive.range_calls.load(Ordering::Relaxed);
    w.drive.offline.store(true, Ordering::Relaxed);
    w.drive.jitter.store(7, Ordering::Relaxed);

    let read = |at| fs.read(a.attr.id, at, 2);
    let (one, two, three) = tokio::join!(read(0), read(2), read(4));

    assert!(one.is_err() && two.is_err() && three.is_err());
    // Each one more would be another wait for the timeout.
    assert_eq!(w.drive.range_calls.load(Ordering::Relaxed), before + 1);
    w.drive.offline.store(false, Ordering::Relaxed);
    assert_eq!(read(2).await.unwrap(), b"23");
}

/// A cache on a full disk.
struct FullCache;

impl BlockCache for FullCache {
    fn read(&self, _: &BlockKey, _: u64, _: Range<u64>) -> Result<Option<Vec<u8>>, PortError> {
        Ok(None)
    }
    fn put(&self, _: &BlockKey, _: &[u8]) -> Result<(), PortError> {
        Err(PortError::new("no space left"))
    }
    fn contains(&self, _: &BlockKey, _: u64) -> bool {
        false
    }
    fn pin(&self, _: &[(DriveItemId, String)]) {}
    fn forget(&self, _: &DriveItemId, _: &str) {}
    fn usage(&self) -> u64 {
        0
    }
    fn clear_except(&self, _: &[(DriveItemId, String)]) -> Result<u64, PortError> {
        Ok(0)
    }
}

#[tokio::test]
async fn a_full_disk_does_not_make_reads_download_the_same_again() {
    let w = world(Duration::from_secs(60));
    let a = w.path(&["My Drive", "Docs", "a.txt"]).await;
    let fs = StreamingDrive::new(
        &w.tokens,
        &w.drive,
        &FullCache,
        &w.settings,
        &w.staging,
        &w.state,
        &w.account,
        &|| "conflict".into(),
    );

    let mut content = Vec::new();
    for at in 0..20 {
        content.extend(fs.read(a.attr.id, at, 1).await.unwrap());
    }

    assert_eq!(content, b"0123456789abcdefghij");
    // Block 0, then 1 and 2 together.
    assert_eq!(w.drive.range_calls.load(Ordering::Relaxed), 2);
}

#[tokio::test]
async fn files_in_drive_named_like_temporary_ones_can_be_edited() {
    let w = world_with(Duration::from_secs(60), |drive| {
        drive.with_content("docs", "n", "notes~", "old")
    });
    let notes = w.path(&["My Drive", "Docs", "notes~"]).await.attr.id;
    w.fs().hold(notes);
    w.fs().open_write(notes, true).await.unwrap();
    w.fs().write(notes, 0, b"my edit").unwrap();
    w.fs().release(notes).unwrap();

    assert_eq!(w.state.waiting().files, 1);
    w.fs().upload_pending(Uploads::All).await;

    assert_eq!(w.drive.content("n").as_deref(), Some("my edit"));
    assert_eq!(w.state.waiting().files, 0);
}

#[tokio::test]
async fn new_versions_never_get_stale_blocks() {
    let w = world(Duration::ZERO);
    let a = w.path(&["My Drive", "Docs", "a.txt"]).await;
    w.fs().read(a.attr.id, 0, 4).await.unwrap();

    w.drive.set_content("a", "NEW CONTENT");
    w.path(&["My Drive", "Docs", "a.txt"]).await;
    w.refresh().await;
    let again = w.path(&["My Drive", "Docs", "a.txt"]).await;

    assert_eq!(again.attr.id, a.attr.id, "same file keeps its node");
    assert_eq!(again.attr.size, 11);
    assert_eq!(w.fs().read(a.attr.id, 0, 4).await.unwrap(), b"NEW ");
}

#[tokio::test]
async fn google_docs_read_as_their_shortcut() {
    let w = world(Duration::from_secs(60));
    let doc = w.path(&["My Drive", "Docs", "Budget.html"]).await;

    let page = w.fs().read(doc.attr.id, 0, 10_000).await.unwrap();

    assert_eq!(page.len() as u64, doc.attr.size);
    assert!(
        String::from_utf8(page)
            .unwrap()
            .contains("docs.google.com/spreadsheets/d/sheet")
    );
}

#[tokio::test]
async fn renamed_items_keep_their_node() {
    let w = world(Duration::ZERO);
    let a = w.path(&["My Drive", "Docs", "a.txt"]).await;

    w.drive.rename("a", "renamed.txt");
    let docs = w.path(&["My Drive", "Docs"]).await;
    w.fs().list(docs.attr.id).await.unwrap();
    w.refresh().await;

    assert!(
        w.fs()
            .lookup(docs.attr.id, "a.txt")
            .await
            .unwrap()
            .is_none()
    );
    assert_eq!(
        w.path(&["My Drive", "Docs", "renamed.txt"]).await.attr.id,
        a.attr.id
    );
}

#[tokio::test]
async fn listings_are_reused_until_they_expire() {
    let w = world(Duration::from_secs(60));
    let docs = w.path(&["My Drive", "Docs"]).await;
    w.fs().list(docs.attr.id).await.unwrap();

    w.drive.rename("a", "renamed.txt");

    assert_eq!(names(&w.fs().list(docs.attr.id).await.unwrap())[1], "a.txt");
}

#[tokio::test]
async fn expired_listings_are_shown_at_once_and_refreshed_in_the_background() {
    let w = world(Duration::ZERO);
    let docs = w.docs().await;
    w.fs().list(docs).await.unwrap();
    w.refresh().await;
    w.drive.rename("a", "renamed.txt");
    let calls = w.drive.children_calls.load(Ordering::Relaxed);

    // Shown without asking Drive, and queued.
    assert_eq!(names(&w.fs().list(docs).await.unwrap())[1], "a.txt");
    assert_eq!(w.drive.children_calls.load(Ordering::Relaxed), calls);
    assert!(w.fs().refresh_pending());

    w.refresh().await;
    assert_eq!(names(&w.fs().list(docs).await.unwrap())[1], "renamed.txt");
}

#[tokio::test]
async fn subfolders_are_listed_ahead_of_being_opened() {
    let w = world(Duration::from_secs(60));
    let docs = w.docs().await;
    w.fs().mkdir(docs, "Inner").await.unwrap();
    w.fs().list(docs).await.unwrap();

    w.refresh().await;
    let calls = w.drive.children_calls.load(Ordering::Relaxed);

    let inner = w.path(&["My Drive", "Docs", "Inner"]).await;
    assert!(w.fs().list(inner.attr.id).await.unwrap().is_empty());
    assert_eq!(w.drive.children_calls.load(Ordering::Relaxed), calls);
}

#[tokio::test]
async fn a_background_listing_never_undoes_a_change_made_meanwhile() {
    let w = world(Duration::ZERO);
    let docs = w.docs().await;
    w.fs().list(docs).await.unwrap();
    assert!(w.fs().refresh_pending());

    // The queued listing is answered after the folder is created here.
    let fs = w.fs();
    let (_, created) = tokio::join!(fs.refresh_next(), fs.mkdir(docs, "New"));
    created.unwrap();

    assert!(names(&w.fs().list(docs).await.unwrap()).contains(&"New"));
}

#[tokio::test]
async fn failed_background_listings_wait_before_retrying() {
    let w = world(Duration::from_millis(50));
    let docs = w.docs().await;
    w.fs().list(docs).await.unwrap();
    std::thread::sleep(Duration::from_millis(60));
    w.drive.fail_listing("docs");

    w.fs().list(docs).await.unwrap();
    w.refresh().await;
    w.fs().list(docs).await.unwrap();

    assert!(!w.fs().refresh_pending(), "trusted for another listing_ttl");
}

// --- Writing -----------------------------------------------------------------

impl World {
    async fn docs(&self) -> NodeId {
        self.path(&["My Drive", "Docs"]).await.attr.id
    }

    async fn node(&self, name: &str) -> NodeId {
        self.path(&["My Drive", "Docs", name]).await.attr.id
    }

    async fn read_all(&self, node: NodeId) -> String {
        String::from_utf8(self.fs().read(node, 0, 1 << 20).await.unwrap()).unwrap()
    }
}

#[tokio::test]
async fn new_files_are_uploaded_when_closed() {
    let w = world(Duration::from_secs(60));
    let docs = w.docs().await;

    let file = w.fs().create(docs, "new.txt").await.unwrap();
    w.fs().write(file.attr.id, 0, b"hello").unwrap();
    w.fs().flush(file.attr.id).await.unwrap();
    assert!(
        w.drive.find("docs", "new.txt").is_none(),
        "new files wait for a quiet moment"
    );
    w.fs().upload_pending(Uploads::All).await;

    let uploaded = w.drive.find("docs", "new.txt").unwrap();
    assert_eq!(
        w.drive.content(uploaded.id.as_str()).as_deref(),
        Some("hello")
    );
    assert_eq!(w.staging.count(), 0);
    // Reading it back comes from the cache.
    assert_eq!(w.read_all(file.attr.id).await, "hello");
    assert_eq!(w.drive.range_calls.load(Ordering::Relaxed), 0);
}

#[tokio::test]
async fn edits_become_a_new_version_of_the_same_file() {
    let w = world(Duration::from_secs(60));
    let a = w.node("a.txt").await;

    w.fs().open_write(a, false).await.unwrap();
    w.fs().write(a, 0, b"XYZ").unwrap();
    w.fs().flush(a).await.unwrap();

    assert_eq!(
        w.drive.content("a").as_deref(),
        Some("XYZ3456789abcdefghij")
    );
    assert_eq!(w.read_all(a).await, "XYZ3456789abcdefghij");
}

#[tokio::test]
async fn truncating_replaces_the_content() {
    let w = world(Duration::from_secs(60));
    let a = w.node("a.txt").await;

    w.fs().open_write(a, true).await.unwrap();
    w.fs().write(a, 0, b"short").unwrap();
    w.fs().flush(a).await.unwrap();

    assert_eq!(w.drive.content("a").as_deref(), Some("short"));
    assert_eq!(w.fs().attr(a).unwrap().size, 5);
}

#[tokio::test]
async fn changed_in_drive_while_editing_becomes_a_conflict_copy() {
    let w = world(Duration::from_secs(60));
    let a = w.node("a.txt").await;
    w.fs().open_write(a, true).await.unwrap();
    w.fs().write(a, 0, b"mine").unwrap();
    w.drive.set_content("a", "theirs");

    let outcome = w.fs().flush(a).await.unwrap().unwrap();

    assert_eq!(outcome.conflict_copy.as_deref(), Some("a (conflict).txt"));
    assert_eq!(w.drive.content("a").as_deref(), Some("theirs"));
    let copy = w.drive.find("docs", "a (conflict).txt").unwrap();
    assert_eq!(w.drive.content(copy.id.as_str()).as_deref(), Some("mine"));
}

#[tokio::test]
async fn failed_uploads_are_kept_and_retried_after_a_restart() {
    let mut w = world(Duration::from_secs(60));
    let docs = w.docs().await;
    w.drive.fail_uploads.store(true, Ordering::Relaxed);
    let file = w.fs().create(docs, "offline.txt").await.unwrap();
    w.fs().write(file.attr.id, 0, b"safe").unwrap();

    let results = w.fs().upload_pending(Uploads::All).await;
    assert!(matches!(results.as_slice(), [(_, Err(_))]), "{results:?}");
    assert_eq!(w.staging.count(), 1);

    // Restart: a new mount finds it, shows it, and uploads it.
    w.state = StreamState::new(w.state.config);
    assert_eq!(w.fs().recover().unwrap(), 1);
    assert_eq!(w.read_all(w.node("offline.txt").await).await, "safe");
    w.drive.fail_uploads.store(false, Ordering::Relaxed);
    let results = w.fs().upload_pending(Uploads::All).await;

    assert!(results.iter().all(|(_, r)| r.is_ok()), "{results:?}");
    let uploaded = w.drive.find("docs", "offline.txt").unwrap();
    assert_eq!(
        w.drive.content(uploaded.id.as_str()).as_deref(),
        Some("safe")
    );
    assert_eq!(w.staging.count(), 0);
}

#[tokio::test]
async fn deleting_moves_to_the_trash() {
    let w = world(Duration::from_secs(60));
    let docs = w.docs().await;
    w.fs().unlink(docs, "a.txt").await.unwrap();
    w.fs().unlink(docs, "Budget.html").await.unwrap();

    assert_eq!(w.drive.trashed(), ["a", "sheet"]);
    assert!(w.fs().lookup(docs, "a.txt").await.unwrap().is_none());
}

#[tokio::test]
async fn others_items_are_removed_from_my_drive_and_locked_ones_refused() {
    let w = world(Duration::from_secs(60));
    let docs = w.docs().await;
    w.drive.set_capabilities(
        "a",
        astradrive_domain::Capabilities {
            edit: true,
            trash: false,
            remove_from_my_drive: true,
        },
    );
    w.fs().unlink(docs, "a.txt").await.unwrap();
    assert_eq!(w.drive.removed_from_my_drive(), ["a"]);

    w.drive.set_capabilities(
        "sheet",
        astradrive_domain::Capabilities {
            edit: false,
            trash: false,
            remove_from_my_drive: false,
        },
    );
    assert!(matches!(
        w.fs().unlink(docs, "Budget.html").await,
        Err(StreamError::NotPermitted)
    ));
}

#[tokio::test]
async fn folders_are_created_and_only_empty_ones_removed() {
    let w = world(Duration::from_secs(60));
    let my_drive = w.path(&["My Drive"]).await.attr.id;

    let new = w.fs().mkdir(my_drive, "New").await.unwrap();
    assert!(w.drive.find("root", "New").is_some());
    assert_eq!(w.fs().attr(new.attr.id).unwrap().kind, NodeKind::Dir);

    assert!(matches!(
        w.fs().rmdir(my_drive, "Docs").await,
        Err(StreamError::NotEmpty)
    ));
    w.fs().rmdir(my_drive, "New").await.unwrap();
    assert!(w.drive.find("root", "New").is_none());
}

#[tokio::test]
async fn saving_through_a_temporary_file_keeps_the_files_identity() {
    let w = world(Duration::from_secs(60));
    let docs = w.docs().await;
    // How gedit and others save: write a temporary file, then rename it over.
    let temp = w.fs().create(docs, ".goutputstream-ABC123").await.unwrap();
    w.fs().write(temp.attr.id, 0, b"saved").unwrap();
    w.fs().flush(temp.attr.id).await.unwrap();
    assert!(
        w.drive.find("docs", ".goutputstream-ABC123").is_none(),
        "temporary files are never uploaded"
    );

    w.fs()
        .rename(docs, ".goutputstream-ABC123", docs, "a.txt")
        .await
        .unwrap();
    w.fs().upload_pending(Uploads::All).await;

    assert_eq!(w.drive.content("a").as_deref(), Some("saved"));
    assert!(w.drive.trashed().is_empty());
    assert_eq!(w.read_all(w.node("a.txt").await).await, "saved");
}

#[tokio::test]
async fn renames_and_moves_happen_in_drive() {
    let w = world(Duration::from_secs(60));
    let docs = w.docs().await;
    let my_drive = w.path(&["My Drive"]).await.attr.id;

    w.fs()
        .rename(docs, "a.txt", my_drive, "moved.txt")
        .await
        .unwrap();
    w.fs()
        .rename(docs, "Budget.html", docs, "Budget 2026.html")
        .await
        .unwrap();

    assert_eq!(w.drive.find("root", "moved.txt").unwrap().id.as_str(), "a");
    // A shortcut renames its document, without the extension.
    assert_eq!(
        w.drive.find("docs", "Budget 2026").unwrap().id.as_str(),
        "sheet"
    );
}

#[tokio::test]
async fn google_doc_shortcuts_and_the_account_folder_are_not_writable() {
    let w = world(Duration::from_secs(60));
    let doc = w.node("Budget.html").await;

    assert!(matches!(
        w.fs().open_write(doc, false).await,
        Err(StreamError::NotPermitted)
    ));
    assert!(matches!(
        w.fs().create(ROOT, "x.txt").await,
        Err(StreamError::NotPermitted)
    ));
}

#[tokio::test]
async fn saving_through_an_ordinary_temporary_name_keeps_identity_too() {
    let w = world(Duration::from_secs(60));
    let docs = w.docs().await;
    // How `sed -i` saves: a temporary file with an ordinary name.
    let temp = w.fs().create(docs, "sedAB12cd").await.unwrap();
    w.fs().write(temp.attr.id, 0, b"edited by sed").unwrap();
    w.fs().flush(temp.attr.id).await.unwrap();

    w.fs()
        .rename(docs, "sedAB12cd", docs, "a.txt")
        .await
        .unwrap();
    w.fs().upload_pending(Uploads::All).await;

    assert_eq!(w.drive.content("a").as_deref(), Some("edited by sed"));
    assert!(w.drive.trashed().is_empty());
    assert!(w.drive.find("docs", "sedAB12cd").is_none());
}

#[tokio::test]
async fn new_files_still_changing_are_not_uploaded_yet() {
    let mut w = world(Duration::from_secs(60));
    w.state = StreamState::new(StreamConfig {
        new_file_quiet: Duration::from_secs(60),
        ..w.state.config
    });
    let docs = w.docs().await;
    let file = w.fs().create(docs, "draft.txt").await.unwrap();
    w.fs().write(file.attr.id, 0, b"draft").unwrap();
    w.fs().flush(file.attr.id).await.unwrap();

    assert!(w.fs().upload_pending(Uploads::All).await.is_empty());
    assert!(w.drive.find("docs", "draft.txt").is_none());
    assert_eq!(
        w.read_all(file.attr.id).await,
        "draft",
        "readable meanwhile"
    );
}

#[tokio::test]
async fn edits_of_existing_files_upload_on_close() {
    let w = world(Duration::from_secs(60));
    let a = w.node("a.txt").await;
    w.fs().open_write(a, true).await.unwrap();
    w.fs().write(a, 0, b"now").unwrap();

    w.fs().flush(a).await.unwrap();

    assert_eq!(w.drive.content("a").as_deref(), Some("now"));
}

#[tokio::test]
async fn deleting_a_file_while_it_uploads_leaves_nothing_in_drive() {
    let w = world(Duration::from_secs(60));
    let docs = w.docs().await;
    let file = w.fs().create(docs, "gone.txt").await.unwrap();
    w.fs().write(file.attr.id, 0, b"short-lived").unwrap();

    // The upload pauses midway; the file is deleted meanwhile.
    let fs = w.fs();
    let (_, deleted) = tokio::join!(fs.upload_pending(Uploads::All), fs.unlink(docs, "gone.txt"));
    deleted.unwrap();
    w.send().await.unwrap();

    assert!(
        w.drive.find("docs", "gone.txt").is_none(),
        "deleted file left in Drive"
    );
    assert_eq!(w.staging.count(), 0);
}

#[tokio::test]
async fn deleting_a_file_before_its_upload_reads_it_is_not_a_failure() {
    let w = world(Duration::from_secs(60));
    let docs = w.docs().await;
    let file = w.fs().create(docs, "gone.txt").await.unwrap();
    w.fs().write(file.attr.id, 0, b"short-lived").unwrap();
    w.drive.slow_sessions.store(true, Ordering::Relaxed);

    // Deleted while Drive opens the upload session: the content is gone too.
    let fs = w.fs();
    let (results, deleted) =
        tokio::join!(fs.upload_pending(Uploads::All), fs.unlink(docs, "gone.txt"));
    deleted.unwrap();

    assert!(results.iter().all(|(_, r)| r.is_ok()), "{results:?}");
    assert!(w.drive.find("docs", "gone.txt").is_none());
    assert_eq!(w.staging.count(), 0);
}

#[tokio::test]
async fn an_edit_is_uploaded_once_when_closing_and_retrying_overlap() {
    let w = world(Duration::from_secs(60));
    let a = w.node("a.txt").await;
    w.fs().open_write(a, true).await.unwrap();
    w.fs().write(a, 0, b"saved").unwrap();
    w.drive.slow_sessions.store(true, Ordering::Relaxed);

    // Closing uploads; the periodic check comes while that upload runs.
    let fs = w.fs();
    let (flushed, results) = tokio::join!(fs.flush(a), async {
        tokio::task::yield_now().await;
        fs.upload_pending(Uploads::All).await
    });
    flushed.unwrap();

    assert!(results.iter().all(|(_, r)| r.is_ok()), "{results:?}");
    assert_eq!(w.drive.uploads.load(Ordering::Relaxed), 1);
    assert_eq!(w.drive.content("a").as_deref(), Some("saved"));
    assert_eq!(w.staging.count(), 0);
}

#[tokio::test]
async fn a_new_file_renamed_while_it_uploads_keeps_its_new_name() {
    let w = world(Duration::from_secs(60));
    let docs = w.docs().await;
    // As file managers do: "New file", then the user types its name.
    let file = w.fs().create(docs, "Untitled").await.unwrap();
    w.fs().write(file.attr.id, 0, b"notes").unwrap();

    let fs = w.fs();
    let (results, renamed) = tokio::join!(
        fs.upload_pending(Uploads::All),
        fs.rename(docs, "Untitled", docs, "notes.txt")
    );
    renamed.unwrap();

    assert!(results.iter().all(|(_, r)| r.is_ok()), "{results:?}");
    assert!(w.drive.find("docs", "Untitled").is_none());
    let uploaded = w.drive.find("docs", "notes.txt").unwrap();
    assert_eq!(
        w.drive.content(uploaded.id.as_str()).as_deref(),
        Some("notes")
    );
    assert_eq!(w.drive.uploads.load(Ordering::Relaxed), 1);
    assert_eq!(w.staging.count(), 0);
    assert_eq!(w.read_all(w.node("notes.txt").await).await, "notes");
}

#[tokio::test]
async fn writes_made_while_a_new_file_uploads_stay_shown_and_follow_it() {
    let w = world(Duration::from_secs(60));
    let docs = w.docs().await;
    let file = w.fs().create(docs, "log.txt").await.unwrap();
    w.fs().write(file.attr.id, 0, b"one").unwrap();

    let fs = w.fs();
    let (results, written) = tokio::join!(fs.upload_pending(Uploads::All), async {
        fs.write(file.attr.id, 3, b" two")
    });
    written.unwrap();
    assert!(results.iter().all(|(_, r)| r.is_ok()), "{results:?}");

    // Listed again, Drive has only what the first upload sent.
    w.state.table().invalidate(docs);
    let node = w.node("log.txt").await;
    assert_eq!(w.read_all(node).await, "one two");
    w.fs().upload_pending(Uploads::All).await;
    let uploaded = w.drive.find("docs", "log.txt").unwrap();
    assert_eq!(
        w.drive.content(uploaded.id.as_str()).as_deref(),
        Some("one two")
    );
    assert_eq!(w.staging.count(), 0);
}

#[tokio::test]
async fn saving_over_a_file_while_the_new_content_uploads_updates_that_file() {
    let w = world(Duration::from_secs(60));
    let docs = w.docs().await;
    let temp = w.fs().create(docs, "draft").await.unwrap();
    w.fs().write(temp.attr.id, 0, b"new version").unwrap();

    // Its upload as a new file starts, then it is renamed over a.txt.
    let fs = w.fs();
    let (results, renamed) = tokio::join!(
        fs.upload_pending(Uploads::All),
        fs.rename(docs, "draft", docs, "a.txt")
    );
    renamed.unwrap();
    assert!(results.iter().all(|(_, r)| r.is_ok()), "{results:?}");
    let results = w.fs().upload_pending(Uploads::All).await;
    assert!(results.iter().all(|(_, r)| r.is_ok()), "{results:?}");

    w.send().await.unwrap();
    assert_eq!(w.drive.content("a").as_deref(), Some("new version"));
    assert!(
        w.drive.find("docs", "draft").is_none(),
        "stray copy in Drive"
    );
    assert!(w.drive.find("docs", "a (conflict).txt").is_none());
    assert_eq!(w.staging.count(), 0);
}

#[tokio::test]
async fn saving_over_a_file_whose_edit_uploads_keeps_the_last_save() {
    let w = world(Duration::from_secs(60));
    let docs = w.docs().await;
    let a = w.node("a.txt").await;
    w.fs().open_write(a, true).await.unwrap();
    w.fs().write(a, 0, b"first").unwrap();

    // The first save uploads on close, and Drive is slow to answer it; a
    // second one (written aside, then renamed over it, as gedit does) comes
    // meanwhile.
    w.drive.next_upload_lag.store(3, Ordering::Relaxed);
    let fs = w.fs();
    let (flushed, saved) = tokio::join!(fs.flush(a), async {
        let temp = fs.create(docs, "draft").await?;
        fs.write(temp.attr.id, 0, b"second")?;
        fs.rename(docs, "draft", docs, "a.txt").await
    });
    flushed.unwrap();
    saved.unwrap();
    let results = w.fs().upload_pending(Uploads::All).await;
    assert!(results.iter().all(|(_, r)| r.is_ok()), "{results:?}");

    assert_eq!(w.drive.content("a").as_deref(), Some("second"));
    assert!(
        w.drive.find("docs", "a (conflict).txt").is_none(),
        "its own upload taken for someone else's change"
    );
    assert_eq!(w.staging.count(), 0);
}

// --- Desktop trash -------------------------------------------------------------

/// What file managers do to "move to trash" on a mount other than home.
async fn trash_folders(w: &World) -> (NodeId, NodeId) {
    let trash = w.fs().mkdir(ROOT, ".Trash-1000").await.unwrap();
    assert!(trash.attr.private);
    let files = w.fs().mkdir(trash.attr.id, "files").await.unwrap();
    let info = w.fs().mkdir(trash.attr.id, "info").await.unwrap();
    (files.attr.id, info.attr.id)
}

#[tokio::test]
async fn moving_to_the_desktop_trash_moves_to_the_drive_trash() {
    let w = world(Duration::from_secs(60));
    let docs = w.docs().await;
    let (files, info) = trash_folders(&w).await;
    // Written under a temporary name, then renamed (as GIO does).
    let description = w.fs().create(info, "a.txt.trashinfo.TMP123").await.unwrap();
    w.fs()
        .write(description.attr.id, 0, b"[Trash Info]\nPath=...")
        .unwrap();
    w.fs()
        .rename(info, "a.txt.trashinfo.TMP123", info, "a.txt.trashinfo")
        .await
        .unwrap();
    assert!(
        w.fs()
            .lookup(info, "a.txt.trashinfo")
            .await
            .unwrap()
            .is_some()
    );

    w.fs().rename(docs, "a.txt", files, "a.txt").await.unwrap();

    assert_eq!(w.drive.trashed(), ["a"]);
    assert!(w.fs().lookup(docs, "a.txt").await.unwrap().is_none());
    // The file manager's trash view finds it.
    assert!(w.fs().lookup(files, "a.txt").await.unwrap().is_some());
    let root = w.fs().list(ROOT).await.unwrap();
    assert!(root.iter().any(|e| e.name == ".Trash-1000"));
    assert!(
        w.drive.find("docs", "a.txt.trashinfo").is_none(),
        "descriptions stay local"
    );
}

#[tokio::test]
async fn restoring_from_the_desktop_trash_restores_from_the_drive_trash() {
    let w = world(Duration::ZERO);
    let docs = w.docs().await;
    let (files, _) = trash_folders(&w).await;
    let trashed = w.fs().lookup(docs, "a.txt").await.unwrap().unwrap();
    w.fs().rename(docs, "a.txt", files, "a.txt").await.unwrap();

    w.fs().rename(files, "a.txt", docs, "a.txt").await.unwrap();

    assert!(w.drive.has("a"));
    assert!(w.fs().lookup(files, "a.txt").await.unwrap().is_none());
    // The kernel keeps using the node it had: it must still be the file.
    assert_eq!(w.read_all(trashed.attr.id).await, "0123456789abcdefghij");
    assert_eq!(
        w.read_all(w.node("a.txt").await).await,
        "0123456789abcdefghij"
    );
}

#[tokio::test]
async fn emptying_the_desktop_trash_never_deletes_from_drive() {
    let w = world(Duration::from_secs(60));
    let docs = w.docs().await;
    let (files, _) = trash_folders(&w).await;
    w.fs().rename(docs, "a.txt", files, "a.txt").await.unwrap();

    w.fs().unlink(files, "a.txt").await.unwrap();

    // Still in the Drive trash, restorable for 30 days.
    let trash = crate::use_cases::DriveTrash::new(&w.tokens, w.fake(), &w.settings);
    let entries = trash.list(&w.account).await.unwrap();
    assert!(entries.iter().any(|e| e.item.id.as_str() == "a"));
}

#[tokio::test]
async fn only_the_trash_can_be_created_in_the_account_folder() {
    let w = world(Duration::from_secs(60));
    assert!(matches!(
        w.fs().mkdir(ROOT, "Notes").await,
        Err(StreamError::NotPermitted)
    ));
    let (_, info) = trash_folders(&w).await;
    assert!(matches!(
        w.fs().mkdir(info, "x").await,
        Err(StreamError::NotPermitted)
    ));
}

#[tokio::test]
async fn trashing_over_a_placeholder_works_as_cosmic_files_does_it() {
    let w = world(Duration::from_secs(60));
    let docs = w.docs().await;
    let (files, info) = trash_folders(&w).await;
    let my_drive = w.path(&["My Drive"]).await.attr.id;
    // trash-rs: description, then an empty placeholder, then the rename over it.
    w.fs().create(info, "a.txt.trashinfo").await.unwrap();
    w.fs().create(files, "a.txt").await.unwrap();
    w.fs().rename(docs, "a.txt", files, "a.txt").await.unwrap();
    // A folder gets an empty folder as placeholder.
    w.fs().mkdir(files, "Docs").await.unwrap();
    w.fs()
        .rename(my_drive, "Docs", files, "Docs")
        .await
        .unwrap();

    assert_eq!(w.drive.trashed(), ["a", "docs"]);
    let names: Vec<_> = w
        .fs()
        .list(files)
        .await
        .unwrap()
        .into_iter()
        .map(|e| e.name)
        .collect();
    assert_eq!(names, ["a.txt", "Docs"]);
}

#[tokio::test]
async fn without_drive_the_last_listing_is_still_shown() {
    let w = world(Duration::ZERO);
    let docs = w.docs().await;
    w.fs().list(docs).await.unwrap();

    w.drive.fail_listing("docs");

    let names: Vec<_> = w
        .fs()
        .list(docs)
        .await
        .unwrap()
        .into_iter()
        .map(|e| e.name)
        .collect();
    assert_eq!(names, ["Budget.html", "a.txt"]);
}

// --- Index -------------------------------------------------------------------

impl World {
    fn new() -> Self {
        world(Duration::from_secs(60))
    }

    fn with(more: impl FnOnce(FakeDrive) -> FakeDrive) -> Self {
        world_with(Duration::from_secs(60), more)
    }

    fn fake(&self) -> &FakeDrive {
        &self.drive
    }

    fn children_calls(&self) -> usize {
        self.fake().children_calls.load(Ordering::Relaxed)
    }

    /// Runs an index update as the mount's task does.
    async fn update(&self) -> Result<IndexUpdate, AppError> {
        let update = UpdateIndex::new(&self.tokens, &self.drive)
            .execute(&self.account)
            .await?;
        self.state.index_changed(&update);
        Ok(update)
    }

    /// Makes the queued changes in Drive, as the mount's task does. Returns
    /// the names of those Drive refused.
    async fn send(&self) -> Result<Vec<String>, AppError> {
        let changes = SendChanges::new(&self.tokens, &self.drive, &self.state);
        let mut undone = Vec::new();
        while let Some(result) = changes.next(&self.account).await {
            undone.extend(result?.undone.into_iter().map(|u| u.name));
        }
        Ok(undone)
    }

    async fn names(&self, path: &[&str]) -> Vec<String> {
        let mut dir = ROOT;
        for name in path {
            dir = self
                .fs()
                .lookup(dir, name)
                .await
                .unwrap()
                .unwrap_or_else(|| panic!("{name}"))
                .attr
                .id;
        }
        let entries = self.fs().list(dir).await.unwrap();
        entries.into_iter().map(|e| e.name).collect()
    }
}

#[tokio::test]
async fn once_indexed_the_drive_is_browsed_without_asking_drive() {
    let w = World::new();
    assert!(w.update().await.unwrap().rebuilt);

    assert_eq!(
        w.names(&["My Drive", "Docs"]).await,
        ["Budget.html", "a.txt"]
    );
    assert_eq!(w.children_calls(), 0);
}

#[tokio::test]
async fn before_the_index_is_built_folders_are_listed_from_drive() {
    let w = World::new();

    assert_eq!(
        w.names(&["My Drive", "Docs"]).await,
        ["Budget.html", "a.txt"]
    );
    assert!(w.children_calls() > 0);
}

#[tokio::test]
async fn changes_in_drive_show_as_soon_as_the_feed_reports_them() {
    let w = World::new();
    w.update().await.unwrap();
    w.names(&["My Drive", "Docs"]).await;

    w.fake().rename("a", "renamed.txt");
    let update = w.update().await.unwrap();

    assert!(!update.rebuilt);
    assert_eq!(update.folders, [DriveItemId::new("docs")]);
    // Listed again at once, though the listing had not expired.
    assert_eq!(
        w.names(&["My Drive", "Docs"]).await,
        ["Budget.html", "renamed.txt"]
    );
    assert_eq!(w.children_calls(), 0);
}

#[tokio::test]
async fn local_changes_are_in_the_index_before_the_feed_reports_them() {
    let w = World::new();
    w.update().await.unwrap();
    let docs = w
        .fs()
        .lookup(ROOT, "My Drive")
        .await
        .unwrap()
        .unwrap()
        .attr
        .id;
    let docs = w.fs().lookup(docs, "Docs").await.unwrap().unwrap().attr.id;

    w.fs().mkdir(docs, "New").await.unwrap();
    w.fs().unlink(docs, "a.txt").await.unwrap();
    let file = w.fs().create(docs, "b.txt").await.unwrap();
    w.fs().write(file.attr.id, 0, b"b").unwrap();
    w.fs().flush(file.attr.id).await.unwrap();
    w.fs().upload_pending(Uploads::All).await;

    let mut names = w.names(&["My Drive", "Docs"]).await;
    names.sort();
    assert_eq!(names, ["Budget.html", "New", "b.txt"]);
    assert_eq!(w.children_calls(), 0);
}

#[tokio::test]
async fn the_indexed_drive_can_be_browsed_without_drive() {
    let w = World::new();
    w.update().await.unwrap();

    w.fake().fail_listing("root");
    w.fake().fail_listing("docs");
    // After a restart offline, not even an access token can be had.
    w.tokens.credentials().delete(&w.account.id).await.unwrap();
    w.tokens.forget(&w.account);

    assert_eq!(
        w.names(&["My Drive", "Docs"]).await,
        ["Budget.html", "a.txt"]
    );
}

#[tokio::test]
async fn the_whole_drive_is_listed_again_now_and_then() {
    let w = World::new();
    w.update().await.unwrap();
    assert!(!w.update().await.unwrap().rebuilt);

    let old = SystemTime::now() - REBUILD_INTERVAL;
    w.index.set_built(&w.account.id, old);

    assert!(w.update().await.unwrap().rebuilt);
}

#[tokio::test]
async fn a_failed_first_listing_leaves_no_index() {
    let w = World::new();
    w.fake().fail_listing("root");

    assert!(w.update().await.is_err());
    assert_eq!(w.index.status(&w.account.id).unwrap(), None);
}

#[tokio::test]
async fn trashed_folders_come_back_with_their_content() {
    let w = World::new();
    w.update().await.unwrap();
    let files = w.to_trash("My Drive/Docs").await;
    w.send().await.unwrap();
    assert!(!w.names(&["My Drive"]).await.contains(&"Docs".to_string()));

    let my_drive = w.dir("My Drive").await;
    let restored = w.fs().rename(files, "Docs", my_drive, "Docs").await;
    restored.unwrap();
    w.state.table().invalidate_all();

    assert_eq!(
        w.names(&["My Drive", "Docs"]).await,
        ["Budget.html", "a.txt"]
    );
    assert_eq!(w.children_calls(), 0);
}

#[tokio::test]
async fn new_shared_drives_show_as_soon_as_the_feed_reports_them() {
    let w = World::new();
    w.update().await.unwrap();
    assert_eq!(w.names(&[]).await, ["My Drive"]);

    w.fake().add_shared_drive("team", "Team");
    assert!(w.update().await.unwrap().drives_changed);

    assert_eq!(w.names(&[]).await, ["My Drive", "Shared drives"]);
    assert!(
        w.names(&["Shared drives"])
            .await
            .contains(&"Team".to_string())
    );
}

// --- Same-name siblings --------------------------------------------------------

/// `world`, plus a file named like `a.txt` in another folder, with an id
/// that sorts before it: moved next to it, it would be numbered first.
fn same_names() -> World {
    world_with(Duration::ZERO, |drive| {
        drive
            .with_folder("root", "other", "Other")
            .with_content("other", "0a", "a.txt", "theirs")
            .with_folder("other", "0docs", "Docs")
    })
}

impl World {
    /// Lists `dir` again, as after its listing expired.
    async fn relist(&self, dir: NodeId) {
        self.fs().list(dir).await.unwrap();
        self.refresh().await;
    }
}

#[tokio::test]
async fn a_same_name_file_joining_never_takes_the_path_of_a_shown_one() {
    let w = same_names();
    let docs = w.docs().await;
    let mine = w.node("a.txt").await;

    w.drive.move_to("0a", "docs");
    w.relist(docs).await;

    assert_eq!(w.node("a.txt").await, mine);
    assert_eq!(w.read_all(w.node("a (2).txt").await).await, "theirs");
    // Programs that save by path still write into the file they opened:
    // by opening the path again...
    let again = w.node("a.txt").await;
    w.fs().open_write(again, true).await.unwrap();
    w.fs().write(again, 0, b"reopened").unwrap();
    w.fs().flush(again).await.unwrap();
    assert_eq!(w.drive.content("a").as_deref(), Some("reopened"));
    // ...or through a temporary file renamed over it.
    let temp = w.fs().create(docs, ".goutputstream-X").await.unwrap();
    w.fs().write(temp.attr.id, 0, b"renamed over").unwrap();
    w.fs().flush(temp.attr.id).await.unwrap();
    w.fs()
        .rename(docs, ".goutputstream-X", docs, "a.txt")
        .await
        .unwrap();
    w.fs().upload_pending(Uploads::All).await;
    assert_eq!(w.drive.content("a").as_deref(), Some("renamed over"));
    assert_eq!(w.drive.content("0a").as_deref(), Some("theirs"));
}

#[tokio::test]
async fn same_name_files_keep_their_names_when_one_leaves() {
    let w = same_names();
    let docs = w.docs().await;
    let mine = w.node("a.txt").await;
    w.drive.move_to("0a", "docs");
    w.relist(docs).await;
    let theirs = w.node("a (2).txt").await;
    assert_ne!(theirs, mine);

    w.drive.remove("a");
    w.relist(docs).await;

    assert_eq!(
        names(&w.fs().list(docs).await.unwrap()),
        ["Budget.html", "a (2).txt"]
    );
    assert_eq!(w.node("a (2).txt").await, theirs);
}

#[tokio::test]
async fn a_same_name_folder_joining_never_takes_the_path_of_a_shown_one() {
    let w = same_names();
    let my_drive = w.path(&["My Drive"]).await.attr.id;
    let docs = w.docs().await;

    w.drive.move_to("0docs", "root");
    w.relist(my_drive).await;

    assert_eq!(w.docs().await, docs);
    assert_eq!(
        w.path(&["My Drive", "Docs (2)"]).await.attr.kind,
        NodeKind::Dir
    );
}

#[tokio::test]
async fn a_same_name_shared_drive_never_takes_the_path_of_a_shown_one() {
    let w = same_names();
    w.drive.add_shared_drive("team", "Team");
    let shared = w.path(&["Shared drives"]).await.attr.id;
    let team = w.path(&["Shared drives", "Team"]).await.attr.id;

    w.drive.add_shared_drive("0team", "Team");
    w.relist(shared).await;

    assert_eq!(w.path(&["Shared drives", "Team"]).await.attr.id, team);
    assert_ne!(w.path(&["Shared drives", "Team (2)"]).await.attr.id, team);
}

impl World {
    /// What the file at `My Drive/Docs/<name>` reads.
    async fn content(&self, name: &str) -> String {
        let fs = self.fs();
        let my_drive = fs.lookup(ROOT, "My Drive").await.unwrap().unwrap().attr.id;
        let docs = fs.lookup(my_drive, "Docs").await.unwrap().unwrap().attr.id;
        let file = fs.lookup(docs, name).await.unwrap().unwrap().attr.id;
        String::from_utf8(fs.read(file, 0, 100).await.unwrap()).unwrap()
    }

    /// The id of the item `Offline` makes available offline for `path`.
    async fn offline_add(&self, path: &str) -> String {
        crate::use_cases::Offline::new(
            &self.tokens,
            self.fake(),
            &self.cache,
            &self.settings,
            &*self.index,
            8,
        )
        .add(&self.account, std::path::Path::new(path))
        .await
        .unwrap()
        .id
        .to_string()
    }
}

#[tokio::test]
async fn kept_names_stay_after_a_restart_and_offline_uses_them_too() {
    let mut w = World::with(|drive| {
        drive
            .with_folder("root", "other", "Other")
            .with_content("other", "0a", "a.txt", "theirs")
    });
    w.update().await.unwrap();
    assert_eq!(
        w.names(&["My Drive", "Docs"]).await,
        ["Budget.html", "a.txt"]
    );
    let restart = |w: &mut World| w.state = world(Duration::from_secs(60)).state;
    let (content, offline) = (World::content, World::offline_add);

    w.fake().move_to("0a", "docs");
    w.update().await.unwrap();
    assert_eq!(content(&w, "a.txt").await, "0123456789abcdefghij");
    assert_eq!(content(&w, "a (2).txt").await, "theirs");
    restart(&mut w);
    assert_eq!(content(&w, "a.txt").await, "0123456789abcdefghij");
    assert_eq!(content(&w, "a (2).txt").await, "theirs");
    assert_eq!(offline(&w, "My Drive/Docs/a.txt").await, "a");
    assert_eq!(offline(&w, "My Drive/Docs/a (2).txt").await, "0a");

    w.fake().remove("a");
    w.update().await.unwrap();
    assert_eq!(
        w.names(&["My Drive", "Docs"]).await,
        ["Budget.html", "a (2).txt"]
    );
    restart(&mut w);
    assert_eq!(
        w.names(&["My Drive", "Docs"]).await,
        ["Budget.html", "a (2).txt"]
    );
    assert_eq!(offline(&w, "My Drive/Docs/a (2).txt").await, "0a");
}

#[tokio::test]
async fn names_kept_by_background_listings_are_recorded_too() {
    let mut w = World::with(|drive| {
        drive
            .with_folder("root", "other", "Other")
            .with_content("other", "0a", "a.txt", "theirs")
    });
    w.state = world(Duration::ZERO).state;
    w.update().await.unwrap();
    assert_eq!(
        w.names(&["My Drive", "Docs"]).await,
        ["Budget.html", "a.txt"]
    );

    // Changes reach the index, and the expired listing is refreshed.
    w.fake().move_to("0a", "docs");
    UpdateIndex::new(&w.tokens, &w.drive)
        .execute(&w.account)
        .await
        .unwrap();
    w.names(&["My Drive", "Docs"]).await;
    while w.fs().refresh_next().await {}

    let recorded = w
        .index
        .local_names(&w.account.id, &DriveItemId::new("docs"))
        .unwrap();
    assert_eq!(
        recorded,
        HashMap::from([(DriveItemId::new("0a"), "a (2).txt".to_owned())])
    );
}

// --- Offline -------------------------------------------------------------------

impl World {
    fn set_offline(&self, offline: bool) {
        self.drive.offline.store(offline, Ordering::Relaxed);
        // As after an hour without internet: no valid token either.
        self.tokens.forget(&self.account);
    }

    fn restart(&mut self) -> usize {
        self.state = StreamState::new(self.state.config);
        self.fs().recover().unwrap()
    }

    /// Opens, as the mount does.
    async fn open(&self, node: NodeId, truncate: bool) {
        self.fs().hold(node);
        self.fs().open_write(node, truncate).await.unwrap();
    }
}

#[tokio::test]
async fn a_file_on_this_computer_is_edited_offline_and_uploaded_later() {
    let w = world(Duration::from_secs(60));
    let a = w.node("a.txt").await;
    w.read_all(a).await;
    w.set_offline(true);

    w.open(a, false).await;
    w.fs().write(a, 0, b"OFFLINE").unwrap();
    w.fs().release(a).unwrap();

    assert_eq!(w.read_all(a).await, "OFFLINE789abcdefghij");
    let results = w.fs().upload_pending(Uploads::All).await;
    assert!(
        matches!(results.as_slice(), [(_, Err(e))] if e.is_unreachable()),
        "{results:?}"
    );
    assert_eq!(w.state.waiting().files, 1);

    w.set_offline(false);
    let results = w.fs().upload_pending(Uploads::All).await;
    assert!(results.iter().all(|(_, r)| r.is_ok()), "{results:?}");
    assert_eq!(
        w.drive.content("a").as_deref(),
        Some("OFFLINE789abcdefghij")
    );
    assert_eq!(w.state.waiting(), Waiting::default());
    assert_eq!(w.staging.count(), 0);
}

#[tokio::test]
async fn offline_edits_survive_a_restart_and_never_overwrite_newer_content() {
    let mut w = world(Duration::from_secs(60));
    let a = w.node("a.txt").await;
    w.read_all(a).await;
    w.set_offline(true);
    w.open(a, true).await;
    w.fs().write(a, 0, b"mine").unwrap();
    w.fs().release(a).unwrap();

    assert_eq!(w.restart(), 1);
    w.set_offline(false);
    w.drive.set_content("a", "theirs");
    let results = w.fs().upload_pending(Uploads::All).await;

    assert!(results.iter().all(|(_, r)| r.is_ok()), "{results:?}");
    assert_eq!(w.drive.content("a").as_deref(), Some("theirs"));
    let copy = w.drive.find("docs", "a (conflict).txt").unwrap();
    assert_eq!(w.drive.content(copy.id.as_str()).as_deref(), Some("mine"));
}

/// The copy made on opening must never be taken for an edit while it is
/// incomplete: uploaded, it would cut the file short in Drive.
#[tokio::test]
async fn a_file_that_could_not_be_opened_is_never_uploaded_cut_short() {
    let mut w = world(Duration::from_secs(60));
    let a = w.node("a.txt").await;
    // The first blocks are here; the rest cannot be downloaded.
    w.fs().read(a, 0, 8).await.unwrap();
    w.set_offline(true);

    assert!(w.fs().open_write(a, false).await.is_err());
    assert_eq!(w.staging.count(), 0);

    w.set_offline(false);
    assert_eq!(w.restart(), 0);
    w.fs().upload_pending(Uploads::All).await;
    assert_eq!(
        w.drive.content("a").as_deref(),
        Some("0123456789abcdefghij")
    );
    assert_eq!(w.drive.uploads.load(Ordering::Relaxed), 0);
}

#[tokio::test]
async fn a_crash_while_a_file_is_open_but_unchanged_uploads_nothing() {
    let mut w = world(Duration::from_secs(60));
    let a = w.node("a.txt").await;
    w.open(a, false).await;

    assert_eq!(w.restart(), 0);
    w.fs().upload_pending(Uploads::All).await;

    assert_eq!(w.drive.uploads.load(Ordering::Relaxed), 0);
}

#[tokio::test]
async fn a_file_closed_without_changes_shows_what_changes_in_drive() {
    let w = world(Duration::from_secs(60));
    let a = w.node("a.txt").await;
    w.open(a, false).await;
    w.fs().release(a).unwrap();
    assert_eq!(w.staging.count(), 0);

    w.drive.set_content("a", "edited on the web");

    assert_eq!(w.node("a.txt").await, a);
    assert_eq!(w.read_all(a).await, "edited on the web");
}

#[tokio::test]
async fn a_file_can_be_written_again_after_uploading_while_still_open() {
    let w = world(Duration::from_secs(60));
    let docs = w.docs().await;
    let log = w.fs().create(docs, "log.txt").await.unwrap().attr.id;
    w.fs().hold(log);
    w.fs().write(log, 0, b"one ").unwrap();
    w.fs().upload_pending(Uploads::All).await;
    let id = w.drive.find("docs", "log.txt").unwrap().id;

    w.fs().write(log, 4, b"two").unwrap();
    assert_eq!(w.node("log.txt").await, log);
    w.fs().release(log).unwrap();
    w.fs().upload_pending(Uploads::All).await;

    assert_eq!(w.drive.content(id.as_str()).as_deref(), Some("one two"));
    assert_eq!(w.read_all(log).await, "one two");
    assert_eq!(w.staging.count(), 0);
}

#[tokio::test]
async fn a_file_open_twice_stays_until_both_close_it() {
    let w = world(Duration::from_secs(60));
    let a = w.node("a.txt").await;
    w.fs().hold(a);
    w.fs().hold(a);
    let fs = w.fs();
    let (one, two) = tokio::join!(fs.open_write(a, false), fs.open_write(a, false));
    one.unwrap();
    two.unwrap();
    assert_eq!(w.staging.count(), 1, "one copy for both");

    w.fs().release(a).unwrap();
    w.fs().write(a, 0, b"X").unwrap();
    w.fs().release(a).unwrap();
    w.fs().upload_pending(Uploads::All).await;

    assert_eq!(
        w.drive.content("a").as_deref(),
        Some("X123456789abcdefghij")
    );
}

#[tokio::test]
async fn a_file_still_being_written_is_not_uploaded_halfway() {
    let mut w = world(Duration::from_secs(60));
    w.state = StreamState::new(StreamConfig {
        open_quiet: Duration::from_secs(60),
        ..w.state.config
    });
    let a = w.node("a.txt").await;
    w.open(a, true).await;
    w.fs().write(a, 0, b"half").unwrap();
    assert!(w.fs().upload_pending(Uploads::All).await.is_empty());

    w.fs().write(a, 4, b" and half").unwrap();
    w.fs().release(a).unwrap();
    w.fs().upload_pending(Uploads::All).await;

    assert_eq!(w.drive.content("a").as_deref(), Some("half and half"));
    assert_eq!(w.drive.uploads.load(Ordering::Relaxed), 1);
}

#[tokio::test]
async fn an_edit_of_a_file_trashed_elsewhere_stays_as_a_new_file() {
    let w = world(Duration::from_secs(60));
    let a = w.node("a.txt").await;
    w.open(a, true).await;
    w.fs().write(a, 0, b"still wanted").unwrap();
    w.fs().release(a).unwrap();
    w.drive.remove("a");

    let results = w.fs().upload_pending(Uploads::All).await;

    assert!(results.iter().all(|(_, r)| r.is_ok()), "{results:?}");
    let kept = w.drive.find("docs", "a.txt").unwrap();
    assert_ne!(kept.id.as_str(), "a");
    assert_eq!(
        w.drive.content(kept.id.as_str()).as_deref(),
        Some("still wanted")
    );
}

#[tokio::test]
async fn one_failure_is_enough_to_know_there_is_no_connection() {
    let mut w = world(Duration::from_secs(60));
    w.state = StreamState::new(StreamConfig {
        offline_backoff: Duration::from_secs(60),
        ..w.state.config
    });
    let docs = w.docs().await;
    for name in ["1.txt", "2.txt", "3.txt"] {
        w.fs().create(docs, name).await.unwrap();
    }
    w.set_offline(true);
    assert_eq!(w.fs().upload_pending(Uploads::All).await.len(), 1);
    assert!(
        w.fs().upload_pending(Uploads::All).await.is_empty(),
        "waiting"
    );

    w.set_offline(false);
    w.state.retry_now();
    assert_eq!(w.fs().upload_pending(Uploads::All).await.len(), 3);
}

#[tokio::test]
async fn tells_file_managers_where_each_file_is() {
    let w = world(Duration::from_secs(60));
    let docs = w.docs().await;
    let a = w.node("a.txt").await;
    let state = |node| w.fs().status(node).unwrap().state;
    let forget_items = || *w.state.offline_items.lock().unwrap() = None;
    assert_eq!(state(a), FileState::Online);
    w.read_all(a).await;
    assert_eq!(state(a), FileState::Cached);

    let mut settings = w.settings.load().unwrap();
    settings
        .offline
        .entry(w.account.id.clone())
        .or_default()
        .insert(DriveItemId::new("docs"));
    w.settings.save(&settings).unwrap();
    forget_items();
    assert_eq!(state(a), FileState::Offline);
    assert_eq!(w.fs().status(a).unwrap().pinned, Pinned::Inside);
    assert_eq!(w.fs().status(docs).unwrap().pinned, Pinned::Itself);
    w.drive.set_content("a", "newer");
    w.state.table().invalidate_all();
    w.node("a.txt").await;
    assert_eq!(state(a), FileState::Downloading);

    w.open(a, true).await;
    w.fs().write(a, 0, b"edit").unwrap();
    w.fs().release(a).unwrap();
    w.set_offline(true);
    w.fs().upload_pending(Uploads::All).await;
    assert_eq!(state(a), FileState::Uploading, "offline is not a failure");
    w.set_offline(false);
    w.drive.fail_uploads.store(true, Ordering::Relaxed);
    w.fs().upload_pending(Uploads::All).await;
    assert_eq!(state(a), FileState::Failed);
    w.drive.fail_uploads.store(false, Ordering::Relaxed);
    w.fs().upload_pending(Uploads::All).await;
    assert_eq!(state(a), FileState::Offline);
    assert_eq!(w.fs().status(ROOT), None);
}

impl World {
    async fn node_at(&self, path: &[&str]) -> NodeId {
        let mut dir = ROOT;
        for name in path {
            let found = self.fs().lookup(dir, name).await.unwrap();
            dir = found.unwrap_or_else(|| panic!("{name}")).attr.id;
        }
        dir
    }

    async fn read(&self, path: &[&str]) -> String {
        let node = self.node_at(path).await;
        String::from_utf8(self.fs().read(node, 0, 1 << 20).await.unwrap()).unwrap()
    }
}

#[tokio::test]
async fn saving_through_a_temporary_file_works_offline() {
    let w = World::new();
    w.update().await.unwrap();
    w.set_offline(true);
    let docs = w.node_at(&["My Drive", "Docs"]).await;
    let temp = w.fs().create(docs, "a.txt.Xy12").await.unwrap().attr.id;
    w.fs().hold(temp);
    w.fs().write(temp, 0, b"atomic").unwrap();
    w.fs().release(temp).unwrap();

    w.fs()
        .rename(docs, "a.txt.Xy12", docs, "a.txt")
        .await
        .unwrap();

    assert_eq!(w.read(&["My Drive", "Docs", "a.txt"]).await, "atomic");
    w.set_offline(false);
    w.fs().upload_pending(Uploads::All).await;
    assert_eq!(w.fake().content("a").as_deref(), Some("atomic"));
}

#[tokio::test]
async fn moving_to_the_desktop_trash_never_loses_what_is_only_here() {
    let w = World::new();
    w.update().await.unwrap();
    let docs = w.node_at(&["My Drive", "Docs"]).await;
    let trash = w.fs().mkdir(ROOT, ".Trash-1000").await.unwrap().attr.id;
    let files = w.fs().mkdir(trash, "files").await.unwrap().attr.id;
    let file = w.fs().create(docs, "draft.txt").await.unwrap();
    w.fs().write(file.attr.id, 0, b"only copy").unwrap();

    w.fs().hold(file.attr.id);
    w.fs().release(file.attr.id).unwrap();

    w.set_offline(true);
    w.fs()
        .rename(docs, "draft.txt", files, "draft.txt")
        .await
        .unwrap();
    assert!(w.fs().lookup(docs, "draft.txt").await.unwrap().is_none());

    w.set_offline(false);
    w.fs().upload_pending(Uploads::All).await;
    w.send().await.unwrap();
    let id = &w.fake().trashed()[0];
    assert_eq!(w.fake().content(id).as_deref(), Some("only copy"));
    assert_eq!(w.staging.count(), 0);

    // And back.
    w.fs()
        .rename(files, "draft.txt", docs, "draft.txt")
        .await
        .unwrap();
    w.send().await.unwrap();
    assert_eq!(
        w.read(&["My Drive", "Docs", "draft.txt"]).await,
        "only copy"
    );
    assert!(w.fake().find("docs", "draft.txt").is_some());
}

mod activity;
mod dates_and_names;
mod queue;
mod races;
mod safety;
mod side_by_side;
