//! Folders and names changed here first, and in Drive later.

use super::*;

impl IndexWorld {
    async fn at(&self, path: &str) -> Option<NodeId> {
        let mut node = ROOT;
        for name in path.split('/').filter(|p| !p.is_empty()) {
            node = self.fs().lookup(node, name).await.unwrap()?.attr.id;
        }
        Some(node)
    }

    async fn dir(&self, path: &str) -> NodeId {
        self.at(path).await.unwrap_or_else(|| panic!("no {path}"))
    }

    async fn mv(&self, from: &str, to: &str) {
        let ((dir, name), (new_dir, new_name)) =
            (from.rsplit_once('/').unwrap(), to.rsplit_once('/').unwrap());
        let (dir, new_dir) = (self.dir(dir).await, self.dir(new_dir).await);
        self.fs()
            .rename(dir, name, new_dir, new_name)
            .await
            .unwrap();
    }

    async fn mkdir(&self, path: &str) {
        let (dir, name) = path.rsplit_once('/').unwrap();
        self.fs().mkdir(self.dir(dir).await, name).await.unwrap();
    }

    async fn rm(&self, path: &str) {
        let (dir, name) = path.rsplit_once('/').unwrap();
        self.fs().unlink(self.dir(dir).await, name).await.unwrap();
    }

    /// As file managers do; returns the folder it is in then.
    async fn to_trash(&self, path: &str) -> NodeId {
        let (dir, name) = path.rsplit_once('/').unwrap();
        let trash = self.fs().mkdir(ROOT, ".Trash-1000").await.unwrap().attr.id;
        let files = self.fs().mkdir(trash, "files").await.unwrap().attr.id;
        let dir = self.dir(dir).await;
        self.fs().rename(dir, name, files, name).await.unwrap();
        files
    }

    async fn write(&self, path: &str, text: &str) {
        let (dir, name) = path.rsplit_once('/').unwrap();
        let node = self.fs().create(self.dir(dir).await, name).await.unwrap();
        self.fs().hold(node.attr.id);
        self.fs().write(node.attr.id, 0, text.as_bytes()).unwrap();
        self.fs().release(node.attr.id).unwrap();
    }

    fn restart(self) -> Self {
        let restarted = Self {
            state: StreamState::new(self.state.config),
            drive: self.drive.restarted(),
            ..self
        };
        restarted.fs().recover().unwrap();
        restarted
    }

    /// Everything shown in My Drive, as sorted paths.
    async fn shown(&self) -> Vec<String> {
        let mut found = Vec::new();
        let mut left = vec![(String::new(), self.dir("My Drive").await)];
        while let Some((path, dir)) = left.pop() {
            for entry in self.fs().list(dir).await.unwrap() {
                let path = format!("{path}/{}", entry.name);
                if entry.attr.kind == NodeKind::Dir {
                    left.push((path.clone(), entry.attr.id));
                }
                found.push(path);
            }
        }
        found.sort();
        found
    }

    /// Everything in Drive, the same way; names there may have no extension.
    fn in_drive(&self) -> Vec<String> {
        let mut found = Vec::new();
        let mut left = vec![(String::new(), "root".to_owned())];
        while let Some((path, dir)) = left.pop() {
            for item in self.fake().inside(&dir) {
                let extension = match item.kind {
                    ItemKind::GoogleDoc { .. } => ".html",
                    ItemKind::Shortcut => continue,
                    _ => "",
                };
                let path = format!("{path}/{}{extension}", item.name);
                left.push((path.clone(), item.id.to_string()));
                found.push(path);
            }
        }
        found.sort();
        found
    }

    fn change_elsewhere(&self, step: usize, pick: &mut impl FnMut(usize) -> usize) {
        let mut items = self.fake().inside("root");
        let mut n = 0;
        while let Some(item) = items.get(n) {
            let inside = self.fake().inside(item.id.as_str());
            items.extend(inside);
            n += 1;
        }
        items.retain(|i| i.kind != ItemKind::Shortcut);
        if items.is_empty() {
            return;
        }
        let item = items.swap_remove(pick(items.len()));
        let id = item.id.as_str();
        let extension = match item.name.rsplit_once('.') {
            Some((_, extension)) => format!(".{extension}"),
            None => String::new(),
        };
        match (pick(4), item.kind) {
            (0, _) => self.fake().rename(id, &format!("e{step}{extension}")),
            (1, ItemKind::File { .. }) => self.fake().move_to(id, "root"),
            (2, ItemKind::File { .. }) => {
                self.fake().set_content(id, &format!("elsewhere {step}"));
            }
            _ => self.fake().remove(id),
        }
    }

    async fn upload(&self) {
        for (name, result) in self.fs().upload_pending(Uploads::All).await {
            assert!(result.is_ok(), "{name}: {result:?}");
        }
    }
}

