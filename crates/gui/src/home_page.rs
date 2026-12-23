//! The main screen: what the background is doing, and a card per account.

use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::{Rc, Weak};
use std::time::{Duration, Instant};

use adw::prelude::*;
use astradrive_adapter_dbus::{HostStatus, STATE_OFFLINE, STATE_SYNCING};
use astradrive_application::use_cases::OfflineItem;
use astradrive_composition::{PendingSignIn, host};
use astradrive_domain::Account;
use astradrive_i18n::Localizer;
use gtk::{gio, glib};

use crate::ctx::{Ctx, keep_alive, navigation_page, spawn, wake_host};
use crate::{offline_page, preferences, trash_page};

/// How often, at most, the cards' offline line is brought up to date.
const OFFLINE_REFRESH: Duration = Duration::from_secs(5);

struct HomePage {
    ctx: Rc<Ctx>,
    /// Shows `welcome`, `main` or `error`.
    stack: gtk::Stack,
    error: adw::StatusPage,
    status: StatusHeader,
    accounts: gtk::Box,
    cards: RefCell<Vec<Rc<AccountCard>>>,
    /// Disabled while a sign-in is in progress.
    add: gio::SimpleAction,
}

pub fn build(ctx: &Rc<Ctx>) -> adw::NavigationPage {
    let i18n = &ctx.i18n;
    let status = StatusHeader::new(i18n);
    let accounts = gtk::Box::new(gtk::Orientation::Vertical, 18);
    let content = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .spacing(24)
        .margin_top(12)
        .margin_bottom(24)
        .margin_start(18)
        .margin_end(18)
        .build();
    content.append(&status.root);
    content.append(&accounts);
    let main = gtk::ScrolledWindow::builder()
        .hscrollbar_policy(gtk::PolicyType::Never)
        .child(
            &adw::Clamp::builder()
                .maximum_size(600)
                .child(&content)
                .build(),
        )
        .build();

    let sign_in = gtk::Button::builder()
        .label(i18n.tr("gui-welcome-action"))
        .action_name("home.add")
        .halign(gtk::Align::Center)
        .css_classes(["suggested-action", "pill"])
        .build();
    let welcome = adw::StatusPage::builder()
        .icon_name(crate::APP_ID)
        .title(i18n.tr("gui-welcome-title"))
        .description(i18n.tr("gui-welcome-description"))
        .child(&sign_in)
        .build();
    let error = adw::StatusPage::builder()
        .icon_name("dialog-error-symbolic")
        .title(i18n.tr("gui-load-error-title"))
        .build();
    let stack = gtk::Stack::builder()
        .transition_type(gtk::StackTransitionType::Crossfade)
        .build();
    stack.add_named(&main, Some("main"));
    stack.add_named(&welcome, Some("welcome"));
    stack.add_named(&error, Some("error"));

    let header = adw::HeaderBar::new();
    header.pack_end(
        &gtk::MenuButton::builder()
            .icon_name("open-menu-symbolic")
            .tooltip_text(i18n.tr("gui-main-menu"))
            .menu_model(&main_menu(i18n))
            .build(),
    );
    let root = navigation_page(&i18n.tr("app-name"), &header, &stack);

    let page = Rc::new(HomePage {
        ctx: ctx.clone(),
        stack,
        error,
        status,
        accounts,
        cards: RefCell::default(),
        add: gio::SimpleAction::new("add", None),
    });
    let actions = gio::SimpleActionGroup::new();
    let on = |action: &gio::SimpleAction, run: fn(&Rc<HomePage>)| {
        let weak = Rc::downgrade(&page);
        action.connect_activate(move |_, _| {
            if let Some(page) = weak.upgrade() {
                run(&page);
            }
        });
        actions.add_action(action);
    };
    on(&page.add, HomePage::add_account);
    on(&gio::SimpleAction::new("sync", None), |_| {
        spawn(wake_host(), |()| {});
    });
    on(&gio::SimpleAction::new("preferences", None), |page| {
        preferences::present(&page.ctx);
    });
    on(&gio::SimpleAction::new("about", None), |page| {
        present_about(&page.ctx);
    });
    root.insert_action_group("home", Some(&actions));

    // Also when coming back from another page.
    let weak = Rc::downgrade(&page);
    root.connect_shown(move |_| {
        if let Some(page) = weak.upgrade() {
            page.refresh();
        }
    });
    // The window was hidden: nothing was kept up to date.
    let weak = Rc::downgrade(&page);
    page.stack.connect_map(move |_| {
        if let Some(page) = weak.upgrade() {
            page.refresh();
        }
    });
    page.refresh();
    page.follow_status();
    keep_alive(&root, page);
    root
}

