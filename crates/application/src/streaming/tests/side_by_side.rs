//! Changes, uploads and index updates at the same time, and what a review of
//! that found.

use std::cell::{Cell, RefCell};

use astradrive_domain::Capabilities;

use super::*;

impl World {
    async fn save_new(&self, dir: NodeId, name: &str, text: &str) -> NodeId {
        let node = self.fs().create(dir, name).await.unwrap().attr.id;
        self.fs().hold(node);
        self.fs().write(node, 0, text.as_bytes()).unwrap();
        self.fs().release(node).unwrap();
        node
    }
}

/// Two staged files must never upload to one Drive file at once.
#[tokio::test]
async fn newest_save_wins_after_a_lost_answer() {
    let w = World::new();
    w.update().await.unwrap();
    let docs = w.docs().await;
    let one = w.save_new(docs, "one.txt", "first").await;
    w.drive.lose_answers.store(1, Ordering::Relaxed);
    w.fs().upload_pending(Uploads::All).await;
    w.update().await.unwrap();
    // Saved again in place...
    w.open(one, true).await;
    w.fs().write(one, 0, b"second").unwrap();
    w.fs().release(one).unwrap();
    w.drive.next_upload_lag.store(20, Ordering::Relaxed);
    let (a, b) = (w.fs(), w.fs());
    tokio::join!(a.upload_pending(Uploads::All), async {
        for _ in 0..10 {
            tokio::task::yield_now().await;
        }
        // ... and once more, through a temporary file.
        w.save_new(docs, "tmp1", "third").await;
        w.fs().rename(docs, "tmp1", docs, "one.txt").await.unwrap();
        b.upload_pending(Uploads::All).await;
    });

    for _ in 0..3 {
        w.fs().upload_pending(Uploads::All).await;
        w.send().await.unwrap();
    }
    let live = w.fake().live_files();
    assert!(
        live.iter().any(|f| f.2 == "third"),
        "{live:?} waiting {:?}",
        w.state.waiting()
    );
}

/// Trashed with a folder of someone else's that is no longer visible.
#[tokio::test]
async fn an_edit_of_a_file_trashed_with_a_folder_out_of_sight_is_kept() {
    for gone in ["parent is 404", "no parents"] {
        let w = World::new();
        w.update().await.unwrap();
        let a = w.node("a.txt").await;
        w.open(a, true).await;
        w.fs().write(a, 0, b"my edit").unwrap();
        w.fs().release(a).unwrap();
        w.fake().remove("docs");
        w.fake().lose_sight_of("docs", gone == "no parents");
        assert!(matches!(
            w.fake()
                .look(
                    &w.tokens.access_token(&w.account).await.unwrap(),
                    &DriveItemId::new("a")
                )
                .await,
            Ok((_, crate::ports::Trashed::WithFolder))
        ));
        for _ in 0..3 {
            w.fs().upload_pending(Uploads::All).await;
        }
        let live = w.fake().live_files();
        assert!(
            live.iter().any(|f| f.2 == "my edit"),
            "{gone}: {live:?} waiting {:?}",
            w.state.waiting()
        );
    }
}

#[tokio::test]
async fn a_new_file_does_not_go_into_a_trashed_folder_whose_parent_is_out_of_sight() {
    let w = World::with(|d| d.with_folder("docs", "sub", "Sub"));
    w.update().await.unwrap();
    let docs = w.docs().await;
    let sub = w.fs().lookup(docs, "Sub").await.unwrap().unwrap().attr.id;
    w.save_new(sub, "new.txt", "new content").await;
    w.fake().remove("docs");
    w.fake().lose_sight_of("docs", false);
    for _ in 0..3 {
        w.fs().upload_pending(Uploads::All).await;
    }
    let live = w.fake().live_files();
    assert!(
        live.iter().any(|f| f.2 == "new content"),
        "{live:?} waiting {:?}",
        w.state.waiting()
    );
}

