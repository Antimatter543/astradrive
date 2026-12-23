use std::cell::{Cell, RefCell};
use std::path::PathBuf;
use std::rc::Rc;
use std::time::Duration;

use adw::prelude::*;
use astradrive_application::use_cases::OfflineItem;
use astradrive_domain::{Account, DriveItemId, ItemKind};
use astradrive_i18n::Localizer;
use gtk::{gio, glib};

use crate::ctx::{Ctx, keep_alive, navigation_page, open_cache, spawn, wake_host};

/// How often the list refreshes while something downloads (each refresh
/// walks the offline folders in Drive, so not when nothing changes).
const REFRESH: Duration = Duration::from_secs(3);

/// What of an account is kept on this computer.
struct OfflinePage {
    ctx: Rc<Ctx>,
    account: Account,
    /// The account folder, where the file chooser starts.
    dir: PathBuf,
    /// Keeps the whole of My Drive offline.
    everything: adw::SwitchRow,
    /// My Drive's root while `everything` is on, to turn it off again.
    root: RefCell<Option<DriveItemId>>,
    /// The switch is being set to what is saved, not by the user.
    showing: Cell<bool>,
    items: adw::PreferencesGroup,
    rows: RefCell<Vec<adw::ActionRow>>,
    downloading: Cell<bool>,
}

