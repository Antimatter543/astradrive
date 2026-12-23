use std::collections::{BTreeMap, HashMap, HashSet};
use std::ops::Range;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::{Duration, SystemTime};

use md5::{Digest, Md5};

use astradrive_domain::{
    Account, AccountId, Capabilities, Drive, DriveItem, DriveItemId, DriveKind, Email, ItemKind,
    Settings, StorageQuota, TrashedItem,
};

use crate::ports::{
    AccessGrant, AccessToken, AccountRepository, Authenticator, AuthorizedTokens, BlockCache,
    BlockKey, ChangedItems, CredentialStore, DriveAccountInfo, DriveIndex, DriveService,
    FileReader, IndexStatus, ItemChange, PendingAuthorization, PortError, QueuedChange,
    RefreshToken, SettingsRepository, StagedFile, StagingArea, Trashed, UploadTarget,
};

#[derive(Default)]
pub struct InMemoryAccounts(Mutex<Vec<Account>>);

impl InMemoryAccounts {
    pub fn with(accounts: impl IntoIterator<Item = Account>) -> Self {
        Self(Mutex::new(accounts.into_iter().collect()))
    }
}

impl AccountRepository for InMemoryAccounts {
    fn list(&self) -> Result<Vec<Account>, PortError> {
        Ok(self.0.lock().unwrap().clone())
    }

    fn find_by_email(&self, email: &Email) -> Result<Option<Account>, PortError> {
        Ok(self
            .0
            .lock()
            .unwrap()
            .iter()
            .find(|a| &a.email == email)
            .cloned())
    }

    fn save(&self, account: &Account) -> Result<(), PortError> {
        let mut accounts = self.0.lock().unwrap();
        match accounts.iter_mut().find(|a| a.id == account.id) {
            Some(existing) => *existing = account.clone(),
            None => accounts.push(account.clone()),
        }
        Ok(())
    }

    fn remove(&self, id: &AccountId) -> Result<(), PortError> {
        self.0.lock().unwrap().retain(|a| &a.id != id);
        Ok(())
    }
}

pub struct InMemorySettings(Mutex<Settings>);

impl Default for InMemorySettings {
    fn default() -> Self {
        Self(Mutex::new(Settings {
            sync_root: "/home/ana/GoogleDrive".into(),
            my_drive_folder: "My Drive".into(),
            shared_drives_folder: "Shared drives".into(),
            poll_interval_secs: Settings::DEFAULT_POLL_INTERVAL_SECS,
            notifications: true,
            offline: BTreeMap::new(),
            cache_limit: Settings::DEFAULT_CACHE_LIMIT,
        }))
    }
}

impl InMemorySettings {
    pub fn update(&self, change: impl FnOnce(&mut Settings)) {
        change(&mut self.0.lock().unwrap());
    }
}

impl SettingsRepository for InMemorySettings {
    fn load(&self) -> Result<Settings, PortError> {
        Ok(self.0.lock().unwrap().clone())
    }

    fn save(&self, settings: &Settings) -> Result<(), PortError> {
        *self.0.lock().unwrap() = settings.clone();
        Ok(())
    }
}

#[derive(Default)]
pub struct InMemoryCredentials(Mutex<HashMap<AccountId, RefreshToken>>);

impl InMemoryCredentials {
    pub fn with_token(id: &str, token: &str) -> Self {
        Self(Mutex::new(HashMap::from([(
            AccountId::new(id),
            RefreshToken::new(token),
        )])))
    }

    pub fn token(&self, id: &str) -> Option<RefreshToken> {
        self.0.lock().unwrap().get(&AccountId::new(id)).cloned()
    }

    pub fn is_empty(&self) -> bool {
        self.0.lock().unwrap().is_empty()
    }
}

impl CredentialStore for InMemoryCredentials {
    async fn store(&self, account: &AccountId, token: &RefreshToken) -> Result<(), PortError> {
        self.0
            .lock()
            .unwrap()
            .insert(account.clone(), token.clone());
        Ok(())
    }

    async fn load(&self, account: &AccountId) -> Result<Option<RefreshToken>, PortError> {
        Ok(self.0.lock().unwrap().get(account).cloned())
    }

    async fn delete(&self, account: &AccountId) -> Result<(), PortError> {
        self.0.lock().unwrap().remove(account);
        Ok(())
    }
}

/// Signs in immediately, always with the same tokens. Counts refreshes.
#[derive(Default)]
pub struct FakeAuth {
    refreshes: AtomicUsize,
    /// Refresh tokens revoked so far.
    pub revoked: Mutex<Vec<RefreshToken>>,
    /// Makes revoking fail, as when offline.
    pub fail_revoke: std::sync::atomic::AtomicBool,
}

pub struct FakePending;

impl FakeAuth {
    pub const URL: &str = "https://accounts.example/sign-in";
    pub const REFRESH_TOKEN: &str = "refresh";
    pub const ACCESS_TOKEN: &str = "access";

    pub fn refresh_count(&self) -> usize {
        self.refreshes.load(Ordering::Relaxed)
    }
}

impl PendingAuthorization for FakePending {
    fn url(&self) -> &str {
        FakeAuth::URL
    }
}

impl Authenticator for FakeAuth {
    type Pending = FakePending;

    async fn start(&self) -> Result<FakePending, PortError> {
        Ok(FakePending)
    }

    async fn finish(&self, _: FakePending) -> Result<AuthorizedTokens, PortError> {
        Ok(AuthorizedTokens {
            access: AccessToken::new(Self::ACCESS_TOKEN),
            refresh: RefreshToken::new(Self::REFRESH_TOKEN),
        })
    }

    async fn refresh(&self, token: &RefreshToken) -> Result<AccessGrant, PortError> {
        self.refreshes.fetch_add(1, Ordering::Relaxed);
        if token.secret() == Self::REFRESH_TOKEN {
            Ok(AccessGrant {
                token: AccessToken::new(Self::ACCESS_TOKEN),
                expires_in: Duration::from_secs(3600),
            })
        } else {
            Err(PortError::new("unknown refresh token"))
        }
    }

