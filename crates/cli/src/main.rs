//! `astradrive` command-line interface: parses the command, runs the use
//! case, and prints the result with translations.

mod cli;

use std::process::{ExitCode, Stdio};
use std::sync::Arc;

use astradrive_adapter_dbus::Client;
use astradrive_application::AppError;
use astradrive_application::ports::{AccountRepository, PendingAuthorization};
use astradrive_application::use_cases::{set_cache_limit, set_sync_root};
use astradrive_composition::host::{self, StartError, SyncHost};
use astradrive_composition::{LocalServices, Services};
use astradrive_domain::{Account, DriveItemId, Email};
use astradrive_i18n::{FluentValue, Localizer};

use cli::{
    AccountCommand, ActivityCommand, CacheCommand, Command, ConfigCommand, OfflineCommand,
    TrashCommand,
};

fn main() -> ExitCode {
    let i18n = Localizer::from_system();
    let command = cli::parse(&i18n);
    // Multi-threaded: a streamed mount answers kernel requests on this runtime
    // while other work runs on it.
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("failed to start the async runtime");
    match runtime.block_on(run(command, &i18n)) {
        Ok(()) => ExitCode::SUCCESS,
        Err(message) => {
            if !message.is_empty() {
                eprintln!("{message}");
            }
            ExitCode::FAILURE
        }
    }
}

