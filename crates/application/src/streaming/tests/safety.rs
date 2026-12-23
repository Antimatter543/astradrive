//! What could lose or misplace something written here: crashes, lost answers,
//! folders deleted elsewhere, revoked access.

use super::*;
use crate::ports::StagedFile;
use crate::streaming::upload::LARGE_FILE;

fn uploads_ok(results: &[(String, Result<UploadOutcome, AppError>)]) {
    assert!(results.iter().all(|(_, r)| r.is_ok()), "{results:?}");
}

impl World {
    async fn edit(&self, name: &str, text: &str) -> NodeId {
        let node = self.node(name).await;
        self.open(node, true).await;
        self.fs().write(node, 0, text.as_bytes()).unwrap();
        self.fs().release(node).unwrap();
        node
    }

    pub async fn new_file(&self, dir: NodeId, name: &str, text: &str) -> NodeId {
        let node = self.fs().create(dir, name).await.unwrap().attr.id;
        self.fs().hold(node);
        self.fs().write(node, 0, text.as_bytes()).unwrap();
        self.fs().release(node).unwrap();
        node
    }

    fn named(&self, part: &str) -> Vec<(String, String, String)> {
        let mut files = self.drive.live_files();
        files.sort();
        files.retain(|(_, name, _)| name.contains(part));
        files
    }
}

#[tokio::test]
async fn lost_answer_to_a_new_file_does_not_duplicate_it() {
    let w = world(Duration::from_secs(60));
    let docs = w.docs().await;
    w.new_file(docs, "thesis.txt", "once").await;
    w.drive.lose_answers.store(2, Ordering::Relaxed);

    for _ in 0..3 {
        w.fs().upload_pending(Uploads::All).await;
    }

    assert_eq!(w.named("thesis").len(), 1, "{:?}", w.named("thesis"));
}

#[tokio::test]
async fn lost_answer_to_an_edit_is_not_taken_for_someone_elses_change() {
    let w = world(Duration::from_secs(60));
    w.edit("a.txt", "mine").await;
    w.drive.lose_answers.store(1, Ordering::Relaxed);

    w.fs().upload_pending(Uploads::All).await;
    let results = w.fs().upload_pending(Uploads::All).await;

    assert_eq!(w.named("a").len(), 1, "{:?} {results:?}", w.named("a"));
}

#[tokio::test]
async fn crash_after_drive_has_a_new_file_does_not_duplicate_it() {
    let mut w = world(Duration::from_secs(60));
    let docs = w.docs().await;
    w.new_file(docs, "thesis.txt", "once").await;
    // Drive has it; the process dies before recording that.
    w.drive.lose_answers.store(1, Ordering::Relaxed);
    w.fs().upload_pending(Uploads::All).await;

    assert_eq!(w.restart(), 1);
    uploads_ok(&w.fs().upload_pending(Uploads::All).await);

    assert_eq!(w.named("thesis").len(), 1, "{:?}", w.named("thesis"));
}

#[tokio::test]
async fn one_file_that_always_breaks_off_does_not_hold_back_the_others() {
    let w = world(Duration::from_secs(60));
    let docs = w.docs().await;
    w.new_file(docs, "video.mp4", &"x".repeat(100)).await;
    for n in 0..8 {
        w.new_file(docs, &format!("note{n}.txt"), "small").await;
    }
    w.drive.breaks_above.store(50, Ordering::Relaxed);

    // The connection is fine for everything but the big one.
    for _ in 0..200 {
        w.fs().upload_pending(Uploads::All).await;
    }

    assert_eq!(w.named("note").len(), 8, "uploaded: {:?}", w.named("note"));
}

#[tokio::test]
async fn a_program_can_keep_saving_after_its_edit_became_a_conflict_copy() {
    let w = world(Duration::from_secs(60));
    let a = w.node("a.txt").await;
    w.open(a, true).await;
    w.fs().write(a, 0, b"mine 1").unwrap();
    w.drive.set_content("a", "theirs");
    uploads_ok(&w.fs().upload_pending(Uploads::All).await);
    // The folder is listed again, as browsing or the change feed does.
    w.state.table().invalidate_all();
    w.node("a.txt").await;

    let saved = w.fs().write(a, 0, b"mine 2");

    assert!(saved.is_ok(), "{saved:?}");
    w.fs().release(a).unwrap();
    uploads_ok(&w.fs().upload_pending(Uploads::All).await);
    assert!(
        w.drive.live_files().iter().any(|(_, _, c)| c == "mine 2"),
        "{:?}",
        w.drive.live_files()
    );
}

