use std::cell::{Cell, RefCell};
use std::path::PathBuf;
use std::rc::Rc;
use std::time::Duration;

use adw::prelude::*;
use astradrive_adapter_dbus::{Client, UPLOAD_FAILED, UPLOAD_SENDING, Upload};
use astradrive_application::ports::{Keep, What};
use astradrive_application::use_cases::{Conflict, Line};
use astradrive_domain::{Account, DriveItem, DriveItemId, ItemKind};
use gtk::{gio, glib};

use crate::ctx::{Ctx, keep_alive, navigation_page, spawn, wake_host};

/// Finds this page among those open.
pub const TAG: &str = "activity";
const REFRESH: Duration = Duration::from_secs(1);
const LINES: usize = 150;

/// What is on its way to an account's Drive, what happened there lately, and
/// the files changed in two places.
struct ActivityPage {
    ctx: Rc<Ctx>,
    account: Account,
    stack: gtk::Stack,
    page: adw::PreferencesPage,
    conflicts: adw::PreferencesGroup,
    uploads: adw::PreferencesGroup,
    upload_rows: RefCell<Vec<UploadRow>>,
    conflict_rows: RefCell<Vec<adw::ActionRow>>,
    /// One group per day.
    days: RefCell<Vec<adw::PreferencesGroup>>,
    shown: RefCell<Shown>,
    loading: Cell<bool>,
}

/// What the rows were made from: made again only once that changes.
#[derive(Default, PartialEq)]
struct Shown {
    conflicts: Vec<Conflict>,
    lines: Vec<Line>,
}

struct UploadRow {
    row: adw::ActionRow,
    progress: gtk::ProgressBar,
}

pub fn build(ctx: &Rc<Ctx>, account: Account) -> adw::NavigationPage {
    let i18n = &ctx.i18n;
    let group = |title: &str| {
        adw::PreferencesGroup::builder()
            .title(i18n.tr(title))
            .visible(false)
            .build()
    };
    let (conflicts, uploads) = (
        group("gui-activity-decide"),
        group("gui-activity-uploading"),
    );
    let page = adw::PreferencesPage::new();
    page.add(&conflicts);
    page.add(&uploads);
    let empty = adw::StatusPage::builder()
        .icon_name("document-open-recent-symbolic")
        .title(i18n.tr("gui-activity-empty-title"))
        .description(i18n.tr("gui-activity-empty-description"))
        .build();
    let error = adw::StatusPage::builder()
        .icon_name("dialog-error-symbolic")
        .title(i18n.tr("gui-load-error-title"))
        .build();
    let stack = gtk::Stack::new();
    // Nothing for the moment it takes to load.
    stack.add_named(&gtk::Box::default(), Some("loading"));
    stack.add_named(&page, Some("list"));
    stack.add_named(&empty, Some("empty"));
    stack.add_named(&error, Some("error"));

    let root = navigation_page(&i18n.tr("gui-activity"), &adw::HeaderBar::new(), &stack);
    root.set_tag(Some(TAG));
    let state = Rc::new(ActivityPage {
        ctx: ctx.clone(),
        account,
        stack,
        page,
        conflicts,
        uploads,
        upload_rows: RefCell::default(),
        conflict_rows: RefCell::default(),
        days: RefCell::default(),
        shown: RefCell::default(),
        loading: Cell::new(false),
    });
    let weak = Rc::downgrade(&state);
    glib::timeout_add_local(REFRESH, move || match weak.upgrade() {
        Some(state) => {
            if state.stack.is_mapped() {
                state.load();
            }
            glib::ControlFlow::Continue
        }
        None => glib::ControlFlow::Break,
    });
    state.load();
    keep_alive(&root, state);
    root
}

