use std::collections::HashMap;
use std::path::PathBuf;
use std::time::{Duration, SystemTime};

use astradrive_domain::{Account, DriveItem, DriveItemId, DriveKind, ItemKind};
use md5::{Digest, Md5};

use super::names;
use crate::ports::{
    AccessToken, Activity, ActivityLog, Authenticator, CredentialStore, DriveIndex, DriveService,
    FileReader, Keep, PortError, SettingsRepository, Trashed, UploadTarget, What,
};
use crate::streaming::{hex, version_of};
use crate::{AppError, TokenProvider};

/// This many alike in a row become one line.
const MANY: usize = 4;
/// Unless there is a longer pause between them.
const PAUSE: Duration = Duration::from_secs(10 * 60);
/// Downloaded at once when one version replaces the other.
const PIECE: u64 = 8 << 20;

/// Something that happened, or many alike that happened together.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Line {
    /// The last of them.
    pub activity: Activity,
    /// How many more there were.
    pub others: usize,
    /// Name of the folder they are in; `None` if it is gone.
    pub folder: Option<String>,
}

/// A file changed in two places, and kept twice.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Conflict {
    pub seq: i64,
    pub at: SystemTime,
    /// The copy with what was saved on this computer.
    pub mine: DriveItem,
    /// The file itself, as it was changed elsewhere.
    pub drives: DriveItem,
    pub folder: Option<String>,
}

/// What happened in an account's Drive, and what the user decides about it.
pub struct Activities<'a, A, C, D> {
    tokens: &'a TokenProvider<A, C>,
    drive: &'a D,
    settings: &'a dyn SettingsRepository,
    index: &'a dyn DriveIndex,
    log: &'a dyn ActivityLog,
}