/// With an up-to-date index, and without internet.
async fn offline() -> IndexWorld {
    let w = IndexWorld::with(|drive| {
        drive
            .with_folder("root", "old", "Old")
            .with_content("old", "b", "b.txt", "bee")
    });
    w.update().await.unwrap();
    w.set_offline(true);
    w
}

#[tokio::test]
async fn folders_and_names_change_without_internet_and_reach_drive_later() {
    let w = offline().await;
    w.mkdir("My Drive/New").await;
    w.mkdir("My Drive/New/Deep").await;
    w.write("My Drive/New/Deep/note.txt", "made offline").await;
    w.mv("My Drive/Docs/a.txt", "My Drive/New/renamed.txt")
        .await;
    w.rm("My Drive/Old/b.txt").await;
    let old = w.dir("My Drive").await;
    w.fs().rmdir(old, "Old").await.unwrap();
    let wanted = [
        "/Docs",
        "/Docs/Budget.html",
        "/New",
        "/New/Deep",
        "/New/Deep/note.txt",
        "/New/renamed.txt",
    ];
    assert_eq!(w.shown().await, wanted);
    assert!(w.send().await.is_err(), "no internet");
    assert!(w.fs().upload_pending(Uploads::All).await.is_empty());

    // Also after a restart, still without internet.
    let w = w.restart();
    assert_eq!(w.shown().await, wanted);
    assert_eq!(w.drive.queued(), 5);

    w.set_offline(false);
    w.update().await.unwrap();
    assert_eq!(w.shown().await, wanted, "not undone by the change feed");
    assert_eq!(w.send().await.unwrap(), [""; 0]);
    w.upload().await;
    assert_eq!(w.in_drive(), wanted);
    let note = w.fake().live_files();
    assert!(
        note.iter()
            .any(|f| f.1 == "note.txt" && f.2 == "made offline")
    );
    w.update().await.unwrap();
    assert_eq!(w.shown().await, wanted);
}

#[tokio::test]
async fn listing_all_of_drive_keeps_queued_changes() {
    let w = offline().await;
    w.mkdir("My Drive/New").await;
    w.mv("My Drive/Docs/a.txt", "My Drive/New/a.txt").await;
    w.rm("My Drive/Old/b.txt").await;
    let before = w.shown().await;

    w.set_offline(false);
    let old = SystemTime::now() - REBUILD_INTERVAL;
    w.index().set_built(&w.account.id, old);
    assert!(w.update().await.unwrap().rebuilt);

    assert_eq!(w.shown().await, before);
    w.send().await.unwrap();
    assert_eq!(w.in_drive(), before);
}

#[tokio::test]
async fn repeating_a_change_whose_answer_got_lost_does_nothing() {
    let w = offline().await;
    w.mkdir("My Drive/New").await;
    w.mv("My Drive/Docs/a.txt", "My Drive/New/moved.txt").await;
    let wanted = w.shown().await;
    w.set_offline(false);

    for _ in 0..2 {
        w.fake().lose_answers.store(1, Ordering::Relaxed);
        assert!(w.send().await.is_err());
    }
    assert_eq!(w.send().await.unwrap(), [""; 0]);

    assert_eq!(w.in_drive(), wanted);
    assert_eq!(w.shown().await, wanted);
}

#[tokio::test]
async fn a_rename_here_and_a_move_elsewhere_are_both_kept() {
    let w = offline().await;
    w.mv("My Drive/Docs/a.txt", "My Drive/Docs/mine.txt").await;
    w.fake().move_to("a", "old");

    w.set_offline(false);
    w.update().await.unwrap();
    assert!(w.at("My Drive/Old/mine.txt").await.is_some());
    w.send().await.unwrap();

    assert!(w.in_drive().contains(&"/Old/mine.txt".to_owned()));
}

#[tokio::test]
async fn a_file_edited_elsewhere_after_it_was_deleted_here_is_kept() {
    let w = offline().await;
    w.rm("My Drive/Docs/a.txt").await;
    w.rm("My Drive/Old/b.txt").await;
    w.fake().set_content("a", "still needed");

    w.set_offline(false);
    w.send().await.unwrap();

    assert!(w.in_drive().contains(&"/Docs/a.txt".to_owned()));
    assert!(w.at("My Drive/Docs/a.txt").await.is_some());
    assert!(!w.in_drive().contains(&"/Old/b.txt".to_owned()));
}

