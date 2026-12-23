use std::path::PathBuf;

use astradrive_domain::Settings;

use crate::AppError;
use crate::ports::SettingsRepository;

pub struct GetSettings<'a, S> {
    settings: &'a S,
}

impl<'a, S: SettingsRepository> GetSettings<'a, S> {
    pub fn new(settings: &'a S) -> Self {
        Self { settings }
    }

    pub fn execute(&self) -> Result<Settings, AppError> {
        self.settings.load().map_err(AppError::Storage)
    }
}

/// Turns desktop notifications on or off.
pub struct SetNotifications<'a, S> {
    settings: &'a S,
}

impl<'a, S: SettingsRepository> SetNotifications<'a, S> {
    pub fn new(settings: &'a S) -> Self {
        Self { settings }
    }

    pub fn execute(&self, enabled: bool) -> Result<(), AppError> {
        let mut settings = self.settings.load().map_err(AppError::Storage)?;
        settings.notifications = enabled;
        self.settings.save(&settings).map_err(AppError::Storage)
    }
}

/// Sets how much disk the cache of streamed files may use. Returns the limit
/// applied, raised to [`Settings::MIN_CACHE_LIMIT`] if lower.
pub struct SetCacheLimit<'a, S> {
    settings: &'a S,
}

impl<'a, S: SettingsRepository> SetCacheLimit<'a, S> {
    pub fn new(settings: &'a S) -> Self {
        Self { settings }
    }

    pub fn execute(&self, limit: u64) -> Result<u64, AppError> {
        let mut settings = self.settings.load().map_err(AppError::Storage)?;
        settings.cache_limit = limit.max(Settings::MIN_CACHE_LIMIT);
        self.settings.save(&settings).map_err(AppError::Storage)?;
        Ok(settings.cache_limit)
    }
}

/// Changes the folder where the accounts' Drives are shown. Nothing is moved:
/// what is not uploaded yet, and the cache, are kept elsewhere.
pub struct SetSyncRoot<'a, S> {
    settings: &'a S,
}

impl<'a, S: SettingsRepository> SetSyncRoot<'a, S> {
    pub fn new(settings: &'a S) -> Self {
        Self { settings }
    }

    pub fn execute(&self, root: PathBuf) -> Result<(), AppError> {
        if !root.is_absolute() {
            return Err(AppError::InvalidSyncRoot(root));
        }
        let mut settings = self.settings.load().map_err(AppError::Storage)?;
        settings.sync_root = root;
        self.settings.save(&settings).map_err(AppError::Storage)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::use_cases::fakes::InMemorySettings;

    #[test]
    fn the_sync_root_must_be_absolute() {
        let settings = InMemorySettings::default();
        let set = SetSyncRoot::new(&settings);

        assert!(matches!(
            set.execute("drive".into()),
            Err(AppError::InvalidSyncRoot(_))
        ));
        set.execute("/data/drive".into()).unwrap();
        assert_eq!(
            settings.load().unwrap().sync_root,
            PathBuf::from("/data/drive")
        );
    }

    #[test]
    fn the_cache_limit_has_a_minimum() {
        let settings = InMemorySettings::default();
        let applied = SetCacheLimit::new(&settings).execute(1).unwrap();
        assert_eq!(applied, Settings::MIN_CACHE_LIMIT);
        assert_eq!(settings.load().unwrap().cache_limit, applied);
    }
}