    async fn revoke(&self, token: &RefreshToken) -> Result<(), PortError> {
        if self.fail_revoke.load(Ordering::Relaxed) {
            return Err(PortError::unreachable("offline"));
        }
        self.revoked.lock().unwrap().push(token.clone());
        Ok(())
    }
}

/// A Drive with one account, a My Drive with root id `root`, and items added
/// with the `with_*` builders. Only accepts [`FakeAuth::ACCESS_TOKEN`].
pub struct FakeDrive {
    account: Account,
    inner: Mutex<DriveState>,
    pub changes_calls: AtomicUsize,
    /// Calls to `children`, to check which listings ask Drive.
    pub children_calls: AtomicUsize,
    /// Calls to `download_range`, to check what reads actually fetch.
    pub range_calls: AtomicUsize,
    /// Makes every upload fail, as when offline.
    pub fail_uploads: std::sync::atomic::AtomicBool,
    /// Uploads that reached Drive.
    pub uploads: AtomicUsize,
    /// Makes uploads also pause before reading the content, as a resumable
    /// upload first waits for Drive to open its session.
    pub slow_sessions: std::sync::atomic::AtomicBool,
    /// Extra pauses the next upload makes once its content is read, as when
    /// Drive is slow to answer it.
    pub next_upload_lag: AtomicUsize,
    /// No internet: every request fails as unreachable.
    pub offline: std::sync::atomic::AtomicBool,
    /// This many uploads reach Drive but their answer never arrives.
    pub lose_answers: AtomicUsize,
    /// Uploads bigger than this break off midway, as unreachable.
    pub breaks_above: AtomicUsize,
    /// This many uploads arrive as something else than was sent.
    pub garble: AtomicUsize,
    /// Pauses before the next upload's content is read, as sending a large
    /// file takes long.
    pub next_session_lag: AtomicUsize,
    /// Pauses before the change feed and listings of whole drives arrive,
    /// which tell how things were when asked.
    pub feed_lag: AtomicUsize,
    /// The access token is not accepted.
    pub expired: std::sync::atomic::AtomicBool,
    /// Looking at an item works this many times more.
    pub fail_looks_after: AtomicUsize,
    /// Seed for random pauses before and after every request; 0: none.
    pub jitter: AtomicUsize,
    /// Drive does not tell yet that what is in a trashed folder is trashed.
    pub just_trashed: AtomicBool,
}

#[derive(Default)]
struct DriveState {
    items: BTreeMap<DriveItemId, DriveItem>,
    contents: BTreeMap<DriveItemId, Vec<u8>>,
    /// Folders whose listing fails, to simulate API errors.
    failing: HashSet<DriveItemId>,
    clock: u64,
    /// Bumped by every change, like Drive's change feed position.
    version: u64,
    next_id: u64,
    trashed: Vec<DriveItemId>,
    /// Trashed items, by the item the user trashed: everything hidden with it.
    bin: BTreeMap<DriveItemId, (SystemTime, Vec<DriveItem>)>,
    removed_from_my_drive: Vec<DriveItemId>,
    /// How many times more items out of a trashed folder still say to be in
    /// the trash, as they do for some seconds.
    stale: BTreeMap<DriveItemId, usize>,
    /// Restored along with a folder around them, also what was trashed before
    /// it.
    back_with_folder: HashSet<DriveItemId>,
    /// Shared drives: (root id, name).
    shared_drives: Vec<(DriveItemId, String)>,
    /// A shared drive was added since the change feed was last read.
    drives_changed: bool,
}

impl DriveState {
    fn tick(&mut self) -> SystemTime {
        self.clock += 1;
        self.version += 1;
        SystemTime::UNIX_EPOCH + Duration::from_secs(self.clock)
    }

    fn item_mut(&mut self, id: &str) -> &mut DriveItem {
        self.version += 1;
        self.items
            .get_mut(&DriveItemId::new(id))
            .expect("no such item")
    }

    fn new_id(&mut self) -> DriveItemId {
        self.next_id += 1;
        DriveItemId::new(format!("new-{}", self.next_id))
    }

    /// Hides an item and everything inside it, as the trash does, and keeps
    /// them in the bin.
    fn hide(&mut self, id: &DriveItemId) {
        let mut hidden = Vec::new();
        self.collect(id, &mut hidden);
        let at = self.tick();
        self.bin.insert(id.clone(), (at, hidden));
    }

    fn collect(&mut self, id: &DriveItemId, hidden: &mut Vec<DriveItem>) {
        let children: Vec<DriveItemId> = self
            .items
            .values()
            .filter(|i| i.parents.contains(id))
            .map(|i| i.id.clone())
            .collect();
        for child in children {
            self.collect(&child, hidden);
        }
        hidden.extend(self.items.remove(id));
    }
}

