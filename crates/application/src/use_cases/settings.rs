//! What the user can set.

use std::path::PathBuf;

use astradrive_domain::Settings;

use crate::AppError;
use crate::ports::SettingsRepository;

fn change(
    settings: &dyn SettingsRepository,
    change: impl FnOnce(&mut Settings),
) -> Result<(), AppError> {
    let mut changed = settings.load().map_err(AppError::Storage)?;
    change(&mut changed);
    settings.save(&changed).map_err(AppError::Storage)
}

/// Turns desktop notifications on or off.
pub fn set_notifications(settings: &dyn SettingsRepository, enabled: bool) -> Result<(), AppError> {
    change(settings, |s| s.notifications = enabled)
}

/// Sets how much disk the cache of streamed files may use. Returns the limit
/// applied, raised to [`Settings::MIN_CACHE_LIMIT`] if lower.
pub fn set_cache_limit(settings: &dyn SettingsRepository, limit: u64) -> Result<u64, AppError> {
    let limit = limit.max(Settings::MIN_CACHE_LIMIT);
    change(settings, |s| s.cache_limit = limit)?;
    Ok(limit)
}

/// Changes the folder where the accounts' Drives are shown. Nothing is moved:
/// what is not uploaded yet, and the cache, are kept elsewhere.
pub fn set_sync_root(settings: &dyn SettingsRepository, root: PathBuf) -> Result<(), AppError> {
    if !root.is_absolute() {
        return Err(AppError::InvalidSyncRoot(root));
    }
    change(settings, |s| s.sync_root = root)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::use_cases::fakes::InMemorySettings;

    #[test]
    fn the_sync_root_must_be_absolute() {
        let settings = InMemorySettings::default();

        assert!(matches!(
            set_sync_root(&settings, "drive".into()),
            Err(AppError::InvalidSyncRoot(_))
        ));
        set_sync_root(&settings, "/data/drive".into()).unwrap();
        assert_eq!(
            settings.load().unwrap().sync_root,
            PathBuf::from("/data/drive")
        );
    }

    #[test]
    fn the_cache_limit_has_a_minimum() {
        let settings = InMemorySettings::default();
        let applied = set_cache_limit(&settings, 1).unwrap();
        assert_eq!(applied, Settings::MIN_CACHE_LIMIT);
        assert_eq!(settings.load().unwrap().cache_limit, applied);
    }
}
