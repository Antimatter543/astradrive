//! Google adapters: OAuth 2.0 sign-in and the Google Drive API.

use std::time::Duration;

mod auth;
mod client_config;
mod drive;

pub use auth::{CallbackPage, GoogleAuthenticator, GooglePendingAuthorization};
pub use client_config::{CLIENT_ID_VAR, CLIENT_SECRET_VAR, ClientConfig, ClientConfigError};
pub use drive::GoogleDrive;

/// How long to wait for a connection, and for the other side to acknowledge
/// what was sent or prove it is still there: without internet some networks
/// drop packets silently, and requests would hang for many minutes.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const SILENCE_TIMEOUT: Duration = Duration::from_secs(30);
/// How long to wait for the (next part of the) answer of a server that is
/// there.
const ANSWER_TIMEOUT: Duration = Duration::from_secs(60);

/// Google compresses its answers only for clients that have "gzip" in here.
const USER_AGENT: &str = concat!("AstraDrive/", env!("CARGO_PKG_VERSION"), " (gzip)");

/// HTTP client shared by the adapters. Redirects are disabled, as required
/// by OAuth token requests.
pub fn http_client() -> oauth2::reqwest::Client {
    client_builder()
        .read_timeout(ANSWER_TIMEOUT)
        .build()
        .expect("TLS backend is available")
}

fn client_builder() -> oauth2::reqwest::ClientBuilder {
    oauth2::reqwest::Client::builder()
        .redirect(oauth2::reqwest::redirect::Policy::none())
        .user_agent(USER_AGENT)
        .gzip(true)
        .connect_timeout(CONNECT_TIMEOUT)
        .tcp_user_timeout(SILENCE_TIMEOUT)
        .tcp_keepalive(SILENCE_TIMEOUT / 3)
        .tcp_keepalive_interval(SILENCE_TIMEOUT / 3)
        .tcp_keepalive_retries(3)
}
