use std::path::PathBuf;

use astradrive_domain::Email;
use thiserror::Error;

use crate::ports::PortError;

/// Each variant tells front-ends what failed, so they can show a suitable message.
#[derive(Debug, Clone, Error)]
pub enum AppError {
    #[error("no account with email {0}")]
    AccountNotFound(Email),
    #[error("no stored credentials for {0}; add the account again")]
    MissingCredentials(Email),
    /// Google wants the user to sign in again; what is here stays here.
    #[error("sign-in for {0} expired; add the account again")]
    SignInExpired(Email),
    /// Streamed files written here are not all in Drive yet.
    #[error("{0} streamed files are not uploaded yet")]
    PendingUploads(usize),
    /// What the user decided about is not what it was any more.
    #[error("it changed again meanwhile")]
    ChangedAgain,
    #[error("sync folder must be an absolute path: {0}")]
    InvalidSyncRoot(PathBuf),
    #[error("storage: {0}")]
    Storage(#[source] PortError),
    #[error("sign-in: {0}")]
    Auth(#[source] PortError),
    #[error("credentials: {0}")]
    Credentials(#[source] PortError),
    #[error("Google Drive: {0}")]
    Drive(#[source] PortError),
}

impl AppError {
    /// Whether this failed only for lack of a connection (see
    /// [`PortError::unreachable`]).
    pub fn is_unreachable(&self) -> bool {
        matches!(self, Self::Auth(e) | Self::Drive(e) if e.is_unreachable())
    }
}