pub fn build(ctx: &Rc<Ctx>, account: Account, dir: PathBuf) -> adw::NavigationPage {
    let i18n = &ctx.i18n;
    let everything = adw::SwitchRow::builder()
        .title(i18n.tr("gui-offline-all"))
        .subtitle(i18n.tr("gui-offline-all-subtitle"))
        .sensitive(false)
        .build();
    let whole = adw::PreferencesGroup::builder()
        .description(i18n.tr("gui-offline-description"))
        .build();
    whole.add(&everything);

    let add = |label: &str| {
        gtk::Button::builder()
            .label(i18n.tr(label))
            .css_classes(["flat"])
            .build()
    };
    let (add_file, add_folder) = (add("gui-offline-add-file"), add("gui-offline-add-folder"));
    let buttons = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    buttons.append(&add_file);
    buttons.append(&add_folder);
    let items = adw::PreferencesGroup::builder()
        .title(i18n.tr("gui-offline-items"))
        .header_suffix(&buttons)
        .build();
    let page = adw::PreferencesPage::new();
    page.add(&whole);
    page.add(&items);
    let root = navigation_page(&i18n.tr("gui-offline"), &adw::HeaderBar::new(), &page);
    let state = Rc::new(OfflinePage {
        ctx: ctx.clone(),
        account,
        dir,
        everything,
        root: RefCell::default(),
        showing: Cell::new(false),
        items,
        rows: RefCell::default(),
        downloading: Cell::new(false),
    });

    for (button, folder) in [(add_file, false), (add_folder, true)] {
        let weak = Rc::downgrade(&state);
        button.connect_clicked(move |_| {
            if let Some(state) = weak.upgrade() {
                state.choose(folder);
            }
        });
    }
    let weak = Rc::downgrade(&state);
    state.everything.connect_active_notify(move |row| {
        if let Some(state) = weak.upgrade()
            && !state.showing.get()
        {
            row.set_sensitive(false);
            state.keep_everything(row.is_active());
        }
    });
    // Refreshes while the page exists; stops once it is gone.
    let weak = Rc::downgrade(&state);
    glib::timeout_add_local(REFRESH, move || match weak.upgrade() {
        Some(state) => {
            if state.downloading.get() {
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

impl OfflinePage {
    fn load(self: &Rc<Self>) {
        let services = self.ctx.services.clone();
        let (account, i18n) = (self.account.clone(), self.ctx.i18n.clone());
        let weak = Rc::downgrade(self);
        spawn(
            async move {
                let cache = open_cache(&services, &i18n)?;
                services
                    .offline(&cache)
                    .status(&account)
                    .await
                    .map_err(|e| i18n.app_error(&e))
            },
            move |result: Result<Vec<OfflineItem>, String>| {
                if let Some(state) = weak.upgrade() {
                    state.show(result);
                }
            },
        );
    }

    fn show(self: &Rc<Self>, result: Result<Vec<OfflineItem>, String>) {
        let i18n = &self.ctx.i18n;
        for row in self.rows.take() {
            self.items.remove(&row);
        }
        self.downloading.set(false);
        let note = |text: &str| {
            adw::ActionRow::builder()
                .title(text)
                .use_markup(false)
                .css_classes(["dim-label"])
                .build()
        };
        let rows = match result {
            Err(message) => vec![note(&message)],
            Ok(items) => {
                self.downloading.set(items.iter().any(|i| !i.complete()));
                let (whole, items): (Vec<_>, Vec<_>) =
                    items.into_iter().partition(|i| i.whole_drive);
                let whole = whole.first();
                self.showing.set(true);
                self.everything.set_active(whole.is_some());
                self.showing.set(false);
                self.everything.set_sensitive(true);
                self.everything.set_subtitle(&whole.map_or_else(
                    || i18n.tr("gui-offline-all-subtitle"),
                    |item| progress(i18n, item),
                ));
                self.root.replace(whole.map(|i| i.item.id.clone()));
                if items.is_empty() {
                    vec![note(&i18n.tr(if whole.is_some() {
                        "gui-offline-all-on"
                    } else {
                        "gui-offline-empty"
                    }))]
                } else {
                    items.iter().map(|item| self.row(item)).collect()
                }
            }
        };
        for row in &rows {
            self.items.add(row);
        }
        self.rows.replace(rows);
    }

    fn keep_everything(self: &Rc<Self>, keep: bool) {
        if !keep {
            // Bound first: `remove` ends up changing `root`.
            let root = self.root.borrow().clone();
            return match root {
                Some(id) => self.remove(&id),
                None => self.load(),
            };
        }
        match self.ctx.services.local.get_settings().execute() {
            Ok(settings) => self.add(self.dir.join(settings.my_drive_folder), true),
            Err(e) => {
                self.ctx.toast(&self.ctx.i18n.app_error(&e));
                self.load();
            }
        }
    }

    fn row(self: &Rc<Self>, item: &OfflineItem) -> adw::ActionRow {
        let i18n = &self.ctx.i18n;
        let row = adw::ActionRow::builder()
            .title(&item.item.name)
            .subtitle(progress(i18n, item))
            .use_markup(false)
            .build();
        let icon = match item.item.kind {
            ItemKind::Folder => "folder-symbolic",
            _ => "text-x-generic-symbolic",
        };
        row.add_prefix(&gtk::Image::from_icon_name(icon));
        if !item.complete() {
            let spinner = gtk::Spinner::builder()
                .spinning(true)
                .valign(gtk::Align::Center)
                .build();
            row.add_suffix(&spinner);
        }
        let remove = gtk::Button::builder()
            .icon_name("window-close-symbolic")
            .tooltip_text(i18n.tr("gui-offline-remove"))
            .valign(gtk::Align::Center)
            .css_classes(["flat"])
            .build();
        let (weak, id) = (Rc::downgrade(self), item.item.id.clone());
        remove.connect_clicked(move |_| {
            if let Some(state) = weak.upgrade() {
                state.remove(&id);
            }
        });
        row.add_suffix(&remove);
        row
    }

    /// Lets the user pick a file or folder inside the account folder.
    fn choose(self: &Rc<Self>, folder: bool) {
        let chooser = gtk::FileDialog::builder()
            .title(self.ctx.i18n.tr(if folder {
                "gui-offline-add-folder"
            } else {
                "gui-offline-add-file"
            }))
            .initial_folder(&gio::File::for_path(&self.dir))
            .modal(true)
            .build();
        let weak = Rc::downgrade(self);
        let window = self.ctx.window();
        glib::spawn_future_local(async move {
            let picked = if folder {
                chooser.select_folder_future(window.as_ref()).await
            } else {
                chooser.open_future(window.as_ref()).await
            };
            // Cancelling the chooser is not an error worth reporting.
            let (Ok(file), Some(state)) = (picked, weak.upgrade()) else {
                return;
            };
            let Some(path) = file.path() else { return };
            state.add(path, false);
        });
    }

    /// `whole`: the path is My Drive itself.
    fn add(self: &Rc<Self>, path: PathBuf, whole: bool) {
        let Ok(relative) = path.strip_prefix(&self.dir).map(PathBuf::from) else {
            let message = self.ctx.i18n.tr_args(
                "cli-offline-outside",
                [("path", path.display().to_string().into())],
            );
            return self.ctx.toast(&message);
        };
        let services = self.ctx.services.clone();
        let (account, i18n) = (self.account.clone(), self.ctx.i18n.clone());
        let weak = Rc::downgrade(self);
        spawn(
            async move {
                let cache = open_cache(&services, &i18n)?;
                let item = services
                    .offline(&cache)
                    .add(&account, &relative)
                    .await
                    .map_err(|e| i18n.app_error(&e))?;
                wake_host().await;
                Ok::<_, String>((item.name, whole))
            },
            move |result| {
                let Some(state) = weak.upgrade() else { return };
                match result {
                    // The switch shows it already.
                    Ok((_, true)) => state.downloading.set(true),
                    Ok((name, false)) => {
                        state.downloading.set(true);
                        state.ctx.toast(
                            &state
                                .ctx
                                .i18n
                                .tr_args("cli-offline-added", [("name", name.into())]),
                        );
                    }
                    Err(message) => state.ctx.toast(&message),
                }
                state.load();
            },
        );
    }

    fn remove(self: &Rc<Self>, id: &DriveItemId) {
        let services = self.ctx.services.clone();
        let (account, id, i18n) = (self.account.clone(), id.clone(), self.ctx.i18n.clone());
        let weak = Rc::downgrade(self);
        spawn(
            async move {
                let cache = open_cache(&services, &i18n)?;
                services
                    .offline(&cache)
                    .remove(&account, &id)
                    .map_err(|e| i18n.app_error(&e))?;
                wake_host().await;
                Ok::<_, String>(())
            },
            move |result| {
                let Some(state) = weak.upgrade() else { return };
                if let Err(message) = result {
                    state.ctx.toast(&message);
                }
                state.load();
            },
        );
    }
}

fn progress(i18n: &Localizer, item: &OfflineItem) -> String {
    i18n.tr_args(
        if item.complete() {
            "offline-complete"
        } else {
            "offline-progress"
        },
        [
            ("cached", i18n.bytes(item.bytes_cached).into()),
            ("total", i18n.bytes(item.bytes_total).into()),
        ],
    )
}
