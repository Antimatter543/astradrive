//! Command-line definition. Built with clap's builder API rather than derive,
//! because help texts must come from the translation files at runtime.

use std::path::PathBuf;

use astradrive_application::ports::Keep;
use astradrive_i18n::Localizer;
use clap::builder::PossibleValuesParser;
use clap::{Arg, ArgAction, ArgMatches, value_parser};

pub enum Command {
    Daemon,
    Status,
    Account(AccountCommand),
    Config(ConfigCommand),
    Sync,
    Trash(TrashCommand),
    Activity(ActivityCommand),
    Offline(OfflineCommand),
    Cache(CacheCommand),
}

pub enum CacheCommand {
    Show,
    Clear,
    Limit { bytes: u64 },
}

pub enum OfflineCommand {
    Add { path: PathBuf },
    Remove { path: PathBuf },
    List,
}

pub enum TrashCommand {
    List { email: String },
    Restore { email: String, id: String },
}

pub enum ActivityCommand {
    Show { email: Option<String> },
    Resolve { id: String, keep: Keep },
}

pub enum AccountCommand {
    List,
    Add,
    Status { email: Option<String> },
    Remove { email: String, force: bool },
}

pub enum ConfigCommand {
    Show,
    SyncRoot { path: PathBuf },
}

pub fn parse(i18n: &Localizer) -> Command {
    from_matches(&command(i18n).get_matches())
}

fn command(i18n: &Localizer) -> clap::Command {
    let email = |help: &str| {
        Arg::new("email")
            .value_name("EMAIL")
            .required(true)
            .help(i18n.tr(help))
    };
    let group = |name: &'static str, about: &str| {
        clap::Command::new(name)
            .about(i18n.tr(about))
            .subcommand_required(true)
            .arg_required_else_help(true)
    };

    let root = clap::Command::new("astradrive")
        .version(clap::crate_version!())
        .about(i18n.tr("cli-about"))
        .subcommand_required(true)
        .arg_required_else_help(true)
        // Replace clap's built-in help/version flags, whose texts are English-only.
        .disable_help_flag(true)
        .disable_version_flag(true)
        .disable_help_subcommand(true)
        .arg(
            Arg::new("help")
                .short('h')
                .long("help")
                .global(true)
                .action(ArgAction::Help)
                .help(i18n.tr("cli-help")),
        )
        .arg(
            Arg::new("version")
                .short('V')
                .long("version")
                .action(ArgAction::Version)
                .help(i18n.tr("cli-version")),
        )
        .subcommand(clap::Command::new("status").about(i18n.tr("cli-status-about")))
        .subcommand(clap::Command::new("daemon").about(i18n.tr("cli-daemon-about")))
        .subcommand(
            group("account", "cli-account-about")
                .subcommand(clap::Command::new("list").about(i18n.tr("cli-account-list-about")))
                .subcommand(clap::Command::new("add").about(i18n.tr("cli-account-add-about")))
                .subcommand(
                    clap::Command::new("status")
                        .about(i18n.tr("cli-account-status-about"))
                        .arg(email("cli-account-status-email").required(false)),
                )
                .subcommand(
                    clap::Command::new("remove")
                        .about(i18n.tr("cli-account-remove-about"))
                        .arg(email("cli-account-remove-email"))
                        .arg(
                            clap::Arg::new("force")
                                .long("force")
                                .action(clap::ArgAction::SetTrue)
                                .help(i18n.tr("cli-account-remove-force")),
                        ),
                ),
        )
        .subcommand(
            group("config", "cli-config-about")
                .subcommand(clap::Command::new("show").about(i18n.tr("cli-config-show-about")))
                .subcommand(
                    clap::Command::new("sync-root")
                        .about(i18n.tr("cli-config-sync-root-about"))
                        .arg(
                            Arg::new("path")
                                .value_name("PATH")
                                .required(true)
                                .value_parser(value_parser!(PathBuf))
                                .help(i18n.tr("cli-config-sync-root-path")),
                        ),
                ),
        )
        .subcommand(clap::Command::new("sync").about(i18n.tr("cli-sync-about")))
        .subcommand({
            let path = || {
                Arg::new("path")
                    .value_name("PATH")
                    .required(true)
                    .value_parser(value_parser!(PathBuf))
                    .help(i18n.tr("cli-offline-path"))
            };
            group("offline", "cli-offline-about")
                .subcommand(
                    clap::Command::new("add")
                        .about(i18n.tr("cli-offline-add-about"))
                        .arg(path()),
                )
                .subcommand(
                    clap::Command::new("remove")
                        .about(i18n.tr("cli-offline-remove-about"))
                        .arg(path()),
                )
                .subcommand(clap::Command::new("list").about(i18n.tr("cli-offline-list-about")))
        })
        .subcommand({
            let invalid = i18n.tr("cli-cache-invalid-size");
            group("cache", "cli-cache-about")
                .subcommand(clap::Command::new("show").about(i18n.tr("cli-cache-show-about")))
                .subcommand(clap::Command::new("clear").about(i18n.tr("cli-cache-clear-about")))
                .subcommand(
                    clap::Command::new("limit")
                        .about(i18n.tr("cli-cache-limit-about"))
                        .arg(
                            Arg::new("size")
                                .value_name("SIZE")
                                .required(true)
                                .value_parser(move |s: &str| parse_size(s).ok_or(invalid.clone()))
                                .help(i18n.tr("cli-cache-size")),
                        ),
                )
        })
        .subcommand(
            group("activity", "cli-activity-about")
                .subcommand(
                    clap::Command::new("show")
                        .about(i18n.tr("cli-activity-show-about"))
                        .arg(email("cli-account-status-email").required(false)),
                )
                .subcommand(
                    clap::Command::new("resolve")
                        .about(i18n.tr("cli-activity-resolve-about"))
                        .arg(
                            Arg::new("id")
                                .value_name("ID")
                                .required(true)
                                .help(i18n.tr("cli-activity-id")),
                        )
                        .arg(
                            Arg::new("keep")
                                .long("keep")
                                .value_name("VERSION")
                                .required(true)
                                .hide_possible_values(true)
                                .value_parser(PossibleValuesParser::new(["mine", "drive", "both"]))
                                .help(i18n.tr("cli-activity-keep")),
                        ),
                ),
        )
        .subcommand(
            group("trash", "cli-trash-about")
                .subcommand(
                    clap::Command::new("list")
                        .about(i18n.tr("cli-trash-list-about"))
                        .arg(email("cli-account-email")),
                )
                .subcommand(
                    clap::Command::new("restore")
                        .about(i18n.tr("cli-trash-restore-about"))
                        .arg(email("cli-account-email"))
                        .arg(
                            Arg::new("id")
                                .value_name("ITEM_ID")
                                .required(true)
                                .help(i18n.tr("cli-trash-item-id")),
                        ),
                ),
        );
    localize_headings(root, i18n)
}

