//! Composition root shared by the front-ends: builds the concrete adapters.
//! Each failure is returned as a localized message, ready to show.

pub mod host;
pub mod stream;

use std::collections::BTreeMap;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::sync::Arc;

use astradrive_adapter_cache::DiskBlockCache;
use astradrive_adapter_config::{TomlAccountRepository, TomlSettingsRepository};
use astradrive_adapter_google::{
    CLIENT_ID_VAR, CLIENT_SECRET_VAR, CallbackPage, ClientConfig, ClientConfigError,
    GoogleAuthenticator, GoogleDrive, http_client,
};
use astradrive_adapter_keyring::KeyringCredentialStore;
use astradrive_adapter_sqlite::SqliteDriveIndex;
use astradrive_application::ports::{AccountRepository, SettingsRepository};
use astradrive_application::streaming::StreamConfig;
use astradrive_application::use_cases::{
    Activities, AddAccount, DriveTrash, GetAccountStatus, Offline, RemoveAccount,
};
use astradrive_application::{AppError, TokenProvider};
use astradrive_domain::{Account, Settings};
use astradrive_i18n::Localizer;

/// A sign-in started by [`Services::add_account`], waiting for the user.
pub type PendingSignIn = astradrive_adapter_google::GooglePendingAuthorization;

pub type Tokens = TokenProvider<GoogleAuthenticator, KeyringCredentialStore>;

pub const OAUTH_CLIENT_FILE: &str = "oauth-client.json";
const INDEX_FILE: &str = "drive-index.sqlite3";
/// Default sync folder, inside the home directory.
const DEFAULT_SYNC_DIR: &str = "GoogleDrive";

/// Waits until this process is asked to end: by the session (SIGTERM), Ctrl+C
/// (SIGINT), or the terminal it was started in closing (SIGHUP, unless told to
/// ignore that, as by `nohup`).
pub async fn asked_to_end() {
    use tokio::signal::unix::{SignalKind, signal};
    let status = std::fs::read_to_string("/proc/self/status").unwrap_or_default();
    let ignored = status.lines().find_map(|l| l.strip_prefix("SigIgn:"));
    let ignored = ignored.and_then(|mask| u64::from_str_radix(mask.trim(), 16).ok());
    let nohup = ignored.is_some_and(|mask| mask & 1 != 0);
    let mut waiting = tokio::task::JoinSet::new();
    for (kind, wanted) in [
        (SignalKind::terminate(), true),
        (SignalKind::interrupt(), true),
        (SignalKind::hangup(), !nohup),
    ] {
        if wanted && let Ok(mut signal) = signal(kind) {
            waiting.spawn(async move { signal.recv().await });
        }
    }
    if waiting.join_next().await.is_none() {
        std::future::pending::<()>().await; // Not one could be listened for.
    }
}

/// Makes this program's folders, readable by nobody else.
fn make_folders() -> std::io::Result<()> {
    use astradrive_adapter_config::{cache_dir, config_dir, data_dir};
    for dir in [config_dir(), data_dir(), cache_dir()]
        .into_iter()
        .flatten()
    {
        std::fs::create_dir_all(&dir)?;
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700))?;
    }
    Ok(())
}

/// Adapters that only touch local files. Enough for commands that need no
/// network or keyring access.
pub struct LocalServices {
    pub accounts: TomlAccountRepository,
    pub settings: TomlSettingsRepository,
    /// Shared with the mounts of streamed accounts.
    pub index: Arc<SqliteDriveIndex>,
}

impl LocalServices {
    pub fn new(i18n: &Localizer) -> Result<Self, String> {
        let no_config_dir = || i18n.tr("error-no-config-dir");
        let data = astradrive_adapter_config::data_dir().ok_or_else(no_config_dir)?;
        let storage =
            |details: String| i18n.tr_args("error-storage", [("details", details.into())]);
        make_folders().map_err(|e| storage(e.to_string()))?;
        let index = SqliteDriveIndex::open(&data.join(INDEX_FILE));
        let index = index.map_err(|e| storage(e.to_string()))?;
        Ok(Self {
            accounts: TomlAccountRepository::in_config_dir().ok_or_else(no_config_dir)?,
            settings: TomlSettingsRepository::in_config_dir(default_settings(i18n)?)
                .ok_or_else(no_config_dir)?,
            index: Arc::new(index),
        })
    }

    /// The linked accounts, sorted by email.
    pub fn list_accounts(&self) -> Result<Vec<Account>, AppError> {
        let mut accounts = self.accounts.list().map_err(AppError::Storage)?;
        accounts.sort_by(|a, b| a.email.as_str().cmp(b.email.as_str()));
        Ok(accounts)
    }

    pub fn load_settings(&self) -> Result<Settings, AppError> {
        self.settings.load().map_err(AppError::Storage)
    }
}

/// Every adapter, including Google and the keyring.
pub struct Services {
    pub local: LocalServices,
    pub tokens: Tokens,
    pub drive: GoogleDrive,
    /// Downloaded content of every account's files.
    pub cache: Arc<DiskBlockCache>,
}

