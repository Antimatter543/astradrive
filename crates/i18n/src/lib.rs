//! Translations shared by the GUI and the CLI, using Fluent (`.ftl` files
//! under `locales/`). English (`en-US`) is the reference and fallback locale.

use std::borrow::Cow;
use std::collections::HashMap;
use std::time::SystemTime;

use astradrive_application::AppError;
use astradrive_application::ports::{Happened, Keep, Place, What};
use astradrive_application::use_cases::Line;
use astradrive_domain::{DomainError, StorageQuota};
pub use fluent_templates::fluent_bundle::FluentValue;
use fluent_templates::{LanguageIdentifier, Loader, langid};

fluent_templates::static_loader! {
    static LOCALES = {
        locales: "./locales",
        fallback_language: "en-US",
        // Unicode isolation marks around arguments show up as garbage in terminals.
        customise: |bundle| bundle.set_use_isolating(false),
    };
}

const FALLBACK: LanguageIdentifier = langid!("en-US");

/// Supported locales. Any other variant of a supported language (e.g. `pt-PT`,
/// `es-MX`) is served by the entry with the same language.
static SUPPORTED: [LanguageIdentifier; 3] = [langid!("en-US"), langid!("pt-BR"), langid!("es")];

#[derive(Clone)]
pub struct Localizer {
    lang: LanguageIdentifier,
}

impl Localizer {
    /// Uses the system locale (`LC_ALL`, `LC_MESSAGES`, `LANG`).
    pub fn from_system() -> Self {
        Self::new(&sys_locale::get_locale().unwrap_or_default())
    }

    /// Picks the best supported match for a BCP 47 tag, falling back to English.
    pub fn new(tag: &str) -> Self {
        // POSIX locales look like `pt_BR.UTF-8`.
        let tag = tag
            .split(['.', '@'])
            .next()
            .unwrap_or_default()
            .replace('_', "-");
        let lang = tag
            .parse::<LanguageIdentifier>()
            .ok()
            .and_then(|requested| {
                SUPPORTED
                    .iter()
                    .find(|s| **s == requested)
                    .or_else(|| SUPPORTED.iter().find(|s| s.language == requested.language))
                    .cloned()
            })
            .unwrap_or(FALLBACK);
        Self { lang }
    }

    pub fn language(&self) -> &LanguageIdentifier {
        &self.lang
    }

    pub fn tr(&self, id: &str) -> String {
        LOCALES.lookup(&self.lang, id)
    }