impl ActivityPage {
    fn load(self: &Rc<Self>) {
        if self.loading.replace(true) {
            return;
        }
        let services = self.ctx.services.clone();
        let (account, i18n) = (self.account.clone(), self.ctx.i18n.clone());
        let weak = Rc::downgrade(self);
        spawn(
            async move {
                let mut uploads = match Client::connect().await {
                    Some(host) => host.uploads().await.unwrap_or_default(),
                    None => Vec::new(),
                };
                uploads.retain(|u| u.account == account.email.as_str());
                let read = tokio::task::spawn_blocking(move || {
                    let activities = services.activities();
                    Ok(Shown {
                        conflicts: activities.conflicts(&account)?,
                        lines: activities.recent(&account, LINES)?,
                    })
                });
                let read = read.await.unwrap_or_else(|_| Ok(Shown::default()));
                (uploads, read.map_err(|e| i18n.app_error(&e)))
            },
            move |(uploads, read): (_, Result<Shown, String>)| {
                let Some(state) = weak.upgrade() else { return };
                state.loading.set(false);
                match read {
                    Ok(now) => state.show(&uploads, now),
                    Err(message) => {
                        if let Some(page) = state.stack.child_by_name("error")
                            && let Ok(page) = page.downcast::<adw::StatusPage>()
                        {
                            page.set_description(Some(&glib::markup_escape_text(&message)));
                        }
                        state.stack.set_visible_child_name("error");
                    }
                }
            },
        );
    }

    fn show(self: &Rc<Self>, uploads: &[Upload], now: Shown) {
        self.show_uploads(uploads);
        let empty = uploads.is_empty() && now == Shown::default();
        if *self.shown.borrow() != now {
            for row in self.conflict_rows.take() {
                self.conflicts.remove(&row);
            }
            let rows = now.conflicts.iter().map(|c| self.conflict_row(c));
            let rows: Vec<_> = rows.collect();
            for row in &rows {
                self.conflicts.add(row);
            }
            self.conflicts.set_visible(!rows.is_empty());
            self.conflict_rows.replace(rows);
            self.show_lines(&now.lines);
            self.shown.replace(now);
        }
        self.stack
            .set_visible_child_name(if empty { "empty" } else { "list" });
    }

    fn show_lines(self: &Rc<Self>, lines: &[Line]) {
        for day in self.days.take() {
            self.page.remove(&day);
        }
        let i18n = &self.ctx.i18n;
        let mut days: Vec<adw::PreferencesGroup> = Vec::new();
        let mut last = String::new();
        for line in lines {
            let day = i18n.day(line.activity.at);
            if day != last {
                let group = adw::PreferencesGroup::builder().title(&day).build();
                self.page.add(&group);
                days.push(group);
                last = day;
            }
            if let Some(group) = days.last() {
                group.add(&self.line_row(line));
            }
        }
        self.days.replace(days);
    }

    fn line_row(self: &Rc<Self>, line: &Line) -> adw::ActionRow {
        let i18n = &self.ctx.i18n;
        let happened = &line.activity.happened;
        let mut subtitle = i18n.happened(happened);
        if let Some(folder) = &line.folder {
            subtitle = format!("{subtitle} · {folder}");
        }
        let row = adw::ActionRow::builder()
            .title(i18n.line_name(line))
            .subtitle(subtitle)
            .use_markup(false)
            .title_lines(1)
            .build();
        row.add_prefix(&gtk::Image::from_icon_name(match &happened.what {
            What::Refused(_) => "dialog-warning-symbolic",
            What::Deleted => "user-trash-symbolic",
            What::Conflict { .. } => "edit-copy-symbolic",
            _ if happened.is_folder => "folder-symbolic",
            _ => "text-x-generic-symbolic",
        }));
        row.add_suffix(
            &gtk::Label::builder()
                .label(i18n.time(line.activity.at))
                .css_classes(["dim-label", "numeric"])
                .build(),
        );
        if !matches!(happened.what, What::Deleted | What::Refused(_)) {
            row.set_activatable(true);
            // The copy may be in the trash.
            let id = match &happened.what {
                What::Conflict { with, .. } => with,
                _ => &happened.id,
            };
            let (weak, id) = (Rc::downgrade(self), id.clone());
            row.connect_activated(move |_| {
                if let Some(state) = weak.upgrade() {
                    state.with_path(&id, |state, path| {
                        gtk::FileLauncher::new(Some(&gio::File::for_path(path)))
                            .open_containing_folder(
                                state.ctx.window().as_ref(),
                                gio::Cancellable::NONE,
                                |_| {},
                            );
                    });
                }
            });
        }
        row
    }

