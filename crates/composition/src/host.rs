//! The long-running service: keeps every account's Drive mounted. Shared by
//! the tray app and `astradrive daemon`, controllable in-process and over D-Bus.

use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, SystemTime};

use astradrive_adapter_dbus::{
    HostControl, HostStatus, STATE_IDLE, STATE_OFFLINE, STATE_SYNCING, ServeError, UPLOAD_FAILED,
    UPLOAD_SENDING, UPLOAD_WAITING, Upload,
};
use astradrive_application::AppError;
use astradrive_application::ports::BlockCache;
use astradrive_application::streaming::UploadState;
use astradrive_application::use_cases::OfflineFile;
use astradrive_domain::{Account, AccountId, DriveItemId, Settings};
use astradrive_i18n::{FluentValue, Localizer};
use tokio::sync::{mpsc, oneshot, watch};
use tokio::time::Instant;

use crate::Services;

/// How often the status shown in the tray is brought up to date.
const STATUS_INTERVAL: Duration = Duration::from_secs(2);

/// Per account, of the files not in Drive yet: there may be thousands.
const UPLOADS_SHOWN: usize = 20;

const MOUNT_RETRY: Duration = Duration::from_secs(5);

/// Offline files are looked at on disk again this often though nothing
/// changed, should some be missing.
const RECHECK: Duration = Duration::from_secs(60 * 60);

/// Offline files downloaded at the same time. Google takes over a second to
/// answer, however small the file, but answers this many at once as fast as one.
const DOWNLOADS: usize = 16;

#[derive(Debug)]
enum Command {
    SyncNow,
    /// Unmount and stop; answered once done.
    Shutdown(oneshot::Sender<()>),
}

/// Translated line describing something that happened, for logs.
pub type LogSink = Box<dyn Fn(String) + Send + Sync>;

/// Receives what deserves the user's attention, for desktop notifications.
pub type NoticeSink = Box<dyn Fn(Notice) + Send + Sync>;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NoticeKind {
    /// Files changed on both sides were kept as conflict copies.
    ConflictCopies,
    /// Something keeps an account from working.
    Problem,
}

/// Something to tell the user, already translated.
#[derive(Debug, Clone)]
pub struct Notice {
    pub kind: NoticeKind,
    pub account: String,
    pub title: String,
    pub body: String,
}

/// Where background sync reports to. Each problem is notified once, until
/// the account syncs fine again.
struct Reporter {
    log: LogSink,
    notify: NoticeSink,
    last_problem: Mutex<HashMap<String, String>>,
}

/// Handle to the running background sync. Dropping it stops the sync.
pub struct SyncHost {
    control: Arc<Control>,
    task: tokio::task::JoinHandle<()>,
    _bus: zbus::Connection,
}

/// Shared with the D-Bus service and the loop.
struct Control {
    commands: mpsc::UnboundedSender<Command>,
    status: watch::Receiver<HostStatus>,
    uploads: watch::Receiver<Vec<Upload>>,
}

impl HostControl for Control {
    fn status(&self) -> HostStatus {
        self.status.borrow().clone()
    }

    fn uploads(&self) -> Vec<Upload> {
        self.uploads.borrow().clone()
    }

    fn sync_now(&self) {
        let _ = self.commands.send(Command::SyncNow);
    }
}

#[derive(Debug)]
pub enum StartError {
    /// Another process (tray app or daemon) already runs background sync.
    AlreadyRunning,
    Bus(String),
}

impl SyncHost {
    /// Starts background sync on the current Tokio runtime and publishes it on
    /// D-Bus. Only one process per session may run it.
    pub async fn start(
        services: Arc<Services>,
        i18n: Localizer,
        log: LogSink,
        notify: NoticeSink,
    ) -> Result<Self, StartError> {
        let (commands, receiver) = mpsc::unbounded_channel();
        let (status_tx, status) = watch::channel(HostStatus {
            state: STATE_IDLE.into(),
            ..HostStatus::default()
        });
        let (uploads_tx, uploads) = watch::channel(Vec::new());
        let control = Arc::new(Control {
            commands,
            status,
            uploads,
        });
        let bus = astradrive_adapter_dbus::serve(control.clone())
            .await
            .map_err(|e| match e {
                ServeError::AlreadyRunning => StartError::AlreadyRunning,
                ServeError::Bus(e) => StartError::Bus(e.to_string()),
            })?;
        let reporter = Arc::new(Reporter {
            log,
            notify,
            last_problem: Mutex::default(),
        });
        let task = tokio::spawn(run(
            services, i18n, reporter, receiver, status_tx, uploads_tx,
        ));
        Ok(Self {
            control,
            task,
            _bus: bus,
        })
    }

