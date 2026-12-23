use std::path::PathBuf;

use crate::ports::{
    AccountRepository, Authenticator, CredentialStore, DriveAccountInfo, DriveService,
    SettingsRepository,
};
use crate::{AppError, TokenProvider};

/// A linked account.
#[derive(Debug)]
pub struct AddedAccount {
    pub info: DriveAccountInfo,
    /// Shows its whole Drive once mounted.
    pub folder: PathBuf,
}

/// Links a Google account, in two steps so front-ends can show the sign-in
/// URL: [`start`](Self::start), then [`finish`](Self::finish).
///
/// Adding an account that is already linked refreshes its stored details and
/// credentials: how to sign in again once Google asks for it.
pub struct AddAccount<'a, A, C, D> {
    tokens: &'a TokenProvider<A, C>,
    drive: &'a D,
    accounts: &'a dyn AccountRepository,
    settings: &'a dyn SettingsRepository,
}

impl<'a, A, C, D> AddAccount<'a, A, C, D>
where
    A: Authenticator,
    C: CredentialStore,
    D: DriveService,
{
    pub fn new(
        tokens: &'a TokenProvider<A, C>,
        drive: &'a D,
        accounts: &'a dyn AccountRepository,
        settings: &'a dyn SettingsRepository,
    ) -> Self {
        Self {
            tokens,
            drive,
            accounts,
            settings,
        }
    }

    /// The user must then open [`url`](crate::ports::PendingAuthorization::url) to sign in.
    pub async fn start(&self) -> Result<A::Pending, AppError> {
        self.tokens.auth().start().await.map_err(AppError::Auth)
    }

    /// Waits for the user to sign in, then stores the account and its credentials.
    pub async fn finish(&self, pending: A::Pending) -> Result<AddedAccount, AppError> {
        let tokens = self
            .tokens
            .auth()
            .finish(pending)
            .await
            .map_err(AppError::Auth)?;
        let info = self
            .drive
            .account_info(&tokens.access)
            .await
            .map_err(AppError::Drive)?;
        self.tokens
            .credentials()
            .store(&info.account.id, &tokens.refresh)
            .await
            .map_err(AppError::Credentials)?;
        self.tokens.forget(&info.account);
        self.accounts
            .save(&info.account)
            .map_err(AppError::Storage)?;
        let settings = self.settings.load().map_err(AppError::Storage)?;
        let folder = settings.account_dir(&info.account);
        Ok(AddedAccount { info, folder })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ports::{PendingAuthorization, RefreshToken};
    use crate::use_cases::fakes::{
        FakeAuth, FakeDrive, InMemoryAccounts, InMemoryCredentials, InMemorySettings, account,
    };

    struct World {
        tokens: TokenProvider<FakeAuth, InMemoryCredentials>,
        drive: FakeDrive,
        accounts: InMemoryAccounts,
        settings: InMemorySettings,
    }

    fn world() -> World {
        World {
            tokens: TokenProvider::new(FakeAuth::default(), InMemoryCredentials::default()),
            drive: FakeDrive::new(account("1", "ana@x.com")),
            accounts: InMemoryAccounts::default(),
            settings: InMemorySettings::default(),
        }
    }

    impl World {
        async fn add(&self) -> AddedAccount {
            let add = AddAccount::new(&self.tokens, &self.drive, &self.accounts, &self.settings);
            let pending = add.start().await.unwrap();
            assert_eq!(pending.url(), FakeAuth::URL);
            add.finish(pending).await.unwrap()
        }
    }

    #[tokio::test]
    async fn links_account_after_sign_in() {
        let w = world();

        let added = w.add().await;

        assert_eq!(added.info.account, account("1", "ana@x.com"));
        assert_eq!(w.accounts.list().unwrap(), [account("1", "ana@x.com")]);
        assert_eq!(
            w.tokens.credentials().token("1"),
            Some(RefreshToken::new(FakeAuth::REFRESH_TOKEN))
        );
    }

    #[tokio::test]
    async fn adding_a_linked_account_again_keeps_what_is_offline() {
        let w = world();
        let before = w.add().await;
        let pinned = astradrive_domain::DriveItemId::new("docs");
        w.settings.update(|s| {
            s.offline
                .insert(before.info.account.id.clone(), [pinned].into());
        });
        let offline = w.settings.load().unwrap().offline;

        let again = w.add().await;

        assert_eq!(
            again.folder,
            std::path::Path::new("/home/ana/GoogleDrive/ana@x.com")
        );
        assert_eq!(w.accounts.list().unwrap().len(), 1);
        assert_eq!(w.settings.load().unwrap().offline, offline);
    }
}