pub fn md5_hex(content: &[u8]) -> String {
    Md5::digest(content)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

fn file_kind(content: &[u8]) -> ItemKind {
    ItemKind::File {
        size: content.len() as u64,
        md5: Some(md5_hex(content)),
    }
}

impl FakeDrive {
    pub const QUOTA: StorageQuota = StorageQuota {
        usage: 5,
        limit: Some(15),
    };

    pub fn new(account: Account) -> Self {
        let root = DriveItem {
            id: DriveItemId::new("root"),
            name: "My Drive".into(),
            kind: ItemKind::Folder,
            modified: SystemTime::UNIX_EPOCH,
            parents: vec![],
            capabilities: Capabilities::default(),
        };
        let mut state = DriveState::default();
        state.items.insert(root.id.clone(), root);
        Self {
            account,
            inner: Mutex::new(state),
            changes_calls: AtomicUsize::new(0),
            children_calls: AtomicUsize::new(0),
            range_calls: AtomicUsize::new(0),
            fail_uploads: std::sync::atomic::AtomicBool::new(false),
            uploads: AtomicUsize::new(0),
            slow_sessions: std::sync::atomic::AtomicBool::new(false),
            next_upload_lag: AtomicUsize::new(0),
            offline: std::sync::atomic::AtomicBool::new(false),
            lose_answers: AtomicUsize::new(0),
            breaks_above: AtomicUsize::new(usize::MAX),
            garble: AtomicUsize::new(0),
            next_session_lag: AtomicUsize::new(0),
            feed_lag: AtomicUsize::new(0),
            expired: std::sync::atomic::AtomicBool::new(false),
            fail_looks_after: AtomicUsize::new(usize::MAX),
            jitter: AtomicUsize::new(0),
            just_trashed: AtomicBool::new(false),
        }
    }

    /// Deletes an item for good, not just to the trash.
    pub fn purge(&self, id: &str) {
        let mut state = self.state();
        state.version += 1;
        state.items.remove(&DriveItemId::new(id));
        state.bin.remove(&DriveItemId::new(id));
    }

    pub async fn pause(&self) {
        let mut r = self.jitter.load(Ordering::Relaxed);
        if r == 0 {
            return;
        }
        r ^= r << 13;
        r ^= r >> 7;
        r ^= r << 17;
        self.jitter.store(r, Ordering::Relaxed);
        for _ in 0..(r >> 9) % 6 {
            tokio::task::yield_now().await;
        }
    }

    /// The user may no longer see a trashed folder: what was in it stays
    /// trashed with it. `unparent`: and does not say what it was in.
    pub fn lose_sight_of(&self, folder: &str, unparent: bool) {
        let folder = DriveItemId::new(folder);
        let mut state = self.state();
        state.version += 1;
        let (at, mut hidden) = state.bin.remove(&folder).unwrap();
        hidden.retain(|i| i.id != folder);
        if unparent {
            for item in &mut hidden {
                item.parents.retain(|p| *p != folder);
            }
        }
        state.bin.insert(DriveItemId::new("unseen"), (at, hidden));
    }

    /// Puts an item in one more folder, as was possible until 2020.
    pub fn also_in(&self, id: &str, folder: &str) {
        let mut state = self.state();
        let parents = &mut state.item_mut(id).parents;
        parents.push(DriveItemId::new(folder));
    }

    /// Items in a folder.
    pub fn inside(&self, folder: &str) -> Vec<DriveItem> {
        let folder = DriveItemId::new(folder);
        let state = self.state();
        let items = state.items.values();
        items
            .filter(|i| i.parents.contains(&folder))
            .cloned()
            .collect()
    }

    /// Every file not in the trash, itself or through a folder it is in, as
    /// (folder, name, content).
    pub fn live_files(&self) -> Vec<(String, String, String)> {
        let state = self.state();
        let live = |mut id: DriveItemId| loop {
            match state.items.get(&id).map(|i| i.parents.first()) {
                None => return false,
                Some(None) => return true,
                Some(Some(parent)) => id = parent.clone(),
            }
        };
        state
            .items
            .values()
            .filter(|i| matches!(i.kind, ItemKind::File { .. }) && live(i.id.clone()))
            .map(|i| {
                let content = state.contents.get(&i.id).cloned().unwrap_or_default();
                (
                    i.parents
                        .first()
                        .map(ToString::to_string)
                        .unwrap_or_default(),
                    i.name.clone(),
                    String::from_utf8_lossy(&content).into_owned(),
                )
            })
            .collect()
    }

    fn state(&self) -> std::sync::MutexGuard<'_, DriveState> {
        self.inner.lock().unwrap()
    }

    pub fn with_item(self, parent: &str, id: &str, name: &str, kind: ItemKind) -> Self {
        self.add_item(parent, id, name, kind);
        self
    }

    pub fn add_item(&self, parent: &str, id: &str, name: &str, kind: ItemKind) {
        {
            let mut state = self.state();
            let modified = state.tick();
            let item = DriveItem {
                id: DriveItemId::new(id),
                name: name.into(),
                kind,
                modified,
                parents: vec![DriveItemId::new(parent)],
                capabilities: Capabilities::default(),
            };
            state.items.insert(item.id.clone(), item);
        }
    }

    pub fn with_folder(self, parent: &str, id: &str, name: &str) -> Self {
        self.with_item(parent, id, name, ItemKind::Folder)
    }

    pub fn with_file(self, parent: &str, id: &str, name: &str) -> Self {
        self.with_content(parent, id, name, name)
    }

    pub fn with_content(self, parent: &str, id: &str, name: &str, content: &str) -> Self {
        self.add_content(parent, id, name, content);
        self
    }

    pub fn add_content(&self, parent: &str, id: &str, name: &str, content: &str) {
        self.add_item(parent, id, name, file_kind(content.as_bytes()));
        self.state()
            .contents
            .insert(DriveItemId::new(id), content.as_bytes().to_vec());
    }

    pub fn set_content(&self, id: &str, content: &str) {
        let mut state = self.state();
        let modified = state.tick();
        let item = state.item_mut(id);
        item.kind = file_kind(content.as_bytes());
        item.modified = modified;
        let id = item.id.clone();
        state.contents.insert(id, content.as_bytes().to_vec());
    }

    pub fn rename(&self, id: &str, name: &str) {
        self.state().item_mut(id).name = name.into();
    }

    pub fn move_to(&self, id: &str, parent: &str) {
        self.state().item_mut(id).parents = vec![DriveItemId::new(parent)];
    }

    pub fn remove(&self, id: &str) {
        let mut state = self.state();
        state.version += 1;
        state.hide(&DriveItemId::new(id));
    }

    pub fn set_capabilities(&self, id: &str, capabilities: Capabilities) {
        self.state().item_mut(id).capabilities = capabilities;
    }

    /// Adds a shared drive (its root folder is not an item, as in Drive).
    pub fn add_shared_drive(&self, id: &str, name: &str) {
        let mut state = self.state();
        state.version += 1;
        state.drives_changed = true;
        state
            .shared_drives
            .push((DriveItemId::new(id), name.into()));
    }

    pub fn fail_listing(&self, folder: &str) {
        self.state().failing.insert(DriveItemId::new(folder));
    }

    pub fn content(&self, id: &str) -> Option<String> {
        let state = self.state();
        let bytes = state.contents.get(&DriveItemId::new(id))?;
        Some(String::from_utf8(bytes.clone()).unwrap())
    }

    /// The item named `name` directly inside `parent`, if any.
    pub fn find(&self, parent: &str, name: &str) -> Option<DriveItem> {
        let parent = DriveItemId::new(parent);
        self.state()
            .items
            .values()
            .find(|i| i.parents.contains(&parent) && i.name == name)
            .cloned()
    }

    pub fn came_back_with_folder(&self, id: &DriveItemId) -> bool {
        self.state().back_with_folder.contains(id)
    }

    pub fn has(&self, id: &str) -> bool {
        self.state().items.contains_key(&DriveItemId::new(id))
    }

    pub fn trashed(&self) -> Vec<String> {
        self.state()
            .trashed
            .iter()
            .map(ToString::to_string)
            .collect()
    }

    pub fn removed_from_my_drive(&self) -> Vec<String> {
        self.state()
            .removed_from_my_drive
            .iter()
            .map(ToString::to_string)
            .collect()
    }

    fn check(&self, token: &AccessToken) -> Result<(), PortError> {
        if self.offline.load(Ordering::Relaxed) {
            return Err(PortError::unreachable("no internet"));
        }
        if self.expired.load(Ordering::Relaxed) {
            return Err(PortError::unauthorized("HTTP 401: Invalid Credentials"));
        }
        if token.secret() == FakeAuth::ACCESS_TOKEN {
            Ok(())
        } else {
            Err(PortError::new("invalid access token"))
        }
    }
}