#[tokio::test]
async fn saving_over_a_file_through_an_uploaded_temporary_keeps_its_identity() {
    let w = world(Duration::from_secs(60));
    let docs = w.docs().await;
    w.new_file(docs, "draft", "new").await;
    uploads_ok(&w.fs().upload_pending(Uploads::All).await);

    w.fs().rename(docs, "draft", docs, "a.txt").await.unwrap();

    assert!(
        w.drive.has("a"),
        "the original (its sharing, history and offline mark) is in the trash"
    );
}

#[tokio::test]
async fn revoked_access_keeps_edits_until_signed_in_again() {
    let mut w = world(Duration::from_secs(60));
    w.edit("a.txt", "mine").await;
    w.tokens = TokenProvider::new(
        FakeAuth::default(),
        InMemoryCredentials::with_token("1", "revoked"),
    );
    let results = w.fs().upload_pending(Uploads::All).await;
    assert!(
        matches!(results.as_slice(), [(_, Err(e))] if !e.is_unreachable()),
        "{results:?}"
    );
    assert_eq!(w.staging.count(), 1);
    assert_eq!(w.restart(), 1);
    w.tokens = TokenProvider::new(
        FakeAuth::default(),
        InMemoryCredentials::with_token("1", FakeAuth::REFRESH_TOKEN),
    );
    uploads_ok(&w.fs().upload_pending(Uploads::All).await);
    assert_eq!(w.drive.content("a").as_deref(), Some("mine"));
}

#[tokio::test]
async fn moved_and_renamed_elsewhere_while_an_edit_waits() {
    let w = world(Duration::from_secs(60));
    w.edit("a.txt", "mine").await;
    w.drive.move_to("a", "root");
    w.drive.rename("a", "moved.txt");
    uploads_ok(&w.fs().upload_pending(Uploads::All).await);
    assert_eq!(w.drive.content("a").as_deref(), Some("mine"));
    assert_eq!(w.named("").len(), 1);
}

#[tokio::test]
async fn connection_back_halfway_then_gone_again() {
    let w = world(Duration::from_secs(60));
    let docs = w.docs().await;
    for n in 0..4 {
        w.new_file(docs, &format!("n{n}"), "x").await;
    }
    w.set_offline(true);
    w.fs().upload_pending(Uploads::All).await;
    w.set_offline(false);
    let fs = w.fs();
    tokio::join!(fs.upload_pending(Uploads::All), async {
        tokio::task::yield_now().await;
        w.set_offline(true);
    });
    w.set_offline(false);
    uploads_ok(&w.fs().upload_pending(Uploads::All).await);
    assert_eq!(w.named("n").len(), 4);
    assert_eq!(w.staging.count(), 0);
}

#[tokio::test]
async fn unlinked_while_open_never_comes_back() {
    let w = world(Duration::from_secs(60));
    let docs = w.docs().await;
    let node = w.fs().create(docs, "tmp").await.unwrap().attr.id;
    w.fs().hold(node);
    w.fs().write(node, 0, b"x").unwrap();
    w.fs().unlink(docs, "tmp").await.unwrap();
    // Unlike a local disk: the open file is gone too.
    assert!(w.fs().write(node, 1, b"y").is_err());
    w.fs().release(node).unwrap();
    w.fs().upload_pending(Uploads::All).await;
    assert!(w.named("tmp").is_empty());
}

#[tokio::test]
async fn renamed_while_open_keeps_following_the_file() {
    let w = world(Duration::from_secs(60));
    let docs = w.docs().await;
    let node = w.fs().create(docs, "one").await.unwrap().attr.id;
    w.fs().hold(node);
    w.fs().write(node, 0, b"x").unwrap();
    w.fs().rename(docs, "one", docs, "two").await.unwrap();
    w.fs().write(node, 1, b"y").unwrap();
    w.fs().upload_pending(Uploads::All).await;
    w.fs().rename(docs, "two", docs, "three").await.unwrap();
    w.fs().write(node, 2, b"z").unwrap();
    w.fs().release(node).unwrap();
    uploads_ok(&w.fs().upload_pending(Uploads::All).await);
    assert_eq!(
        w.named(""),
        [
            ("docs".into(), "a.txt".into(), "0123456789abcdefghij".into()),
            ("docs".into(), "three".into(), "xyz".into())
        ]
    );
}