impl<'a, A, C, D> Activities<'a, A, C, D>
where
    A: Authenticator,
    C: CredentialStore,
    D: DriveService,
{
    pub fn new(
        tokens: &'a TokenProvider<A, C>,
        drive: &'a D,
        settings: &'a dyn SettingsRepository,
        index: &'a dyn DriveIndex,
        log: &'a dyn ActivityLog,
    ) -> Self {
        Self {
            tokens,
            drive,
            settings,
            index,
            log,
        }
    }

    /// Newest first, at most `limit` lines. Conflicts to decide are not in it.
    pub fn recent(&self, account: &Account, limit: usize) -> Result<Vec<Line>, AppError> {
        let all = self.log.recent(&account.id, usize::MAX);
        let mut all = all.map_err(AppError::Storage)?;
        all.retain(|a| !matches!(a.happened.what, What::Conflict { kept: None, .. }));
        let mut folders = Folders::default();
        together(&all)
            .into_iter()
            .take(limit)
            .map(|(activity, others)| {
                let folder = self.folder(account, activity.happened.folder.as_ref(), &mut folders);
                Ok(Line {
                    folder: folder.map_err(AppError::Storage)?,
                    activity: activity.clone(),
                    others,
                })
            })
            .collect()
    }

    /// Those still to be decided. Where one of both was deleted, moved to the
    /// trash or is unknown, there is nothing to decide.
    pub fn conflicts(&self, account: &Account) -> Result<Vec<Conflict>, AppError> {
        self.open_conflicts(account).map_err(AppError::Storage)
    }

    fn open_conflicts(&self, account: &Account) -> Result<Vec<Conflict>, PortError> {
        let mut folders = Folders::default();
        let settings = self.settings.load()?;
        let mut conflicts = Vec::new();
        for Activity { seq, at, happened } in self.log.conflicts(&account.id)? {
            let What::Conflict { with, .. } = &happened.what else {
                continue;
            };
            let mine = self.index.item(&account.id, &happened.id)?;
            let drives = self.index.item(&account.id, with)?;
            if let (Some(mine), Some(drives)) = (mine, drives)
                // The index still has what is in a deleted folder.
                && names::path_of(self.index, &account.id, &settings, &mine.id)?.is_some()
                && names::path_of(self.index, &account.id, &settings, &drives.id)?.is_some()
            {
                conflicts.push(Conflict {
                    seq,
                    at,
                    folder: self.folder(account, drives.parents.first(), &mut folders)?,
                    mine,
                    drives,
                });
            }
        }
        Ok(conflicts)
    }

    /// Where an item is inside the account's folder, if it is.
    pub fn path(&self, account: &Account, id: &DriveItemId) -> Result<Option<PathBuf>, AppError> {
        let settings = self.settings.load().map_err(AppError::Storage)?;
        names::path_of(self.index, &account.id, &settings, id).map_err(AppError::Storage)
    }

    /// Ends a conflict. Nothing is lost by it: the copy goes to the trash, and
    /// what a file held before stays in its version history in Drive. Refused
    /// if one of both is not as the user saw it.
    pub async fn decide(
        &self,
        account: &Account,
        conflict: &Conflict,
        keep: Keep,
    ) -> Result<(), AppError> {
        let mut done = self.carry_out(account, conflict, keep).await;
        if self.tokens.refused(account, &done) {
            done = self.carry_out(account, conflict, keep).await;
        }
        done?;
        self.log
            .decide(&account.id, conflict.seq, keep, SystemTime::now())
            .map_err(AppError::Storage)
    }

    async fn carry_out(
        &self,
        account: &Account,
        Conflict { mine, drives, .. }: &Conflict,
        keep: Keep,
    ) -> Result<(), AppError> {
        if keep == Keep::Both {
            return Ok(());
        }
        let token = self.tokens.access_token(account).await?;
        let mine_there = self.is_there(&token, mine).await?;
        let drives_there = self.is_there(&token, drives).await?;
        match (keep, mine_there, drives_there) {
            (Keep::Mine, false, _) | (Keep::Drives, _, false) => {
                return Err(AppError::ChangedAgain);
            }
            // The copy is all there is: it takes the place of the file.
            (Keep::Mine, true, false) => {
                let named = self
                    .drive
                    .move_item(&token, &mine.id, None, None, &drives.name);
                return named.await.map(|_| ()).map_err(AppError::Drive);
            }
            (Keep::Mine, true, true) => self.replace(&token, drives, mine).await?,
            _ if !mine_there => return Ok(()),
            _ => {}
        }
        let trashed = self.drive.trash(&token, &mine.id).await;
        trashed.map_err(AppError::Drive)
    }

    /// Whether an item is in Drive and not in the trash. An error if it holds
    /// something else than expected.
    async fn is_there(&self, token: &AccessToken, item: &DriveItem) -> Result<bool, AppError> {
        match self.drive.look(token, &item.id).await {
            Ok((now, Trashed::No)) if version_of(&now) == version_of(item) => Ok(true),
            Ok((_, Trashed::No)) => Err(AppError::ChangedAgain),
            Ok(_) => Ok(false),
            Err(e) if e.is_not_found() => Ok(false),
            Err(e) => Err(AppError::Drive(e)),
        }
    }

    /// Gives `file` the content of `by`, as a new version: links to it, and
    /// who it is shared with, stay.
    async fn replace(
        &self,
        token: &AccessToken,
        file: &DriveItem,
        by: &DriveItem,
    ) -> Result<(), AppError> {
        let ItemKind::File { size, .. } = by.kind else {
            return Err(AppError::ChangedAgain);
        };
        let version = version_of(by);
        if version_of(file) == version {
            return Ok(());
        }
        let mut content = Content {
            drive: self.drive,
            token,
            id: &by.id,
            size,
            version: &version,
            fetched: 0,
            hash: Md5::new(),
            piece: Vec::new(),
            read: 0,
        };
        let target = UploadTarget::Existing(&file.id);
        let sent = self
            .drive
            .upload(token, target, size, by.modified, &mut content)
            .await
            .map_err(AppError::Drive)?;
        if version_of(&sent) != version {
            return Err(AppError::Drive(PortError::new(
                "Drive received something else than was sent",
            )));
        }
        Ok(())
    }

    fn folder(
        &self,
        account: &Account,
        id: Option<&DriveItemId>,
        known: &mut Folders,
    ) -> Result<Option<String>, PortError> {
        let Some(id) = id else { return Ok(None) };
        if known.is_empty() {
            let settings = self.settings.load()?;
            for drive in self.index.drives(&account.id)? {
                let name = match drive.kind {
                    DriveKind::MyDrive => settings.my_drive_folder.clone(),
                    DriveKind::Shared { name } => name,
                };
                known.insert(drive.root, Some(name));
            }
        }
        if let Some(name) = known.get(id) {
            return Ok(name.clone());
        }
        let name = self.index.item(&account.id, id)?.map(|item| item.name);
        known.insert(id.clone(), name.clone());
        Ok(name)
    }
}

type Folders = HashMap<DriveItemId, Option<String>>;