/// Replaces clap's English section headings, recursively.
fn localize_headings(command: clap::Command, i18n: &Localizer) -> clap::Command {
    let template = format!(
        "{{about-with-newline}}\n{} {{usage}}\n\n{{all-args}}",
        i18n.tr("cli-heading-usage")
    );
    let subcommands: Vec<_> = command.get_subcommands().cloned().collect();
    let mut command = command
        .help_template(template)
        .subcommand_help_heading(i18n.tr("cli-heading-commands"))
        .mut_args(|arg| {
            let heading = if arg.is_positional() {
                "cli-heading-arguments"
            } else {
                "cli-heading-options"
            };
            arg.help_heading(i18n.tr(heading))
        });
    for sub in subcommands {
        let name = sub.get_name().to_owned();
        let localized = localize_headings(sub, i18n);
        command = command.mut_subcommand(name, |_| localized);
    }
    command
}

/// A size such as `5G`, `500MB` or `1.5GiB` (binary units), or plain bytes.
fn parse_size(text: &str) -> Option<u64> {
    let text = text.trim().to_ascii_uppercase();
    let split = text
        .find(|c: char| !c.is_ascii_digit() && c != '.' && c != ',')
        .unwrap_or(text.len());
    let (number, unit) = text.split_at(split);
    let number: f64 = number.replace(',', ".").parse().ok()?;
    let shift = match unit.trim().trim_end_matches("IB").trim_end_matches('B') {
        "" => 0,
        "K" => 10,
        "M" => 20,
        "G" => 30,
        "T" => 40,
        _ => return None,
    };
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    // Checked finite and positive.
    (number.is_finite() && number > 0.0).then(|| (number * (1u64 << shift) as f64) as u64)
}

fn string(matches: &ArgMatches, id: &str) -> String {
    matches.get_one::<String>(id).cloned().unwrap_or_default()
}

fn no_subcommand() -> ! {
    unreachable!("clap enforces a subcommand")
}