fn main_menu(i18n: &Localizer) -> gio::Menu {
    let section = |items: &[(&str, &str)]| {
        let menu = gio::Menu::new();
        for (label, action) in items {
            menu.append(Some(&i18n.tr(label)), Some(action));
        }
        menu
    };
    let menu = gio::Menu::new();
    menu.append_section(None, &section(&[("gui-add-account", "home.add")]));
    menu.append_section(
        None,
        &section(&[
            ("gui-preferences", "home.preferences"),
            ("gui-about", "home.about"),
        ]),
    );
    menu.append_section(None, &section(&[("gui-quit", "app.quit")]));
    menu
}

/// What the background process is doing, at a glance.
struct StatusHeader {
    root: gtk::Box,
    badge: gtk::Box,
    icon: gtk::Image,
    title: gtk::Label,
    detail: gtk::Label,
}

impl StatusHeader {
    fn new(i18n: &Localizer) -> Self {
        let icon = gtk::Image::builder().pixel_size(22).hexpand(true).build();
        // Round: the icon's `hexpand` must not reach it.
        let badge = gtk::Box::builder()
            .valign(gtk::Align::Center)
            .hexpand(false)
            .build();
        badge.append(&icon);
        let label = |classes: &[&str]| {
            gtk::Label::builder()
                .xalign(0.0)
                .wrap(true)
                .wrap_mode(gtk::pango::WrapMode::WordChar)
                .css_classes(
                    classes
                        .iter()
                        .copied()
                        .map(String::from)
                        .collect::<Vec<_>>(),
                )
                .build()
        };
        let (title, detail) = (label(&["title-3"]), label(&["dim-label"]));
        let text = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(2)
            .hexpand(true)
            .valign(gtk::Align::Center)
            .build();
        text.append(&title);
        text.append(&detail);
        let sync = gtk::Button::builder()
            .icon_name("view-refresh-symbolic")
            .tooltip_text(i18n.tr("tray-sync-now"))
            .action_name("home.sync")
            .valign(gtk::Align::Center)
            .css_classes(["flat", "circular"])
            .build();
        let root = gtk::Box::new(gtk::Orientation::Horizontal, 14);
        root.append(&badge);
        root.append(&text);
        root.append(&sync);
        Self {
            root,
            badge,
            icon,
            title,
            detail,
        }
    }

    fn show(&self, i18n: &Localizer, status: &HostStatus) {
        let (class, icon) = match status.state.as_str() {
            STATE_OFFLINE => ("offline", "network-offline-symbolic"),
            _ if !status.errors.is_empty() => ("problem", "dialog-warning-symbolic"),
            STATE_SYNCING => ("busy", "emblem-synchronizing-symbolic"),
            _ if status.last_check == 0 => ("busy", "emblem-synchronizing-symbolic"),
            _ => ("ok", "object-select-symbolic"),
        };
        self.badge.set_css_classes(&["status-badge", class]);
        self.icon.set_icon_name(Some(icon));
        let summary = host::summary(i18n, status);
        self.title.set_label(&summary.title);
        let mut lines: Vec<String> = summary.problems;
        lines.extend(summary.detail.map(|line| capitalized(&line)));
        self.detail.set_label(&lines.join("\n"));
        self.detail.set_visible(!lines.is_empty());
    }
}

/// One account: who it is, its storage, and where to go from here.
struct AccountCard {
    account: Account,
    root: gtk::ListBox,
    avatar: adw::Avatar,
    name: gtk::Label,
    email: gtk::Label,
    storage: gtk::ProgressBar,
    quota: gtk::Label,
    activity: adw::ActionRow,
    offline: adw::ActionRow,
}