    pub fn status(&self) -> watch::Receiver<HostStatus> {
        self.control.status.clone()
    }

    pub fn sync_now(&self) {
        self.control.sync_now();
    }

    /// Unmounts streamed folders and stops background sync. Call it before
    /// the process exits.
    pub async fn shutdown(&self) {
        let (done, wait) = oneshot::channel();
        if self.control.commands.send(Command::Shutdown(done)).is_ok() {
            let _ = wait.await;
        }
    }
}

impl Drop for SyncHost {
    /// Safe at any point: what was written waits on disk for the next start.
    fn drop(&mut self) {
        self.task.abort();
    }
}

fn unix_time(time: SystemTime) -> i64 {
    let since = time.duration_since(SystemTime::UNIX_EPOCH);
    i64::try_from(since.unwrap_or_default().as_secs()).unwrap_or(i64::MAX)
}

async fn run(
    services: Arc<Services>,
    i18n: Localizer,
    reporter: Arc<Reporter>,
    mut commands: mpsc::UnboundedReceiver<Command>,
    status: watch::Sender<HostStatus>,
    uploads: watch::Sender<Vec<Upload>>,
) {
    let mut mounts = Mounts::default();
    loop {
        let settings = services.local.load_settings();
        let interval = settings
            .as_ref()
            .map_or(Settings::DEFAULT_POLL_INTERVAL_SECS, |s| {
                s.poll_interval_secs
            });
        let accounts = settings.and_then(|settings| {
            let accounts = services.local.list_accounts()?;
            mounts.reconcile(&services, &settings, &accounts, &i18n, &reporter);
            Ok(accounts)
        });
        let broken = accounts.err().map(|e| i18n.app_error(&e));
        let round = SystemTime::now();
        // A mount that failed (e.g. right after a crash) is tried again soon.
        let interval = Duration::from_secs(interval);
        let next = Instant::now()
            + if mounts.unmounted.is_empty() && mounts.unmounting.is_empty() {
                interval
            } else {
                interval.min(MOUNT_RETRY)
            };
        loop {
            let current = mounts.status(&i18n, round, broken.clone());
            status.send_if_modified(|status| {
                let changed = *status != current;
                *status = current;
                changed
            });
            uploads.send_replace(mounts.uploads());
            tokio::select! {
                () = tokio::time::sleep_until(next) => break,
                () = tokio::time::sleep(STATUS_INTERVAL) => {}
                command = commands.recv() => match command {
                    None => return,
                    Some(Command::SyncNow) => {
                        mounts.check_now();
                        mounts.look_again();
                        break;
                    }
                    Some(Command::Shutdown(done)) => {
                        mounts.unmount_all().await;
                        let _ = done.send(());
                        return;
                    }
                },
            }
        }
    }
}

type OfflineItems = BTreeMap<AccountId, BTreeSet<DriveItemId>>;

/// The offline items, and the state of each account's index: while neither
/// changes, there is nothing new to download.
type ToKeep = (OfflineItems, BTreeMap<AccountId, u64>);

type Pins = Arc<Mutex<HashMap<AccountId, Vec<(DriveItemId, String)>>>>;

/// How keeping things offline is going.
#[derive(Default)]
struct Downloads {
    bytes_left: AtomicU64,
    /// What keeps an account's files from being downloaded, per email.
    problems: Mutex<HashMap<String, String>>,
}