impl DriveService for FakeDrive {
    async fn account_info(&self, token: &AccessToken) -> Result<DriveAccountInfo, PortError> {
        self.check(token)?;
        self.pause().await;
        Ok(DriveAccountInfo {
            account: self.account.clone(),
            quota: Self::QUOTA,
        })
    }

    async fn drives(&self, token: &AccessToken) -> Result<Vec<Drive>, PortError> {
        self.check(token)?;
        self.pause().await;
        let mut drives = vec![Drive {
            root: DriveItemId::new("root"),
            kind: DriveKind::MyDrive,
        }];
        drives.extend(self.state().shared_drives.iter().map(|(root, name)| Drive {
            root: root.clone(),
            kind: DriveKind::Shared { name: name.clone() },
        }));
        Ok(drives)
    }

    async fn children(
        &self,
        token: &AccessToken,
        folder: &DriveItemId,
    ) -> Result<Vec<DriveItem>, PortError> {
        self.check(token)?;
        self.pause().await;
        self.children_calls.fetch_add(1, Ordering::Relaxed);
        let children = {
            let state = self.state();
            if state.failing.contains(folder) {
                return Err(PortError::new("listing failed"));
            }
            state
                .items
                .values()
                .filter(|item| item.parents.contains(folder))
                .cloned()
                .collect()
        };
        // Drive answers a moment later: what changed meanwhile is not in it.
        tokio::task::yield_now().await;
        Ok(children)
    }

    async fn look(
        &self,
        token: &AccessToken,
        id: &DriveItemId,
    ) -> Result<(DriveItem, Trashed), PortError> {
        self.check(token)?;
        self.pause().await;
        let found = self.look_now(id);
        self.pause().await;
        found
    }

    async fn changes_cursor(&self, token: &AccessToken) -> Result<String, PortError> {
        self.check(token)?;
        self.pause().await;
        self.changes_calls.fetch_add(1, Ordering::Relaxed);
        Ok(self.state().version.to_string())
    }

    /// Every item as changed, and everything trashed as removed, unless
    /// nothing changed since `cursor`: more than Drive reports, which is
    /// harmless since applying a change twice changes nothing.
    async fn changed_items(
        &self,
        token: &AccessToken,
        cursor: &str,
    ) -> Result<ChangedItems, PortError> {
        self.check(token)?;
        self.pause().await;
        self.changes_calls.fetch_add(1, Ordering::Relaxed);
        let (changes, drives_changed, current) = {
            let mut state = self.state();
            let current = state.version.to_string();
            let drives_changed = std::mem::take(&mut state.drives_changed);
            let mut changes = Vec::new();
            if cursor != current {
                changes.extend(
                    state
                        .items
                        .values()
                        .filter(|i| i.id.as_str() != "root")
                        .cloned()
                        .map(ItemChange::Changed),
                );
                changes.extend(state.bin.keys().cloned().map(ItemChange::Removed));
                // What was in a trashed folder is not trashed by itself.
                let hidden = state.bin.values().flat_map(|(_, hidden)| hidden);
                changes.extend(
                    hidden
                        .filter(|i| !state.bin.contains_key(&i.id))
                        .cloned()
                        .map(ItemChange::Changed),
                );
            }
            (changes, drives_changed, current)
        };
        for _ in 0..self.feed_lag.load(Ordering::Relaxed) {
            tokio::task::yield_now().await;
        }
        Ok(ChangedItems {
            changes,
            drives_changed,
            cursor: current,
        })
    }

    async fn items_in(
        &self,
        token: &AccessToken,
        drive: &Drive,
    ) -> Result<Vec<DriveItem>, PortError> {
        self.check(token)?;
        self.pause().await;
        let items = {
            let state = self.state();
            if state.failing.contains(&drive.root) {
                return Err(PortError::new("listing failed"));
            }
            state
                .items
                .values()
                .filter(|i| i.id != drive.root)
                .cloned()
                .collect()
        };
        for _ in 0..self.feed_lag.load(Ordering::Relaxed) {
            tokio::task::yield_now().await;
        }
        Ok(items)
    }

    async fn create_folder(
        &self,
        token: &AccessToken,
        id: &DriveItemId,
        parent: &DriveItemId,
        name: &str,
    ) -> Result<DriveItem, PortError> {
        let result = async {
            self.check(token)?;
            self.pause().await;
            let mut state = self.state();
            let mut binned = state.bin.values().flat_map(|(_, hidden)| hidden);
            if state.items.contains_key(id) || binned.any(|i| i.id == *id) {
                return Err(PortError::new("409: an item with this id exists"));
            }
            if !state.items.contains_key(parent) && parent.as_str() != "root" {
                return Err(PortError::not_found("no such folder"));
            }
            let modified = state.tick();
            let item = DriveItem {
                id: id.clone(),
                name: name.into(),
                kind: ItemKind::Folder,
                modified,
                parents: vec![parent.clone()],
                capabilities: Capabilities::default(),
            };
            state.items.insert(item.id.clone(), item.clone());
            drop(state);
            self.answer(item)
        }
        .await;
        self.pause().await;
        result
    }