/// The version differs then too, but it came from here.
#[tokio::test]
async fn a_file_deleted_while_an_edit_of_it_uploads_is_deleted() {
    let w = offline().await;
    w.set_offline(false);
    let a = w.dir("My Drive/Docs/a.txt").await;
    w.fs().hold(a);
    w.fs().open_write(a, true).await.unwrap();
    w.fs().write(a, 0, b"edited").unwrap();
    w.fs().release(a).unwrap();
    w.fake().next_upload_lag.store(10, Ordering::Relaxed);
    let fs = w.fs();
    let ((), _) = tokio::join!(
        async {
            for _ in 0..3 {
                tokio::task::yield_now().await;
            }
            w.rm("My Drive/Docs/a.txt").await;
        },
        fs.upload_pending(Uploads::All)
    );

    w.send().await.unwrap();

    assert!(!w.fake().has("a"));
    assert!(w.at("My Drive/Docs/a.txt").await.is_none());
}

#[tokio::test]
async fn what_is_put_in_a_folder_deleted_elsewhere_goes_to_my_drive() {
    let w = offline().await;
    w.mkdir("My Drive/Docs/Trip").await;
    w.write("My Drive/Docs/Trip/plan.txt", "the plan").await;
    w.fake().remove("docs");

    w.set_offline(false);
    w.update().await.unwrap();
    w.send().await.unwrap();
    w.upload().await;
    w.update().await.unwrap();

    assert!(w.in_drive().contains(&"/Trip/plan.txt".to_owned()));
    assert_eq!(w.shown().await, w.in_drive());
}

#[tokio::test]
async fn what_drive_refuses_is_undone_and_told() {
    let w = offline().await;
    w.mv("My Drive/Docs/a.txt", "My Drive/Old/a.txt").await;
    w.fake().remove("old");

    w.set_offline(false);
    w.update().await.unwrap();
    assert_eq!(w.send().await.unwrap(), ["a.txt"]);

    assert!(w.at("My Drive/Docs/a.txt").await.is_some());
    assert_eq!(w.shown().await, w.in_drive());
    assert_eq!(w.drive.queued(), 0);
}

#[tokio::test]
async fn moving_out_of_a_folder_before_deleting_it_keeps_what_was_moved() {
    let w = offline().await;
    w.mkdir("My Drive/Docs/Sub").await;
    w.mv("My Drive/Docs/a.txt", "My Drive/Old/a.txt").await;
    let my_drive = w.dir("My Drive").await;
    let trash = w.fs().mkdir(ROOT, ".Trash-1000").await.unwrap().attr.id;
    let files = w.fs().mkdir(trash, "files").await.unwrap().attr.id;
    // As file managers do: the whole folder at once.
    w.fs()
        .rename(my_drive, "Docs", files, "Docs")
        .await
        .unwrap();
    assert_eq!(w.shown().await, ["/Old", "/Old/a.txt", "/Old/b.txt"]);

    w.set_offline(false);
    assert_eq!(w.send().await.unwrap(), [""; 0]);
    assert_eq!(w.in_drive(), ["/Old", "/Old/a.txt", "/Old/b.txt"]);

    // And back, without internet again.
    w.set_offline(true);
    w.fs()
        .rename(files, "Docs", my_drive, "Docs again")
        .await
        .unwrap();
    assert!(w.at("My Drive/Docs again/Sub").await.is_some());
    w.set_offline(false);
    assert_eq!(w.send().await.unwrap(), [""; 0]);
    assert!(w.in_drive().contains(&"/Docs again/Sub".to_owned()));
}

/// Whatever is done, sent and heard from Drive in between, both ends show the
/// same afterwards, and nothing was refused.
#[tokio::test]
async fn any_mix_of_changes_ends_the_same_on_both_sides() {
    for seed in seeds() {
        mix(seed, false).await;
    }
}

#[tokio::test]
async fn so_does_a_mix_with_changes_made_elsewhere() {
    for seed in seeds() {
        mix(seed, true).await;
    }
}

/// 400 of them, or those in `SEEDS`, as `401..9000`.
fn seeds() -> std::ops::Range<u64> {
    let asked = std::env::var("SEEDS").ok();
    let asked = asked.as_deref().and_then(|s| s.split_once(".."));
    let asked = asked.map(|(from, to)| from.parse().unwrap()..to.parse().unwrap());
    asked.unwrap_or(1..401)
}

