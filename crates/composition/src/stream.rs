//! Streaming mounts: an account's whole Drive as a folder, read on demand and
//! written through a staging area.

use std::collections::VecDeque;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};

use astradrive_adapter_fuse::{Mount, StreamBackend};
use astradrive_adapter_localfs::DiskStaging;
use astradrive_application::AppError;
use astradrive_application::ports::{ActivityLog, Happened, Place, PortError, StagingArea, What};
use astradrive_application::streaming::{
    Entry, FileStatus, IndexedDrive, NodeAttr, NodeId, SendChanges, Sent, StreamConfig,
    StreamError, StreamState, StreamingDrive, Unsent, UpdateIndex, UploadOutcome, Uploads, Waiting,
};
use astradrive_domain::{Account, StorageQuota};
use astradrive_i18n::Localizer;

use crate::Services;

const QUOTA_TTL: Duration = Duration::from_secs(5 * 60);
/// How often staged files are checked for uploading: new files once quiet
/// (`StreamConfig::new_file_quiet`), failed ones after their backoff.
const UPLOAD_CHECK_INTERVAL: Duration = Duration::from_secs(2);
/// Folders listed at once in the background (stale ones, and subfolders
/// listed ahead of being opened).
const LISTING_WORKERS: usize = 4;
/// Changes sent at once: Google slows down those who make many.
const CHANGE_WORKERS: usize = 6;
/// Small files uploaded at once.
const UPLOAD_WORKERS: usize = 6;

/// Something a mount did that is worth telling, already translated.
#[derive(Debug, Clone)]
pub enum StreamEvent {
    Log(String),
    /// A file changed in Drive while being edited here; this copy kept the
    /// edit. The user may decide which one to keep.
    ConflictCopy {
        account: String,
        name: String,
    },
    /// The folder a file belongs in is gone or read-only; it was saved in
    /// this one instead.
    MovedTo {
        account: String,
        name: String,
        folder: String,
    },
    /// The account cannot be reached for a reason other than being offline.
    Problem {
        account: String,
        message: String,
    },
    /// Whatever problem there was is over.
    Recovered {
        account: String,
    },
    /// Drive refused a change to a folder or name: it is as before again.
    ChangeUndone {
        account: String,
        name: String,
        message: String,
    },
    /// Uploading failed; the content is safe and will be retried.
    UploadFailed {
        account: String,
        name: String,
        message: String,
    },
}

pub type EventSink = Box<dyn Fn(StreamEvent) + Send + Sync>;

type Drive = IndexedDrive<crate::GoogleDrive>;

/// How a mount is doing.
#[derive(Debug, Clone, Default)]
pub struct Health {
    /// Last time Drive was checked for changes; `None` if not yet.
    pub last_check: Option<SystemTime>,
    pub offline: bool,
    /// Why Drive cannot be checked, already translated.
    pub problem: Option<String>,
}

struct AccountStream {
    services: Arc<Services>,
    /// Drive as this mount sees it: listed from the index once it is built.
    drive: Drive,
    staging: Arc<DiskStaging>,
    account: Account,
    state: StreamState,
    quota: Mutex<Option<(Instant, Option<StorageQuota>)>>,
    events: EventSink,
    i18n: Localizer,
    conflict_label: Box<dyn Fn() -> String + Send + Sync>,
    /// Wakes the task listing folders in the background.
    refresh: tokio::sync::Notify,
    /// Wake the tasks uploading what was written: small files, and large ones.
    uploads: [tokio::sync::Notify; 2],
    /// Whether that waits for a connection, as was logged.
    uploads_wait: AtomicBool,
    /// Wakes the task sending changes to folders and names.
    changes: tokio::sync::Notify,
    /// Wakes the task checking Drive for changes.
    check: tokio::sync::Notify,
    health: Mutex<Health>,
}

type Fs<'a> = StreamingDrive<
    'a,
    crate::GoogleAuthenticator,
    crate::KeyringCredentialStore,
    crate::GoogleDrive,
>;