    fn show_uploads(&self, uploads: &[Upload]) {
        let i18n = &self.ctx.i18n;
        let mut rows = self.upload_rows.borrow_mut();
        // Kept while they only progress: made anew, they would flicker.
        while rows.len() > uploads.len() {
            if let Some(last) = rows.pop() {
                self.uploads.remove(&last.row);
            }
        }
        while rows.len() < uploads.len() {
            let row = adw::ActionRow::builder()
                .use_markup(false)
                .title_lines(1)
                .build();
            row.add_prefix(&gtk::Image::from_icon_name("go-up-symbolic"));
            let progress = gtk::ProgressBar::builder()
                .valign(gtk::Align::Center)
                .width_request(120)
                .build();
            row.add_suffix(&progress);
            self.uploads.add(&row);
            rows.push(UploadRow { row, progress });
        }
        for (UploadRow { row, progress }, upload) in rows.iter().zip(uploads) {
            let size = ("size", i18n.bytes(upload.size).into());
            let sending = upload.state == UPLOAD_SENDING;
            row.set_title(&upload.name);
            row.set_subtitle(&match upload.state.as_str() {
                UPLOAD_SENDING => {
                    let sent = ("sent", i18n.bytes(upload.sent.min(upload.size)).into());
                    i18n.tr_args("gui-activity-sent", [sent, size])
                }
                UPLOAD_FAILED => i18n.tr_args("gui-activity-failed", [size]),
                _ => i18n.tr_args("gui-activity-waiting", [size]),
            });
            progress.set_visible(sending);
            #[allow(clippy::cast_precision_loss)] // Display only.
            let done = upload.sent as f64 / upload.size.max(1) as f64;
            progress.set_fraction(done.clamp(0.0, 1.0));
        }
        self.uploads.set_visible(!uploads.is_empty());
    }

    fn conflict_row(self: &Rc<Self>, conflict: &Conflict) -> adw::ActionRow {
        let i18n = &self.ctx.i18n;
        let date = i18n.date_time(conflict.at);
        let row = adw::ActionRow::builder()
            .title(&conflict.drives.name)
            .subtitle(i18n.tr_args("gui-activity-decide-subtitle", [("date", date.into())]))
            .use_markup(false)
            .title_lines(1)
            .build();
        row.add_prefix(
            &gtk::Image::builder()
                .icon_name("dialog-warning-symbolic")
                .css_classes(["warning"])
                .build(),
        );
        let choose = gtk::Button::builder()
            .label(i18n.tr("gui-conflict-resolve"))
            .valign(gtk::Align::Center)
            .css_classes(["suggested-action"])
            .build();
        row.add_suffix(&choose);
        let (weak, conflict) = (Rc::downgrade(self), conflict.clone());
        choose.connect_clicked(move |_| {
            if let Some(state) = weak.upgrade() {
                state.ask(&conflict);
            }
        });
        row
    }