#[tokio::test]
async fn truncate_without_opening() {
    let w = world(Duration::from_secs(60));
    let a = w.node("a.txt").await;
    w.fs().set_len(a, 5).await.unwrap();
    uploads_ok(&w.fs().upload_pending(Uploads::All).await);
    assert_eq!(w.drive.content("a").as_deref(), Some("01234"));
    assert_eq!(w.staging.count(), 0);
}

type Upload =
    std::pin::Pin<Box<dyn Future<Output = Vec<(String, Result<UploadOutcome, AppError>)>> + Send>>;

/// A staging area in which the running upload finishes right after the next
/// `write_at` put its bytes on disk, before `write` takes the lock again.
#[derive(Default)]
struct Racing {
    inner: InMemoryStaging,
    upload: std::sync::Mutex<Option<Upload>>,
}

fn poll(upload: &mut Upload) -> bool {
    let mut cx = std::task::Context::from_waker(std::task::Waker::noop());
    upload.as_mut().poll(&mut cx).is_ready()
}

impl StagingArea for Racing {
    fn create(&self, f: &StagedFile) -> Result<(), PortError> {
        self.inner.create(f)
    }
    fn prepare(&self, k: &str) -> Result<(), PortError> {
        self.inner.prepare(k)
    }
    fn update(&self, f: &StagedFile) -> Result<(), PortError> {
        self.inner.update(f)
    }
    fn sync(&self, k: &str) -> Result<(), PortError> {
        self.inner.sync(k)
    }
    fn settle(&self, k: &str) -> Result<(), PortError> {
        self.inner.settle(k)
    }
    fn remove_leftovers(&self) -> Result<(), PortError> {
        self.inner.remove_leftovers()
    }
    fn list(&self) -> Result<Vec<StagedFile>, PortError> {
        self.inner.list()
    }
    fn len(&self, k: &str) -> Result<u64, PortError> {
        self.inner.len(k)
    }
    fn read_at(&self, k: &str, o: u64, s: usize) -> Result<Vec<u8>, PortError> {
        self.inner.read_at(k, o, s)
    }
    fn write_at(&self, k: &str, o: u64, d: &[u8]) -> Result<(), PortError> {
        self.inner.write_at(k, o, d)?;
        if let Some(mut upload) = self.upload.lock().unwrap().take() {
            while !poll(&mut upload) {}
        }
        Ok(())
    }
    fn set_len(&self, k: &str, l: u64) -> Result<(), PortError> {
        self.inner.set_len(k, l)
    }
    fn remove(&self, k: &str) -> Result<(), PortError> {
        self.inner.remove(k)
    }
}

#[tokio::test]
async fn a_write_while_an_upload_is_being_recorded_survives_a_restart() {
    let w: &'static World = Box::leak(Box::new(world(Duration::from_secs(60))));
    let staging: &'static Racing = Box::leak(Box::default());
    let fs = |state: &'static StreamState| {
        StreamingDrive::new(
            &w.tokens,
            &w.drive,
            &w.cache,
            &w.settings,
            staging,
            state,
            &w.account,
            &|| "conflict".into(),
        )
    };
    let a = w.node("a.txt").await;
    fs(&w.state).hold(a);
    fs(&w.state).open_write(a, true).await.unwrap();
    fs(&w.state).write(a, 0, b"one").unwrap();

    // The upload has read "one" and waits for Drive's answer.
    w.drive.next_upload_lag.store(20, Ordering::Relaxed);
    let mut upload: Upload =
        Box::pin(async move { fs(&w.state).upload_pending(Uploads::All).await });
    for _ in 0..5 {
        assert!(!poll(&mut upload));
    }
    *staging.upload.lock().unwrap() = Some(upload);
    fs(&w.state).write(a, 3, b" two").unwrap();
    assert_eq!(w.drive.content("a").as_deref(), Some("one"));
    assert!(
        w.state.waiting().files == 1,
        "known to be unsaved in memory"
    );
    fs(&w.state).release(a).unwrap();

    // Offline from here, then the computer restarts.
    let state: &'static StreamState = Box::leak(Box::new(StreamState::new(w.state.config)));
    let found = fs(state).recover().unwrap();
    fs(state).upload_pending(Uploads::All).await;

    assert_eq!(
        w.drive.content("a").as_deref(),
        Some("one two"),
        "found after the restart: {found}"
    );
}