    pub fn tr_args<'a>(
        &self,
        id: &str,
        args: impl IntoIterator<Item = (&'static str, FluentValue<'a>)>,
    ) -> String {
        let args: HashMap<Cow<'static, str>, FluentValue<'a>> = args
            .into_iter()
            .map(|(k, v)| (Cow::Borrowed(k), v))
            .collect();
        LOCALES.lookup_with_args(&self.lang, id, &args)
    }

    /// User-facing message for an application error.
    pub fn app_error(&self, error: &AppError) -> String {
        let details =
            |id, e: &dyn std::fmt::Display| self.tr_args(id, [("details", e.to_string().into())]);
        match error {
            AppError::AccountNotFound(email) => self.tr_args(
                "error-account-not-found",
                [("email", email.to_string().into())],
            ),
            AppError::SignInExpired(email) => self.tr_args(
                "error-sign-in-expired",
                [("email", email.to_string().into())],
            ),
            AppError::PendingUploads(count) => self.tr_args(
                "error-pending-uploads",
                [("count", FluentValue::from(*count))],
            ),
            AppError::MissingCredentials(email) => self.tr_args(
                "error-missing-credentials",
                [("email", email.to_string().into())],
            ),
            AppError::InvalidSyncRoot(path) => self.tr_args(
                "error-invalid-sync-root",
                [("path", path.display().to_string().into())],
            ),
            AppError::ChangedAgain => self.tr("error-changed-again"),
            AppError::Storage(e) => details("error-storage", e),
            AppError::Auth(e) => details("error-auth", e),
            AppError::Credentials(e) => details("error-credentials", e),
            AppError::Drive(e) => details("error-drive", e),
        }
    }

    /// Size in the units Google uses: powers of 1024 labeled KB, MB, GB, TB.
    pub fn bytes(&self, bytes: u64) -> String {
        const UNITS: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
        #[allow(clippy::cast_precision_loss)] // Display only.
        let mut value = bytes as f64;
        let mut unit = 0;
        while value >= 1024.0 && unit < UNITS.len() - 1 {
            value /= 1024.0;
            unit += 1;
        }
        // One decimal for small values ("1.5 GB"), none for large ones ("15 GB").
        let number = if unit > 0 && value < 10.0 && value.fract() >= 0.05 {
            format!("{value:.1}").replace('.', &self.tr("decimal-separator"))
        } else {
            format!("{value:.0}")
        };
        format!("{number} {}", UNITS[unit])
    }

    pub fn quota(&self, quota: &StorageQuota) -> String {
        let used = ("used", self.bytes(quota.usage).into());
        match (quota.limit, quota.available()) {
            (Some(limit), Some(free)) => self.tr_args(
                "quota-used",
                [
                    used,
                    ("total", self.bytes(limit).into()),
                    ("free", self.bytes(free).into()),
                ],
            ),
            _ => self.tr_args("quota-used-unlimited", [used]),
        }
    }

    /// Local date and time, in the format the translation chooses (`date-format`,
    /// strftime syntax).
    pub fn date_time(&self, time: SystemTime) -> String {
        self.formatted(time, "date-format")
    }

    pub fn time(&self, time: SystemTime) -> String {
        self.formatted(time, "time-format")
    }

    /// "Today", "Yesterday", or the date.
    pub fn day(&self, time: SystemTime) -> String {
        let today = jiff::ZonedDateTime::now().date();
        match local(time).map(|t| t.date()) {
            Some(day) if day == today => self.tr("activity-today"),
            Some(day) if today.yesterday().is_ok_and(|y| y == day) => self.tr("activity-yesterday"),
            _ => self.formatted(time, "day-format"),
        }
    }

    fn formatted(&self, time: SystemTime, format: &str) -> String {
        let time = local(time).map(|t| t.strftime(&self.tr(format)).to_string());
        time.unwrap_or_default()
    }

    /// What happened to a file or folder, without its name.
    pub fn happened(&self, happened: &Happened) -> String {
        let here = happened.place == Place::Here;
        self.tr(match &happened.what {
            What::Refused(why) => {
                return self.tr_args("activity-refused", [("details", why.into())]);
            }
            What::Added if !here => "activity-drive-added",
            What::Added if happened.is_folder => "activity-created",
            What::Added => "activity-added",
            What::Edited if here => "activity-edited",
            What::Edited => "activity-drive-edited",
            What::Renamed if here => "activity-renamed",
            What::Renamed => "activity-drive-renamed",
            What::Moved if here => "activity-moved",
            What::Moved => "activity-drive-moved",
            What::Deleted if here => "activity-deleted",
            What::Deleted => "activity-drive-deleted",
            What::Restored => "activity-restored",
            What::SavedElsewhere => "activity-saved-elsewhere",
            What::Conflict { kept, .. } => match kept {
                Some(Keep::Mine) => "activity-kept-mine",
                Some(Keep::Drives) => "activity-kept-drives",
                Some(Keep::Both) | None => "activity-kept-both",
            },
        })
    }

    /// The name of what a line is about, and how many more there are.
    pub fn line_name(&self, line: &Line) -> String {
        let name = line.activity.happened.name.clone();
        if line.others == 0 {
            return name;
        }
        let args = [("name", name.into()), ("count", line.others.into())];
        self.tr_args("activity-others", args)
    }

    /// User-facing message for a domain error.
    pub fn domain_error(&self, error: &DomainError) -> String {
        match error {
            DomainError::InvalidEmail(raw) => {
                self.tr_args("error-invalid-email", [("email", raw.clone().into())])
            }
        }
    }
}