impl Downloads {
    fn done(&self, bytes: u64) {
        let left = |left: u64| Some(left.saturating_sub(bytes));
        let _ = self
            .bytes_left
            .fetch_update(Ordering::Relaxed, Ordering::Relaxed, left);
    }

    fn set_problem(&self, email: String, problem: Option<String>) {
        if let Ok(mut problems) = self.problems.lock() {
            match problem {
                Some(problem) => problems.insert(email, problem),
                None => problems.remove(&email),
            };
        }
    }
}

/// Downloads `files`, several at a time, and returns how many could not be.
/// One that fails does not hold up the others, except when they would fail
/// alike (no connection, a full disk).
async fn download_all(
    services: &Arc<Services>,
    account: &Account,
    files: Vec<(OfflineFile, u64)>,
    downloads: &Arc<Downloads>,
) -> Result<u64, AppError> {
    let queue = Arc::new(Mutex::new(VecDeque::from(files)));
    let mut workers = tokio::task::JoinSet::new();
    for _ in 0..DOWNLOADS {
        let (services, account) = (services.clone(), account.clone());
        let (queue, downloads) = (queue.clone(), downloads.clone());
        workers.spawn(async move {
            let mut failed = 0;
            loop {
                let next = queue.lock().ok().and_then(|mut q| q.pop_front());
                let Some((file, bytes)) = next else {
                    return Ok(failed);
                };
                match services.offline().download(&account, &[file]).await {
                    Ok(_) => {}
                    Err(AppError::Drive(e)) if !e.is_unreachable() => failed += 1,
                    Err(e) => return Err(e),
                }
                downloads.done(bytes);
            }
        });
    }
    let mut failed = 0;
    while let Some(worker) = workers.join_next().await {
        match worker {
            Ok(Ok(count)) => failed += count,
            Ok(Err(e)) => {
                workers.shutdown().await;
                return Err(e);
            }
            // It panicked, on one file.
            Err(_) => failed += 1,
        }
    }
    Ok(failed)
}

/// The Drives mounted by this host.
#[derive(Default)]
struct Mounts {
    mounted: HashMap<AccountId, (PathBuf, crate::stream::StreamMount)>,
    unmounting: HashMap<AccountId, tokio::task::JoinHandle<()>>,
    /// Keeps offline items downloaded; one run at a time.
    offline: Option<tokio::task::JoinHandle<()>>,
    /// What that run keeps offline.
    wanted: OfflineItems,
    /// What the last run that got everything found to keep, and when.
    kept: Arc<Mutex<Option<(Instant, ToKeep)>>>,
    /// The files each account keeps offline, as last known.
    pins: Pins,
    downloads: Arc<Downloads>,
    /// Accounts that could not be mounted, and why.
    unmounted: Vec<(String, String)>,
}

impl Mounts {
    fn check_now(&self) {
        for (_, mount) in self.mounted.values() {
            mount.check_now();
        }
    }

    fn uploads(&self) -> Vec<Upload> {
        let mounts = self.mounted.values();
        mounts
            .flat_map(|(_, mount)| {
                let files = mount.unsent_files(UPLOADS_SHOWN).into_iter();
                files.map(|file| Upload {
                    account: mount.account().email.to_string(),
                    name: file.name,
                    state: match file.state {
                        UploadState::Sending => UPLOAD_SENDING,
                        UploadState::Failed => UPLOAD_FAILED,
                        UploadState::Waiting => UPLOAD_WAITING,
                    }
                    .into(),
                    sent: file.sent,
                    size: file.size,
                })
            })
            .collect()
    }