/// "whatever goes wrong before leaves both"
#[tokio::test]
async fn a_rename_that_fails_changes_nothing() {
    let w = World::with(|d| d.with_content("docs", "b", "b.txt", "bee"));
    w.fake().set_capabilities(
        "b",
        Capabilities {
            edit: true,
            trash: false,
            remove_from_my_drive: false,
        },
    );
    w.update().await.unwrap();
    let docs = w.docs().await;
    let r = w.fs().rename(docs, "a.txt", docs, "b.txt").await;
    assert!(matches!(r, Err(StreamError::NotPermitted)), "{r:?}");
    w.send().await.unwrap();
    let names: Vec<_> = w
        .fake()
        .inside("docs")
        .into_iter()
        .map(|i| (i.id.to_string(), i.name))
        .collect();
    assert!(names.contains(&("a".into(), "a.txt".into())), "{names:?}");
}

/// A file whose first answer was lost stays listed while it is sent again.
#[tokio::test]
async fn a_file_stays_listed_while_it_is_sent_again() {
    let w = World::new();
    w.update().await.unwrap();
    let docs = w.docs().await;
    let one = w.save_new(docs, "one.txt", "first").await;
    w.drive.lose_answers.store(1, Ordering::Relaxed);
    w.fs().upload_pending(Uploads::All).await;
    w.open(one, true).await;
    w.fs().write(one, 0, b"second").unwrap();
    w.fs().release(one).unwrap();
    w.drive.next_upload_lag.store(20, Ordering::Relaxed);
    let a = w.fs();
    tokio::join!(a.upload_pending(Uploads::All), async {
        for _ in 0..10 {
            tokio::task::yield_now().await;
        }
        assert!(
            w.fs().lookup(docs, "one.txt").await.unwrap().is_some(),
            "gone from the folder"
        );
    });
}

impl World {
    async fn contents(&self) -> Vec<(String, String)> {
        let mut out = Vec::new();
        for path in self.shown().await {
            if !path.ends_with(".txt") {
                continue;
            }
            let node = self.dir(&format!("My Drive{path}")).await;
            let mut tries = 0;
            let text = loop {
                match self.fs().read(node, 0, 1000).await {
                    Ok(t) => break String::from_utf8(t).unwrap(),
                    Err(e) => {
                        tries += 1;
                        assert!(tries < 50, "{path}: {e:?}");
                        tokio::task::yield_now().await;
                    }
                }
            };
            out.push((path, text));
        }
        out
    }
    /// Every path in Drive with its text, and whether it came back with a
    /// folder: Drive then also restores what was deleted in it before.
    fn everything_in_drive(&self) -> Vec<(String, String, bool)> {
        let mut found = Vec::new();
        let mut left = vec![(String::new(), "root".to_owned(), false)];
        while let Some((path, dir, back)) = left.pop() {
            for item in self.fake().inside(&dir) {
                let back = back || self.fake().came_back_with_folder(&item.id);
                let (extension, text) = match item.kind {
                    ItemKind::GoogleDoc { .. } => (".html", None),
                    ItemKind::Shortcut => continue,
                    _ => ("", self.fake().content(item.id.as_str())),
                };
                let path = format!("{path}/{}{extension}", item.name);
                found.push((path.clone(), text.unwrap_or_default(), back));
                left.push((path, item.id.to_string(), back));
            }
        }
        found
    }

    /// What Drive has too little or too much, where `shown` are the paths and
    /// `texts` what is in the files.
    fn differences(&self, shown: &[String], texts: &[(String, String)]) -> Vec<String> {
        let mut in_drive = self.everything_in_drive();
        let mut found = Vec::new();
        for path in shown {
            let text = texts.iter().find(|(p, _)| p == path).map(|(_, text)| text);
            let in_drive_as = unnumbered(path);
            let same = |(p, t, _): &(String, String, bool)| {
                *p == in_drive_as && text.is_none_or(|text| text == t)
            };
            match in_drive.iter().position(same) {
                Some(at) => drop(in_drive.swap_remove(at)),
                None => found.push(format!("lacks {path} {text:?}")),
            }
        }
        // Nor is a folder removed with something in it.
        let back: Vec<String> = in_drive
            .extract_if(.., |(.., back)| *back)
            .map(|(path, ..)| path)
            .collect();
        in_drive.retain(|(path, ..)| !back.iter().any(|b| b.starts_with(&format!("{path}/"))));
        found.extend(
            in_drive
                .into_iter()
                .map(|(p, t, _)| format!("has {p} {t:?}")),
        );
        found
    }
}