impl AccountStream {
    fn fs(&self) -> Fs<'_> {
        StreamingDrive::new(
            &self.services.tokens,
            &self.drive,
            &*self.services.cache,
            &self.services.local.settings,
            &*self.staging,
            &self.state,
            &self.account,
            &self.conflict_label,
        )
    }

    /// Notes what happened, for the user to look at.
    fn note(&self, happened: &[Happened]) {
        if happened.is_empty() {
            return;
        }
        let log = &self.services.local.index;
        if let Err(e) = log.add(&self.account.id, happened, SystemTime::now()) {
            let e = self.i18n.app_error(&AppError::Storage(e));
            (self.events)(StreamEvent::Log(format!("{}: {e}", self.account.email)));
        }
    }

    fn log_outcome(&self, name: String, outcome: UploadOutcome) {
        self.note(outcome.done.as_slice());
        if let Some(copy) = &outcome.conflict_copy {
            (self.events)(StreamEvent::ConflictCopy {
                account: self.account.email.to_string(),
                name: copy.clone(),
            });
        }
        if let Some(folder) = outcome.moved_to {
            (self.events)(StreamEvent::MovedTo {
                account: self.account.email.to_string(),
                name: outcome.conflict_copy.unwrap_or(name),
                folder,
            });
        }
    }

    fn wake_uploads(&self) {
        for task in &self.uploads {
            task.notify_one();
        }
    }

    /// Whether the last look at what changed in Drive worked.
    fn up_to_date(&self) -> bool {
        let health = self.health.lock();
        health.is_ok_and(|h| h.last_check.is_some() && !h.offline && h.problem.is_none())
    }

    /// Lets the background task list what browsing queued.
    fn wake_refresh(&self) {
        if self.fs().refresh_pending() {
            self.refresh.notify_one();
        }
    }

    /// Lists queued folders, `LISTING_WORKERS` at a time, until none is left.
    async fn refresh_listings(self: &Arc<Self>) {
        let mut workers = tokio::task::JoinSet::new();
        for _ in 0..LISTING_WORKERS {
            let stream = self.clone();
            workers.spawn(async move { while stream.fs().refresh_next().await {} });
        }
        while workers.join_next().await.is_some() {}
    }

    /// Brings the index up to date and forgets the listings it changed.
    /// Failures are told once, until it works again.
    async fn update_index(&self) {
        let result = UpdateIndex::new(&self.services.tokens, &self.drive)
            .execute(&self.account)
            .await;
        let account = self.account.email.to_string();
        let now = match &result {
            Ok(_) => Health {
                last_check: Some(SystemTime::now()),
                ..Health::default()
            },
            Err(e) => Health {
                last_check: None,
                offline: e.is_unreachable(),
                problem: (!e.is_unreachable()).then(|| self.i18n.app_error(e)),
            },
        };
        let before = {
            let Ok(mut health) = self.health.lock() else {
                return;
            };
            let last_check = now.last_check.or(health.last_check);
            std::mem::replace(
                &mut *health,
                Health {
                    last_check,
                    ..now.clone()
                },
            )
        };
        if let Ok(update) = &result {
            self.state.index_changed(update);
            self.note(&update.elsewhere);
            self.changes.notify_one();
            if before.offline || before.problem.is_some() {
                self.state.retry_now();
                self.wake_uploads();
                (self.events)(StreamEvent::Recovered { account });
            }
        } else if let Some(message) = now.problem {
            if before.problem.as_ref() != Some(&message) {
                (self.events)(StreamEvent::Problem { account, message });
            }
        } else if !before.offline {
            let offline = self.i18n.tr("status-offline");
            (self.events)(StreamEvent::Log(format!("{account}: {offline}")));
        }
    }

    /// Makes in Drive what changed here, several changes at a time.
    async fn send_changes(self: &Arc<Self>) {
        let mut running = tokio::task::JoinSet::new();
        // Whether another could be sent now, as far as is known.
        let mut more = true;
        loop {
            while more && running.len() < CHANGE_WORKERS {
                let stream = self.clone();
                running.spawn(async move { stream.send_change().await });
            }
            match running.join_next().await {
                // Those that waited for it can go now.
                Some(Ok(Some(true))) => more = true,
                Some(Ok(None)) => more = false,
                // Whatever keeps them from being sent, the next index update
                // meets as well, and tells.
                Some(_) => break,
                None => return,
            }
        }
        while running.join_next().await.is_some() {}
    }

    /// Sends one change: whether that worked; `None` if there was none to send.
    async fn send_change(&self) -> Option<bool> {
        let changes = SendChanges::new(&self.services.tokens, &self.drive, &self.state);
        let Ok(Sent { done, undone }) = changes.next(&self.account).await? else {
            return Some(false);
        };
        self.note(done.as_slice());
        // In case all others found nothing just before, and for the files
        // waiting for their folder.
        self.changes.notify_one();
        self.wake_uploads();
        for undone in undone {
            let message = self.i18n.app_error(&undone.error);
            self.note(&[Happened {
                id: undone.id,
                name: undone.name.clone(),
                is_folder: false,
                folder: None,
                place: Place::Here,
                what: What::Refused(message.clone()),
            }]);
            (self.events)(StreamEvent::ChangeUndone {
                account: self.account.email.to_string(),
                name: undone.name,
                message,
            });
        }
        Some(true)
    }

    /// Uploads what is ready, small files side by side: Google takes over a
    /// second for each, however small. Looks again meanwhile for what became
    /// ready, so a document saved during a large copy does not wait for all
    /// of it.
    async fn upload_pending(self: &Arc<Self>, which: Uploads) {
        let at_once = match which {
            Uploads::Large => 1,
            _ => UPLOAD_WORKERS,
        };
        let mut running = tokio::task::JoinSet::new();
        let mut ready = VecDeque::from(self.fs().ready_uploads(which));
        let mut looked = Instant::now();
        loop {
            if looked.elapsed() >= UPLOAD_CHECK_INTERVAL {
                ready = self.fs().ready_uploads(which).into();
                looked = Instant::now();
            }
            while running.len() < at_once
                && let Some(file) = ready.pop_front()
            {
                let stream = self.clone();
                running.spawn(async move {
                    if let Some(result) = stream.fs().upload_ready(&file).await {
                        stream.uploaded(file.name, result);
                    }
                });
            }
            let ended = tokio::time::timeout(UPLOAD_CHECK_INTERVAL, running.join_next()).await;
            if matches!(ended, Ok(None)) {
                return;
            }
        }
    }

    /// Being offline is no problem to tell the user about each time: only
    /// logged, once until an upload works again.
    fn uploaded(&self, name: String, result: Result<UploadOutcome, AppError>) {
        match result {
            Ok(outcome) => {
                self.uploads_wait.store(false, Ordering::Relaxed);
                // The folder it is in may be waiting to be trashed.
                self.changes.notify_one();
                self.log_outcome(name, outcome);
            }
            Err(e) if e.is_unreachable() => {
                if !self.uploads_wait.swap(true, Ordering::Relaxed) {
                    (self.events)(StreamEvent::Log(format!(
                        "{}: {}",
                        self.account.email,
                        self.i18n.tr("stream-waiting")
                    )));
                }
            }
            Err(e) => (self.events)(StreamEvent::UploadFailed {
                account: self.account.email.to_string(),
                name,
                message: self.i18n.app_error(&e),
            }),
        }
    }
}

