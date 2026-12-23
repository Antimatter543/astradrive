use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant, SystemTime};

use astradrive_domain::{Account, AccountId};

use crate::AppError;
use crate::ports::{AccessToken, Authenticator, CredentialStore};

/// Renew tokens this long before Google says they expire, so a token never
/// expires in the middle of a request.
const EXPIRY_MARGIN: Duration = Duration::from_secs(60);

/// By both clocks: one stands still while the computer sleeps, the other may
/// be set back.
#[derive(Clone, Copy)]
struct Expiry(Instant, SystemTime);

impl Expiry {
    fn after(time: Duration) -> Self {
        Self(Instant::now() + time, SystemTime::now() + time)
    }

    fn passed(self) -> bool {
        Instant::now() >= self.0 || SystemTime::now() >= self.1
    }
}

/// Hands out access tokens for accounts, refreshing them only when needed.
/// Shared by all use cases that call Google APIs.
pub struct TokenProvider<A, C> {
    auth: A,
    credentials: C,
    cache: Mutex<HashMap<AccountId, (AccessToken, Expiry)>>,
}

impl<A: Authenticator, C: CredentialStore> TokenProvider<A, C> {
    pub fn new(auth: A, credentials: C) -> Self {
        Self {
            auth,
            credentials,
            cache: Mutex::default(),
        }
    }

    pub fn auth(&self) -> &A {
        &self.auth
    }

    pub fn credentials(&self) -> &C {
        &self.credentials
    }

    pub async fn access_token(&self, account: &Account) -> Result<AccessToken, AppError> {
        if let Some((token, expiry)) = self.cache.lock().expect("lock poisoned").get(&account.id)
            && !expiry.passed()
        {
            return Ok(token.clone());
        }
        let refresh = self
            .credentials
            .load(&account.id)
            .await
            .map_err(AppError::Credentials)?
            .ok_or_else(|| AppError::MissingCredentials(account.email.clone()))?;
        let grant = self.auth.refresh(&refresh).await.map_err(|e| {
            if e.is_sign_in_expired() {
                AppError::SignInExpired(account.email.clone())
            } else {
                AppError::Auth(e)
            }
        })?;
        let expiry = Expiry::after(grant.expires_in.saturating_sub(EXPIRY_MARGIN));
        self.cache
            .lock()
            .expect("lock poisoned")
            .insert(account.id.clone(), (grant.token.clone(), expiry));
        Ok(grant.token)
    }

    /// Whether a request failed because Google does not accept the token (it
    /// was withdrawn, or a clock is off). It is forgotten then: the next one
    /// may work.
    pub fn refused<T>(&self, account: &Account, result: &Result<T, AppError>) -> bool {
        let refused = matches!(result, Err(AppError::Drive(e)) if e.is_unauthorized());
        if refused {
            self.forget(account);
        }
        refused
    }

    /// Forgets the cached token, e.g. after the account is removed.
    pub fn forget(&self, account: &Account) {
        self.cache
            .lock()
            .expect("lock poisoned")
            .remove(&account.id);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::use_cases::fakes::{FakeAuth, InMemoryCredentials, account};

    #[tokio::test]
    async fn caches_token_until_expiry() {
        let tokens = TokenProvider::new(
            FakeAuth::default(),
            InMemoryCredentials::with_token("1", FakeAuth::REFRESH_TOKEN),
        );
        let ana = account("1", "ana@x.com");

        tokens.access_token(&ana).await.unwrap();
        tokens.access_token(&ana).await.unwrap();
        assert_eq!(tokens.auth().refresh_count(), 1);

        tokens.forget(&ana);
        tokens.access_token(&ana).await.unwrap();
        assert_eq!(tokens.auth().refresh_count(), 2);
    }

    #[test]
    fn a_token_expires_by_either_clock() {
        let (hour, now) = (Duration::from_secs(3600), SystemTime::now());
        let later = Instant::now() + hour;
        assert!(!Expiry(later, now + hour).passed());
        // Woken up after its time, or the clock set back.
        assert!(Expiry(later, now - hour).passed());
        assert!(Expiry(Instant::now(), now + hour).passed());
    }

    #[tokio::test]
    async fn fails_without_credentials() {
        let tokens = TokenProvider::new(FakeAuth::default(), InMemoryCredentials::default());
        let result = tokens.access_token(&account("1", "ana@x.com")).await;
        assert!(matches!(result, Err(AppError::MissingCredentials(_))));
    }
}