    /// `round` is when accounts were last looked at, and `broken` why they
    /// could not be.
    fn status(&self, i18n: &Localizer, round: SystemTime, broken: Option<String>) -> HostStatus {
        let mut status = HostStatus {
            last_check: unix_time(round),
            errors: broken.map(|e| (String::new(), e)).into_iter().collect(),
            ..HostStatus::default()
        };
        status.errors.extend(self.unmounted.iter().cloned());
        let mut offline = false;
        for (_, mount) in self.mounted.values() {
            let email = mount.account().email.to_string();
            let (health, waiting) = (mount.health(), mount.waiting());
            status.last_check = status
                .last_check
                .min(health.last_check.map_or(0, unix_time));
            status.waiting += waiting.files as u64;
            offline |= health.offline;
            let failed = waiting
                .failed
                .into_iter()
                .map(|name| i18n.tr_args("notify-upload-failed-title", [("name", name.into())]));
            let undownloaded = self.downloads.problems.lock().ok();
            let undownloaded = undownloaded.and_then(|problems| problems.get(&email).cloned());
            let problems = health.problem.into_iter().chain(failed).chain(undownloaded);
            status.errors.extend(problems.map(|p| (email.clone(), p)));
        }
        status.downloading = self.downloads.bytes_left.load(Ordering::Relaxed);
        status.state = match status.waiting + status.downloading {
            _ if offline => STATE_OFFLINE,
            0 => STATE_IDLE,
            _ => STATE_SYNCING,
        }
        .into();
        status
    }

    /// Offline files are looked at on disk again, though nothing changed.
    fn look_again(&self) {
        *self.kept.lock().unwrap_or_else(PoisonError::into_inner) = None;
    }

    /// Pins the files of every streamed account's offline items and
    /// downloads what is missing, in the background.
    fn refresh_offline(
        &mut self,
        services: &Arc<Services>,
        accounts: Vec<Account>,
        wanted: &OfflineItems,
        reporter: &Arc<Reporter>,
        i18n: &Localizer,
    ) {
        if let Some(task) = self.offline.as_ref().filter(|task| !task.is_finished()) {
            if self.wanted == *wanted {
                return;
            }
            // Something else is to be kept offline now: not only once all of
            // the rest is downloaded.
            task.abort();
        }
        let mounted = self.mounted.iter();
        let indexes = mounted.map(|(id, (_, mount))| (id.clone(), mount.index_changes()));
        let to_keep = (wanted.clone(), indexes.collect());
        let mut last = self.kept.lock().unwrap_or_else(PoisonError::into_inner);
        if matches!(&*last, Some((at, kept)) if *kept == to_keep && at.elapsed() < RECHECK) {
            return;
        }
        *last = None;
        drop(last);
        self.wanted.clone_from(wanted);
        let kept = self.kept.clone();
        let (services, reporter, i18n) = (services.clone(), reporter.clone(), i18n.clone());
        let (pins, downloads) = (self.pins.clone(), self.downloads.clone());
        self.offline = Some(tokio::spawn(async move {
            let mut complete = true;
            let mut wanted = Vec::new();
            if let Ok(mut pins) = pins.lock() {
                pins.retain(|id, _| accounts.iter().any(|a| a.id == *id));
            }
            let count = accounts.len();
            for account in accounts {
                match services.offline().files(&account).await {
                    Ok(files) => {
                        let keep = files.iter().map(|f| (f.id.clone(), f.version.clone()));
                        if let Ok(mut pins) = pins.lock() {
                            pins.insert(account.id.clone(), keep.collect());
                        }
                        wanted.push((account, files));
                    }
                    Err(e) => {
                        complete = false;
                        (reporter.log)(format!("{}: {}", account.email, i18n.app_error(&e)));
                    }
                }
            }
            // Looks at every block on disk.
            let local = services.clone();
            let looked = tokio::task::spawn_blocking(move || {
                // Pinned first: what is about to be downloaded is never
                // evicted. Pinning replaces what was pinned: not before
                // knowing all of it. Locked meanwhile, or an aborted run
                // could still undo what the one after it pinned.
                if let Ok(pins) = pins.lock()
                    && pins.len() == count
                {
                    let all: Vec<_> = pins.values().flatten().cloned().collect();
                    local.cache.pin(&all);
                }
                let lacking = |files| local.offline().missing(files);
                let wanted = wanted.into_iter().map(|(a, files)| (a, lacking(files)));
                wanted.collect::<Vec<_>>()
            });
            let Ok(wanted) = looked.await else { return };
            let bytes = wanted.iter().flat_map(|(_, files)| files).map(|(_, n)| n);
            downloads.bytes_left.store(bytes.sum(), Ordering::Relaxed);
            for (account, files) in wanted {
                let email = account.email.to_string();
                match download_all(&services, &account, files, &downloads).await {
                    Ok(0) => downloads.set_problem(email, None),
                    Ok(failed) => {
                        complete = false;
                        let count = [("count", failed.into())];
                        let problem = i18n.tr_args("status-download-failed", count);
                        downloads.set_problem(email, Some(problem));
                    }
                    Err(e) => {
                        complete = false;
                        let problem = i18n.app_error(&e);
                        (reporter.log)(format!("{email}: {problem}"));
                        // Without a connection there is nothing to tell: what
                        // is left to download stays so until the next round.
                        downloads.set_problem(email, (!e.is_unreachable()).then_some(problem));
                    }
                }
            }
            if complete && let Ok(mut kept) = kept.lock() {
                *kept = Some((Instant::now(), to_keep));
            }
        }));
    }