impl StreamBackend for AccountStream {
    fn attr(&self, id: NodeId) -> Option<NodeAttr> {
        self.fs().attr(id)
    }

    async fn list(&self, dir: NodeId) -> Result<Vec<Entry>, StreamError> {
        let entries = self.fs().list(dir).await;
        self.wake_refresh();
        entries
    }

    async fn lookup(&self, dir: NodeId, name: &str) -> Result<Option<Entry>, StreamError> {
        let entry = self.fs().lookup(dir, name).await;
        self.wake_refresh();
        entry
    }

    async fn read(&self, id: NodeId, offset: u64, size: u32) -> Result<Vec<u8>, StreamError> {
        self.fs().read(id, offset, size).await
    }

    async fn read_ahead(&self, id: NodeId, offset: u64, size: u32) {
        self.fs().read_ahead(id, offset, size).await;
    }

    async fn create(&self, dir: NodeId, name: &str) -> Result<Entry, StreamError> {
        let entry = self.fs().create(dir, name).await?;
        self.fs().hold(entry.attr.id);
        self.wake_uploads();
        Ok(entry)
    }

    async fn open_write(&self, id: NodeId, truncate: bool) -> Result<(), StreamError> {
        // Held first: an upload ending meanwhile must not drop its content.
        self.fs().hold(id);
        let opened = self.fs().open_write(id, truncate).await;
        if opened.is_err() {
            let _ = self.fs().release(id);
        }
        self.wake_uploads();
        opened
    }

    fn write(&self, id: NodeId, offset: u64, data: &[u8]) -> Result<u32, StreamError> {
        self.fs().write(id, offset, data)
    }

    async fn set_len(&self, id: NodeId, len: u64) -> Result<(), StreamError> {
        self.fs().set_len(id, len).await?;
        self.wake_uploads();
        Ok(())
    }

    fn set_modified(&self, id: NodeId, date: SystemTime) -> Result<(), StreamError> {
        self.fs().set_modified(id, date)?;
        self.wake_uploads();
        Ok(())
    }

