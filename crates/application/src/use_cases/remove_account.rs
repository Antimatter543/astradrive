use astradrive_domain::{Account, Email};

use crate::ports::{
    AccountRepository, Authenticator, CredentialStore, DriveIndex, PortError, SettingsRepository,
};
use crate::{AppError, TokenProvider};

/// How many files written here an account has not uploaded yet.
pub type CountWaiting = fn(&Account) -> Result<usize, PortError>;

/// Unlinks an account from AstraDrive: forgets its credentials, offline
/// items and Drive index. What is not in Drive yet stays on disk, and gets
/// there if the account is added again.
pub struct RemoveAccount<'a, A, C> {
    tokens: &'a TokenProvider<A, C>,
    accounts: &'a dyn AccountRepository,
    settings: &'a dyn SettingsRepository,
    index: &'a dyn DriveIndex,
    waiting: CountWaiting,
}

impl<'a, A, C> RemoveAccount<'a, A, C>
where
    A: Authenticator,
    C: CredentialStore,
{
    pub fn new(
        tokens: &'a TokenProvider<A, C>,
        accounts: &'a dyn AccountRepository,
        settings: &'a dyn SettingsRepository,
        index: &'a dyn DriveIndex,
        waiting: CountWaiting,
    ) -> Self {
        Self {
            tokens,
            accounts,
            settings,
            index,
            waiting,
        }
    }

    /// Also asks Google to withdraw the app's access. Refused while
    /// something changed here is not in Drive yet (`waiting` counts files), unless `force`.
    pub async fn execute(&self, email: &Email, force: bool) -> Result<RemovedAccount, AppError> {
        let account = self
            .accounts
            .find_by_email(email)
            .map_err(AppError::Storage)?
            .ok_or_else(|| AppError::AccountNotFound(email.clone()))?;
        if !force {
            let files = (self.waiting)(&account).map_err(AppError::Storage)?;
            let changes = self.index.queued(&account.id).map_err(AppError::Storage)?;
            let waiting = files + changes.len();
            if waiting > 0 {
                return Err(AppError::PendingUploads(waiting));
            }
        }
        let token = self.tokens.credentials().load(&account.id).await;
        // Credentials go first: if removing the account then fails, it can be
        // re-added, whereas the opposite order would leave an orphan secret.
        self.tokens
            .credentials()
            .delete(&account.id)
            .await
            .map_err(AppError::Credentials)?;
        self.tokens.forget(&account);
        let mut settings = self.settings.load().map_err(AppError::Storage)?;
        if settings.offline.remove(&account.id).is_some() {
            self.settings.save(&settings).map_err(AppError::Storage)?;
        }
        self.index.forget(&account.id).map_err(AppError::Storage)?;
        self.accounts
            .remove(&account.id)
            .map_err(AppError::Storage)?;
        // Last, as it can take a while without internet: the account is
        // already unlinked if the user does not wait.
        let revoked = match token {
            Ok(Some(token)) => self.tokens.auth().revoke(&token).await,
            Ok(None) => Err(PortError::new("no stored credentials")),
            Err(e) => Err(e),
        };
        Ok(RemovedAccount { account, revoked })
    }
}

#[derive(Debug)]
pub struct RemovedAccount {
    pub account: Account,
    /// Whether Google confirmed that the app's access was withdrawn. If not,
    /// the account is unlinked all the same, but the user should be told.
    pub revoked: Result<(), PortError>,
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::Ordering;

    use super::*;
    use crate::ports::RefreshToken;
    use crate::use_cases::fakes::{
        FakeAuth, InMemoryAccounts, InMemoryCredentials, InMemoryIndex, InMemorySettings, account,
    };
    use astradrive_domain::{AccountId, DriveItemId};

