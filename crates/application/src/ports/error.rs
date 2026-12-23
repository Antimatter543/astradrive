use std::error::Error;
use std::sync::Arc;

use thiserror::Error;

/// Failure of an adapter behind a port. Opaque to the application layer.
#[derive(Debug, Clone, Error)]
#[error("{source}")]
pub struct PortError {
    source: Arc<dyn Error + Send + Sync>,
    kind: Kind,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    Unreachable,
    SignInExpired,
    NotFound,
    Unauthorized,
    Other,
}

impl PortError {
    pub fn new(source: impl Into<Box<dyn Error + Send + Sync>>) -> Self {
        Self::of(Kind::Other, source)
    }

    /// The service could not be reached at all, as without internet: nothing
    /// is wrong with the request, which is worth repeating later.
    pub fn unreachable(source: impl Into<Box<dyn Error + Send + Sync>>) -> Self {
        Self::of(Kind::Unreachable, source)
    }

    /// Google no longer accepts the stored credentials: only signing in again
    /// helps.
    pub fn sign_in_expired(source: impl Into<Box<dyn Error + Send + Sync>>) -> Self {
        Self::of(Kind::SignInExpired, source)
    }

    /// The item asked about does not exist, or not for this account.
    pub fn not_found(source: impl Into<Box<dyn Error + Send + Sync>>) -> Self {
        Self::of(Kind::NotFound, source)
    }

    /// The access token is not accepted (any more): a new one may be.
    pub fn unauthorized(source: impl Into<Box<dyn Error + Send + Sync>>) -> Self {
        Self::of(Kind::Unauthorized, source)
    }

    pub fn is_unauthorized(&self) -> bool {
        self.kind == Kind::Unauthorized
    }

    pub fn is_unreachable(&self) -> bool {
        self.kind == Kind::Unreachable
    }

    pub fn is_sign_in_expired(&self) -> bool {
        self.kind == Kind::SignInExpired
    }

    pub fn is_not_found(&self) -> bool {
        self.kind == Kind::NotFound
    }

    fn of(kind: Kind, source: impl Into<Box<dyn Error + Send + Sync>>) -> Self {
        Self {
            source: source.into().into(),
            kind,
        }
    }
}