    async fn upload<R: FileReader>(
        &self,
        token: &AccessToken,
        target: UploadTarget<'_>,
        size: u64,
        modified: SystemTime,
        content: &mut R,
    ) -> Result<DriveItem, PortError> {
        self.check(token)?;
        self.pause().await;
        if self.fail_uploads.load(Ordering::Relaxed) {
            return Err(PortError::new("offline"));
        }
        if self.slow_sessions.load(Ordering::Relaxed) {
            tokio::task::yield_now().await;
        }
        for _ in 0..self.next_session_lag.swap(0, Ordering::Relaxed) {
            tokio::task::yield_now().await;
        }
        if size > self.breaks_above.load(Ordering::Relaxed) as u64 {
            return Err(PortError::unreachable("connection reset by peer"));
        }
        if let UploadTarget::New { id, .. } = &target
            && self.state().items.contains_key(*id)
        {
            return Err(PortError::new("409: a file with this id exists"));
        }
        let mut bytes = Vec::new();
        let mut buf = [0; 4];
        while (bytes.len() as u64) < size {
            let read = content.read(&mut buf).await?;
            if read == 0 {
                break;
            }
            bytes.extend_from_slice(&buf[..read]);
        }
        if bytes.len() as u64 != size {
            return Err(PortError::new("size mismatch"));
        }
        // A real upload takes time: let other tasks run meanwhile.
        for _ in 0..=self.next_upload_lag.swap(0, Ordering::Relaxed) {
            tokio::task::yield_now().await;
        }
        self.uploads.fetch_add(1, Ordering::Relaxed);
        let one_of = |count: &AtomicUsize| {
            count
                .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |n| n.checked_sub(1))
                .is_ok()
        };
        if one_of(&self.garble) {
            bytes = b"garbled".to_vec();
        }
        let mut state = self.state();
        state.version += 1;
        let item = match target {
            UploadTarget::New { id, parent, name } => {
                if state.items.contains_key(id) {
                    return Err(PortError::new("a file with this id exists"));
                }
                // As in Drive, a trashed folder takes new files silently.
                let exists = state.items.contains_key(parent)
                    || state.shared_drives.iter().any(|(id, _)| id == parent)
                    || state
                        .bin
                        .values()
                        .any(|(_, i)| i.iter().any(|i| i.id == *parent));
                if !exists {
                    return Err(PortError::not_found("no such folder"));
                }
                let item = DriveItem {
                    id: id.clone(),
                    name: name.into(),
                    kind: file_kind(&bytes),
                    modified,
                    parents: vec![parent.clone()],
                    capabilities: Capabilities::default(),
                };
                state.items.insert(item.id.clone(), item.clone());
                item
            }
            UploadTarget::Existing(id) => {
                let state = &mut *state;
                let hidden = state
                    .bin
                    .values_mut()
                    .flat_map(|(_, h)| h)
                    .find(|i| i.id == *id);
                let item = state
                    .items
                    .get_mut(id)
                    .or(hidden)
                    .ok_or_else(|| PortError::new("no such file"))?;
                if !item.capabilities.edit {
                    return Err(PortError::new("read-only"));
                }
                item.kind = file_kind(&bytes);
                item.modified = modified;
                item.clone()
            }
        };
        state.contents.insert(item.id.clone(), bytes);
        if one_of(&self.lose_answers) {
            return Err(PortError::unreachable("connection reset by peer"));
        }
        Ok(item)
    }

    async fn new_ids(&self, token: &AccessToken) -> Result<Vec<DriveItemId>, PortError> {
        self.check(token)?;
        self.pause().await;
        let mut state = self.state();
        Ok((0..50).map(|_| state.new_id()).collect())
    }

    async fn move_item(
        &self,
        token: &AccessToken,
        id: &DriveItemId,
        from: Option<&DriveItemId>,
        to: Option<&DriveItemId>,
        name: &str,
    ) -> Result<DriveItem, PortError> {
        let result = async {
            self.check(token)?;
            self.pause().await;
            let mut state = self.state();
            let state = &mut *state;
            let mut above = to.cloned();
            while let Some(at) = above {
                if at == *id {
                    return Err(PortError::new("403: a folder cannot be inside itself"));
                }
                let parent = state.items.get(&at).and_then(|i| i.parents.first());
                above = parent.cloned();
            }
            let in_bin = |id: &DriveItemId| {
                let mut binned = state.bin.iter();
                binned.find(|(_, (_, hidden))| hidden.iter().any(|i| i.id == *id))
            };
            // Drive takes it for one in the trash as well: gone with it.
            let lost_in = to.and_then(in_bin).map(|(at, _)| at.clone());
            if to.is_some_and(|to| !state.items.contains_key(to)) && lost_in.is_none() {
                return Err(PortError::not_found("no such folder"));
            }
            // What is in a trashed folder can be moved out of it.
            if to.is_some()
                && let Some(at) = in_bin(id).map(|(at, _)| at.clone()).filter(|at| at != id)
                && let Some((_, hidden)) = state.bin.get_mut(&at)
            {
                let mut out = vec![id.clone()];
                while let Some(id) = out.pop() {
                    out.extend(
                        hidden
                            .iter()
                            .filter(|i| i.parents.contains(&id))
                            .map(|i| i.id.clone()),
                    );
                    let item = hidden.extract_if(.., |i| i.id == id).next();
                    state.stale.insert(id.clone(), 2);
                    state.items.extend(item.map(|item| (id, item)));
                }
            }
            state.version += 1;
            let item = state
                .items
                .get_mut(id)
                .ok_or_else(|| PortError::new("no such item"))?;
            if from.is_some_and(|from| !item.parents.contains(from)) {
                return Err(PortError::new("not in that folder"));
            }
            if let Some(to) = to {
                item.parents.retain(|p| Some(p) != from);
                item.parents.push(to.clone());
            }
            item.name = name.into();
            let item = item.clone();
            if let Some(at) = lost_in {
                let mut lost = Vec::new();
                state.collect(id, &mut lost);
                if let Some((_, hidden)) = state.bin.get_mut(&at) {
                    hidden.extend(lost);
                }
            }
            self.answer(item)
        }
        .await;
        self.pause().await;
        result
    }

    async fn trash(&self, token: &AccessToken, id: &DriveItemId) -> Result<(), PortError> {
        let result = async {
            self.check(token)?;
            self.pause().await;
            let mut state = self.state();
            // What is in the trash with its folder can be, but comes back with
            // it all the same.
            let mut hidden = state.bin.values().flat_map(|(_, hidden)| hidden);
            if hidden.any(|i| i.id == *id) {
                return Ok(());
            }
            if !self.get_unlocked(&state, id)?.capabilities.trash {
                return Err(PortError::new("not allowed"));
            }
            state.version += 1;
            state.hide(id);
            state.trashed.push(id.clone());
            Ok(())
        }
        .await;
        self.pause().await;
        result
    }

    async fn download_range(
        &self,
        token: &AccessToken,
        id: &DriveItemId,
        offset: u64,
        len: u64,
    ) -> Result<Vec<u8>, PortError> {
        self.range_calls.fetch_add(1, Ordering::Relaxed);
        self.pause().await;
        self.check(token)?;
        let state = self.state();
        let content = state
            .contents
            .get(id)
            .ok_or_else(|| PortError::new("no content"))?;
        let start = usize::try_from(offset)
            .unwrap_or(usize::MAX)
            .min(content.len());
        let end = start
            .saturating_add(usize::try_from(len).unwrap_or(usize::MAX))
            .min(content.len());
        Ok(content[start..end].to_vec())
    }

    async fn trashed_items(&self, token: &AccessToken) -> Result<Vec<TrashedItem>, PortError> {
        self.check(token)?;
        self.pause().await;
        let state = self.state();
        Ok(state
            .bin
            .iter()
            .filter_map(|(id, (at, hidden))| {
                let item = hidden.iter().find(|i| &i.id == id)?.clone();
                Some(TrashedItem {
                    item,
                    trashed_at: Some(*at),
                })
            })
            .collect())
    }

    async fn restore(&self, token: &AccessToken, id: &DriveItemId) -> Result<DriveItem, PortError> {
        let result = async {
            self.check(token)?;
            self.pause().await;
            let mut state = self.state();
            let (_, hidden) = state
                .bin
                .remove(id)
                .ok_or_else(|| PortError::new("not in the trash"))?;
            state.version += 1;
            let restored = hidden.iter().find(|i| &i.id == id).cloned();
            let mut back = vec![hidden];
            while let Some(hidden) = back.pop() {
                for item in hidden {
                    // Also what was trashed in it before.
                    let before: Vec<_> = state
                        .bin
                        .iter()
                        .filter(|(at, (_, hidden))| {
                            let mut hidden = hidden.iter();
                            hidden.any(|i| i.id == **at && i.parents.contains(&item.id))
                        })
                        .map(|(at, _)| at.clone())
                        .collect();
                    for at in before {
                        back.extend(state.bin.remove(&at).map(|(_, hidden)| hidden));
                    }
                    if item.id != *id {
                        state.back_with_folder.insert(item.id.clone());
                        state.stale.insert(item.id.clone(), 2);
                    }
                    state.items.insert(item.id.clone(), item);
                }
            }
            restored.ok_or_else(|| PortError::new("not in the trash"))
        }
        .await;
        self.pause().await;
        result
    }

    async fn remove_from_my_drive(
        &self,
        token: &AccessToken,
        id: &DriveItemId,
        parent: &DriveItemId,
    ) -> Result<(), PortError> {
        let result = async {
            self.check(token)?;
            self.pause().await;
            let mut state = self.state();
            state.version += 1;
            let item = state
                .items
                .get_mut(id)
                .ok_or_else(|| PortError::new("no such item"))?;
            item.parents.retain(|p| p != parent);
            state.removed_from_my_drive.push(id.clone());
            Ok(())
        }
        .await;
        self.pause().await;
        result
    }
}