impl HomePage {
    fn follow_status(self: &Rc<Self>) {
        let mut status = self.ctx.status.clone();
        let weak = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            let mut downloading = 0;
            let mut loaded = Instant::now();
            loop {
                let current = status.borrow_and_update().clone();
                {
                    let Some(page) = weak.upgrade() else { return };
                    page.status.show(&page.ctx.i18n, &current);
                    // Offline items change from Dolphin and the terminal too,
                    // so this does not wait for a download to be reported.
                    // Counting looks at every offline file: only when seen.
                    let turned = (downloading == 0) != (current.downloading == 0);
                    if page.stack.is_mapped() && (turned || loaded.elapsed() > OFFLINE_REFRESH) {
                        loaded = Instant::now();
                        for card in page.cards.borrow().iter() {
                            page.load_offline(card);
                        }
                    }
                    if page.stack.is_mapped() {
                        for card in page.cards.borrow().iter() {
                            page.load_activity(card);
                        }
                    }
                    downloading = current.downloading;
                }
                if status.changed().await.is_err() {
                    return;
                }
            }
        });
    }

    fn refresh(self: &Rc<Self>) {
        let list = match self.ctx.services.local.list_accounts() {
            Ok(list) => list,
            Err(e) => {
                self.error.set_description(Some(&glib::markup_escape_text(
                    &self.ctx.i18n.app_error(&e),
                )));
                return self.stack.set_visible_child_name("error");
            }
        };
        let same = {
            let cards = self.cards.borrow();
            cards.len() == list.len() && cards.iter().zip(&list).all(|(c, a)| c.account.id == a.id)
        };
        if !same {
            for card in self.cards.take() {
                self.accounts.remove(&card.root);
            }
            let cards: Vec<_> = list.iter().map(|account| self.card(account)).collect();
            for card in &cards {
                self.accounts.append(&card.root);
            }
            self.cards.replace(cards);
        }
        for card in self.cards.borrow().iter() {
            self.load_quota(card);
            self.load_activity(card);
            self.load_offline(card);
        }
        self.stack
            .set_visible_child_name(if list.is_empty() { "welcome" } else { "main" });
    }

    fn card(self: &Rc<Self>, account: &Account) -> Rc<AccountCard> {
        let i18n = &self.ctx.i18n;
        let label = |classes: &[&str]| {
            gtk::Label::builder()
                .xalign(0.0)
                .ellipsize(gtk::pango::EllipsizeMode::End)
                .css_classes(
                    classes
                        .iter()
                        .copied()
                        .map(String::from)
                        .collect::<Vec<_>>(),
                )
                .build()
        };
        let avatar = adw::Avatar::new(44, None, true);
        let (name, email) = (label(&["heading"]), label(&["dim-label", "caption"]));
        let who = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(2)
            .hexpand(true)
            .valign(gtk::Align::Center)
            .build();
        who.append(&name);
        who.append(&email);
        let open = gtk::Button::builder()
            .label(i18n.tr("gui-open-folder"))
            .action_name("account.open")
            .valign(gtk::Align::Center)
            .css_classes(["suggested-action"])
            .build();
        let menu = gio::Menu::new();
        menu.append(Some(&i18n.tr("gui-open-web")), Some("account.web"));
        let unlink = gio::Menu::new();
        unlink.append(Some(&i18n.tr("gui-remove-account")), Some("account.unlink"));
        menu.append_section(None, &unlink);
        let more = gtk::MenuButton::builder()
            .icon_name("view-more-symbolic")
            .tooltip_text(i18n.tr("gui-account-menu"))
            .menu_model(&menu)
            .valign(gtk::Align::Center)
            .css_classes(["flat"])
            .build();
        let top = gtk::Box::new(gtk::Orientation::Horizontal, 12);
        top.append(&avatar);
        top.append(&who);
        top.append(&open);
        top.append(&more);

        let storage = gtk::ProgressBar::builder()
            .css_classes(["storage"])
            .margin_end(6)
            .build();
        let quota = label(&["dim-label", "caption"]);
        quota.set_label(&i18n.tr("gui-quota-loading"));
        let header = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(8)
            .css_classes(["account-header"])
            .build();
        top.set_margin_bottom(8);
        header.append(&top);
        header.append(&storage);
        header.append(&quota);

        let row = |icon: &str, title: &str, subtitle: &str| {
            let row = adw::ActionRow::builder()
                .title(i18n.tr(title))
                .subtitle(i18n.tr(subtitle))
                .activatable(true)
                .build();
            row.add_prefix(&gtk::Image::from_icon_name(icon));
            row.add_suffix(&gtk::Image::from_icon_name("go-next-symbolic"));
            row
        };
        let activity = row(
            "document-open-recent-symbolic",
            "gui-activity",
            "gui-activity-subtitle",
        );
        activity.set_use_markup(false);
        let offline = row(
            "folder-download-symbolic",
            "gui-offline",
            "gui-offline-none",
        );
        let trash = row("user-trash-symbolic", "gui-trash", "gui-trash-subtitle");
        let root = gtk::ListBox::builder()
            .selection_mode(gtk::SelectionMode::None)
            .css_classes(["boxed-list"])
            .build();
        root.append(
            &gtk::ListBoxRow::builder()
                .activatable(false)
                .focusable(false)
                .child(&header)
                .build(),
        );
        root.append(&activity);
        root.append(&offline);
        root.append(&trash);

        let card = Rc::new(AccountCard {
            account: account.clone(),
            root,
            avatar,
            name,
            email,
            storage,
            quota,
            activity,
            offline,
        });
        card.show_name(account.display_name.as_deref());

        let on_activated = |row: &adw::ActionRow, open: fn(&HomePage, Account)| {
            let (weak, account) = (Rc::downgrade(self), account.clone());
            row.connect_activated(move |_| {
                if let Some(page) = weak.upgrade() {
                    open(&page, account.clone());
                }
            });
        };
        on_activated(&card.activity, |page, account| {
            page.ctx.show_activity(account.email.as_str());
        });
        on_activated(&card.offline, |page, account| {
            if let Some(dir) = page.account_dir(&account) {
                page.ctx.push(&offline_page::build(&page.ctx, account, dir));
            }
        });
        on_activated(&trash, |page, account| {
            page.ctx.push(&trash_page::build(&page.ctx, account));
        });

        let actions = gio::SimpleActionGroup::new();
        let on = |name: &str, run: fn(&Rc<HomePage>, &Account)| {
            let (weak, account) = (Rc::downgrade(self), account.clone());
            let action = gio::SimpleAction::new(name, None);
            action.connect_activate(move |_, _| {
                if let Some(page) = weak.upgrade() {
                    run(&page, &account);
                }
            });
            actions.add_action(&action);
        };
        on("open", |page, account| {
            if let Some(dir) = page.account_dir(account) {
                gtk::FileLauncher::new(Some(&gio::File::for_path(dir))).launch(
                    page.ctx.window().as_ref(),
                    gio::Cancellable::NONE,
                    |_| {},
                );
            }
        });
        on("web", |page, account| {
            // Which of the browser's Google accounts to show.
            let email = glib::Uri::escape_string(account.email.as_str(), None, false);
            page.open_url(&format!(
                "https://drive.google.com/drive/my-drive?authuser={email}"
            ));
        });
        on("unlink", HomePage::confirm_remove);
        card.root.insert_action_group("account", Some(&actions));
        card
    }

    fn account_dir(&self, account: &Account) -> Option<PathBuf> {
        let settings = self.ctx.services.local.load_settings().ok()?;
        Some(settings.account_dir(account))
    }

    fn open_url(&self, url: &str) {
        gtk::UriLauncher::new(url).launch(
            self.ctx.window().as_ref(),
            gio::Cancellable::NONE,
            |_| {},
        );
    }

    fn load_quota(&self, card: &Rc<AccountCard>) {
        let services = self.ctx.services.clone();
        let (account, i18n) = (card.account.clone(), self.ctx.i18n.clone());
        let card = Rc::downgrade(card);
        spawn(
            async move { services.account_status().execute(&account).await },
            move |result| {
                let Some(card) = card.upgrade() else { return };
                match result {
                    Ok(info) => {
                        card.show_name(info.account.display_name.as_deref());
                        card.quota.set_label(&i18n.quota(&info.quota));
                        card.quota.set_tooltip_text(None);
                        let limit = info.quota.limit.filter(|l| *l > 0);
                        card.storage.set_visible(limit.is_some());
                        #[allow(clippy::cast_precision_loss)] // Display only.
                        let used = info.quota.usage as f64 / limit.unwrap_or(1) as f64;
                        card.storage.set_fraction(used.clamp(0.0, 1.0));
                        if used >= 0.9 {
                            card.storage.add_css_class("full");
                        } else {
                            card.storage.remove_css_class("full");
                        }
                    }
                    Err(e) => {
                        card.quota.set_label(&i18n.tr("gui-quota-error"));
                        card.quota.set_tooltip_text(Some(&i18n.app_error(&e)));
                        card.storage.set_visible(false);
                    }
                }
            },
        );
    }

    /// Says on the card what happened last, or what waits for the user.
    fn load_activity(&self, card: &Rc<AccountCard>) {
        let services = self.ctx.services.clone();
        let (account, i18n) = (card.account.clone(), self.ctx.i18n.clone());
        let card = Rc::downgrade(card);
        let read = async move {
            let read = tokio::task::spawn_blocking(move || {
                let activities = services.activities();
                let conflicts = activities.conflicts(&account).ok()?.len();
                Some((conflicts, activities.recent(&account, 1).ok()?.pop()))
            });
            read.await.ok().flatten()
        };
        spawn(read, move |read| {
            let (Some(card), Some((conflicts, last))) = (card.upgrade(), read) else {
                return;
            };
            card.activity.set_subtitle(&match last {
                _ if conflicts > 0 => {
                    i18n.tr_args("activity-conflicts", [("count", conflicts.into())])
                }
                Some(line) => {
                    let what = i18n.happened(&line.activity.happened);
                    format!("{} · {what}", i18n.line_name(&line))
                }
                None => i18n.tr("gui-activity-subtitle"),
            });
            if conflicts > 0 {
                card.activity.add_css_class("attention");
            } else {
                card.activity.remove_css_class("attention");
            }
        });
    }

    /// Says on the card how much is kept offline.
    fn load_offline(&self, card: &Rc<AccountCard>) {
        let services = self.ctx.services.clone();
        let (account, i18n) = (card.account.clone(), self.ctx.i18n.clone());
        let card = Rc::downgrade(card);
        spawn(
            async move {
                let items = services
                    .offline()
                    .status(&account)
                    .await
                    .map_err(|e| i18n.app_error(&e))?;
                Ok::<_, String>(offline_summary(&i18n, &items))
            },
            move |result| {
                if let (Some(card), Ok(summary)) = (card.upgrade(), result) {
                    card.offline.set_subtitle(&summary);
                }
            },
        );
    }

    /// Starts sign-in, opens the browser, and waits in a dialog that lets the user cancel.
    fn add_account(self: &Rc<Self>) {
        self.add.set_enabled(false);
        let services = self.ctx.services.clone();
        let weak = Rc::downgrade(self);
        spawn(
            async move { services.add_account().start().await },
            move |result| {
                let Some(page) = weak.upgrade() else { return };
                match result {
                    Ok(pending) => page.wait_for_sign_in(pending),
                    Err(e) => {
                        page.add.set_enabled(true);
                        page.ctx.toast(&page.ctx.i18n.app_error(&e));
                    }
                }
            },
        );
    }

    fn wait_for_sign_in(self: &Rc<Self>, pending: PendingSignIn) {
        use astradrive_application::ports::PendingAuthorization;

        let i18n = &self.ctx.i18n;
        let url = pending.url().to_owned();
        self.open_url(&url);
        let dialog = adw::AlertDialog::new(
            Some(&i18n.tr("gui-add-waiting-title")),
            Some(&i18n.tr("gui-add-waiting-body")),
        );
        dialog.set_extra_child(Some(&gtk::LinkButton::with_label(
            &url,
            &i18n.tr("gui-open-browser"),
        )));
        dialog.add_response("cancel", &i18n.tr("gui-cancel"));
        dialog.set_close_response("cancel");

        let services = self.ctx.services.clone();
        let (finished, weak) = (dialog.downgrade(), Rc::downgrade(self));
        // Aborting drops the pending authorization, which closes the loopback server.
        let abort = spawn(
            async move {
                let added = services.add_account().finish(pending).await?;
                // Mounted on the next round.
                wake_host().await;
                Ok(added)
            },
            move |result| {
                if let Some(dialog) = finished.upgrade() {
                    dialog.force_close();
                }
                let Some(page) = weak.upgrade() else { return };
                page.add.set_enabled(true);
                let i18n = &page.ctx.i18n;
                match result {
                    Ok(added) => {
                        let email = added.info.account.email.to_string();
                        page.ctx
                            .toast(&i18n.tr_args("account-added", [("email", email.into())]));
                        // The Drive is there from now on, unless turned off in
                        // Preferences: adding another account leaves that be.
                        let accounts = page.ctx.services.local.list_accounts();
                        if accounts.is_ok_and(|accounts| accounts.len() == 1)
                            && let Err(e) = crate::autostart::set_enabled(true)
                        {
                            let details = [("details", e.to_string().into())];
                            page.ctx
                                .toast(&i18n.tr_args("gui-autostart-failed", details));
                        }
                        page.refresh();
                    }
                    Err(e) => page.ctx.toast(&i18n.app_error(&e)),
                }
            },
        );
        let weak = Rc::downgrade(self);
        dialog.connect_response(Some("cancel"), move |_, _| {
            abort.abort();
            // An aborted task's continuation never runs, so re-enable here.
            if let Some(page) = weak.upgrade() {
                page.add.set_enabled(true);
            }
        });
        dialog.present(self.ctx.window().as_ref());
    }

    fn confirm_remove(self: &Rc<Self>, account: &Account) {
        let i18n = &self.ctx.i18n;
        let email = account.email.to_string();
        let dialog = adw::AlertDialog::new(
            Some(&i18n.tr_args("gui-remove-confirm-title", [("email", email.into())])),
            Some(&i18n.tr("gui-remove-confirm-body")),
        );
        dialog.add_responses(&[
            ("cancel", &i18n.tr("gui-cancel")),
            ("remove", &i18n.tr("gui-remove")),
        ]);
        dialog.set_response_appearance("remove", adw::ResponseAppearance::Destructive);
        dialog.set_default_response(Some("cancel"));
        dialog.set_close_response("cancel");

        let weak: Weak<Self> = Rc::downgrade(self);
        let email = account.email.clone();
        dialog.connect_response(Some("remove"), move |_, _| {
            let Some(page) = weak.upgrade() else { return };
            let services = page.ctx.services.clone();
            let email = email.clone();
            let weak = Rc::downgrade(&page);
            spawn(
                async move { services.remove_account().execute(&email, false).await },
                move |result| {
                    let Some(page) = weak.upgrade() else { return };
                    let i18n = &page.ctx.i18n;
                    match result {
                        Ok(removed) => {
                            spawn(wake_host(), |()| {});
                            let message = i18n.tr_args(
                                "account-removed",
                                [("email", removed.account.email.to_string().into())],
                            );
                            match removed.revoked {
                                Ok(()) => page.ctx.toast(&message),
                                Err(e) => page.warn_not_revoked(&message, &e.to_string()),
                            }
                        }
                        Err(e) => page.ctx.toast(&i18n.app_error(&e)),
                    }
                    page.refresh();
                },
            );
        });
        dialog.present(self.ctx.window().as_ref());
    }

    /// A dialog, not a toast: there is something left for the user to do.
    fn warn_not_revoked(&self, removed: &str, details: &str) {
        let i18n = &self.ctx.i18n;
        let body = i18n.tr_args("account-not-revoked", [("details", details.into())]);
        let dialog = adw::AlertDialog::new(Some(removed), Some(&body));
        dialog.add_response("close", &i18n.tr("gui-close"));
        dialog.present(self.ctx.window().as_ref());
    }
}