    /// Unmounts everything, waiting until done: before the process exits,
    /// or the folders are left as dead mounts ("not connected").
    async fn unmount_all(&mut self) {
        if let Some(task) = self.offline.take() {
            task.abort();
        }
        let unmounts: Vec<_> = self
            .mounted
            .drain()
            .map(|(_, mount)| tokio::task::spawn_blocking(move || drop(mount)))
            .collect();
        for unmount in unmounts {
            let _ = unmount.await;
        }
    }

    /// Mounts accounts just added and unmounts the ones removed.
    fn reconcile(
        &mut self,
        services: &Arc<Services>,
        settings: &Settings,
        accounts: &[Account],
        i18n: &Localizer,
        reporter: &Arc<Reporter>,
    ) {
        // A mount left by a crash makes the folder unusable.
        for account in accounts {
            crate::stream::clear_stale_mount(&settings.account_dir(account));
        }
        let wanted: HashMap<AccountId, (&Account, PathBuf)> = accounts
            .iter()
            .map(|a| (a.id.clone(), (a, settings.account_dir(a))))
            .collect();
        // Unmounted when dropped (also remounted if the sync folder moved).
        // Unmounting runs `fusermount`: not on this runtime's threads.
        let stale: Vec<AccountId> = self
            .mounted
            .iter()
            .filter(|(id, (dir, mount))| match wanted.get(*id) {
                // Not while a program writes a file there: it would lose it.
                Some((_, wanted_dir)) => wanted_dir != dir && !mount.writing(),
                None => true,
            })
            .map(|(id, _)| id.clone())
            .collect();
        for id in stale {
            if let Some(mount) = self.mounted.remove(&id) {
                let task = tokio::task::spawn_blocking(move || drop(mount));
                self.unmounting.insert(id, task);
            }
        }
        self.unmounting.retain(|_, task| !task.is_finished());
        // Changed in Preferences or from the CLI.
        if services.cache.limit() != settings.cache_limit {
            let cache = services.cache.clone();
            let limit = settings.cache_limit;
            tokio::task::spawn_blocking(move || cache.set_limit(limit));
        }
        let streamed: Vec<Account> = wanted.values().map(|(a, _)| (*a).clone()).collect();
        let mut unmounted = Vec::new();
        for (id, (account, dir)) in wanted {
            // Two mounts at once would both upload what waits.
            if self.mounted.contains_key(&id) || self.unmounting.contains_key(&id) {
                continue;
            }
            // Logged too (`daemon` shows no notifications), once per problem:
            // mounting is tried again every round.
            let mut problem = |message: String| {
                unmounted.push((account.email.to_string(), message.clone()));
                let line = format!("{}: {message}", account.email);
                let new = reporter.problem(Notice {
                    kind: NoticeKind::Problem,
                    title: i18n.tr_args(
                        "notify-mount-failed-title",
                        [("email", account.email.to_string().into())],
                    ),
                    body: message,
                    account: account.email.to_string(),
                });
                if new {
                    (reporter.log)(line);
                }
            };
            if std::fs::create_dir_all(&dir).is_err() || !crate::stream::is_empty_dir(&dir) {
                problem(i18n.tr_args(
                    "error-mount-not-empty",
                    [("path", dir.display().to_string().into())],
                ));
                continue;
            }
            match crate::stream::mount(
                services.clone(),
                account.clone(),
                &dir,
                i18n.clone(),
                stream_events(reporter.clone(), i18n.clone()),
            ) {
                Ok(mount) => {
                    reporter.recovered(account.email.as_str());
                    self.mounted.insert(id, (dir, mount));
                }
                Err(message) => problem(message),
            }
        }
        self.unmounted = unmounted;
        if !streamed.is_empty() {
            self.refresh_offline(services, streamed, &settings.offline, reporter, i18n);
        }
    }
}

