//! What an upload or a move leaves as it was: dates and names.

use super::*;

const NOON: Duration = Duration::from_millis(1_588_766_400_123);

impl World {
    fn date_of(&self, node: NodeId) -> SystemTime {
        self.fs().attr(node).unwrap().modified
    }
}

#[tokio::test]
async fn uploading_does_not_change_the_date_date_of() {
    let w = world(Duration::from_secs(60));
    let docs = w.docs().await;
    let node = w.new_file(docs, "new.txt", "text").await;
    let date = w.date_of(node);
    w.fs().upload_pending(Uploads::All).await;
    assert_eq!(w.date_of(node), date);
    assert_eq!(w.date_of(w.node("new.txt").await), date);

    // The same for an edit, and while the program still has it open.
    w.open(node, false).await;
    assert_eq!(w.date_of(node), date);
    w.fs().write(node, 0, b"TEXT").unwrap();
    let date = w.date_of(node);
    w.fs().upload_pending(Uploads::All).await;
    assert_eq!(w.date_of(node), date);
    w.fs().release(node).unwrap();
    assert_eq!(w.date_of(node), date);
}

#[tokio::test]
async fn a_file_copied_with_its_date_keeps_it() {
    let mut w = world(Duration::from_secs(60));
    let docs = w.docs().await;
    let date = SystemTime::UNIX_EPOCH + NOON;
    let node = w.new_file(docs, "photo.jpg", "one").await;
    // Drive has no nanoseconds.
    let exact = date + Duration::from_nanos(4567);
    w.fs().set_modified(node, exact).unwrap();
    assert_eq!(w.date_of(node), date);
    let again = w.new_file(docs, "log.txt", "one").await;
    w.fs().set_modified(again, date).unwrap();
    w.fs().write(again, 3, b" two").unwrap();

    w.restart();
    w.fs().upload_pending(Uploads::All).await;
    assert_eq!(w.date_of(w.node("photo.jpg").await), date);
    // Written to after that.
    assert!(w.date_of(w.node("log.txt").await) > date);

    // Over an existing one, through a temporary file, as rsync does it.
    let temp = w.new_file(docs, "a.tmp1", "newer").await;
    w.fs().set_modified(temp, date).unwrap();
    w.fs().rename(docs, "a.tmp1", docs, "a.txt").await.unwrap();
    w.fs().upload_pending(Uploads::All).await;
    assert_eq!(w.drive.content("a").as_deref(), Some("newer"));
    assert_eq!(w.date_of(w.node("a.txt").await), date);

    // The same if the temporary one was uploaded before.
    let temp = w.new_file(docs, "b.tmp1", "newest").await;
    let date = date + Duration::from_secs(1);
    w.fs().set_modified(temp, date).unwrap();
    w.fs().upload_pending(Uploads::All).await;
    w.fs().rename(docs, "b.tmp1", docs, "a.txt").await.unwrap();
    w.fs().upload_pending(Uploads::All).await;
    assert_eq!(w.drive.content("a").as_deref(), Some("newest"));
    assert_eq!(w.date_of(w.node("a.txt").await), date);
}

#[tokio::test]
async fn a_date_given_while_it_uploads_arrives() {
    let w = world(Duration::from_secs(60));
    let docs = w.docs().await;
    let node = w.new_file(docs, "photo.jpg", "one").await;
    let date = SystemTime::UNIX_EPOCH + NOON;
    let fs = w.fs();
    w.drive.next_upload_lag.store(5, Ordering::Relaxed);
    tokio::join!(fs.upload_pending(Uploads::All), async {
        for _ in 0..3 {
            tokio::task::yield_now().await;
        }
        w.fs().set_modified(node, date).unwrap();
    });
    w.fs().upload_pending(Uploads::All).await;
    w.state.table().invalidate_all();
    assert_eq!(w.date_of(w.node("photo.jpg").await), date);
    assert!(w.staging.list().unwrap().is_empty());
}

#[tokio::test]
async fn moving_a_file_keeps_its_name_in_drive() {
    let long = "長い名前".repeat(30) + ".pdf";
    let w = world_with(Duration::from_secs(60), |drive| {
        drive
            .with_folder("root", "other", "Other")
            .with_content("docs", "slash", "Invoice 10/12.pdf", "x")
            .with_content("docs", "long", &long, "y")
            .with_content("docs", "r", "r.txt", "z")
    });
    w.update().await.unwrap();
    let docs = w.docs().await;
    let other = w.path(&["My Drive", "Other"]).await.attr.id;
    for entry in w.fs().list(docs).await.unwrap() {
        if entry.name.ends_with(".pdf") || entry.name == "r.txt" {
            let (fs, name) = (w.fs(), &entry.name);
            fs.rename(docs, name, other, name).await.unwrap();
        }
    }
    w.drive.rename("r", "renamed elsewhere.txt");

    assert!(w.send().await.unwrap().is_empty());

    let mut names: Vec<_> = w
        .drive
        .inside("other")
        .into_iter()
        .map(|i| i.name)
        .collect();
    names.sort();
    assert_eq!(names, ["Invoice 10/12.pdf", "renamed elsewhere.txt", &long]);
}

#[tokio::test]
async fn a_file_not_opened_for_lack_of_space_stays_as_it_is() {
    let w = world(Duration::from_secs(60));
    let a = w.node("a.txt").await;
    w.staging.full.store(true, Ordering::Relaxed);
    w.fs().hold(a);
    assert!(w.fs().open_write(a, true).await.is_err());
    let _ = w.fs().release(a);
    w.staging.full.store(false, Ordering::Relaxed);

    w.fs().upload_pending(Uploads::All).await;

    assert_eq!(
        w.drive.content("a").as_deref(),
        Some("0123456789abcdefghij")
    );
    assert_eq!(
        w.read_all(w.node("a.txt").await).await,
        "0123456789abcdefghij"
    );
}
