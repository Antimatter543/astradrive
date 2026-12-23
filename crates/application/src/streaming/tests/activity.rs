//! What is told about what happened.

use super::*;
use crate::ports::{Happened, ItemChange, Place, What};

fn told(happened: &[Happened]) -> Vec<String> {
    let mut told: Vec<_> = happened
        .iter()
        .map(|h| {
            let folder = h.folder.as_ref().map_or("", |f| f.as_str());
            assert_eq!(h.place, Place::Drive);
            format!("{:?} {} in {folder}", h.what, h.name)
        })
        .collect();
    told.sort();
    told
}

#[tokio::test]
async fn what_is_done_elsewhere_is_told_once() {
    let w = world(Duration::from_secs(60));
    // The first listing of everything is no news.
    assert_eq!(w.update().await.unwrap().elsewhere, []);

    w.fake().add_content("docs", "b", "b.txt", "new");
    w.fake().set_content("a", "edited");
    w.fake().rename("sheet", "Budget 2");
    w.fake().add_item("root", "pics", "Pics", ItemKind::Folder);
    w.fake().add_content("pics", "p", "p.jpg", "photo");
    let told_now = told(&w.update().await.unwrap().elsewhere);
    assert_eq!(
        told_now,
        [
            "Added Pics in root",
            "Added b.txt in docs",
            "Added p.jpg in pics",
            "Edited a.txt in docs",
            "Renamed Budget 2 in docs",
        ]
    );
    assert_eq!(w.update().await.unwrap().elsewhere, []);

    w.fake().move_to("p", "docs");
    w.fake().remove("pics");
    assert_eq!(
        told(&w.update().await.unwrap().elsewhere),
        ["Deleted Pics in root", "Moved p.jpg in docs"]
    );
    // Not every file in it.
    w.fake().remove("docs");
    let deleted = w.update().await.unwrap().elsewhere;
    assert_eq!(told(&deleted), ["Deleted Docs in root"]);
}

#[tokio::test]
async fn what_was_done_while_the_computer_was_off_is_told_too() {
    let w = world(Duration::from_secs(60));
    w.update().await.unwrap();
    w.index
        .set_built(&w.account.id, SystemTime::now() - REBUILD_INTERVAL * 3);
    w.fake().add_content("docs", "b", "b.txt", "new");

    let update = w.update().await.unwrap();

    assert!(update.rebuilt);
    assert_eq!(told(&update.elsewhere), ["Added b.txt in docs"]);
    assert_eq!(w.names(&["My Drive", "Docs"]).await.len(), 3);
}

#[tokio::test]
async fn what_is_done_here_is_told_once_and_not_as_done_elsewhere() {
    let w = super::queue::offline().await;
    w.set_offline(false);
    w.update().await.unwrap();
    w.mkdir("My Drive/New").await;
    w.mv("My Drive/Docs/a.txt", "My Drive/New/a.txt").await;
    w.mv("My Drive/New/a.txt", "My Drive/New/z.txt").await;
    let changes = SendChanges::new(&w.tokens, &w.drive, &w.state);
    let mut done = Vec::new();
    while let Some(sent) = changes.next(&w.account).await {
        done.extend(sent.unwrap().done);
    }
    let done: Vec<_> = done
        .iter()
        .map(|h| (h.what.clone(), h.name.as_str(), h.place))
        .collect();
    assert_eq!(
        done,
        [
            (What::Added, "New", Place::Here),
            (What::Moved, "a.txt", Place::Here),
            (What::Renamed, "z.txt", Place::Here),
        ]
    );
    assert_eq!(w.update().await.unwrap().elsewhere, []);

    // While Drive has it, but its answer is still on its way.
    w.write("My Drive/New/n.txt", "new").await;
    w.fake().next_upload_lag.store(0, Ordering::Relaxed);
    w.fake().lose_answers.store(1, Ordering::Relaxed);
    let fs = w.fs();
    assert!(fs.upload_pending(Uploads::All).await[0].1.is_err());
    assert!(w.fake().find("root", "New").is_some());
    assert_eq!(w.update().await.unwrap().elsewhere, []);
    let uploaded = w.fs().upload_pending(Uploads::All).await;
    let done = uploaded[0].1.as_ref().unwrap().done.clone().unwrap();
    assert_eq!((done.name.as_str(), done.place), ("n.txt", Place::Here));

    w.rm("My Drive/New/n.txt").await;
    let sent = changes.next(&w.account).await.unwrap().unwrap();
    let done = sent.done.unwrap();
    assert_eq!((done.what, done.name.as_str()), (What::Deleted, "n.txt"));
    assert_eq!(w.update().await.unwrap().elsewhere, []);
}

#[tokio::test]
async fn a_conflict_tells_which_two_files_it_is_about() {
    let w = world(Duration::from_secs(60));
    w.update().await.unwrap();
    let a = w.node("a.txt").await;
    w.fs().open_write(a, true).await.unwrap();
    w.fs().write(a, 0, b"mine").unwrap();
    w.fake().set_content("a", "theirs");

    let outcome = w.fs().flush(a).await.unwrap().unwrap();

    let done = outcome.done.unwrap();
    let copy = w.fake().find("docs", "a (conflict).txt").unwrap();
    assert_eq!((done.id, done.name.as_str()), (copy.id, "a.txt"));
    let with = DriveItemId::new("a");
    assert_eq!(done.what, What::Conflict { with, kept: None });
    // Known at once as it is in Drive, for the user to decide.
    let drives = w.index.item(&w.account.id, &DriveItemId::new("a")).unwrap();
    assert_eq!(version_of(&drives.unwrap()), md5_of(b"theirs"));
    assert!(!w.drive.pending().is_ours(&ItemChange::Changed(
        w.fake().find("docs", "a.txt").unwrap()
    )));
    // The conflict says it already.
    assert_eq!(w.update().await.unwrap().elsewhere, []);

    // The next edit of the copy is only that.
    let b = w.node("a (conflict).txt").await;
    w.fs().open_write(b, true).await.unwrap();
    w.fs().write(b, 0, b"more").unwrap();
    let outcome = w.fs().flush(b).await.unwrap().unwrap();
    assert_eq!(outcome.done.unwrap().what, What::Edited);
}

#[tokio::test]
async fn files_on_their_way_are_listed_with_how_far_they_are() {
    let w = super::queue::offline().await;
    w.write("My Drive/Docs/b.txt", "0123456789").await;
    w.write("My Drive/Docs/a2.txt", "01").await;
    let files = w.state.unsent_files(10);
    let names: Vec<_> = files.iter().map(|f| (f.name.as_str(), f.size)).collect();
    assert_eq!(names, [("a2.txt", 2), ("b.txt", 10)]);
    assert!(files.iter().all(|f| f.state == UploadState::Waiting));
    assert_eq!(w.state.unsent_files(1).len(), 1);

    w.set_offline(false);
    w.update().await.unwrap();
    w.fake().next_upload_lag.store(50, Ordering::Relaxed);
    let ready = w.fs().ready_uploads(Uploads::All);
    let fs = w.fs();
    let mut seen = Vec::new();
    let (result, ()) = tokio::join!(fs.upload_ready(&ready[1]), async {
        for _ in 0..50 {
            tokio::task::yield_now().await;
            seen.push(w.state.unsent_files(1).remove(0));
        }
    });
    result.unwrap().unwrap();
    assert!(
        seen.iter()
            .any(|f| f.name == "b.txt" && f.state == UploadState::Sending && f.sent == 10)
    );
    assert_eq!(w.state.unsent_files(10).len(), 1);
}