fn from_matches(matches: &ArgMatches) -> Command {
    match matches.subcommand() {
        Some(("daemon", _)) => Command::Daemon,
        Some(("status", _)) => Command::Status,
        Some(("account", m)) => Command::Account(match m.subcommand() {
            Some(("list", _)) => AccountCommand::List,
            Some(("add", _)) => AccountCommand::Add,
            Some(("status", m)) => AccountCommand::Status {
                email: m.get_one::<String>("email").cloned(),
            },
            Some(("remove", m)) => AccountCommand::Remove {
                email: string(m, "email"),
                force: m.get_flag("force"),
            },
            _ => no_subcommand(),
        }),
        Some(("config", m)) => Command::Config(match m.subcommand() {
            Some(("show", _)) => ConfigCommand::Show,
            Some(("sync-root", m)) => ConfigCommand::SyncRoot {
                path: m.get_one::<PathBuf>("path").cloned().unwrap_or_default(),
            },
            _ => no_subcommand(),
        }),
        Some(("sync", _)) => Command::Sync,
        Some(("offline", m)) => Command::Offline(match m.subcommand() {
            Some(("add", m)) => OfflineCommand::Add {
                path: m.get_one::<PathBuf>("path").cloned().unwrap_or_default(),
            },
            Some(("remove", m)) => OfflineCommand::Remove {
                path: m.get_one::<PathBuf>("path").cloned().unwrap_or_default(),
            },
            Some(("list", _)) => OfflineCommand::List,
            _ => no_subcommand(),
        }),
        Some(("cache", m)) => Command::Cache(match m.subcommand() {
            Some(("show", _)) => CacheCommand::Show,
            Some(("clear", _)) => CacheCommand::Clear,
            Some(("limit", m)) => CacheCommand::Limit {
                bytes: m.get_one::<u64>("size").copied().unwrap_or_default(),
            },
            _ => no_subcommand(),
        }),
        Some(("activity", m)) => Command::Activity(match m.subcommand() {
            Some(("show", m)) => ActivityCommand::Show {
                email: m.get_one::<String>("email").cloned(),
            },
            Some(("resolve", m)) => ActivityCommand::Resolve {
                id: string(m, "id"),
                keep: match string(m, "keep").as_str() {
                    "mine" => Keep::Mine,
                    "drive" => Keep::Drives,
                    _ => Keep::Both,
                },
            },
            _ => no_subcommand(),
        }),
        Some(("trash", m)) => Command::Trash(match m.subcommand() {
            Some(("list", m)) => TrashCommand::List {
                email: string(m, "email"),
            },
            Some(("restore", m)) => TrashCommand::Restore {
                email: string(m, "email"),
                id: string(m, "id"),
            },
            _ => no_subcommand(),
        }),
        _ => no_subcommand(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse_args(args: &[&str]) -> Command {
        let matches = command(&Localizer::new("en-US"))
            .try_get_matches_from(std::iter::once("astradrive").chain(args.iter().copied()))
            .unwrap();
        from_matches(&matches)
    }

    #[test]
    fn cache_sizes_take_binary_units() {
        assert_eq!(parse_size("5G"), Some(5 << 30));
        assert_eq!(parse_size("500mb"), Some(500 << 20));
        assert_eq!(parse_size("1.5GiB"), Some(3 << 29));
        assert_eq!(parse_size("1,5 G"), Some(3 << 29));
        assert_eq!(parse_size("4096"), Some(4096));
        assert_eq!(parse_size("5X"), None);
        assert_eq!(parse_size("0"), None);
        assert!(matches!(
            parse_args(&["cache", "limit", "2G"]),
            Command::Cache(CacheCommand::Limit { bytes }) if bytes == 2 << 30
        ));
    }

    #[test]
    fn command_definition_is_valid() {
        command(&Localizer::new("en-US")).debug_assert();
    }

    #[test]
    fn parses_subcommands() {
        assert!(matches!(
            parse_args(&["account", "remove", "ana@x.com"]),
            Command::Account(AccountCommand::Remove { email, force: false }) if email == "ana@x.com"
        ));
        assert!(matches!(parse_args(&["sync"]), Command::Sync));
        // Dolphin separates paths this way, so none is taken for an option.
        assert!(matches!(
            parse_args(&["offline", "add", "--", "-x"]),
            Command::Offline(OfflineCommand::Add { path }) if path.as_os_str() == "-x"
        ));
        assert!(matches!(
            parse_args(&["trash", "restore", "ana@x.com", "abc"]),
            Command::Trash(TrashCommand::Restore { id, .. }) if id == "abc"
        ));
        assert!(matches!(
            parse_args(&["activity", "resolve", "7", "--keep", "drive"]),
            Command::Activity(ActivityCommand::Resolve { id, keep: Keep::Drives }) if id == "7"
        ));
        assert!(matches!(
            parse_args(&["config", "sync-root", "/data"]),
            Command::Config(ConfigCommand::SyncRoot { path }) if path.as_os_str() == "/data"
        ));
    }
}