/// Mount events, as logs and notifications.
fn stream_events(reporter: Arc<Reporter>, i18n: Localizer) -> crate::stream::EventSink {
    use crate::stream::StreamEvent;
    Box::new(move |event| match event {
        StreamEvent::Log(line) => (reporter.log)(line),
        StreamEvent::ConflictCopy { account, name } => {
            (reporter.log)(i18n.tr_args("sync-conflict-copy", [("path", name.clone().into())]));
            reporter.notice(Notice {
                kind: NoticeKind::ConflictCopies,
                title: i18n.tr_args("notify-conflict-title", [("count", FluentValue::from(1))]),
                body: name,
                account,
            });
        }
        StreamEvent::MovedTo {
            account,
            name,
            folder,
        } => {
            let args = || {
                [
                    ("name", FluentValue::from(name.clone())),
                    ("folder", FluentValue::from(folder.clone())),
                ]
            };
            (reporter.log)(format!(
                "{account}: {}",
                i18n.tr_args("sync-moved-to", args())
            ));
            reporter.notice(Notice {
                kind: NoticeKind::ConflictCopies,
                title: i18n.tr_args("notify-moved-title", args()),
                body: i18n.tr("notify-moved-body"),
                account,
            });
        }
        StreamEvent::Recovered { account } => reporter.recovered(&account),
        StreamEvent::Problem { account, message } => {
            (reporter.log)(format!("{account}: {message}"));
            reporter.problem(Notice {
                kind: NoticeKind::Problem,
                title: i18n.tr_args("notify-problem-title", [("email", account.clone().into())]),
                body: message,
                account,
            });
        }
        StreamEvent::ChangeUndone {
            account,
            name,
            message,
        } => {
            let title = i18n.tr_args("notify-change-undone-title", [("name", name.into())]);
            (reporter.log)(format!("{account}: {title}: {message}"));
            (reporter.notify)(Notice {
                kind: NoticeKind::Problem,
                title,
                body: message,
                account,
            });
        }
        StreamEvent::UploadFailed {
            account,
            name,
            message,
        } => {
            (reporter.log)(format!("{account}: {name}: {message}"));
            reporter.problem(Notice {
                kind: NoticeKind::Problem,
                title: i18n.tr_args("notify-upload-failed-title", [("name", name.into())]),
                body: message,
                account,
            });
        }
    })
}

impl Reporter {
    fn notice(&self, notice: Notice) {
        (self.notify)(notice);
    }

    /// Notifies a problem unless the same one was already notified. Returns
    /// whether it was.
    fn problem(&self, notice: Notice) -> bool {
        let Ok(mut last) = self.last_problem.lock() else {
            return false;
        };
        if last.get(&notice.account) == Some(&notice.body) {
            return false;
        }
        last.insert(notice.account.clone(), notice.body.clone());
        drop(last);
        self.notice(notice);
        true
    }

    fn recovered(&self, email: &str) {
        if let Ok(mut last) = self.last_problem.lock() {
            last.remove(email);
        }
    }
}

/// The status in words, for people.
pub struct Summary {
    pub title: String,
    pub problems: Vec<String>,
    /// More about it: what is left to download, or how long ago changes were
    /// last looked for.
    pub detail: Option<String>,
}