impl FakeDrive {
    fn look_now(&self, id: &DriveItemId) -> Result<(DriveItem, Trashed), PortError> {
        let left = self.fail_looks_after.load(Ordering::Relaxed);
        if left == 0 {
            return Err(PortError::new("403: rate limit"));
        }
        self.fail_looks_after.fetch_sub(1, Ordering::Relaxed);
        let mut state = self.state();
        if let Some(item) = state.items.get(id).cloned() {
            // As in Drive: restored itself, but a folder around it is still in the trash.
            let mut above = item.parents.first().cloned();
            while let Some(at) = above {
                if state
                    .bin
                    .values()
                    .any(|(_, h)| h.iter().any(|i| i.id == at))
                {
                    return Ok((item, Trashed::WithFolder));
                }
                above = state
                    .items
                    .get(&at)
                    .and_then(|i| i.parents.first().cloned());
            }
            let stale = state.stale.get_mut(id).filter(|n| **n > 0);
            return Ok(match stale.map(|n| *n -= 1) {
                Some(()) => (item, Trashed::WithFolder),
                None => (item, Trashed::No),
            });
        }
        let mut hidden = state.bin.values().flat_map(|(_, hidden)| hidden);
        let item = hidden.find(|i| i.id == *id).cloned();
        let item = item.ok_or_else(|| PortError::not_found(format!("no item {id}")))?;
        let trashed = match state.bin.contains_key(id) {
            true => Trashed::Itself,
            false if self.just_trashed.load(Ordering::Relaxed) => Trashed::No,
            false => Trashed::WithFolder,
        };
        Ok((item, trashed))
    }

    /// Unless it is to get lost.
    fn answer(&self, item: DriveItem) -> Result<DriveItem, PortError> {
        let lost = self
            .lose_answers
            .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |n| n.checked_sub(1));
        match lost {
            Ok(_) => Err(PortError::unreachable("connection reset by peer")),
            Err(_) => Ok(item),
        }
    }

    fn get_unlocked<'s>(
        &self,
        state: &'s DriveState,
        id: &DriveItemId,
    ) -> Result<&'s DriveItem, PortError> {
        state
            .items
            .get(id)
            .ok_or_else(|| PortError::not_found(format!("no item {id}")))
    }
}

pub fn account(id: &str, email: &str) -> Account {
    Account {
        id: AccountId::new(id),
        email: Email::parse(email).unwrap(),
        display_name: None,
    }
}

