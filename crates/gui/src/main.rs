//! `astradrive-gui`: GTK4 + libadwaita interface, living in the system tray
//! while it keeps accounts in sync.
//!
//! GTK runs on the main thread; use cases and background sync run on a Tokio
//! runtime (see [`ctx::runtime`]) and their results come back to the main thread.

mod activity_page;
mod autostart;
mod ctx;
mod home_page;
mod notifications;
mod offline_page;
mod preferences;
mod trash_page;
mod tray;

use std::cell::Cell;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use adw::prelude::*;
use astradrive_adapter_dbus::{Client, HostStatus};
use astradrive_composition::Services;
use astradrive_composition::host::{Notice, StartError, SyncHost};
use astradrive_i18n::Localizer;
use gtk::glib;
use tokio::sync::watch;

const APP_ID: &str = "io.github.antimatter543.AstraDrive";

const STATUS_INTERVAL: Duration = Duration::from_secs(2);

fn main() -> glib::ExitCode {
    // GtkApplication adds the resources' `icons/` folder to the icon theme,
    // so the app icon is found without being installed.
    gtk::gio::resources_register_include!("astradrive.gresource")
        .expect("embedded resources are valid");
    let hidden = std::env::args().any(|arg| arg == autostart::BACKGROUND_FLAG);
    let app = adw::Application::builder().application_id(APP_ID).build();
    // Only the first activation may start hidden; later ones (launching the
    // app again, clicking the tray icon) show the window.
    let first = Cell::new(true);
    app.connect_activate(move |app| activate(app, first.replace(false) && hidden));
    // GApplication would reject our own flag.
    app.run_with_args::<&str>(&[])
}

fn activate(app: &adw::Application, hidden: bool) {
    if let Some(window) = app.windows().into_iter().next() {
        window.present();
        return;
    }

    let i18n = Localizer::from_system();
    gtk::Window::set_default_icon_name(APP_ID);
    let window = adw::ApplicationWindow::builder()
        .application(app)
        .title(i18n.tr("app-name"))
        .default_width(600)
        .default_height(500)
        .build();

    // May show the system prompt to unlock the keyring.
    let services = match ctx::runtime().block_on(Services::new(&i18n)) {
        Ok(services) => Arc::new(services),
        Err(message) => return show_error(&window, &message),
    };
    // Notices come from the sync thread; notifications are sent from GTK's.
    let (notices_tx, mut notices) = tokio::sync::mpsc::unbounded_channel::<Notice>();
    let notify = Box::new(move |notice: Notice| {
        let _ = notices_tx.send(notice);
    });
    let host = ctx::runtime().block_on(SyncHost::start(
        services.clone(),
        i18n.clone(),
        Box::new(|_| {}),
        notify,
    ));
    let (app_ref, notifying) = (app.downgrade(), services.clone());
    glib::spawn_future_local(async move {
        while let Some(notice) = notices.recv().await {
            let enabled = notifying
                .local
                .load_settings()
                .is_ok_and(|s| s.notifications);
            if let (true, Some(app)) = (enabled, app_ref.upgrade()) {
                notifications::send(&app, &notice);
            }
        }
    });
    let show = gtk::gio::SimpleAction::new("show-window", None);
    let shown = window.downgrade();
    show.connect_activate(move |_, _| {
        if let Some(window) = shown.upgrade() {
            window.present();
        }
    });
    app.add_action(&show);
    let quit = gtk::gio::SimpleAction::new("quit", None);
    let quitting = app.downgrade();
    quit.connect_activate(move |_, _| {
        if let Some(app) = quitting.upgrade() {
            app.quit();
        }
    });
    app.add_action(&quit);
    app.set_accels_for_action("app.quit", &["<Control>q"]);

    let nav = adw::NavigationView::new();
    let toasts = adw::ToastOverlay::new();
    toasts.set_child(Some(&nav));
    window.set_content(Some(&toasts));
    let status = match &host {
        Ok(host) => host.status(),
        Err(_) => status_elsewhere(),
    };
    let ctx = ctx::Ctx::new(i18n.clone(), services, status, &nav, &toasts);
    nav.add(&home_page::build(&ctx));
    let string = Some(glib::VariantTy::STRING);
    let show_activity = gtk::gio::SimpleAction::new("show-activity", string);
    let (shown, activity) = (window.downgrade(), Rc::downgrade(&ctx));
    show_activity.connect_activate(move |_, email| {
        if let (Some(window), Some(ctx)) = (shown.upgrade(), activity.upgrade()) {
            window.present();
            ctx.show_activity(email.and_then(|e| e.str()).unwrap_or_default());
        }
    });
    app.add_action(&show_activity);

    let host = host.map(Arc::new);
    if let Ok(host) = &host {
        // However the app ends, streamed folders are unmounted first; a
        // process that exits without that leaves them dead ("not connected").
        let stopping = host.clone();
        app.connect_shutdown(move |_| ctx::runtime().block_on(stopping.shutdown()));
        // Ending the session sends a signal: quit the normal way.
        let (terminated, mut on_terminate) = tokio::sync::mpsc::unbounded_channel::<()>();
        ctx::runtime().spawn(async move {
            astradrive_composition::asked_to_end().await;
            let _ = terminated.send(());
        });
        let quitting = app.downgrade();
        glib::spawn_future_local(async move {
            if on_terminate.recv().await.is_some()
                && let Some(app) = quitting.upgrade()
            {
                app.quit();
            }
        });
    }
    let hosting = host.is_ok();
    let tray = match host {
        Ok(host) => tray::start(i18n, host),
        Err(StartError::AlreadyRunning) => {
            ctx.toast(&ctx.i18n.tr("gui-host-elsewhere"));
            None
        }
        Err(StartError::Bus(details)) => {
            ctx.toast(
                &ctx.i18n
                    .tr_args("error-dbus", [("details", details.into())]),
            );
            None
        }
    };
    if !hosting {
        window.present();
        return;
    }
    // This process runs background sync, so closing the window leaves it
    // running, tray icon or not. Without one, launching the app again shows
    // the window, and Quit in its menu stops syncing.
    std::mem::forget(app.hold());
    window.set_hide_on_close(true);
    let shown = tray.as_ref().map(|tray| tray.shown.clone());
    let (told, app_ref, i18n) = (Cell::new(false), app.downgrade(), ctx.i18n.clone());
    window.connect_close_request(move |_| {
        if !shown.as_ref().is_some_and(tray::Shown::get)
            && !told.replace(true)
            && let Some(app) = app_ref.upgrade()
        {
            notifications::send_still_running(&app, &i18n);
        }
        glib::Propagation::Proceed
    });
    if let Some(mut tray) = tray {
        let (app, window_ref) = (app.clone(), window.downgrade());
        glib::spawn_future_local(async move {
            while let Some(action) = tray.actions.recv().await {
                match action {
                    tray::TrayAction::Open => {
                        if let Some(window) = window_ref.upgrade() {
                            window.present();
                        }
                    }
                    tray::TrayAction::Quit => app.quit(),
                }
            }
        });
    }
    if !hidden {
        window.present();
    }
}