/// Folders are asked about again only after a while: as if it had passed.
impl World {
    fn forget_folders(&self) {
        self.state.table().usable_folders.clear();
    }

    fn uploads(&self) -> usize {
        self.drive.uploads.load(Ordering::Relaxed)
    }
}

#[tokio::test]
async fn what_arrived_without_an_answer_is_not_sent_twice() {
    let w = world(Duration::from_secs(60));
    let docs = w.docs().await;
    w.new_file(docs, "new.txt", "new").await;
    w.edit("a.txt", "edited").await;
    w.drive.lose_answers.store(2, Ordering::Relaxed);

    for _ in 0..4 {
        w.fs().upload_pending(Uploads::All).await;
    }

    assert_eq!(w.uploads(), 2, "found in Drive by their MD5");
    assert_eq!(w.staging.count(), 0);
}

#[tokio::test]
async fn a_new_file_renamed_after_a_lost_answer_gets_its_new_name() {
    let w = world(Duration::from_secs(60));
    let docs = w.docs().await;
    w.new_file(docs, "Untitled", "notes").await;
    w.drive.lose_answers.store(1, Ordering::Relaxed);
    w.fs().upload_pending(Uploads::All).await;

    w.fs()
        .rename(docs, "Untitled", docs, "notes.txt")
        .await
        .unwrap();
    uploads_ok(&w.fs().upload_pending(Uploads::All).await);

    let mine: Vec<_> = w.named("").into_iter().filter(|f| f.1 != "a.txt").collect();
    assert_eq!(mine, [("docs".into(), "notes.txt".into(), "notes".into())]);
}

#[tokio::test]
async fn content_that_arrives_damaged_is_kept_and_sent_again() {
    let w = world(Duration::from_secs(60));
    let docs = w.docs().await;
    w.edit("a.txt", "mine").await;
    w.new_file(docs, "new.txt", "new").await;
    w.drive.garble.store(2, Ordering::Relaxed);

    let first = w.fs().upload_pending(Uploads::All).await;
    assert!(first.iter().all(|(_, r)| r.is_err()), "{first:?}");
    assert_eq!(w.staging.count(), 2);
    uploads_ok(&w.fs().upload_pending(Uploads::All).await);

    assert_eq!(
        w.named(""),
        [
            ("docs".into(), "a.txt".into(), "mine".into()),
            ("docs".into(), "new.txt".into(), "new".into())
        ]
    );
}

#[tokio::test]
async fn nothing_goes_into_a_folder_trashed_elsewhere() {
    // Drive takes seconds to tell that what is in it is trashed.
    for just_trashed in [false, true] {
        let w = world(Duration::from_secs(60));
        let docs = w.docs().await;
        w.new_file(docs, "new.txt", "new").await;
        w.edit("a.txt", "edited").await;
        w.drive.remove("docs");
        w.fake().just_trashed.store(just_trashed, Ordering::Relaxed);
        w.forget_folders();

        let results = w.fs().upload_pending(Uploads::All).await;

        uploads_ok(&results);
        assert!(
            results
                .iter()
                .all(|(_, r)| r.as_ref().unwrap().moved_to.as_deref() == Some("My Drive")),
            "{results:?}"
        );
        assert_eq!(
            w.named(""),
            [
                ("root".into(), "a.txt".into(), "edited".into()),
                ("root".into(), "new.txt".into(), "new".into())
            ]
        );
    }
}

#[tokio::test]
async fn an_edit_of_a_file_deleted_for_good_becomes_a_new_file() {
    let w = world(Duration::from_secs(60));
    w.edit("a.txt", "irreplaceable").await;
    w.drive.purge("a");

    uploads_ok(&w.fs().upload_pending(Uploads::All).await);

    assert_eq!(
        w.named(""),
        [("root".into(), "a.txt".into(), "irreplaceable".into())]
    );
}

fn read_only() -> astradrive_domain::Capabilities {
    astradrive_domain::Capabilities {
        edit: false,
        ..Default::default()
    }
}