/// The name in Drive of one of several that have the same.
fn unnumbered(path: &str) -> String {
    (2..9).fold(path.to_owned(), |path, n| {
        path.replace(&format!(" ({n})"), "")
    })
}

#[tokio::test]
async fn side_by_side_runs() {
    let range = std::env::var("SEEDS").ok();
    let range = range
        .as_deref()
        .and_then(|s| s.split_once(".."))
        .map_or(1..400, |(a, b)| a.parse().unwrap()..b.parse().unwrap());
    let mut bad = 0;
    for seed in range {
        if let Err(e) = side_by_side(seed).await {
            println!("seed {seed}: {e}");
            bad += 1;
        }
    }
    assert_eq!(bad, 0);
}

async fn side_by_side(seed: u64) -> Result<(), String> {
    let w = super::queue::offline().await;
    w.set_offline(false);
    w.fake().jitter.store(
        (seed as usize).wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1,
        Ordering::Relaxed,
    );
    let stop = Cell::new(false);
    let lossy = seed.is_multiple_of(3);
    let mut random = seed.wrapping_mul(0x2545_F491_4F6C_DD1D) | 1;
    let mut log = Vec::new();
    let mut pick = |n: usize| {
        random ^= random << 13;
        random ^= random >> 7;
        random ^= random << 17;
        usize::try_from(random >> 8).unwrap() % n
    };
    let user = async {
        for step in 0..60 {
            for _ in 0..pick(12) {
                tokio::task::yield_now().await;
            }
            if lossy && pick(8) == 0 {
                w.fake().lose_answers.store(1, Ordering::Relaxed);
            }
            let shown = w.shown().await;
            let folders: Vec<&String> = shown.iter().filter(|p| !p.contains('.')).collect();
            let files: Vec<&String> = shown.iter().filter(|p| p.ends_with(".txt")).collect();
            let folder = match pick(folders.len() + 1) {
                0 => String::new(),
                n => folders[n - 1].clone(),
            };
            let any = (!shown.is_empty()).then(|| shown[pick(shown.len())].clone());
            let file = (!files.is_empty()).then(|| files[pick(files.len())].clone());
            let ext = |p: &str| {
                p.rsplit_once('.')
                    .map(|(_, e)| format!(".{e}"))
                    .unwrap_or_default()
            };
            match (pick(13), any, file) {
                (0 | 1, ..) => {
                    log.push(format!("mkdir {folder}/d{step}"));
                    w.mkdir(&format!("My Drive{folder}/d{step}")).await
                }
                (2..=4, Some(path), _)
                    if !format!("{folder}/").starts_with(&format!("{path}/")) =>
                {
                    let to = format!("{folder}/m{step}{}", ext(&path));
                    log.push(format!("mv {path} {to}"));
                    w.mv(&format!("My Drive{path}"), &format!("My Drive{to}"))
                        .await;
                }
                (5, _, Some(path)) => {
                    log.push(format!("rm {path}"));
                    w.rm(&format!("My Drive{path}")).await
                }
                (6, Some(path), _) => {
                    log.push(format!("trash {path}"));
                    w.to_trash(&format!("My Drive{path}")).await;
                }
                (7 | 8, ..) => {
                    log.push(format!("write {folder}/f{step}.txt"));
                    w.write(
                        &format!("My Drive{folder}/f{step}.txt"),
                        &format!("text {step}"),
                    )
                    .await
                }
                (9, _, Some(path)) => {
                    log.push(format!("edit {path} {step}"));
                    let node = w.dir(&format!("My Drive{path}")).await;
                    w.open(node, true).await;
                    w.fs()
                        .write(node, 0, format!("edit {step}").as_bytes())
                        .unwrap();
                    if pick(2) == 0 {
                        tokio::task::yield_now().await;
                    }
                    w.fs().release(node).unwrap();
                }
                (10, _, Some(path)) => {
                    let tmp = format!("{}/t{step}.tmp", path.rsplit_once('/').unwrap().0);
                    log.push(format!("save over {path} {step}"));
                    w.write(&format!("My Drive{tmp}"), &format!("saved {step}"))
                        .await;
                    for _ in 0..pick(8) {
                        tokio::task::yield_now().await;
                    }
                    w.mv(&format!("My Drive{tmp}"), &format!("My Drive{path}"))
                        .await;
                }
                (11, ..) => {
                    let inside = |f: &str| shown.iter().any(|p| p.starts_with(&format!("{f}/")));
                    if let Some(empty) = folders.iter().find(|f| !inside(f)) {
                        log.push(format!("rmdir {empty}"));
                        w.rmdir(&format!("My Drive{empty}")).await;
                    }
                }
                (12, ..) => {
                    if let Some(files) = w.at(".Trash-1000/files").await {
                        let trashed = w.fs().list(files).await.unwrap();
                        let entry = (!trashed.is_empty()).then(|| &trashed[pick(trashed.len())]);
                        if let Some(name) = entry.map(|e| e.name.clone()) {
                            let to = format!("{folder}/r{step}{}", ext(&name));
                            log.push(format!("restore {name} {to}"));
                            w.take_from_trash(&name, &format!("My Drive{to}")).await;
                        }
                    }
                }
                _ => {}
            }
        }
        stop.set(true);
    };
    let uploads = async {
        while !stop.get() {
            let ready = RefCell::new(VecDeque::from(w.fs().ready_uploads(Uploads::All)));
            let worker = || async {
                loop {
                    let next = ready.borrow_mut().pop_front();
                    let Some(file) = next else { break };
                    let _ = w.fs().upload_ready(&file).await;
                }
            };
            tokio::join!(worker(), worker(), worker(), worker());
            tokio::task::yield_now().await;
        }
    };
    let undone = RefCell::new(Vec::new());
    let sender = || async {
        while !stop.get() {
            let changes = SendChanges::new(&w.tokens, &w.drive, &w.state);
            if let Some(Ok(u)) = changes.next(&w.account).await {
                undone.borrow_mut().extend(
                    u.undone
                        .into_iter()
                        .map(|u| format!("{} {}", u.name, u.error)),
                );
            }
            tokio::task::yield_now().await;
        }
    };
    let updates = async {
        while !stop.get() {
            let _ = w.update().await;
            for _ in 0..20 {
                tokio::task::yield_now().await;
            }
        }
    };
    tokio::join!(user, uploads, sender(), sender(), sender(), updates);
    w.fake().lose_answers.store(0, Ordering::Relaxed);
    let wanted = w.contents().await;
    let shown = w.shown().await;
    w.update().await.unwrap();
    for _ in 0..4 {
        let more = w.send().await.unwrap();
        undone.borrow_mut().extend(more);
        w.fs().upload_pending(Uploads::All).await;
    }
    let log = log.join("; ");
    if !undone.borrow().is_empty() {
        return Err(format!("undone {:?}\n   {log}", undone.borrow()));
    }
    if w.drive.queued() != 0 || w.state.waiting().files != 0 {
        return Err(format!(
            "left {} {:?}\n   {log}",
            w.drive.queued(),
            w.state.waiting()
        ));
    }
    let differences = w.differences(&shown, &wanted);
    if !differences.is_empty() {
        return Err(format!("Drive {differences:?}\n   {log}"));
    }
    w.update().await.unwrap();
    let mut shown: Vec<_> = w.shown().await.iter().map(|p| unnumbered(p)).collect();
    shown.sort();
    let in_drive = w.in_drive();
    if shown != in_drive {
        return Err(format!(
            "at the end\n   shown {shown:?}\n   drive {in_drive:?}\n   {log}"
        ));
    }
    Ok(())
}

