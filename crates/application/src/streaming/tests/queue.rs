//! Folders and names changed here first, and in Drive later.

use astradrive_domain::Capabilities;

use super::*;

impl World {
    pub(super) async fn at(&self, path: &str) -> Option<NodeId> {
        let mut node = ROOT;
        for name in path.split('/').filter(|p| !p.is_empty()) {
            node = self.fs().lookup(node, name).await.unwrap()?.attr.id;
        }
        Some(node)
    }

    pub(super) async fn dir(&self, path: &str) -> NodeId {
        self.at(path).await.unwrap_or_else(|| panic!("no {path}"))
    }

    pub(super) async fn mv(&self, from: &str, to: &str) {
        let ((dir, name), (new_dir, new_name)) =
            (from.rsplit_once('/').unwrap(), to.rsplit_once('/').unwrap());
        let (dir, new_dir) = (self.dir(dir).await, self.dir(new_dir).await);
        self.fs()
            .rename(dir, name, new_dir, new_name)
            .await
            .unwrap();
    }

    pub(super) async fn mkdir(&self, path: &str) {
        let (dir, name) = path.rsplit_once('/').unwrap();
        self.fs().mkdir(self.dir(dir).await, name).await.unwrap();
    }

    pub(super) async fn rm(&self, path: &str) {
        let (dir, name) = path.rsplit_once('/').unwrap();
        self.fs().unlink(self.dir(dir).await, name).await.unwrap();
    }

    /// As file managers do; returns the folder it is in then.
    pub(super) async fn to_trash(&self, path: &str) -> NodeId {
        let (dir, name) = path.rsplit_once('/').unwrap();
        let trash = self.fs().mkdir(ROOT, ".Trash-1000").await.unwrap().attr.id;
        let files = self.fs().mkdir(trash, "files").await.unwrap().attr.id;
        let dir = self.dir(dir).await;
        self.fs().rename(dir, name, files, name).await.unwrap();
        files
    }

    pub(super) async fn write(&self, path: &str, text: &str) {
        let (dir, name) = path.rsplit_once('/').unwrap();
        let node = self.fs().create(self.dir(dir).await, name).await.unwrap();
        self.fs().hold(node.attr.id);
        self.fs().write(node.attr.id, 0, text.as_bytes()).unwrap();
        self.fs().release(node.attr.id).unwrap();
    }

    pub(super) fn restarted(self) -> Self {
        let restarted = Self {
            state: StreamState::new(self.state.config),
            drive: self.drive.restarted(),
            ..self
        };
        restarted.fs().recover().unwrap();
        restarted
    }