/// Returns the localized error message on failure (empty if already reported).
async fn run(command: Command, i18n: &Localizer) -> Result<(), String> {
    let app_error = |e: AppError| i18n.app_error(&e);
    match command {
        Command::Daemon => daemon(i18n).await?,
        Command::Offline(command) => offline(i18n, command).await?,
        Command::Cache(command) => cache(i18n, command).await?,
        Command::Activity(command) => activity(i18n, command).await?,
        Command::Trash(TrashCommand::List { email }) => {
            let services = Services::new(i18n).await?;
            let account = find_account(&services.local, &email, i18n)?;
            let entries = services
                .drive_trash()
                .list(&account)
                .await
                .map_err(app_error)?;
            if entries.is_empty() {
                println!("{}", i18n.tr("cli-trash-empty"));
            }
            for entry in entries {
                let location = entry
                    .location
                    .unwrap_or_else(|| i18n.tr("trash-location-unknown"));
                let line = i18n.tr_args(
                    "cli-trash-entry",
                    [
                        ("name", entry.item.name.into()),
                        ("location", location.into()),
                        ("id", entry.item.id.to_string().into()),
                    ],
                );
                match entry.trashed_at {
                    Some(at) => println!("{}  {line}", i18n.date_time(at)),
                    None => println!("{line}"),
                }
            }
        }
        Command::Trash(TrashCommand::Restore { email, id }) => {
            let services = Services::new(i18n).await?;
            let account = find_account(&services.local, &email, i18n)?;
            let trash = services.drive_trash();
            // Look it up first, to say where it went back to.
            let entry = trash
                .list(&account)
                .await
                .map_err(app_error)?
                .into_iter()
                .find(|e| e.item.id.as_str() == id);
            let item = trash
                .restore(&account, &DriveItemId::new(id))
                .await
                .map_err(app_error)?;
            println!(
                "{}",
                restored_message(i18n, &item.name, entry.and_then(|e| e.location))
            );
        }
        Command::Status => match Client::connect().await {
            None => println!("{}", i18n.tr("cli-status-not-running")),
            Some(client) => {
                let status = client
                    .status()
                    .await
                    .map_err(|e| i18n.tr_args("error-dbus", [("details", e.to_string().into())]))?;
                println!("{}", host::describe(i18n, &status));
                for (email, message) in status.errors.iter().skip(1) {
                    println!("{email}: {message}");
                }
            }
        },
        Command::Account(AccountCommand::List) => {
            let local = LocalServices::new(i18n)?;
            let list = local.list_accounts().map_err(app_error)?;
            if list.is_empty() {
                println!("{}", i18n.tr("cli-account-list-empty"));
            }
            for account in list {
                match account.display_name {
                    Some(name) => println!("{}  ({name})", account.email),
                    None => println!("{}", account.email),
                }
            }
        }
        Command::Account(AccountCommand::Add) => {
            let services = Services::new(i18n).await?;
            let add = services.add_account();
            let pending = add.start().await.map_err(app_error)?;
            println!(
                "{}\n\n  {}\n",
                i18n.tr("cli-account-add-open-url"),
                pending.url()
            );
            open_in_browser(pending.url());
            println!("{}", i18n.tr("cli-account-add-waiting"));
            let added = add.finish(pending).await.map_err(app_error)?;
            let email = added.info.account.email.to_string();
            println!(
                "{}",
                i18n.tr_args("account-added", [("email", email.into())])
            );
            println!("{}", i18n.quota(&added.info.quota));
            println!(
                "\n{}",
                i18n.tr_args(
                    "cli-account-add-stream",
                    [("path", added.folder.display().to_string().into())]
                )
            );
            wake_host().await;
        }
        Command::Account(AccountCommand::Status { email }) => {
            let services = Services::new(i18n).await?;
            let list = match email {
                Some(email) => vec![find_account(&services.local, &email, i18n)?],
                None => services.local.list_accounts().map_err(app_error)?,
            };
            if list.is_empty() {
                println!("{}", i18n.tr("cli-account-list-empty"));
            }
            let status = services.account_status();
            let mut failed = false;
            for account in list {
                match status.execute(&account).await {
                    Ok(info) => println!("{}: {}", info.account.email, i18n.quota(&info.quota)),
                    Err(e) => {
                        failed = true;
                        eprintln!("{}: {}", account.email, i18n.app_error(&e));
                    }
                }
            }
            if failed {
                // Each failure was already reported above.
                return Err(String::new());
            }
        }
        Command::Account(AccountCommand::Remove { email, force }) => {
            let email = Email::parse(&email).map_err(|e| i18n.domain_error(&e))?;
            let services = Services::new(i18n).await?;
            let removed = services
                .remove_account()
                .execute(&email, force)
                .await
                .map_err(app_error)?;
            wake_host().await;
            println!(
                "{}",
                i18n.tr_args(
                    "account-removed",
                    [("email", removed.account.email.to_string().into())]
                )
            );
            if let Err(e) = removed.revoked {
                eprintln!(
                    "{}",
                    i18n.tr_args("account-not-revoked", [("details", e.to_string().into())])
                );
            }
        }
        Command::Config(ConfigCommand::Show) => {
            let local = LocalServices::new(i18n)?;
            let settings = local.load_settings().map_err(app_error)?;
            println!(
                "{}",
                i18n.tr_args(
                    "cli-settings-sync-root",
                    [("path", settings.sync_root.display().to_string().into())]
                )
            );
        }
        Command::Config(ConfigCommand::SyncRoot { path }) => {
            // Relative paths are a convenience of the command line: resolve them here.
            let path = std::path::absolute(&path).unwrap_or(path);
            let local = LocalServices::new(i18n)?;
            set_sync_root(&local.settings, path.clone()).map_err(app_error)?;
            wake_host().await;
            println!(
                "{}",
                i18n.tr_args(
                    "cli-sync-root-changed",
                    [("path", path.display().to_string().into())]
                )
            );
        }
        Command::Sync => match Client::connect().await {
            None => return Err(i18n.tr("cli-status-not-running")),
            Some(client) => {
                client
                    .sync_now()
                    .await
                    .map_err(|e| i18n.tr_args("error-dbus", [("details", e.to_string().into())]))?;
                println!("{}", i18n.tr("cli-sync-requested"));
            }
        },
    }
    Ok(())
}