/// Trash F was being sent (so restoring queued a Restore) when the connection broke; then a file is put in F.
#[tokio::test]
async fn a_folder_restored_while_its_deletion_was_being_sent_takes_new_files() {
    let w = super::queue::offline().await;
    w.to_trash("My Drive/Docs").await;
    // What `IndexedDrive::restore` does while the change is being sent; sending it then fails.
    w.drive
        .queue(
            &DriveItemId::new("docs"),
            None,
            crate::ports::LocalChange::Restore,
        )
        .unwrap();
    w.state.table().invalidate_all();
    w.write("My Drive/Docs/new.txt", "new").await;
    w.set_offline(false);
    for _ in 0..5 {
        w.update().await.unwrap();
        w.send().await.unwrap();
        w.fs().upload_pending(Uploads::All).await;
    }
    assert_eq!((w.drive.queued(), w.state.waiting().files), (0, 0), "stuck");
}

/// The same through the mount's calls only.
#[tokio::test]
async fn the_same_with_the_connection_breaking_halfway() {
    for seed in 1..200usize {
        let w = super::queue::offline().await;
        w.to_trash("My Drive/Docs").await;
        w.set_offline(false);
        w.fake().jitter.store(seed * 7919, Ordering::Relaxed);
        let changes = SendChanges::new(&w.tokens, &w.drive, &w.state);
        let (sent, ()) = tokio::join!(changes.next(&w.account), async {
            tokio::task::yield_now().await;
            w.take_from_trash("Docs", "My Drive/Docs").await;
            w.fake().offline.store(true, Ordering::Relaxed);
        });
        if !matches!(sent, Some(Err(_))) {
            continue;
        }
        w.write("My Drive/Docs/new.txt", "new").await;
        w.set_offline(false);
        let w = w.restarted();
        for _ in 0..5 {
            w.update().await.unwrap();
            w.send().await.unwrap();
            w.fs().upload_pending(Uploads::All).await;
        }
        assert_eq!((w.drive.queued(), w.state.waiting().files), (0, 0), "stuck");

        return;
    }
    panic!("never happened");
}