fn local(time: SystemTime) -> Option<jiff::ZonedDateTime> {
    let time = jiff::Timestamp::try_from(time).ok()?;
    Some(time.to_zoned_datetime(jiff::tz::TimeZone::system()))
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;
    use std::fs;

    use super::*;

    #[test]
    fn negotiates_supported_locale() {
        for (tag, expected) in [
            ("pt-BR", "pt-BR"),
            ("pt_BR.UTF-8", "pt-BR"),
            ("pt-PT", "pt-BR"),
            ("es-MX", "es"),
            ("en-GB", "en-US"),
            ("de-DE", "en-US"),
            ("C", "en-US"),
            ("", "en-US"),
        ] {
            assert_eq!(
                Localizer::new(tag).language().to_string(),
                expected,
                "{tag:?}"
            );
        }
    }

    #[test]
    fn translates_with_arguments() {
        let pt = Localizer::new("pt-BR");
        assert_eq!(
            pt.tr_args("error-account-not-found", [("email", "ana@x.com".into())]),
            "Nenhuma conta com o e-mail ana@x.com."
        );
    }

    #[test]
    fn formats_dates_per_locale() {
        let time =
            std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_761_000_000);
        let pt = Localizer::new("pt-BR").date_time(time);
        let en = Localizer::new("en-US").date_time(time);
        assert_eq!(pt.len(), "20/10/2025 19:40".len(), "{pt}");
        assert!(pt.contains("/2025"), "{pt}");
        assert!(en.starts_with("2025-10-"), "{en}");
    }

    #[test]
    fn names_the_last_two_days() {
        let i18n = Localizer::new("en-US");
        let now = SystemTime::now();
        let ago = |hours: u64| now - std::time::Duration::from_secs(hours * 3600);
        assert_eq!(i18n.day(now), "Today");
        assert_eq!(i18n.time(now).len(), "19:40".len());
        assert!(["Yesterday", "Today"].contains(&i18n.day(ago(23)).as_str()));
        assert_eq!(i18n.day(ago(72)).len(), "2025-10-20".len());
    }

    #[test]
    fn formats_sizes_per_locale() {
        let (en, pt) = (Localizer::new("en-US"), Localizer::new("pt-BR"));
        assert_eq!(en.bytes(0), "0 B");
        assert_eq!(en.bytes(1536), "1.5 KB");
        assert_eq!(pt.bytes(1536), "1,5 KB");
        assert_eq!(pt.bytes(5 << 30), "5 GB");
        assert_eq!(pt.bytes(15 << 30), "15 GB");
        assert_eq!(
            pt.quota(&StorageQuota {
                usage: 3 << 29,
                limit: Some(15 << 30)
            }),
            "1,5 GB de 15 GB usados (14 GB livres)"
        );
        assert_eq!(
            en.quota(&StorageQuota {
                usage: 10,
                limit: None
            }),
            "10 B used"
        );
    }

    fn message_ids(locale: &str) -> BTreeSet<String> {
        let path = format!("{}/locales/{locale}/main.ftl", env!("CARGO_MANIFEST_DIR"));
        fs::read_to_string(path)
            .unwrap()
            .lines()
            .filter_map(|line| line.split_once(" =").map(|(id, _)| id))
            .filter(|id| id.starts_with(|c: char| c.is_ascii_lowercase()))
            .map(str::to_owned)
            .collect()
    }

    #[test]
    fn all_locales_define_the_same_messages() {
        let reference = message_ids("en-US");
        for locale in SUPPORTED.iter().map(ToString::to_string) {
            assert_eq!(
                message_ids(&locale),
                reference,
                "messages differ in {locale}"
            );
        }
    }
}