/// Runs background sync in the foreground until interrupted.
async fn daemon(i18n: &Localizer) -> Result<(), String> {
    let services = Arc::new(Services::new(i18n).await?);
    let interval = services
        .local
        .load_settings()
        .map_err(|e| i18n.app_error(&e))?
        .poll_interval_secs;
    let log = Box::new(|line: String| println!("{line}"));
    // Without a desktop, the log above already says everything.
    let host = match SyncHost::start(services, i18n.clone(), log, Box::new(|_| {})).await {
        Ok(host) => host,
        Err(StartError::AlreadyRunning) => return Err(i18n.tr("cli-daemon-already-running")),
        Err(StartError::Bus(details)) => {
            return Err(i18n.tr_args("error-dbus", [("details", details.into())]));
        }
    };
    println!(
        "{}",
        i18n.tr_args(
            "cli-daemon-started",
            [("secs", FluentValue::from(interval))]
        )
    );
    astradrive_composition::asked_to_end().await;
    host.shutdown().await;
    println!("{}", i18n.tr("cli-daemon-stopped"));
    Ok(())
}

/// Tells the background process, if it runs, to look at what changed now.
async fn wake_host() {
    if let Some(client) = Client::connect().await {
        let _ = client.sync_now().await;
    }
}

/// Offline items: given by their path inside a streamed account's folder.
async fn offline(i18n: &Localizer, command: OfflineCommand) -> Result<(), String> {
    let services = Services::new(i18n).await?;
    let settings = services
        .local
        .load_settings()
        .map_err(|e| i18n.app_error(&e))?;
    let offline = services.offline();
    let accounts = services
        .local
        .list_accounts()
        .map_err(|e| i18n.app_error(&e))?;
    // Which streamed account a path is in, and where inside it.
    let locate = |path: &std::path::Path| -> Result<(Account, std::path::PathBuf), String> {
        let path = std::path::absolute(path).unwrap_or_else(|_| path.to_owned());
        for account in &accounts {
            if let Ok(rest) = path.strip_prefix(settings.account_dir(account)) {
                return Ok((account.clone(), rest.to_owned()));
            }
        }
        Err(i18n.tr_args(
            "cli-offline-outside",
            [("path", path.display().to_string().into())],
        ))
    };
    match command {
        OfflineCommand::Add { path } => {
            let (account, relative) = locate(&path)?;
            let item = offline
                .add(&account, &relative)
                .await
                .map_err(|e| i18n.app_error(&e))?;
            println!(
                "{}",
                i18n.tr_args("cli-offline-added", [("name", item.name.into())])
            );
            wake_host().await;
        }
        OfflineCommand::Remove { path } => {
            let (account, relative) = locate(&path)?;
            let item = offline
                .remove_path(&account, &relative)
                .await
                .map_err(|e| i18n.app_error(&e))?;
            println!(
                "{}",
                i18n.tr_args("cli-offline-removed", [("name", item.name.into())])
            );
            wake_host().await;
        }
        OfflineCommand::List => {
            let mut any = false;
            for account in &accounts {
                for item in offline
                    .status(account)
                    .await
                    .map_err(|e| i18n.app_error(&e))?
                {
                    any = true;
                    let progress = i18n.tr_args(
                        if item.complete() {
                            "offline-complete"
                        } else {
                            "offline-progress"
                        },
                        [
                            ("cached", i18n.bytes(item.bytes_cached).into()),
                            ("total", i18n.bytes(item.bytes_total).into()),
                        ],
                    );
                    println!("{}  {}  ({progress})", account.email, item.item.name);
                }
            }
            if !any {
                println!("{}", i18n.tr("cli-offline-empty"));
            }
        }
    }
    Ok(())
}

/// How many lines `activity show` prints per account.
const ACTIVITY_LINES: usize = 50;