/// D is trashed, then its folder; D comes back elsewhere, and a file goes into it.
#[tokio::test]
async fn a_file_goes_into_a_folder_being_moved_out_of_a_deleted_one() {
    let w = super::queue::offline().await;
    w.mkdir("My Drive/Old/D").await;
    w.set_offline(false);
    w.send().await.unwrap();
    let files = w.to_trash("My Drive/Old/D").await;
    w.fs()
        .rename(w.dir("My Drive").await, "Old", files, "Old")
        .await
        .unwrap();
    w.send().await.unwrap();
    w.take_from_trash("D", "My Drive/D").await;
    w.write("My Drive/D/new.txt", "new").await;
    // Restore is sent; the move out of Old comes next.
    let changes = SendChanges::new(&w.tokens, &w.drive, &w.state);
    changes.next(&w.account).await.unwrap().unwrap();

    w.finish().await;
    assert!(w.has("/D/new.txt"), "{:?}", w.in_drive());
}

#[tokio::test]
async fn a_move_into_a_folder_being_moved_out_of_a_deleted_one_is_not_refused() {
    let w = super::queue::offline().await;
    w.mkdir("My Drive/Old/D").await;
    w.mkdir("My Drive/Old/D/E").await;
    w.set_offline(false);
    w.send().await.unwrap();
    let files = w.to_trash("My Drive/Old/D").await;
    w.fs()
        .rename(w.dir("My Drive").await, "Old", files, "Old")
        .await
        .unwrap();
    w.send().await.unwrap();
    w.take_from_trash("D", "My Drive/D").await;
    w.mv("My Drive/Docs/a.txt", "My Drive/D/E/a.txt").await;
    let changes = SendChanges::new(&w.tokens, &w.drive, &w.state);
    changes.next(&w.account).await.unwrap().unwrap();
    w.fake().jitter.store(12345, Ordering::Relaxed);
    let sent = tokio::join!(changes.next(&w.account), changes.next(&w.account));
    assert!(!matches!(sent, (Some(Err(_)), _) | (_, Some(Err(_)))));

    w.finish().await;
    assert!(w.has("/D/E/a.txt"), "{:?}", w.in_drive());
}