    fn close_write(&self, id: NodeId) -> Result<(), StreamError> {
        self.fs().release(id)?;
        self.wake_uploads();
        Ok(())
    }

    fn sync(&self, id: NodeId) -> Result<(), StreamError> {
        self.fs().sync(id)
    }

    fn status(&self, id: NodeId) -> Option<FileStatus> {
        self.fs().status(id)
    }

    async fn mkdir(&self, dir: NodeId, name: &str) -> Result<Entry, StreamError> {
        let entry = self.fs().mkdir(dir, name).await;
        self.changes.notify_one();
        entry
    }

    async fn unlink(&self, dir: NodeId, name: &str) -> Result<(), StreamError> {
        let result = self.fs().unlink(dir, name).await;
        self.changes.notify_one();
        result
    }

    async fn rmdir(&self, dir: NodeId, name: &str) -> Result<(), StreamError> {
        let result = self.fs().rmdir(dir, name).await;
        self.changes.notify_one();
        result
    }

    async fn rename(
        &self,
        dir: NodeId,
        name: &str,
        new_dir: NodeId,
        new_name: &str,
    ) -> Result<(), StreamError> {
        let result = self.fs().rename(dir, name, new_dir, new_name).await;
        self.changes.notify_one();
        result?;
        // Saving through a temporary file ends this way.
        self.wake_uploads();
        Ok(())
    }

    async fn quota(&self) -> Option<StorageQuota> {
        if let Some((at, quota)) = *self.quota.lock().ok()?
            && at.elapsed() < QUOTA_TTL
        {
            return quota;
        }
        let info = self.services.account_status().execute(&self.account).await;
        let mut last = self.quota.lock().ok()?;
        // Without a connection the last one known has to do: file managers
        // ask in every folder, and each would wait for the timeout.
        let quota = info.map_or_else(|_| last.and_then(|(_, q)| q), |info| Some(info.quota));
        *last = Some((Instant::now(), quota));
        quota
    }

    fn report(&self, error: &StreamError) {
        let message = match error {
            StreamError::Failed(e) => self.i18n.app_error(e),
            other => format!("{other:?}"),
        };
        (self.events)(StreamEvent::Log(format!(
            "{}: {message}",
            self.account.email
        )));
    }
}

/// A mounted account; dropping it stops retrying uploads and unmounts.
pub struct StreamMount {
    _mount: Mount,
    uploads: [tokio::task::JoinHandle<()>; 2],
    refresh: tokio::task::JoinHandle<()>,
    changes: tokio::task::JoinHandle<()>,
    index: tokio::task::JoinHandle<()>,
    stream: Arc<AccountStream>,
}

impl StreamMount {
    /// Checks Drive for changes, and uploads what waits, without waiting for
    /// the next round.
    pub fn check_now(&self) {
        self.stream.state.retry_now();
        self.stream.wake_uploads();
        self.stream.check.notify_one();
    }

    pub fn account(&self) -> &Account {
        &self.stream.account
    }

    pub fn health(&self) -> Health {
        self.stream
            .health
            .lock()
            .map_or_else(|_| Health::default(), |h| h.clone())
    }

    /// Differs once what is in this Drive did, as far as is known here.
    pub fn index_changes(&self) -> u64 {
        self.stream.drive.changes()
    }

    /// Whether a program has a file open for writing.
    pub fn writing(&self) -> bool {
        self.stream.state.writing()
    }

    /// The first `limit` files not in Drive yet, those being sent first.
    pub fn unsent_files(&self, limit: usize) -> Vec<Unsent> {
        self.stream.state.unsent_files(limit)
    }

    pub fn waiting(&self) -> Waiting {
        let mut waiting = self.stream.state.waiting();
        waiting.files += self.stream.drive.queued();
        waiting
    }
}

impl Drop for StreamMount {
    fn drop(&mut self) {
        for task in &self.uploads {
            task.abort();
        }
        self.refresh.abort();
        self.changes.abort();
        self.index.abort();
    }
}