async fn mix(seed: u64, elsewhere: bool) {
    {
        let mut w = offline().await;
        w.set_offline(false);
        let mut random = seed;
        let mut pick = |n: usize| {
            // xorshift
            random ^= random << 13;
            random ^= random >> 7;
            random ^= random << 17;
            usize::try_from(random >> 8).unwrap() % n
        };
        for step in 0..40 {
            if elsewhere && pick(4) == 0 {
                w.change_elsewhere(step, &mut pick);
            }
            let shown = w.shown().await;
            let folders: Vec<&String> = shown.iter().filter(|p| !p.contains('.')).collect();
            let folder = match pick(folders.len() + 1) {
                0 => String::new(),
                n => folders[n - 1].clone(),
            };
            let any = (!shown.is_empty()).then(|| shown[pick(shown.len())].clone());
            let ext = |p: &str| p.rsplit_once('.').map(|(_, e)| format!(".{e}"));
            match (pick(10), any) {
                (0 | 1, _) => w.mkdir(&format!("My Drive{folder}/d{step}")).await,
                (2..=4, Some(path)) if !format!("{folder}/").starts_with(&format!("{path}/")) => {
                    let to = format!("{folder}/m{step}{}", ext(&path).unwrap_or_default());
                    w.mv(&format!("My Drive{path}"), &format!("My Drive{to}"))
                        .await;
                }
                (5, Some(path)) if path.contains('.') && pick(2) == 0 => {
                    w.rm(&format!("My Drive{path}")).await
                }
                (5, Some(path)) => {
                    w.to_trash(&format!("My Drive{path}")).await;
                }
                (6, _) => {
                    let path = format!("My Drive{folder}/f{step}.txt");
                    w.write(&path, &format!("text {step}")).await;
                }
                (7, _) => {
                    w.set_offline(pick(2) == 0);
                    let _ = w.update().await;
                }
                (8, _) => {
                    let lost = usize::from(pick(4) == 0);
                    w.fake().lose_answers.store(lost, Ordering::Relaxed);
                    let changes = SendChanges::new(&w.tokens, &w.drive, &w.state);
                    if let Some(Ok(undone)) = changes.next(&w.account).await {
                        assert!(elsewhere || undone.is_none(), "seed {seed}: {undone:?}");
                    }
                    w.fs().upload_pending(Uploads::All).await;
                }
                (9, _) if pick(3) == 0 => w = w.restart(),
                _ => {}
            }
        }
        let wanted = w.shown().await;
        w.set_offline(false);
        w.fake().lose_answers.store(0, Ordering::Relaxed);
        w.update().await.unwrap();
        if !elsewhere {
            assert_eq!(w.shown().await, wanted, "seed {seed}: undone by an update");
        }
        // Some changes wait for uploads, and the other way round.
        for _ in 0..3 {
            let undone = w.send().await.unwrap();
            assert!(elsewhere || undone.is_empty(), "seed {seed}: {undone:?}");
            w.upload().await;
        }
        assert_eq!(w.drive.queued(), 0, "seed {seed}");
        assert_eq!(w.state.waiting().files, 0, "seed {seed}");
        if !elsewhere {
            assert_eq!(w.in_drive(), wanted, "seed {seed}: in Drive");
        }
        w.update().await.unwrap();
        // A number given for a clash that is over by now stays.
        let plain = |names: Vec<String>| -> Vec<String> {
            let mut names: Vec<_> = names.iter().map(|n| n.replace(" (2)", "")).collect();
            names.sort();
            names
        };
        assert_eq!(
            plain(w.shown().await),
            plain(w.in_drive()),
            "seed {seed}: at the end"
        );
    }
}

#[tokio::test]
async fn a_trashed_folder_takes_what_was_not_uploaded_yet_with_it() {
    let w = offline().await;
    w.mkdir("My Drive/Trip").await;
    w.write("My Drive/Trip/plan.txt", "the plan").await;
    w.write("My Drive/Docs/new.txt", "new").await;
    let my_drive = w.dir("My Drive").await;
    let files = w.to_trash("My Drive/Trip").await;
    w.to_trash("My Drive/Docs").await;
    let w = w.restart();

    w.set_offline(false);
    for _ in 0..2 {
        w.send().await.unwrap();
        w.upload().await;
    }
    w.send().await.unwrap();
    assert_eq!(w.in_drive(), ["/Old", "/Old/b.txt"]);
    assert_eq!(w.shown().await, w.in_drive());
    let (trip, _) = (w.fake().trashed(), (my_drive, files));
    assert_eq!(trip.len(), 2, "two folders, nothing on its own: {trip:?}");
}

#[tokio::test]
async fn deleting_a_new_file_whose_answer_got_lost_deletes_it_in_drive_too() {
    let w = offline().await;
    w.set_offline(false);
    w.write("My Drive/Docs/secret.txt", "x").await;
    w.fake().lose_answers.store(1, Ordering::Relaxed);
    w.fs().upload_pending(Uploads::All).await;
    w.set_offline(true);
    w.rm("My Drive/Docs/secret.txt").await;
    let w = w.restart();
    w.set_offline(false);
    w.update().await.unwrap();
    assert!(w.at("My Drive/Docs/secret.txt").await.is_none());

    // Not forgotten when it cannot be deleted right away.
    w.fake().expired.store(true, Ordering::Relaxed);
    assert!(w.send().await.is_err());
    w.fake().expired.store(false, Ordering::Relaxed);
    w.send().await.unwrap();

    assert!(!w.in_drive().contains(&"/Docs/secret.txt".to_owned()));
}