#[tokio::test]
async fn files_the_user_may_only_read_are_refused_when_opened_for_writing() {
    let w = world(Duration::from_secs(60));
    let docs = w.docs().await;
    w.drive.set_capabilities("a", read_only());
    w.state.table().invalidate_all();
    let a = w.node("a.txt").await;
    w.new_file(docs, "draft", "new").await;

    assert!(w.fs().attr(a).unwrap().read_only);
    let opened = w.fs().open_write(a, true).await;
    assert!(matches!(opened, Err(StreamError::NotPermitted)));
    let saved = w.fs().rename(docs, "draft", docs, "a.txt").await;
    assert!(matches!(saved, Err(StreamError::NotPermitted)));
    assert_eq!(w.staging.count(), 1, "the draft is kept");
}

#[tokio::test]
async fn an_edit_no_longer_allowed_is_kept_where_the_user_may_write() {
    let w = world(Duration::from_secs(60));
    w.edit("a.txt", "mine").await;
    w.drive.set_capabilities("a", read_only());
    w.drive.set_capabilities("docs", read_only());

    uploads_ok(&w.fs().upload_pending(Uploads::All).await);

    assert_eq!(
        w.drive.content("a").as_deref(),
        Some("0123456789abcdefghij")
    );
    let copy = w.drive.find("root", "a (conflict).txt").unwrap();
    assert_eq!(w.drive.content(copy.id.as_str()).as_deref(), Some("mine"));
}

#[tokio::test]
async fn a_file_half_rewritten_when_the_computer_crashed_replaces_nothing() {
    let mut w = world(Duration::from_secs(60));
    let a = w.node("a.txt").await;
    w.open(a, true).await;
    w.fs().write(a, 0, b"01").unwrap(); // 2 of 20 bytes, then the crash.

    assert_eq!(w.restart(), 1);
    // Meanwhile the good version is shown, not the half one.
    assert_eq!(
        w.read_all(w.node("a.txt").await).await,
        "0123456789abcdefghij"
    );
    uploads_ok(&w.fs().upload_pending(Uploads::All).await);

    assert_eq!(
        w.drive.content("a").as_deref(),
        Some("0123456789abcdefghij")
    );
    let half = w.drive.find("docs", "a (conflict).txt").unwrap();
    assert_eq!(w.drive.content(half.id.as_str()).as_deref(), Some("01"));
}

#[tokio::test]
async fn an_edit_closed_before_the_crash_does_replace_the_file() {
    let mut w = world(Duration::from_secs(60));
    w.edit("a.txt", "mine").await;

    assert_eq!(w.restart(), 1);
    assert_eq!(w.read_all(w.node("a.txt").await).await, "mine");
    uploads_ok(&w.fs().upload_pending(Uploads::All).await);

    assert_eq!(
        w.named(""),
        [("docs".into(), "a.txt".into(), "mine".into())]
    );
}

#[tokio::test]
async fn a_full_disk_while_saving_over_a_pending_edit_loses_neither() {
    let mut w = world(Duration::from_secs(60));
    let docs = w.docs().await;
    w.edit("a.txt", "first save").await;
    w.new_file(docs, ".goutputstream-X1", "second save").await;

    w.staging.full.store(true, Ordering::Relaxed);
    let fs = w.fs();
    let renamed = fs.rename(docs, ".goutputstream-X1", docs, "a.txt");
    assert!(renamed.await.is_err());
    w.staging.full.store(false, Ordering::Relaxed);
    assert_eq!(w.read_all(w.node("a.txt").await).await, "first save");
    let temp = w.node(".goutputstream-X1").await;
    assert_eq!(w.read_all(temp).await, "second save");

    w.restart();
    w.fs().upload_pending(Uploads::All).await;
    assert_eq!(w.drive.content("a").as_deref(), Some("first save"));
}

#[tokio::test]
async fn a_crash_while_saving_over_a_pending_edit_loses_neither() {
    let mut w = world(Duration::from_secs(60));
    let docs = w.docs().await;
    w.edit("a.txt", "first save").await;
    let first = w.staging.list().unwrap().remove(0);
    w.new_file(docs, ".goutputstream-X1", "second save").await;
    w.fs()
        .rename(docs, ".goutputstream-X1", docs, "a.txt")
        .await
        .unwrap();
    // As if it came between saving the second and forgetting the first.
    w.staging.create(&first).unwrap();
    w.staging.write_at(&first.key, 0, b"first save").unwrap();

    assert_eq!(w.restart(), 2);
    assert_eq!(w.read_all(w.node("a.txt").await).await, "second save");
    for _ in 0..2 {
        w.fs().upload_pending(Uploads::All).await;
    }

    assert_eq!(w.drive.content("a").as_deref(), Some("second save"));
    assert_eq!(w.named("conflict").len(), 1, "{:?}", w.named(""));
}