/// The status of the other process that runs background sync, asked for
/// every so often.
fn status_elsewhere() -> watch::Receiver<HostStatus> {
    let (sender, receiver) = watch::channel(HostStatus::default());
    ctx::runtime().spawn(async move {
        while !sender.is_closed() {
            if let Some(client) = Client::connect().await
                && let Ok(status) = client.status().await
            {
                sender.send_replace(status);
            }
            tokio::time::sleep(STATUS_INTERVAL).await;
        }
    });
    receiver
}

fn show_error(window: &adw::ApplicationWindow, message: &str) {
    let toolbar = adw::ToolbarView::new();
    toolbar.add_top_bar(&adw::HeaderBar::new());
    toolbar.set_content(Some(
        &adw::StatusPage::builder()
            .icon_name("dialog-error-symbolic")
            .description(gtk::glib::markup_escape_text(message))
            .build(),
    ));
    window.set_content(Some(&toolbar));
    window.present();
}

#[cfg(test)]
mod tests {
    use gtk::gio;

    /// GtkApplication adds `<base path>/icons` to the icon theme, which looks
    /// for `<size>/apps/<name>` there: no theme folder in between.
    #[test]
    fn the_app_icon_is_where_the_icon_theme_looks() {
        gio::resources_register_include!("astradrive.gresource").unwrap();
        let icons = "/io/github/antimatter543/AstraDrive/icons";
        let path = format!("{icons}/scalable/apps/{}.svg", super::APP_ID);
        assert!(gio::resources_lookup_data(&path, gio::ResourceLookupFlags::NONE).is_ok());
        // The real lookup needs a display (not in CI).
        if gtk::init().is_ok() {
            let theme = gtk::IconTheme::new();
            theme.set_search_path(&[] as &[&std::path::Path]);
            theme.add_resource_path(icons);
            assert!(theme.has_icon(super::APP_ID));
        }
    }
}