    /// Shows both versions, for the user to choose.
    fn ask(self: &Rc<Self>, conflict: &Conflict) {
        let i18n = &self.ctx.i18n;
        let content = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(18)
            .margin_start(18)
            .margin_end(18)
            .margin_bottom(18)
            .build();
        let text = |text: &str, classes: &[&str]| {
            let label = gtk::Label::builder()
                .label(text)
                .wrap(true)
                .wrap_mode(gtk::pango::WrapMode::WordChar)
                .xalign(0.0)
                .build();
            label.set_css_classes(classes);
            label
        };
        let name = conflict.drives.name.clone();
        let body = i18n.tr_args("gui-conflict-body", [("name", name.into())]);
        content.append(&text(&body, &[]));

        let dialog = adw::Dialog::builder()
            .title(i18n.tr("gui-conflict-title"))
            .content_width(480)
            .build();
        let decide = |button: &gtk::Button, keep: Keep| {
            let (weak, dialog) = (Rc::downgrade(self), dialog.downgrade());
            let conflict = conflict.clone();
            button.connect_clicked(move |_| {
                if let Some(dialog) = dialog.upgrade() {
                    dialog.close();
                }
                if let Some(state) = weak.upgrade() {
                    state.decide(conflict.clone(), keep);
                }
            });
        };
        let versions = gtk::ListBox::builder()
            .selection_mode(gtk::SelectionMode::None)
            .css_classes(["boxed-list"])
            .build();
        for (title, icon, item, keep) in [
            (
                "gui-conflict-mine",
                "computer-symbolic",
                &conflict.mine,
                Keep::Mine,
            ),
            (
                "gui-conflict-drives",
                "network-server-symbolic",
                &conflict.drives,
                Keep::Drives,
            ),
        ] {
            let row = adw::ActionRow::builder()
                .title(i18n.tr(title))
                .subtitle(self.describe(item))
                .use_markup(false)
                .build();
            row.add_prefix(&gtk::Image::from_icon_name(icon));
            let button = |label: &str, classes: &[&str]| {
                let button = gtk::Button::builder()
                    .label(i18n.tr(label))
                    .valign(gtk::Align::Center)
                    .build();
                button.set_css_classes(classes);
                row.add_suffix(&button);
                button
            };
            let open = button("gui-conflict-open", &["flat"]);
            let (weak, id) = (Rc::downgrade(self), item.id.clone());
            open.connect_clicked(move |_| {
                if let Some(state) = weak.upgrade() {
                    state.with_path(&id, |state, path| {
                        gtk::FileLauncher::new(Some(&gio::File::for_path(path))).launch(
                            state.ctx.window().as_ref(),
                            gio::Cancellable::NONE,
                            |_| {},
                        );
                    });
                }
            });
            let choose = button("gui-conflict-keep", &[]);
            choose.set_sensitive(keep != Keep::Mine || conflict.drives.capabilities.edit);
            decide(&choose, keep);
            versions.append(&row);
        }
        content.append(&versions);
        let both = gtk::Button::builder()
            .label(i18n.tr("gui-conflict-both"))
            .halign(gtk::Align::Center)
            .css_classes(["pill"])
            .build();
        decide(&both, Keep::Both);
        content.append(&both);
        let note = match conflict.drives.capabilities.edit {
            true => "gui-conflict-note",
            false => "gui-conflict-read-only",
        };
        content.append(&text(&i18n.tr(note), &["dim-label", "caption"]));

        let toolbar = adw::ToolbarView::new();
        toolbar.add_top_bar(&adw::HeaderBar::new());
        toolbar.set_content(Some(&content));
        dialog.set_child(Some(&toolbar));
        dialog.present(self.ctx.window().as_ref());
    }

    fn describe(&self, item: &DriveItem) -> String {
        let i18n = &self.ctx.i18n;
        let size = match item.kind {
            ItemKind::File { size, .. } => size,
            _ => 0,
        };
        let args = [
            ("date", i18n.date_time(item.modified).into()),
            ("size", i18n.bytes(size).into()),
        ];
        i18n.tr_args("gui-conflict-version", args)
    }

    fn decide(self: &Rc<Self>, conflict: Conflict, keep: Keep) {
        self.conflicts.set_sensitive(false);
        let services = self.ctx.services.clone();
        let (account, name) = (self.account.clone(), conflict.drives.name.clone());
        let weak = Rc::downgrade(self);
        spawn(
            async move {
                let decided = services.activities();
                let decided = decided.decide(&account, &conflict, keep).await;
                wake_host().await;
                decided
            },
            move |decided| {
                let Some(state) = weak.upgrade() else { return };
                let i18n = &state.ctx.i18n;
                state.conflicts.set_sensitive(true);
                state.ctx.toast(&match decided {
                    Ok(()) => i18n.tr_args("gui-conflict-done", [("name", name.into())]),
                    Err(e) => i18n.app_error(&e),
                });
                state.load();
            },
        );
    }

    /// Runs `then` with where an item is on this computer, if it still is.
    fn with_path(&self, id: &DriveItemId, then: impl FnOnce(&Self, PathBuf)) {
        let settings = self.ctx.services.local.load_settings();
        let inside = self.ctx.services.activities().path(&self.account, id);
        if let (Ok(settings), Ok(Some(inside))) = (settings, inside) {
            then(self, settings.account_dir(&self.account).join(inside));
        }
    }
}
