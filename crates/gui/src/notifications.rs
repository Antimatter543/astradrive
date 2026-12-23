//! Desktop notifications (freedesktop.org, through GNotification).

use adw::prelude::*;
use astradrive_composition::host::{Notice, NoticeKind};
use astradrive_i18n::Localizer;
use gtk::gio;

pub fn send(app: &adw::Application, notice: &Notice) {
    let notification = gio::Notification::new(&notice.title);
    notification.set_body(Some(&notice.body));
    notification.set_icon(&gio::ThemedIcon::new(match notice.kind {
        NoticeKind::ConflictCopies => "edit-copy-symbolic",
        NoticeKind::Problem => "dialog-error-symbolic",
    }));
    match notice.kind {
        NoticeKind::ConflictCopies => notification.set_default_action_and_target_value(
            "app.show-activity",
            Some(&notice.account.to_variant()),
        ),
        NoticeKind::Problem => notification.set_default_action("app.show-window"),
    }
    // One notification per kind and account: a newer one replaces it.
    let id = format!("{:?}-{}", notice.kind, notice.account);
    app.send_notification(Some(&id), &notification);
}

/// Closing the window without a tray icon to bring it back: says that sync
/// goes on, and how to get back or stop it.
pub fn send_still_running(app: &adw::Application, i18n: &Localizer) {
    let notification = gio::Notification::new(&i18n.tr("notify-background-title"));
    notification.set_body(Some(&i18n.tr("notify-background-body")));
    notification.set_default_action("app.show-window");
    app.send_notification(Some("background"), &notification);
}