#[tokio::test]
async fn saving_through_a_rename_uploads_afterwards() {
    let w = world(Duration::from_secs(60));
    let docs = w.docs().await;
    w.new_file(docs, "draft", "new").await;

    w.fs().rename(docs, "draft", docs, "a.txt").await.unwrap();
    assert_eq!(w.uploads(), 0, "rename(2) does not wait for it");
    uploads_ok(&w.fs().upload_pending(Uploads::All).await);

    assert_eq!(w.drive.content("a").as_deref(), Some("new"));
}

#[tokio::test]
async fn a_connection_lost_while_saving_over_a_file_leaves_both() {
    let w = world(Duration::from_secs(60));
    let docs = w.docs().await;
    // The temporary file was uploaded before its rename (slow program).
    w.new_file(docs, "draft", "new").await;
    uploads_ok(&w.fs().upload_pending(Uploads::All).await);
    let draft = w.node("draft").await;
    w.set_offline(true);

    let renamed = w.fs().rename(docs, "draft", docs, "a.txt").await;

    assert!(renamed.is_err());
    assert!(w.drive.has("a"));
    assert_eq!(w.read_all(draft).await, "new");
}

#[tokio::test]
async fn replacing_a_file_by_one_not_on_this_computer_downloads_nothing() {
    let w = world(Duration::from_secs(60));
    let theirs = "far too much to download";
    w.fake().add_content("docs", "big", "big.iso", theirs);
    let docs = w.docs().await;

    w.fs().rename(docs, "big.iso", docs, "a.txt").await.unwrap();

    assert_eq!(w.drive.range_calls.load(Ordering::Relaxed), 0);
    assert_eq!(w.drive.trashed(), ["a"]);
    assert_eq!(w.drive.find("docs", "a.txt").unwrap().id.as_str(), "big");
}

#[tokio::test]
async fn failing_files_are_retried_less_and_less_and_then_told() {
    let mut w = world(Duration::from_secs(60));
    w.state = StreamState::new(StreamConfig {
        retry_backoff: Duration::from_secs(60),
        ..w.state.config
    });
    let docs = w.docs().await;
    w.new_file(docs, "video.mp4", &"x".repeat(100)).await;
    w.drive.breaks_above.store(50, Ordering::Relaxed);

    let mut waits = Vec::new();
    for _ in 0..4 {
        w.fs().upload_pending(Uploads::All).await;
        assert!(w.fs().upload_pending(Uploads::All).await.is_empty());
        let mut table = w.state.table();
        let staging = table.staged.values_mut().next().unwrap();
        let wait = staging.retry_after.unwrap() - Instant::now();
        waits.push((wait.as_secs_f64() / 60.0).round());
        staging.retry_after = None;
    }

    assert_eq!(waits, [1.0, 2.0, 4.0, 8.0]);
    assert_eq!(w.state.waiting().failed, ["video.mp4"]);
}

#[tokio::test]
async fn large_files_upload_apart_from_the_others() {
    let w = world(Duration::from_secs(60));
    let docs = w.docs().await;
    w.new_file(docs, "note.txt", "small").await;
    let video = w.new_file(docs, "video.mp4", "x").await;
    w.fs().set_len(video, LARGE_FILE).await.unwrap();

    let small = w.fs().upload_pending(Uploads::Small).await;
    assert_eq!(
        small.iter().map(|(n, _)| n).collect::<Vec<_>>(),
        ["note.txt"]
    );
}

#[tokio::test]
async fn blocks_cached_while_the_file_was_written_to_are_forgotten() {
    let w = world(Duration::from_secs(60));
    let a = w.node("a.txt").await;
    w.open(a, true).await;
    w.fs().write(a, 0, b"one").unwrap();
    let fs = w.fs();
    let (results, written) = tokio::join!(fs.upload_pending(Uploads::All), async {
        fs.write(a, 0, b"two")
    });
    written.unwrap();
    uploads_ok(&results);

    let block = BlockKey {
        file: DriveItemId::new("a"),
        version: crate::use_cases::fakes::md5_hex(b"one"),
        index: 0,
    };
    let cached = w.cache.read(&block, 3, 0..3).unwrap();
    assert!(cached.is_none_or(|data| data == b"one"));
}