/// Block cache in memory, without a size limit.
#[derive(Default)]
pub struct InMemoryBlocks(Mutex<HashMap<BlockKey, Vec<u8>>>);

impl BlockCache for InMemoryBlocks {
    fn read(
        &self,
        key: &BlockKey,
        len: u64,
        part: Range<u64>,
    ) -> Result<Option<Vec<u8>>, PortError> {
        let blocks = self.0.lock().unwrap();
        let block = blocks.get(key).filter(|block| block.len() as u64 == len);
        let part = usize::try_from(part.start).unwrap()..usize::try_from(part.end).unwrap();
        Ok(block.map(|block| block[part].to_vec()))
    }

    fn put(&self, key: &BlockKey, data: &[u8]) -> Result<(), PortError> {
        self.0.lock().unwrap().insert(key.clone(), data.to_vec());
        Ok(())
    }

    fn contains(&self, key: &BlockKey, _: u64) -> bool {
        self.0.lock().unwrap().contains_key(key)
    }

    /// Nothing is ever evicted here, so pinning changes nothing.
    fn pin(&self, _: &[(DriveItemId, String)]) {}

    fn forget(&self, file: &DriveItemId, version: &str) {
        let mut blocks = self.0.lock().unwrap();
        blocks.retain(|key, _| key.file != *file || key.version != version);
    }

    fn usage(&self) -> u64 {
        self.0
            .lock()
            .unwrap()
            .values()
            .map(|b| b.len() as u64)
            .sum()
    }

    fn clear_except(&self, keep: &[(DriveItemId, String)]) -> Result<u64, PortError> {
        let mut blocks = self.0.lock().unwrap();
        let before: u64 = blocks.values().map(|b| b.len() as u64).sum();
        blocks.retain(|key, _| {
            keep.iter()
                .any(|(id, version)| *id == key.file && *version == key.version)
        });
        Ok(before - blocks.values().map(|b| b.len() as u64).sum::<u64>())
    }
}

/// A staged file's details, once saved, and its content.
type Staged = (Option<StagedFile>, Vec<u8>);

/// Staging area in memory.
#[derive(Default)]
pub struct InMemoryStaging {
    files: Mutex<HashMap<String, Staged>>,
    /// Saving details fails, as with a full disk.
    pub full: std::sync::atomic::AtomicBool,
}

impl InMemoryStaging {
    fn with<T>(&self, key: &str, f: impl FnOnce(&mut Staged) -> T) -> Result<T, PortError> {
        let mut files = self.files.lock().unwrap();
        files
            .get_mut(key)
            .map(f)
            .ok_or_else(|| PortError::new("not staged"))
    }

    pub fn count(&self) -> usize {
        self.files.lock().unwrap().len()
    }
}

impl StagingArea for InMemoryStaging {
    fn create(&self, file: &StagedFile) -> Result<(), PortError> {
        self.files
            .lock()
            .unwrap()
            .insert(file.key.clone(), (Some(file.clone()), Vec::new()));
        Ok(())
    }

    fn prepare(&self, key: &str) -> Result<(), PortError> {
        self.files
            .lock()
            .unwrap()
            .insert(key.to_owned(), (None, Vec::new()));
        Ok(())
    }

    fn update(&self, file: &StagedFile) -> Result<(), PortError> {
        if self.full.load(Ordering::Relaxed) {
            return Err(PortError::new("no space left on device"));
        }
        self.with(&file.key, |entry| entry.0 = Some(file.clone()))
    }

    fn sync(&self, key: &str) -> Result<(), PortError> {
        self.with(key, |_| ())
    }

    fn settle(&self, key: &str) -> Result<(), PortError> {
        self.with(key, |entry| entry.0 = None)
    }

    fn remove_leftovers(&self) -> Result<(), PortError> {
        self.files
            .lock()
            .unwrap()
            .retain(|_, (file, _)| file.is_some());
        Ok(())
    }

    fn list(&self) -> Result<Vec<StagedFile>, PortError> {
        Ok(self
            .files
            .lock()
            .unwrap()
            .values()
            .filter_map(|(f, _)| f.clone())
            .collect())
    }

    fn len(&self, key: &str) -> Result<u64, PortError> {
        self.with(key, |entry| entry.1.len() as u64)
    }

    fn read_at(&self, key: &str, offset: u64, size: usize) -> Result<Vec<u8>, PortError> {
        self.with(key, |entry| {
            let start = usize::try_from(offset)
                .unwrap_or(usize::MAX)
                .min(entry.1.len());
            let end = start.saturating_add(size).min(entry.1.len());
            entry.1[start..end].to_vec()
        })
    }

    fn write_at(&self, key: &str, offset: u64, data: &[u8]) -> Result<(), PortError> {
        self.with(key, |entry| {
            let start = usize::try_from(offset).unwrap_or(usize::MAX);
            if entry.1.len() < start + data.len() {
                entry.1.resize(start + data.len(), 0);
            }
            entry.1[start..start + data.len()].copy_from_slice(data);
        })
    }

    fn set_len(&self, key: &str, len: u64) -> Result<(), PortError> {
        self.with(key, |entry| {
            entry
                .1
                .resize(usize::try_from(len).unwrap_or(usize::MAX), 0)
        })
    }

    fn remove(&self, key: &str) -> Result<(), PortError> {
        self.files.lock().unwrap().remove(key);
        Ok(())
    }
}

/// An account's `DriveIndex` in memory.
#[derive(Default)]
pub struct InMemoryIndex {
    inner: Mutex<HashMap<AccountId, IndexedAccount>>,
    /// Makes every write fail, as with a full disk.
    pub fail: std::sync::atomic::AtomicBool,
}

#[derive(Default)]
struct IndexedAccount {
    status: Option<IndexStatus>,
    drives: Vec<Drive>,
    items: BTreeMap<DriveItemId, DriveItem>,
    /// Kept across rebuilds, as the real index does.
    local_names: HashMap<DriveItemId, HashMap<DriveItemId, String>>,
    queued: Vec<QueuedChange>,
    spare_ids: Vec<DriveItemId>,
}