async fn activity(i18n: &Localizer, command: ActivityCommand) -> Result<(), String> {
    let app_error = |e: AppError| i18n.app_error(&e);
    let services = Services::new(i18n).await?;
    let activities = services.activities();
    match command {
        ActivityCommand::Show { email } => {
            let accounts = match email {
                Some(email) => vec![find_account(&services.local, &email, i18n)?],
                None => services.local.list_accounts().map_err(app_error)?,
            };
            let mut any = false;
            for account in &accounts {
                for conflict in activities.conflicts(account).map_err(app_error)? {
                    any = true;
                    let args = [
                        ("id", conflict.seq.to_string().into()),
                        ("name", conflict.drives.name.into()),
                        ("mine", i18n.date_time(conflict.mine.modified).into()),
                        ("drives", i18n.date_time(conflict.drives.modified).into()),
                    ];
                    println!("{}", i18n.tr_args("cli-activity-conflict", args));
                }
                let lines = activities.recent(account, ACTIVITY_LINES);
                for line in lines.map_err(app_error)? {
                    any = true;
                    let at = i18n.date_time(line.activity.at);
                    let what = i18n.happened(&line.activity.happened);
                    let folder = line.folder.as_ref().map(|f| format!(" · {f}"));
                    let folder = folder.unwrap_or_default();
                    println!("{at}  {}  ({what}{folder})", i18n.line_name(&line));
                }
            }
            if !any {
                println!("{}", i18n.tr("cli-activity-empty"));
            }
        }
        ActivityCommand::Resolve { id, keep } => {
            for account in services.local.list_accounts().map_err(app_error)? {
                let conflicts = activities.conflicts(&account).map_err(app_error)?;
                let Some(conflict) = conflicts.iter().find(|c| c.seq.to_string() == id) else {
                    continue;
                };
                let decided = activities.decide(&account, conflict, keep).await;
                wake_host().await;
                decided.map_err(app_error)?;
                let name = [("name", conflict.drives.name.clone().into())];
                println!("{}", i18n.tr_args("gui-conflict-done", name));
                return Ok(());
            }
            return Err(i18n.tr_args("cli-activity-unknown", [("id", id.into())]));
        }
    }
    Ok(())
}

/// The cache of streamed files, shared by every streamed account.
async fn cache(i18n: &Localizer, command: CacheCommand) -> Result<(), String> {
    let app_error = |e: AppError| i18n.app_error(&e);
    if let CacheCommand::Limit { bytes } = command {
        let local = LocalServices::new(i18n)?;
        let limit = set_cache_limit(&local.settings, bytes).map_err(app_error)?;
        println!(
            "{}",
            i18n.tr_args("cli-cache-limit-set", [("limit", i18n.bytes(limit).into())])
        );
        wake_host().await;
        return Ok(());
    }
    let services = Services::new(i18n).await?;
    let settings = services.local.load_settings().map_err(app_error)?;
    let accounts = services.local.list_accounts().map_err(app_error)?;
    let offline = services.offline();
    match command {
        CacheCommand::Show => {
            let usage = offline.cache_usage(&accounts).await.map_err(app_error)?;
            println!("{}", cache_usage_message(i18n, usage, settings.cache_limit));
        }
        CacheCommand::Clear => {
            let freed = offline.clear_cache(&accounts).await.map_err(app_error)?;
            println!(
                "{}",
                i18n.tr_args("cache-cleared", [("freed", i18n.bytes(freed).into())])
            );
        }
        CacheCommand::Limit { .. } => unreachable!("handled above"),
    }
    Ok(())
}

fn cache_usage_message(
    i18n: &Localizer,
    usage: astradrive_application::use_cases::CacheUsage,
    limit: u64,
) -> String {
    i18n.tr_args(
        "cache-usage",
        [
            ("used", i18n.bytes(usage.used).into()),
            ("limit", i18n.bytes(limit).into()),
            ("offline", i18n.bytes(usage.offline).into()),
        ],
    )
}

fn restored_message(i18n: &Localizer, name: &str, location: Option<String>) -> String {
    match location {
        Some(location) => i18n.tr_args(
            "trash-restored",
            [
                ("name", name.to_owned().into()),
                ("location", location.into()),
            ],
        ),
        None => i18n.tr_args("trash-restored-unknown", [("name", name.to_owned().into())]),
    }
}

fn find_account(local: &LocalServices, email: &str, i18n: &Localizer) -> Result<Account, String> {
    let email = Email::parse(email).map_err(|e| i18n.domain_error(&e))?;
    local
        .accounts
        .find_by_email(&email)
        .map_err(|e| i18n.app_error(&AppError::Storage(e)))?
        .ok_or_else(|| i18n.app_error(&AppError::AccountNotFound(email)))
}

/// Best effort: the URL is also printed, for headless sessions.
fn open_in_browser(url: &str) {
    let _ = std::process::Command::new("xdg-open")
        .arg(url)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn();
}