/// An edit uploads while a rename of the same file is sent: the answer to the rename still has the old content.
#[tokio::test]
async fn an_edit_and_a_rename_sent_side_by_side() {
    let mut stale = 0;
    let mut conflicts = 0;
    let mut old_names = 0;
    for seed in 1..400usize {
        let w = super::queue::offline().await;
        w.set_offline(false);
        let a = w.dir("My Drive/Docs/a.txt").await;
        w.fs().read(a, 0, 100).await.unwrap();
        w.open(a, true).await;
        w.fs().write(a, 0, b"edited").unwrap();
        w.fs().release(a).unwrap();
        w.mv("My Drive/Docs/a.txt", "My Drive/Docs/b.txt").await;
        w.fake().jitter.store(seed * 7919, Ordering::Relaxed);
        let changes = SendChanges::new(&w.tokens, &w.drive, &w.state);
        let fs = w.fs();
        let (_, sent) = tokio::join!(fs.upload_pending(Uploads::All), changes.next(&w.account));
        // It may have had to wait for the upload, or the other way round.
        assert!(!matches!(sent, Some(Err(_))));
        w.fake().jitter.store(0, Ordering::Relaxed);
        w.send().await.unwrap();
        w.fs().upload_pending(Uploads::All).await;
        assert_eq!(w.state.waiting().files + w.drive.queued(), 0);
        let Some(b) = w.at("My Drive/Docs/b.txt").await else {
            old_names += 1;
            continue;
        };
        let shown = w.fs().read(b, 0, 100).await.unwrap();
        if shown != b"edited" {
            stale += 1;
            w.open(b, true).await;
            w.fs().write(b, 0, b"edited again").unwrap();
            w.fs().release(b).unwrap();
            w.fs().upload_pending(Uploads::All).await;
            conflicts += usize::from(w.in_drive().iter().any(|p| p.contains("conflict")));
        }
    }
    assert_eq!(
        (stale, conflicts, old_names),
        (0, 0, 0),
        "of 399: (old content shown, own edit became a conflict copy, old name shown)"
    );
}

/// One new file whose first upload lost its answer; then an operation while it is sent again.
#[tokio::test]
async fn after_a_lost_answer() {
    let mut bad = std::collections::BTreeMap::<&str, (usize, String)>::new();
    for op in ["rm", "over", "edit+rm", "edit+over", "renamed"] {
        for seed in 1..300usize {
            let w = World::new();
            w.update().await.unwrap();
            let docs = w.docs().await;
            let one = w.save_new(docs, "one.txt", "first").await;
            w.drive.lose_answers.store(1, Ordering::Relaxed);
            w.fs().upload_pending(Uploads::All).await;
            if op.starts_with("edit") {
                w.open(one, true).await;
                w.fs().write(one, 0, b"second").unwrap();
                w.fs().release(one).unwrap();
            }
            if op == "renamed" {
                w.mv("My Drive/Docs/one.txt", "My Drive/Docs/two.txt").await;
            }
            w.fake().jitter.store(seed * 7919, Ordering::Relaxed);
            let fs = w.fs();
            tokio::join!(fs.upload_pending(Uploads::All), async {
                for _ in 0..seed % 25 {
                    tokio::task::yield_now().await;
                }
                if op.ends_with("rm") {
                    let _ = w.fs().unlink(docs, "one.txt").await;
                } else if op == "renamed" {
                    w.mv("My Drive/Docs/two.txt", "My Drive/Docs/three.txt")
                        .await;
                } else {
                    let _ = w.fs().rename(docs, "one.txt", docs, "a.txt").await;
                }
            });
            w.fake().jitter.store(0, Ordering::Relaxed);
            for _ in 0..4 {
                w.update().await.unwrap();
                w.send().await.unwrap();
                w.fs().upload_pending(Uploads::All).await;
            }
            let names: Vec<_> = w
                .fake()
                .inside("docs")
                .into_iter()
                .map(|i| i.name)
                .collect();
            if names
                .iter()
                .any(|n| n == "one.txt" || n == "two.txt" || n.contains("conflict"))
            {
                let e = bad.entry(op).or_default();
                e.0 += 1;
                e.1 = format!("{names:?} seed {seed}");
            }
        }
    }
    assert!(bad.is_empty(), "{bad:?}");
}