impl InMemoryIndex {
    fn accounts(
        &self,
    ) -> Result<std::sync::MutexGuard<'_, HashMap<AccountId, IndexedAccount>>, PortError> {
        if self.fail.load(Ordering::Relaxed) {
            return Err(PortError::new("index failed"));
        }
        Ok(self.inner.lock().unwrap())
    }

    pub fn set_built(&self, account: &AccountId, built: SystemTime) {
        let mut accounts = self.inner.lock().unwrap();
        if let Some(status) = accounts.entry(account.clone()).or_default().status.as_mut() {
            status.built = built;
        }
    }
}

impl DriveIndex for InMemoryIndex {
    fn status(&self, account: &AccountId) -> Result<Option<IndexStatus>, PortError> {
        Ok(self.accounts()?.get(account).and_then(|a| a.status.clone()))
    }

    fn rebuild(
        &self,
        account: &AccountId,
        drives: &[Drive],
        items: &[DriveItem],
        cursor: &str,
        built: SystemTime,
    ) -> Result<(), PortError> {
        let mut accounts = self.accounts()?;
        let before = accounts.remove(account).unwrap_or_default();
        accounts.insert(
            account.clone(),
            IndexedAccount {
                status: Some(IndexStatus {
                    cursor: cursor.into(),
                    built,
                }),
                drives: drives.to_vec(),
                items: items.iter().map(|i| (i.id.clone(), i.clone())).collect(),
                ..before
            },
        );
        Ok(())
    }

    fn apply(
        &self,
        account: &AccountId,
        changes: &[ItemChange],
        cursor: Option<&str>,
    ) -> Result<Vec<DriveItemId>, PortError> {
        let mut accounts = self.accounts()?;
        let indexed = accounts.entry(account.clone()).or_default();
        let mut folders = Vec::new();
        for change in changes {
            let (id, new) = match change {
                ItemChange::Changed(item) => (&item.id, Some(item)),
                ItemChange::Removed(id) => (id, None),
            };
            let old = indexed.items.get(id);
            if old == new {
                continue;
            }
            folders.extend(old.iter().chain(new.iter()).flat_map(|i| i.parents.clone()));
            match new {
                Some(item) => indexed.items.insert(id.clone(), item.clone()),
                None => indexed.items.remove(id),
            };
        }
        if let (Some(cursor), Some(status)) = (cursor, indexed.status.as_mut()) {
            status.cursor = cursor.into();
        }
        folders.sort();
        folders.dedup();
        Ok(folders)
    }

    fn set_drives(&self, account: &AccountId, drives: &[Drive]) -> Result<(), PortError> {
        self.accounts()?.entry(account.clone()).or_default().drives = drives.to_vec();
        Ok(())
    }

    fn drives(&self, account: &AccountId) -> Result<Vec<Drive>, PortError> {
        Ok(self
            .accounts()?
            .get(account)
            .map(|a| a.drives.clone())
            .unwrap_or_default())
    }

    fn item(&self, account: &AccountId, id: &DriveItemId) -> Result<Option<DriveItem>, PortError> {
        Ok(self
            .accounts()?
            .get(account)
            .and_then(|a| a.items.get(id).cloned()))
    }

    fn children(
        &self,
        account: &AccountId,
        folder: &DriveItemId,
    ) -> Result<Vec<DriveItem>, PortError> {
        Ok(self
            .accounts()?
            .get(account)
            .map(|a| {
                a.items
                    .values()
                    .filter(|i| i.parents.contains(folder))
                    .cloned()
                    .collect()
            })
            .unwrap_or_default())
    }

    fn local_names(
        &self,
        account: &AccountId,
        folder: &DriveItemId,
    ) -> Result<HashMap<DriveItemId, String>, PortError> {
        Ok(self
            .accounts()?
            .get(account)
            .and_then(|a| a.local_names.get(folder).cloned())
            .unwrap_or_default())
    }

    fn set_local_names(
        &self,
        account: &AccountId,
        folder: &DriveItemId,
        names: &HashMap<DriveItemId, String>,
    ) -> Result<(), PortError> {
        let mut accounts = self.accounts()?;
        let recorded = &mut accounts.entry(account.clone()).or_default().local_names;
        if names.is_empty() {
            recorded.remove(folder);
        } else {
            recorded.insert(folder.clone(), names.clone());
        }
        Ok(())
    }

    fn queued(&self, account: &AccountId) -> Result<Vec<QueuedChange>, PortError> {
        let accounts = self.accounts()?;
        Ok(accounts
            .get(account)
            .map(|a| a.queued.clone())
            .unwrap_or_default())
    }

    fn queue(
        &self,
        account: &AccountId,
        change: &QueuedChange,
        now: &ItemChange,
    ) -> Result<i64, PortError> {
        self.apply(account, std::slice::from_ref(now), None)?;
        let mut accounts = self.accounts()?;
        let queued = &mut accounts.entry(account.clone()).or_default().queued;
        let seq = queued.last().map_or(1, |last| last.seq + 1);
        queued.push(QueuedChange {
            seq,
            ..change.clone()
        });
        Ok(seq)
    }

    fn settle(
        &self,
        account: &AccountId,
        seq: i64,
        now: &ItemChange,
    ) -> Result<Vec<DriveItemId>, PortError> {
        if let Some(indexed) = self.accounts()?.get_mut(account) {
            indexed.queued.retain(|q| q.seq != seq);
        }
        self.apply(account, std::slice::from_ref(now), None)
    }

    fn add_spare_ids(&self, account: &AccountId, ids: &[DriveItemId]) -> Result<(), PortError> {
        let mut accounts = self.accounts()?;
        let indexed = accounts.entry(account.clone()).or_default();
        indexed.spare_ids.extend_from_slice(ids);
        Ok(())
    }

    fn spare_ids(&self, account: &AccountId) -> Result<usize, PortError> {
        Ok(self
            .accounts()?
            .get(account)
            .map_or(0, |a| a.spare_ids.len()))
    }

    fn take_spare_id(&self, account: &AccountId) -> Result<Option<DriveItemId>, PortError> {
        let mut accounts = self.accounts()?;
        Ok(accounts.get_mut(account).and_then(|a| a.spare_ids.pop()))
    }

    fn forget(&self, account: &AccountId) -> Result<(), PortError> {
        self.accounts()?.remove(account);
        Ok(())
    }
}