    /// Everything shown in My Drive, as sorted paths.
    pub(super) async fn shown(&self) -> Vec<String> {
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
    pub(super) fn in_drive(&self) -> Vec<String> {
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
        match (pick(5), item.kind) {
            (4, ItemKind::Folder) => {
                let name = format!("n{step}.txt");
                self.fake()
                    .add_content(id, &format!("n{step}"), &name, "new");
            }
            (0, _) => self.fake().rename(id, &format!("e{step}{extension}")),
            (1, ItemKind::File { .. }) => self.fake().move_to(id, "root"),
            (2, ItemKind::File { .. }) => {
                self.fake().set_content(id, &format!("elsewhere {step}"));
            }
            _ => self.fake().remove(id),
        }
    }

    pub(super) async fn rmdir(&self, path: &str) {
        let (dir, name) = path.rsplit_once('/').unwrap();
        self.fs().rmdir(self.dir(dir).await, name).await.unwrap();
    }

    /// Out of the desktop trash, to `to`.
    pub(super) async fn take_from_trash(&self, name: &str, to: &str) {
        let files = self.dir(".Trash-1000/files").await;
        let (dir, new_name) = to.rsplit_once('/').unwrap();
        let dir = self.dir(dir).await;
        self.fs().rename(files, name, dir, new_name).await.unwrap();
    }

    /// Online again, until nothing is left to do. Returns what was undone.
    pub(super) async fn finish(&self) -> Vec<String> {
        self.set_offline(false);
        self.update().await.unwrap();
        let mut undone = Vec::new();
        for _ in 0..3 {
            undone.extend(self.send().await.unwrap());
            self.upload().await;
        }
        assert_eq!(self.drive.queued(), 0);
        assert_eq!(self.state.waiting().files, 0);
        self.update().await.unwrap();
        assert_eq!(self.shown().await, self.in_drive());
        undone
    }

    pub(super) fn has(&self, path: &str) -> bool {
        self.in_drive().contains(&path.to_owned())
    }

    async fn upload(&self) {
        for (name, result) in self.fs().upload_pending(Uploads::All).await {
            assert!(result.is_ok(), "{name}: {result:?}");
        }
    }
}

/// Someone else's file that is shared for editing.
const THEIRS: Capabilities = Capabilities {
    edit: true,
    trash: false,
    remove_from_my_drive: true,
};

/// With an up-to-date index, and without internet.
pub(super) async fn offline() -> World {
    let w = World::with(|drive| {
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
    let w = w.restarted();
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
    w.index.set_built(&w.account.id, old);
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
        let mut folder_restored = false;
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
            match (pick(12), any) {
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
                    if let Some(Ok(sent)) = changes.next(&w.account).await {
                        let undone = sent.undone;
                        assert!(elsewhere || undone.is_empty(), "seed {seed}: {undone:?}");
                    }
                    w.fs().upload_pending(Uploads::All).await;
                }
                (9, _) if pick(3) == 0 => w = w.restarted(),
                (10, _) => {
                    let inside = |f: &str| shown.iter().any(|p| p.starts_with(&format!("{f}/")));
                    let empty = folders.iter().find(|f| !inside(f));
                    if let Some(empty) = empty {
                        w.rmdir(&format!("My Drive{empty}")).await;
                    }
                }
                (11, _) => {
                    if let Some(files) = w.at(".Trash-1000/files").await {
                        let trashed = w.fs().list(files).await.unwrap();
                        let entry = (!trashed.is_empty()).then(|| &trashed[pick(trashed.len())]);
                        if let Some(name) = entry.map(|e| e.name.clone()) {
                            folder_restored |= !name.contains('.');
                            let to = format!("{folder}/r{step}{}", ext(&name).unwrap_or_default());
                            w.take_from_trash(&name, &format!("My Drive{to}")).await;
                        }
                    }
                }
                _ => {}
            }
        }
        let wanted = w.shown().await;
        w.set_offline(false);
        w.fake().lose_answers.store(0, Ordering::Relaxed);
        w.update().await.unwrap();
        let as_wanted = |mut names: Vec<String>| {
            // Drive brings back with a folder what was trashed in it before.
            names.retain(|name| !folder_restored || wanted.contains(name));
            names == wanted
        };
        if !elsewhere {
            let shown = w.shown().await;
            assert!(as_wanted(shown), "seed {seed}: undone by an update");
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
            assert!(as_wanted(w.in_drive()), "seed {seed}: in Drive");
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
    let w = w.restarted();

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
    let w = w.restarted();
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

// --- Defects found in reviews --------------------------------------------------

#[tokio::test]
async fn a_restored_folder_takes_new_items() {
    for sent in [false, true] {
        let w = offline().await;
        w.to_trash("My Drive/Docs").await;
        if sent {
            w.finish().await;
            w.set_offline(true);
        }
        w.take_from_trash("Docs", "My Drive/Docs").await;
        w.mkdir("My Drive/Docs/Sub").await;
        w.write("My Drive/Docs/Sub/new.txt", "new").await;

        assert_eq!(w.finish().await, [""; 0]);

        assert!(w.has("/Docs/Sub/new.txt"));
        assert!(w.has("/Docs/a.txt"));
    }
}

#[tokio::test]
async fn a_file_that_cannot_leave_a_deleted_folder_keeps_the_folder() {
    let w = offline().await;
    w.mkdir("My Drive/Around").await;
    w.mv("My Drive/Docs", "My Drive/Around/Docs").await;
    w.mv("My Drive/Around/Docs/a.txt", "My Drive/Old/a.txt")
        .await;
    w.to_trash("My Drive/Around").await;
    w.fake().remove("old");

    let undone = w.finish().await;

    assert!(undone.contains(&"a.txt".to_owned()), "{undone:?}");
    assert!(undone.contains(&"Around".to_owned()), "{undone:?}");
    assert!(w.has("/Around/Docs/a.txt"));
}

#[tokio::test]
async fn removing_an_empty_folder_keeps_what_others_put_in_it() {
    let w = offline().await;
    w.rm("My Drive/Old/b.txt").await;
    w.rmdir("My Drive/Old").await;
    w.fake()
        .add_content("old", "theirs", "theirs.txt", "theirs");

    w.finish().await;

    assert!(w.has("/Old/theirs.txt"));
    assert!(!w.has("/Old/b.txt"));
}

#[tokio::test]
async fn removing_a_folder_and_all_in_it_keeps_what_others_edited() {
    let w = offline().await;
    w.rm("My Drive/Old/b.txt").await;
    w.rmdir("My Drive/Old").await;
    w.fake().set_content("b", "still needed");

    w.finish().await;

    assert!(w.has("/Old/b.txt"));
}

#[tokio::test]
async fn any_number_of_folders_can_be_made_at_once() {
    let w = offline().await;
    w.set_offline(false);
    for n in 0..1100 {
        w.mkdir(&format!("My Drive/n{n}")).await;
    }
    assert_eq!(w.drive.queued(), 1100);
}

#[tokio::test]
async fn a_file_drive_refuses_does_not_keep_folders_from_being_deleted() {
    let w = offline().await;
    w.write("My Drive/Docs/big.txt", "too big for this Drive")
        .await;
    w.to_trash("My Drive/Old").await;
    w.set_offline(false);
    w.update().await.unwrap();
    w.fake().fail_uploads.store(true, Ordering::Relaxed);
    w.fs().upload_pending(Uploads::All).await;

    w.send().await.unwrap();

    assert!(!w.has("/Old"));
}

#[tokio::test]
async fn an_error_while_looking_at_an_item_changes_nothing() {
    let w = offline().await;
    w.mv("My Drive/Docs/a.txt", "My Drive/Old/a.txt").await;
    w.fake().remove("old");
    w.set_offline(false);
    w.update().await.unwrap();
    // The move is refused, and then looking at the item fails.
    w.fake().fail_looks_after.store(1, Ordering::Relaxed);

    assert!(w.send().await.is_err());
    assert_eq!(w.drive.queued(), 1);
    w.fake()
        .fail_looks_after
        .store(usize::MAX, Ordering::Relaxed);

    assert_eq!(w.finish().await, ["a.txt"]);
    assert!(w.has("/Docs/a.txt"));
}

#[tokio::test]
async fn a_change_whose_end_cannot_be_saved_stays_queued() {
    let w = offline().await;
    w.mv("My Drive/Docs/a.txt", "My Drive/Docs/one.txt").await;
    w.set_offline(false);
    w.index.fail.store(true, Ordering::Relaxed);
    assert!(w.send().await.is_err());
    assert_eq!(w.drive.queued(), 1);

    w.index.fail.store(false, Ordering::Relaxed);
    w.finish().await;
    assert!(w.has("/Docs/one.txt"));
}

#[tokio::test]
async fn a_file_is_moved_out_of_a_folder_trashed_elsewhere() {
    let w = offline().await;
    w.mv("My Drive/Docs/a.txt", "My Drive/Old/a.txt").await;
    w.fake().remove("docs");

    assert_eq!(w.finish().await, [""; 0]);

    assert!(w.has("/Old/a.txt"));
}

#[tokio::test]
async fn nothing_is_moved_into_a_folder_just_trashed_elsewhere() {
    let w = offline().await;
    w.mv("My Drive/Docs/a.txt", "My Drive/Old/a.txt").await;
    w.set_offline(false);
    w.update().await.unwrap();
    // The index does not know yet.
    w.fake().remove("old");

    assert_eq!(w.send().await.unwrap(), ["a.txt"]);

    assert!(w.has("/Docs/a.txt"));
}

#[tokio::test]
async fn a_file_trashed_before_there_was_an_index_can_be_restored() {
    let w = World::new();
    w.to_trash("My Drive/Docs/a.txt").await;
    assert!(!w.fake().has("a"));
    w.update().await.unwrap();

    w.take_from_trash("a.txt", "My Drive/Docs/a.txt").await;

    w.finish().await;
    assert!(w.has("/Docs/a.txt"));
}

#[tokio::test]
async fn someone_elses_file_leaves_my_drive_and_can_come_back() {
    let w = offline().await;
    w.fake().set_capabilities("a", THEIRS);
    w.set_offline(false);
    w.update().await.unwrap();

    w.to_trash("My Drive/Docs/a.txt").await;
    w.finish().await;
    assert!(w.fake().has("a"), "not trashed for its owner");
    assert!(!w.has("/Docs/a.txt"));

    w.take_from_trash("a.txt", "My Drive/Docs/a.txt").await;
    w.finish().await;
    assert!(w.has("/Docs/a.txt"));
}

#[tokio::test]
async fn someone_elses_file_leaves_my_drive_from_where_it_is_by_then() {
    let w = offline().await;
    w.fake().set_capabilities("a", THEIRS);
    w.set_offline(false);
    w.update().await.unwrap();
    w.rm("My Drive/Docs/a.txt").await;
    w.fake().move_to("a", "old");

    w.finish().await;

    assert!(w.fake().has("a"));
    assert!(!w.has("/Old/a.txt"));
}

#[tokio::test]
async fn someone_elses_file_deleted_right_after_an_edit_leaves_my_drive() {
    let w = offline().await;
    w.fake().set_capabilities("a", THEIRS);
    w.set_offline(false);
    w.update().await.unwrap();
    let a = w.dir("My Drive/Docs/a.txt").await;
    w.fs().hold(a);
    w.fs().open_write(a, true).await.unwrap();
    w.fs().write(a, 0, b"edited").unwrap();
    w.fs().release(a).unwrap();
    w.to_trash("My Drive/Docs/a.txt").await;
    w.upload().await;

    assert_eq!(w.finish().await, [""; 0]);

    assert!(!w.has("/Docs/a.txt"));
    assert_eq!(w.fake().content("a").as_deref(), Some("edited"));
}

#[tokio::test]
async fn a_file_trashed_while_it_is_open_stays_in_the_trash() {
    for restart in [false, true] {
        let mut w = offline().await;
        w.set_offline(false);
        let docs = w.dir("My Drive/Docs").await;
        let open = w.fs().create(docs, "open.txt").await.unwrap().attr.id;
        w.fs().hold(open);
        w.fs().write(open, 0, b"being written").unwrap();
        w.to_trash("My Drive/Docs/open.txt").await;
        w.fs().sync(open).unwrap();
        w.fs().upload_pending(Uploads::All).await;
        if restart {
            w = w.restarted();
        } else {
            w.fs().release(open).unwrap();
        }

        w.finish().await;

        assert!(!w.has("/Docs/open.txt"), "restart: {restart}");
    }
}

#[tokio::test]
async fn a_deleted_file_stays_deleted_after_a_lost_answer_and_a_restart() {
    let w = offline().await;
    w.set_offline(false);
    let a = w.dir("My Drive/Docs/a.txt").await;
    w.fs().hold(a);
    w.fs().open_write(a, true).await.unwrap();
    w.fs().write(a, 0, b"edited").unwrap();
    w.fs().release(a).unwrap();
    w.fake().lose_answers.store(1, Ordering::Relaxed);
    w.fs().upload_pending(Uploads::All).await;
    assert_eq!(w.fake().content("a").as_deref(), Some("edited"));
    w.rm("My Drive/Docs/a.txt").await;
    let w = w.restarted();

    w.finish().await;

    assert!(!w.has("/Docs/a.txt"));
}

#[tokio::test]
async fn an_item_in_two_folders_is_taken_out_of_the_one_it_was_moved_from() {
    let w = offline().await;
    w.set_offline(false);
    w.fake().also_in("a", "old");
    w.fake().add_item("root", "new", "New", ItemKind::Folder);
    w.update().await.unwrap();
    w.mv("My Drive/Old/a.txt", "My Drive/New/a.txt").await;

    w.finish().await;

    assert!(w.has("/Docs/a.txt"));
    assert!(w.has("/New/a.txt"));
    assert!(!w.has("/Old/a.txt"));
}

/// Neither may hold the lock the other waits for.
#[tokio::test]
async fn uploading_and_rebuilding_do_not_block_each_other() {
    let w: &'static World = Box::leak(Box::new(offline().await));
    w.set_offline(false);
    let (done, both) = std::sync::mpsc::channel();
    let run = |work: std::pin::Pin<Box<dyn Future<Output = ()> + Send>>| {
        let done = done.clone();
        std::thread::spawn(move || {
            let runtime = tokio::runtime::Builder::new_current_thread().build();
            runtime.unwrap().block_on(work);
            done.send(()).unwrap();
        });
    };
    run(Box::pin(async {
        for _ in 0..300 {
            let old = SystemTime::now() - REBUILD_INTERVAL;
            w.index.set_built(&w.account.id, old);
            w.update().await.unwrap();
        }
    }));
    run(Box::pin(async {
        for n in 0..300 {
            w.mkdir(&format!("My Drive/d{n}")).await;
            w.write(&format!("My Drive/d{n}/f.txt"), "f").await;
            w.fs().upload_pending(Uploads::All).await;
            w.send().await.unwrap();
        }
    }));
    for _ in 0..2 {
        both.recv_timeout(Duration::from_secs(60)).expect("stuck");
    }
}

/// Drive says for some seconds more that it is in the trash.
#[tokio::test]
async fn what_is_in_a_folder_just_restored_can_be_changed() {
    let w = offline().await;
    w.set_offline(false);
    let token = w.tokens.access_token(&w.account).await.unwrap();
    w.fake().remove("docs");
    let docs = DriveItemId::new("docs");
    w.fake().restore(&token, &docs).await.unwrap();

    w.mv("My Drive/Docs/a.txt", "My Drive/Docs/b.txt").await;

    assert_eq!(w.finish().await, [""; 0]);
    assert!(w.has("/Docs/b.txt"));
}

#[tokio::test]
async fn it_shows_whether_anything_in_the_index_changed() {
    let w = offline().await;
    w.set_offline(false);
    w.update().await.unwrap();
    let mut before = w.drive.changes();
    let mut changed = || std::mem::replace(&mut before, w.drive.changes()) != before;

    w.update().await.unwrap();
    assert!(!changed(), "nothing happened");

    w.fake().rename("a", "elsewhere.txt");
    w.update().await.unwrap();
    assert!(changed());

    w.mv("My Drive/Docs/elsewhere.txt", "My Drive/Docs/here.txt")
        .await;
    assert!(changed());
}

#[tokio::test]
async fn a_folder_changed_here_shows_the_same_once_listed_again() {
    let w = world(Duration::from_secs(60));
    w.update().await.unwrap();
    let docs = w.path(&["My Drive", "Docs"]).await.attr.id;
    let fs = w.fs();
    let sub = fs.mkdir(docs, "Sub").await.unwrap().attr.id;
    fs.list(docs).await.unwrap();
    fs.list(sub).await.unwrap();

    for step in 0..9 {
        match step {
            0 => drop(fs.create(docs, "new.txt").await.unwrap()),
            1 => drop(fs.mkdir(docs, "Aaa").await.unwrap()),
            2 => fs.rename(docs, "new.txt", docs, "zz.txt").await.unwrap(),
            3 => fs.rename(docs, "zz.txt", sub, "new.txt").await.unwrap(),
            4 => fs.rename(docs, "a.txt", docs, "b.txt").await.unwrap(),
            // Over another one.
            5 => fs.rename(sub, "new.txt", docs, "b.txt").await.unwrap(),
            6 => fs.rename(docs, "b.txt", sub, "b.txt").await.unwrap(),
            7 => fs.rmdir(docs, "Aaa").await.unwrap(),
            _ => fs.unlink(sub, "b.txt").await.unwrap(),
        }
        let now = [fs.list(docs).await.unwrap(), fs.list(sub).await.unwrap()];
        w.state.table().invalidate_all();
        let again = [fs.list(docs).await.unwrap(), fs.list(sub).await.unwrap()];
        for (now, again) in now.iter().zip(&again) {
            assert_eq!(names(now), names(again), "step {step}");
            let ids = |all: &[Entry]| all.iter().map(|e| e.attr.id).collect::<Vec<_>>();
            assert_eq!(ids(now), ids(again), "step {step}");
        }
    }
}

#[tokio::test]
async fn a_folder_is_not_removed_before_what_went_through_it_arrived() {
    let w = offline().await;
    w.mkdir("My Drive/New").await;
    let b = w.dir("My Drive/Old/b.txt").await;
    w.open(b, true).await;
    w.fs().write(b, 0, b"edited").unwrap();
    w.fs().release(b).unwrap();
    w.set_offline(false);
    w.send().await.unwrap();
    w.mv("My Drive/Old/b.txt", "My Drive/New/b.txt").await;
    w.to_trash("My Drive/New/b.txt").await;
    let my_drive = w.dir("My Drive").await;
    w.fs().rmdir(my_drive, "New").await.unwrap();

    // Several are sent at once.
    w.fake().jitter.store(3, Ordering::Relaxed);
    let changes = SendChanges::new(&w.tokens, &w.drive, &w.state);
    let (one, two) = tokio::join!(changes.next(&w.account), changes.next(&w.account));

    assert_eq!(one.unwrap().unwrap().undone.len(), 0);
    assert!(two.is_none(), "sent before the file arrived there");
    w.fake().jitter.store(0, Ordering::Relaxed);
    assert_eq!(w.finish().await, [""; 0]);
    assert!(!w.has("/New") && !w.has("/Old/b.txt"));
}