impl Services {
    pub async fn new(i18n: &Localizer) -> Result<Self, String> {
        let local = LocalServices::new(i18n)?;
        let dir = astradrive_adapter_config::config_dir()
            .ok_or_else(|| i18n.tr("error-no-config-dir"))?;
        let config = ClientConfig::load(&dir.join(OAUTH_CLIENT_FILE))
            .map_err(|e| client_config_error(i18n, &e))?;
        let page = CallbackPage {
            success: i18n.tr("auth-callback-success"),
            failure: i18n.tr("auth-callback-failure"),
        };
        let credentials = KeyringCredentialStore::new()
            .await
            .map_err(|e| i18n.tr_args("error-credentials", [("details", e.to_string().into())]))?;
        let http = http_client();
        let limit = local.load_settings().map_err(|e| i18n.app_error(&e))?;
        let cache =
            astradrive_adapter_config::cache_dir().ok_or_else(|| i18n.tr("error-no-config-dir"))?;
        let cache = DiskBlockCache::open(cache.join("blocks"), limit.cache_limit)
            .map_err(|e| i18n.tr_args("error-storage", [("details", e.to_string().into())]))?;
        Ok(Self {
            local,
            cache: Arc::new(cache),
            tokens: TokenProvider::new(
                GoogleAuthenticator::new(config, http.clone(), page),
                credentials,
            ),
            drive: GoogleDrive::new(http),
        })
    }

    pub fn add_account(
        &self,
    ) -> AddAccount<'_, GoogleAuthenticator, KeyringCredentialStore, GoogleDrive> {
        AddAccount::new(
            &self.tokens,
            &self.drive,
            &self.local.accounts,
            &self.local.settings,
        )
    }

    pub fn account_status(
        &self,
    ) -> GetAccountStatus<'_, GoogleAuthenticator, KeyringCredentialStore, GoogleDrive> {
        GetAccountStatus::new(&self.tokens, &self.drive, &self.local.accounts)
    }

    pub fn remove_account(&self) -> RemoveAccount<'_, GoogleAuthenticator, KeyringCredentialStore> {
        RemoveAccount::new(
            &self.tokens,
            &self.local.accounts,
            &self.local.settings,
            &*self.local.index,
            stream::waiting_uploads,
        )
    }

    pub fn offline(&self) -> Offline<'_, GoogleAuthenticator, KeyringCredentialStore, GoogleDrive> {
        Offline::new(
            &self.tokens,
            &self.drive,
            &*self.cache,
            &self.local.settings,
            &*self.local.index,
            StreamConfig::default().block_size,
        )
    }

    pub fn activities(
        &self,
    ) -> Activities<'_, GoogleAuthenticator, KeyringCredentialStore, GoogleDrive> {
        Activities::new(
            &self.tokens,
            &self.drive,
            &self.local.settings,
            &*self.local.index,
            &*self.local.index,
        )
    }

    pub fn drive_trash(
        &self,
    ) -> DriveTrash<'_, GoogleAuthenticator, KeyringCredentialStore, GoogleDrive> {
        DriveTrash::new(&self.tokens, &self.drive, &self.local.settings)
    }
}

/// Label for conflict copies, with the local date and time:
/// `report (conflicted copy 2026-10-23 14-30).pdf`.
pub fn conflict_label(i18n: &Localizer) -> String {
    let now = jiff::ZonedDateTime::now()
        .strftime("%Y-%m-%d %H-%M")
        .to_string();
    i18n.tr_args("conflict-copy-label", [("date", now.into())])
}

/// `~/GoogleDrive`, with folder names in the current language.
fn default_settings(i18n: &Localizer) -> Result<Settings, String> {
    let home = std::env::home_dir().ok_or_else(|| i18n.tr("error-no-config-dir"))?;
    Ok(Settings {
        sync_root: home.join(DEFAULT_SYNC_DIR),
        my_drive_folder: i18n.tr("folder-my-drive"),
        shared_drives_folder: i18n.tr("folder-shared-drives"),
        poll_interval_secs: Settings::DEFAULT_POLL_INTERVAL_SECS,
        notifications: true,
        offline: BTreeMap::new(),
        cache_limit: Settings::DEFAULT_CACHE_LIMIT,
    })
}

fn client_config_error(i18n: &Localizer, error: &ClientConfigError) -> String {
    let path = |p: &PathBuf| p.display().to_string().into();
    match error {
        ClientConfigError::NotFound(p) => i18n.tr_args(
            "error-oauth-client-missing",
            [
                ("path", path(p)),
                ("id_var", CLIENT_ID_VAR.into()),
                ("secret_var", CLIENT_SECRET_VAR.into()),
            ],
        ),
        ClientConfigError::Unreadable(p, details) => i18n.tr_args(
            "error-oauth-client-unreadable",
            [("path", path(p)), ("details", details.clone().into())],
        ),
    }
}