/// Puts many alike in a row together: the last one, and how many more.
fn together(all: &[Activity]) -> Vec<(&Activity, usize)> {
    let alike = |a: &Activity, b: &Activity| {
        let (one, other) = (&a.happened, &b.happened);
        one.what == other.what
            && one.place == other.place
            && one.folder == other.folder
            && !matches!(one.what, What::Conflict { .. } | What::Refused(_))
            // Newest first.
            && a.at.duration_since(b.at).is_ok_and(|pause| pause <= PAUSE)
    };
    let mut lines = Vec::new();
    for run in all.chunk_by(alike) {
        if run.len() >= MANY {
            lines.push((&run[0], run.len() - 1));
        } else {
            lines.extend(run.iter().map(|a| (a, 0)));
        }
    }
    lines
}

/// Reads a file from Drive to upload it again. Fails before handing over the
/// last piece if it is not the version expected.
struct Content<'a, D> {
    drive: &'a D,
    token: &'a AccessToken,
    id: &'a DriveItemId,
    size: u64,
    version: &'a str,
    fetched: u64,
    hash: Md5,
    piece: Vec<u8>,
    /// How much of `piece` was handed over.
    read: usize,
}

impl<D: DriveService> FileReader for Content<'_, D> {
    async fn read(&mut self, buf: &mut [u8]) -> Result<usize, PortError> {
        if self.read == self.piece.len() && self.fetched < self.size {
            let len = PIECE.min(self.size - self.fetched);
            let piece = self
                .drive
                .download_range(self.token, self.id, self.fetched, len)
                .await?;
            self.hash.update(&piece);
            self.fetched += piece.len() as u64;
            let whole = self.fetched == self.size;
            if piece.len() as u64 != len || (whole && hex(self.hash.clone()) != self.version) {
                return Err(PortError::new("the file changed in Drive meanwhile"));
            }
            (self.piece, self.read) = (piece, 0);
        }
        let left = &self.piece[self.read..];
        let count = left.len().min(buf.len());
        buf[..count].copy_from_slice(&left[..count]);
        self.read += count;
        Ok(count)
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;
    use std::sync::atomic::Ordering;

    use astradrive_domain::AccountId;

    use super::*;
    use crate::ports::{Happened, ItemChange, Place};
    use crate::use_cases::fakes::{
        FakeAuth, FakeDrive, InMemoryCredentials, InMemoryIndex, InMemorySettings, account,
    };

    #[derive(Default)]
    struct Log(Mutex<Vec<Activity>>);

    impl ActivityLog for Log {
        fn add(&self, _: &AccountId, new: &[Happened], at: SystemTime) -> Result<(), PortError> {
            let mut all = self.0.lock().unwrap();
            for happened in new {
                let seq = all.len() as i64;
                let happened = happened.clone();
                all.insert(0, Activity { seq, at, happened });
            }
            Ok(())
        }
        fn recent(&self, _: &AccountId, limit: usize) -> Result<Vec<Activity>, PortError> {
            Ok(self.0.lock().unwrap().iter().take(limit).cloned().collect())
        }
        fn conflicts(&self, _: &AccountId) -> Result<Vec<Activity>, PortError> {
            let open = |a: &&Activity| matches!(a.happened.what, What::Conflict { kept: None, .. });
            Ok(self
                .0
                .lock()
                .unwrap()
                .iter()
                .filter(open)
                .cloned()
                .collect())
        }
        fn decide(
            &self,
            _: &AccountId,
            conflict: i64,
            keep: Keep,
            _: SystemTime,
        ) -> Result<(), PortError> {
            for one in self.0.lock().unwrap().iter_mut() {
                if let What::Conflict { kept, .. } = &mut one.happened.what
                    && one.seq == conflict
                {
                    *kept = Some(keep);
                }
            }
            Ok(())
        }
    }

    struct World {
        ana: Account,
        tokens: TokenProvider<FakeAuth, InMemoryCredentials>,
        drive: FakeDrive,
        settings: InMemorySettings,
        index: InMemoryIndex,
        log: Log,
    }

    const MINE: &str = "saved here";
    const DRIVES: &str = "changed elsewhere";

    /// A file changed in two places.
    async fn world() -> World {
        let ana = account("1", "ana@x.com");
        let w = World {
            tokens: TokenProvider::new(
                FakeAuth::default(),
                InMemoryCredentials::with_token("1", FakeAuth::REFRESH_TOKEN),
            ),
            drive: FakeDrive::new(ana.clone())
                .with_folder("root", "docs", "Docs")
                .with_content("docs", "a", "a.txt", DRIVES)
                .with_content("docs", "copy", "a (conflict copy).txt", MINE),
            settings: InMemorySettings::default(),
            index: InMemoryIndex::default(),
            log: Log::default(),
            ana,
        };
        w.look().await;
        let copy = w.index.item(&w.ana.id, &DriveItemId::new("copy")).unwrap();
        let conflict = What::Conflict {
            with: DriveItemId::new("a"),
            kept: None,
        };
        let conflict = Happened::to(&copy.unwrap(), Place::Here, conflict);
        w.log
            .add(&w.ana.id, &[conflict], SystemTime::now())
            .unwrap();
        w
    }

    impl World {
        fn activities(&self) -> Activities<'_, FakeAuth, InMemoryCredentials, FakeDrive> {
            Activities::new(
                &self.tokens,
                &self.drive,
                &self.settings,
                &self.index,
                &self.log,
            )
        }

        /// Brings the index up to date.
        async fn look(&self) {
            let token = AccessToken::new(FakeAuth::ACCESS_TOKEN);
            let drives = self.drive.drives(&token).await.unwrap();
            let items = self.drive.items_in(&token, &drives[0]).await.unwrap();
            self.index
                .rebuild(&self.ana.id, &drives, &items, "1", SystemTime::now())
                .unwrap();
        }

        fn conflict(&self) -> Conflict {
            self.activities().conflicts(&self.ana).unwrap().remove(0)
        }

        async fn decide(&self, keep: Keep) -> Result<(), AppError> {
            let conflict = self.conflict();
            self.activities().decide(&self.ana, &conflict, keep).await
        }

        fn open(&self) -> usize {
            self.log.conflicts(&self.ana.id).unwrap().len()
        }
    }

    #[tokio::test]
    async fn keeping_mine_makes_it_a_new_version_of_the_same_file() {
        let w = world().await;
        let conflict = w.conflict();
        assert_eq!(conflict.drives.name, "a.txt");
        assert_eq!(conflict.folder.as_deref(), Some("Docs"));

        w.decide(Keep::Mine).await.unwrap();

        assert_eq!(w.drive.content("a").as_deref(), Some(MINE));
        assert_eq!(w.drive.trashed(), ["copy"]);
        assert_eq!(w.open(), 0);
        let line = &w.activities().recent(&w.ana, 10).unwrap()[0];
        assert!(matches!(
            line.activity.happened.what,
            What::Conflict {
                kept: Some(Keep::Mine),
                ..
            }
        ));
    }

    #[tokio::test]
    async fn keeping_drives_only_trashes_the_copy() {
        let w = world().await;
        w.decide(Keep::Drives).await.unwrap();
        assert_eq!(w.drive.content("a").as_deref(), Some(DRIVES));
        assert_eq!(w.drive.trashed(), ["copy"]);
        assert_eq!(w.drive.uploads.load(Ordering::Relaxed), 0);
        assert_eq!(w.open(), 0);
    }

    #[tokio::test]
    async fn keeping_both_changes_nothing_even_without_internet() {
        let w = world().await;
        w.drive.offline.store(true, Ordering::Relaxed);
        w.decide(Keep::Both).await.unwrap();
        assert!(w.drive.trashed().is_empty());
        assert_eq!(w.open(), 0);
    }

    #[tokio::test]
    async fn nothing_is_decided_about_what_the_user_has_not_seen() {
        for (changed, keep) in [
            ("a", Keep::Mine),
            ("a", Keep::Drives),
            ("copy", Keep::Mine),
            ("copy", Keep::Drives),
        ] {
            let w = world().await;
            w.drive.set_content(changed, "newer");
            let refused = w.decide(keep).await;
            assert!(matches!(refused, Err(AppError::ChangedAgain)), "{changed}");
            assert_eq!(w.drive.content(changed).as_deref(), Some("newer"));
            assert!(w.drive.trashed().is_empty());
            assert_eq!(w.open(), 1);

            // Seen now.
            w.look().await;
            w.decide(keep).await.unwrap();
            assert_eq!(w.open(), 0);
        }
    }

    #[tokio::test]
    async fn what_fails_leaves_both_and_can_be_tried_again() {
        let w = world().await;
        w.drive.offline.store(true, Ordering::Relaxed);
        assert!(w.decide(Keep::Mine).await.unwrap_err().is_unreachable());
        w.drive.offline.store(false, Ordering::Relaxed);
        w.drive.fail_uploads.store(true, Ordering::Relaxed);
        assert!(w.decide(Keep::Mine).await.is_err());
        w.drive.fail_uploads.store(false, Ordering::Relaxed);

        // It arrives as something else.
        w.drive.garble.store(1, Ordering::Relaxed);
        assert!(w.decide(Keep::Mine).await.is_err());
        assert_eq!(w.drive.content("copy").as_deref(), Some(MINE));
        assert!(w.drive.trashed().is_empty());
        assert_eq!(w.open(), 1);
        w.look().await;
        w.decide(Keep::Mine).await.unwrap();
        assert_eq!(w.drive.content("a").as_deref(), Some(MINE));

        // Without an answer: it is there all the same.
        let w = world().await;
        w.drive.lose_answers.store(1, Ordering::Relaxed);
        assert!(w.decide(Keep::Mine).await.is_err());
        w.look().await;
        w.decide(Keep::Mine).await.unwrap();
        assert_eq!(w.drive.uploads.load(Ordering::Relaxed), 1);
        assert_eq!(w.drive.trashed(), ["copy"]);
    }

    #[tokio::test]
    async fn once_one_of_both_is_gone_there_is_nothing_to_decide() {
        let w = world().await;
        let before = w.conflict();
        w.drive.remove("a");
        // Not known here yet: the copy takes its place.
        w.activities()
            .decide(&w.ana, &before, Keep::Mine)
            .await
            .unwrap();
        assert!(
            w.drive
                .find("docs", "a.txt")
                .is_some_and(|i| i.id.as_str() == "copy")
        );

        let w = world().await;
        let before = w.conflict();
        w.drive.remove("a");
        let refused = w.activities().decide(&w.ana, &before, Keep::Drives).await;
        assert!(matches!(refused, Err(AppError::ChangedAgain)));
        assert!(w.drive.has("copy"));
        let gone = [ItemChange::Removed(DriveItemId::new("a"))];
        w.index.apply(&w.ana.id, &gone, None).unwrap();
        assert!(w.activities().conflicts(&w.ana).unwrap().is_empty());

        // Or both are, with their folder.
        let w = world().await;
        w.conflict();
        let gone = [ItemChange::Removed(DriveItemId::new("docs"))];
        w.index.apply(&w.ana.id, &gone, None).unwrap();
        assert!(w.activities().conflicts(&w.ana).unwrap().is_empty());
    }

    #[tokio::test]
    async fn an_expired_token_is_asked_for_again() {
        let w = world().await;
        w.drive.expired.store(true, Ordering::Relaxed);
        assert!(w.decide(Keep::Drives).await.is_err());
        assert_eq!(w.tokens.auth().refresh_count(), 2);
    }

    #[tokio::test]
    async fn finds_where_items_are_on_this_computer() {
        let w = world().await;
        w.drive.add_content("docs", "a2", "a.txt", "same name");
        w.drive.add_shared_drive("team", "Team");
        w.drive.add_content("team", "t", "t.txt", "shared");
        w.look().await;
        let path = |id: &str| {
            let path = w.activities().path(&w.ana, &DriveItemId::new(id)).unwrap();
            path.map(|p| p.display().to_string())
        };
        assert_eq!(path("a").as_deref(), Some("My Drive/Docs/a.txt"));
        assert_eq!(path("a2").as_deref(), Some("My Drive/Docs/a (2).txt"));
        assert_eq!(path("t").as_deref(), Some("Shared drives/Team/t.txt"));
        assert_eq!(path("root").as_deref(), Some("My Drive"));
        assert_eq!(path("nope"), None);
    }

    #[tokio::test]
    async fn many_alike_become_one_line() {
        let w = world().await;
        let start = SystemTime::now();
        let file = |n: usize, what: What| Happened {
            id: DriveItemId::new(format!("{n}")),
            name: format!("{n}.jpg"),
            is_folder: false,
            folder: Some(DriveItemId::new(if n < 100 { "docs" } else { "root" })),
            place: Place::Drive,
            what,
        };
        let add = |minute: u64, happened: Happened| {
            let at = start + Duration::from_secs(minute * 60);
            w.log.add(&w.ana.id, &[happened], at).unwrap();
        };
        for n in 0..20 {
            add(n as u64, file(n, What::Added));
        }
        add(40, file(20, What::Added));
        add(41, file(21, What::Edited));
        for n in 100..103 {
            add(42, file(n, What::Edited));
        }

        let lines = w.activities().recent(&w.ana, 10).unwrap();
        let lines: Vec<_> = lines
            .iter()
            .map(|l| {
                let name = l.activity.happened.name.as_str();
                (name, l.others, l.folder.as_deref().unwrap_or_default())
            })
            .collect();
        assert_eq!(
            lines,
            [
                ("102.jpg", 0, "My Drive"),
                ("101.jpg", 0, "My Drive"),
                ("100.jpg", 0, "My Drive"),
                ("21.jpg", 0, "Docs"),
                ("20.jpg", 0, "Docs"),
                ("19.jpg", 19, "Docs"),
            ]
        );
        assert_eq!(w.activities().recent(&w.ana, 2).unwrap().len(), 2);
    }
}