pub fn summary(i18n: &Localizer, status: &HostStatus) -> Summary {
    let count = |id| i18n.tr_args(id, [("count", FluentValue::from(status.waiting))]);
    let mut detail = None;
    let title = match status.state.as_str() {
        STATE_OFFLINE if status.waiting > 0 => count("status-offline-waiting"),
        STATE_OFFLINE => i18n.tr("status-offline"),
        STATE_SYNCING if status.waiting > 0 => count("status-uploading"),
        STATE_SYNCING => {
            let size = i18n.bytes(status.downloading);
            detail = Some(i18n.tr_args("status-left", [("size", size.into())]));
            i18n.tr("status-downloading")
        }
        _ if status.last_check == 0 && status.errors.is_empty() => i18n.tr("status-starting"),
        _ => {
            if status.last_check > 0 {
                let minutes = (unix_time(SystemTime::now()) - status.last_check).max(0) / 60;
                let minutes = [("minutes", FluentValue::from(minutes))];
                detail = Some(i18n.tr_args("status-checked-ago", minutes));
            }
            i18n.tr(if status.errors.is_empty() {
                "status-up-to-date"
            } else {
                "status-attention"
            })
        }
    };
    let problems = status.errors.iter().map(|(email, message)| {
        if email.is_empty() {
            return message.clone();
        }
        let args = [("email", email.into()), ("message", message.into())];
        i18n.tr_args("status-problem", args)
    });
    Summary {
        title,
        problems: problems.collect(),
        detail,
    }
}

/// The same in a few lines, for the tray and the terminal: only the first
/// problem.
pub fn describe(i18n: &Localizer, status: &HostStatus) -> String {
    let summary = summary(i18n, status);
    let line = match summary.detail {
        Some(detail) => format!("{} · {detail}", summary.title),
        None => summary.title,
    };
    match summary.problems.first() {
        Some(problem) => format!("{line}\n{problem}"),
        None => line,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn reporter(sent: Arc<Mutex<Vec<String>>>) -> Reporter {
        Reporter {
            log: Box::new(|_| {}),
            notify: Box::new(move |n| sent.lock().unwrap().push(n.body)),
            last_problem: Mutex::default(),
        }
    }

    fn problem(body: &str) -> Notice {
        Notice {
            kind: NoticeKind::Problem,
            account: "ana@x.com".into(),
            title: String::new(),
            body: body.into(),
        }
    }

    #[test]
    fn never_says_up_to_date_while_changes_wait_or_something_fails() {
        let i18n = Localizer::new("en-US");
        let status = |state: &str, waiting, errors: &[&str]| {
            let status = HostStatus {
                state: state.into(),
                waiting,
                downloading: 0,
                last_check: unix_time(SystemTime::now()),
                errors: errors
                    .iter()
                    .map(|e| ("ana@x.com".into(), (*e).into()))
                    .collect(),
            };
            describe(&i18n, &status)
        };
        assert!(status(STATE_IDLE, 0, &[]).starts_with("Up to date"));
        assert!(status(STATE_SYNCING, 2, &[]).starts_with("Sending 2 changes"));
        let downloading = HostStatus {
            state: STATE_SYNCING.into(),
            downloading: 3 << 20,
            ..HostStatus::default()
        };
        let downloading = describe(&i18n, &downloading);
        assert_eq!(downloading, "Downloading offline files · 3 MB left");
        let offline = status(STATE_OFFLINE, 1, &[]);
        assert!(offline.contains("1 change will be sent"), "{offline}");
        let failing = status(STATE_IDLE, 0, &["sign in again"]);
        assert!(!failing.contains("Up to date"), "{failing}");
        assert!(failing.contains("sign in again"), "{failing}");
    }

    #[test]
    fn each_problem_is_notified_once_until_it_recovers() {
        let sent = Arc::new(Mutex::new(Vec::new()));
        let reporter = reporter(sent.clone());

        reporter.problem(problem("offline"));
        reporter.problem(problem("offline"));
        reporter.problem(problem("token expired"));
        reporter.recovered("ana@x.com");
        reporter.problem(problem("offline"));

        assert_eq!(
            *sent.lock().unwrap(),
            ["offline", "token expired", "offline"]
        );
    }
}