    #[tokio::test]
    async fn removes_account_credentials_offline_items_and_index() {
        let repo = InMemoryAccounts::with([account("1", "ana@x.com"), account("2", "zoe@x.com")]);
        let tokens = TokenProvider::new(
            FakeAuth::default(),
            InMemoryCredentials::with_token("1", "refresh-1"),
        );
        let settings = InMemorySettings::default();
        settings.update(|s| {
            s.offline
                .insert(AccountId::new("1"), [DriveItemId::new("folder")].into());
        });
        let index = InMemoryIndex::default();
        index
            .rebuild(
                &AccountId::new("1"),
                &[],
                &[],
                "c",
                std::time::SystemTime::now(),
            )
            .unwrap();

        let removed = RemoveAccount::new(&tokens, &repo, &settings, &index, |_| Ok(0))
            .execute(&Email::parse("ana@x.com").unwrap(), false)
            .await
            .unwrap();

        assert_eq!(removed.account.id.as_str(), "1");
        assert!(removed.revoked.is_ok());
        assert_eq!(
            *tokens.auth().revoked.lock().unwrap(),
            [RefreshToken::new("refresh-1")]
        );
        assert_eq!(repo.list().unwrap(), [account("2", "zoe@x.com")]);
        assert!(tokens.credentials().is_empty());
        assert!(settings.load().unwrap().offline.is_empty());
        assert_eq!(index.status(&AccountId::new("1")).unwrap(), None);
    }

    #[tokio::test]
    async fn removes_the_account_even_if_revoking_fails() {
        let tokens = TokenProvider::new(
            FakeAuth::default(),
            InMemoryCredentials::with_token("1", "refresh-1"),
        );
        tokens.auth().fail_revoke.store(true, Ordering::Relaxed);
        let repo = InMemoryAccounts::with([account("1", "ana@x.com")]);
        let (settings, index) = (InMemorySettings::default(), InMemoryIndex::default());

        let removed = RemoveAccount::new(&tokens, &repo, &settings, &index, |_| Ok(0))
            .execute(&Email::parse("ana@x.com").unwrap(), false)
            .await
            .unwrap();

        assert!(removed.revoked.is_err());
        assert!(tokens.credentials().is_empty());
        assert!(repo.list().unwrap().is_empty());
    }

    /// Without the token nothing can be revoked, and the access may remain.
    #[tokio::test]
    async fn tells_when_there_was_no_token_to_revoke() {
        let tokens = TokenProvider::new(FakeAuth::default(), InMemoryCredentials::default());
        let repo = InMemoryAccounts::with([account("1", "ana@x.com")]);
        let (settings, index) = (InMemorySettings::default(), InMemoryIndex::default());

        let removed = RemoveAccount::new(&tokens, &repo, &settings, &index, |_| Ok(0))
            .execute(&Email::parse("ana@x.com").unwrap(), false)
            .await
            .unwrap();

        assert!(removed.revoked.is_err());
        assert!(repo.list().unwrap().is_empty());
    }

    #[tokio::test]
    async fn refuses_while_files_wait_to_be_uploaded_unless_forced() {
        let tokens = TokenProvider::new(
            FakeAuth::default(),
            InMemoryCredentials::with_token("1", "refresh-1"),
        );
        let repo = InMemoryAccounts::with([account("1", "ana@x.com")]);
        let (settings, index) = (InMemorySettings::default(), InMemoryIndex::default());
        let remove = RemoveAccount::new(&tokens, &repo, &settings, &index, |_| Ok(2));
        let email = Email::parse("ana@x.com").unwrap();

        let refused = remove.execute(&email, false).await;
        assert!(matches!(refused, Err(AppError::PendingUploads(2))));
        assert!(!tokens.credentials().is_empty());
        assert_eq!(repo.list().unwrap().len(), 1);

        remove.execute(&email, true).await.unwrap();
        assert!(repo.list().unwrap().is_empty());
    }

    #[tokio::test]
    async fn fails_when_account_does_not_exist() {
        let tokens = TokenProvider::new(FakeAuth::default(), InMemoryCredentials::default());
        let (repo, settings) = (InMemoryAccounts::default(), InMemorySettings::default());

        let result =
            RemoveAccount::new(&tokens, &repo, &settings, &InMemoryIndex::default(), |_| {
                Ok(0)
            })
            .execute(&Email::parse("ana@x.com").unwrap(), false)
            .await;

        assert!(matches!(result, Err(AppError::AccountNotFound(e)) if e.as_str() == "ana@x.com"));
    }
}