impl AccountCard {
    fn show_name(&self, name: Option<&str>) {
        let email = self.account.email.as_str();
        let name = name.filter(|n| !n.is_empty());
        self.avatar.set_text(Some(name.unwrap_or(email)));
        self.name.set_label(name.unwrap_or(email));
        self.email.set_label(email);
        self.email.set_visible(name.is_some());
    }
}

/// For text that also appears in the middle of a line.
fn capitalized(text: &str) -> String {
    let mut chars = text.chars();
    let first = chars.next().map(char::to_uppercase);
    first.into_iter().flatten().chain(chars).collect()
}

fn offline_summary(i18n: &Localizer, items: &[OfflineItem]) -> String {
    if items.is_empty() {
        return i18n.tr("gui-offline-none");
    }
    let total = items.iter().map(|i| i.bytes_total).sum::<u64>();
    let cached = items.iter().map(|i| i.bytes_cached).sum::<u64>();
    let size = if cached < total {
        i18n.tr_args(
            "offline-progress",
            [
                ("cached", i18n.bytes(cached).into()),
                ("total", i18n.bytes(total).into()),
            ],
        )
    } else {
        i18n.bytes(total)
    };
    let what = if items.iter().any(|i| i.whole_drive) {
        i18n.tr("gui-offline-everything")
    } else {
        i18n.tr_args("gui-offline-count", [("count", items.len().into())])
    };
    format!("{what} · {size}")
}

fn present_about(ctx: &Rc<Ctx>) {
    let i18n = &ctx.i18n;
    let about = adw::AboutDialog::builder()
        .application_name(i18n.tr("app-name"))
        .application_icon(crate::APP_ID)
        .version(env!("CARGO_PKG_VERSION"))
        .comments(i18n.tr("gui-about-comments"))
        .license_type(gtk::License::Gpl30)
        .build();
    // "Name URL" shows the name as a link.
    about.add_acknowledgement_section(
        Some(&i18n.tr("gui-about-built-on")),
        &["NextGDrive, by Diego Araujo https://github.com/diegofaraujo/nextgdrive"],
    );
    about.present(ctx.window().as_ref());
}