/// Mounts `account`'s Drive at `mountpoint`, answering on the current Tokio
/// runtime. Content written but not uploaded before (e.g. while offline, or
/// before a restart) is shown again and uploaded.
pub fn mount(
    services: Arc<Services>,
    account: Account,
    mountpoint: &Path,
    i18n: Localizer,
    events: EventSink,
) -> Result<StreamMount, String> {
    let staging = open_staging(&account)
        .map_err(|e| i18n.tr_args("error-storage", [("details", e.to_string().into())]))?;
    clear_stale_mount(mountpoint);
    let drive = IndexedDrive::new(
        services.drive.clone(),
        services.local.index.clone(),
        account.id.clone(),
    )
    .map_err(|e| i18n.tr_args("error-storage", [("details", e.to_string().into())]))?;
    let stream = Arc::new(AccountStream {
        drive,
        services,
        staging: Arc::new(staging),
        account,
        state: StreamState::new(StreamConfig::default()),
        quota: Mutex::default(),
        events,
        i18n: i18n.clone(),
        conflict_label: {
            let i18n = i18n.clone();
            Box::new(move || crate::conflict_label(&i18n))
        },
        refresh: tokio::sync::Notify::new(),
        uploads: Default::default(),
        uploads_wait: AtomicBool::new(false),
        changes: tokio::sync::Notify::new(),
        check: tokio::sync::Notify::new(),
        health: Mutex::default(),
    });
    let pending = stream.fs().recover().map_err(|e| i18n.app_error(&e))?;
    if pending > 0 {
        (stream.events)(StreamEvent::Log(
            i18n.tr_args("stream-pending", [("count", pending.into())]),
        ));
    }
    let mount = astradrive_adapter_fuse::mount(
        stream.clone(),
        mountpoint,
        tokio::runtime::Handle::current(),
    )
    .map_err(|e| {
        i18n.tr_args(
            "error-mount",
            [
                ("path", mountpoint.display().to_string().into()),
                ("details", e.to_string().into()),
            ],
        )
    })?;
    // Apart, so a large file does not hold up small ones saved meanwhile.
    let uploads = [(0, Uploads::Small), (1, Uploads::Large)].map(|(task, which)| {
        let stream = stream.clone();
        tokio::spawn(async move {
            loop {
                stream.upload_pending(which).await;
                // Whichever comes first: a file opened or closed, or the
                // periodic check.
                let woken = stream.uploads[task].notified();
                match stream.state.may_upload() {
                    true => drop(tokio::time::timeout(UPLOAD_CHECK_INTERVAL, woken).await),
                    false => woken.await,
                }
            }
        })
    });
    let indexing = stream.clone();
    let index = tokio::spawn(async move {
        loop {
            indexing.update_index().await;
            let interval = indexing.services.local.load_settings().map_or(
                astradrive_domain::Settings::DEFAULT_POLL_INTERVAL_SECS,
                |s| s.poll_interval_secs,
            );
            let _ = tokio::time::timeout(Duration::from_secs(interval), indexing.check.notified())
                .await;
        }
    });
    let changing = stream.clone();
    // Woken first by the first index update: what is queued is sent knowing
    // what changed in Drive meanwhile, and not while there is no connection.
    let changes = tokio::spawn(async move {
        loop {
            changing.changes.notified().await;
            if changing.up_to_date() {
                changing.send_changes().await;
            }
        }
    });
    let refreshing = stream.clone();
    let refresh = tokio::spawn(async move {
        loop {
            refreshing.refresh.notified().await;
            refreshing.refresh_listings().await;
        }
    });
    Ok(StreamMount {
        _mount: mount,
        uploads,
        refresh,
        changes,
        index,
        stream,
    })
}

/// The account's streamed files not uploaded yet. One folder per account:
/// its pending files belong to its Drive.
fn open_staging(account: &Account) -> Result<DiskStaging, PortError> {
    let data =
        astradrive_adapter_config::data_dir().ok_or_else(|| PortError::new("no data directory"))?;
    DiskStaging::open(data.join("staging").join(account.id.as_str()))
}

/// How many files written here `account` has not uploaded yet, whether its
/// Drive is mounted or not.
pub(crate) fn waiting_uploads(account: &Account) -> Result<usize, PortError> {
    let staged = open_staging(account)?.list()?;
    Ok(staged.iter().filter(|f| !f.stays_here()).count())
}

/// After a crash the mount point is left dead ("Transport endpoint is not
/// connected") and cannot be mounted again until it is unmounted.
pub(crate) fn clear_stale_mount(mountpoint: &Path) {
    let dead = matches!(std::fs::metadata(mountpoint), Err(e) if e.raw_os_error() == Some(107)); // ENOTCONN
    if dead {
        let _ = std::process::Command::new("fusermount3")
            .args(["-u", "-z"])
            .arg(mountpoint)
            .status();
    }
}

/// Whether a folder is empty (or missing), so a Drive can be mounted on it.
pub fn is_empty_dir(path: &Path) -> bool {
    std::fs::read_dir(path).map_or(true, |mut entries| entries.next().is_none())
}
