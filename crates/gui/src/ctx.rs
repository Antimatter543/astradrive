//! What every page needs, and helpers to run work off the GTK main thread.
//!
//! Ownership rule for pages: a page's state lives in an `Rc` kept alive by
//! its root widget ([`keep_alive`]). The state may hold the root's children
//! but never the root itself, and closures stored in widgets the state owns
//! must only hold a `Weak` to it; otherwise the page would never be freed.

use std::future::Future;
use std::rc::Rc;
use std::sync::{Arc, OnceLock};

use adw::prelude::*;
use astradrive_adapter_cache::DiskBlockCache;
use astradrive_adapter_dbus::HostStatus;
use astradrive_composition::Services;
use astradrive_i18n::Localizer;
use gtk::glib;
use tokio::sync::watch;

pub struct Ctx {
    pub i18n: Localizer,
    pub services: Arc<Services>,
    /// What the process running background sync (maybe another one) is doing.
    pub status: watch::Receiver<HostStatus>,
    /// Weak: the window owns these widgets, and they own the pages holding `Ctx`.
    nav: glib::WeakRef<adw::NavigationView>,
    toasts: glib::WeakRef<adw::ToastOverlay>,
}

impl Ctx {
    pub fn new(
        i18n: Localizer,
        services: Arc<Services>,
        status: watch::Receiver<HostStatus>,
        nav: &adw::NavigationView,
        toasts: &adw::ToastOverlay,
    ) -> Rc<Self> {
        Rc::new(Self {
            i18n,
            services,
            status,
            nav: nav.downgrade(),
            toasts: toasts.downgrade(),
        })
    }

    pub fn push(&self, page: &adw::NavigationPage) {
        if let Some(nav) = self.nav.upgrade() {
            nav.push(page);
        }
    }

    pub fn toast(&self, message: &str) {
        if let Some(toasts) = self.toasts.upgrade() {
            toasts.add_toast(adw::Toast::new(message));
        }
    }

    pub fn window(&self) -> Option<gtk::Window> {
        self.nav.upgrade()?.root().and_downcast()
    }
}

/// Runtime for network and keyring work, kept off the GTK main thread.
pub fn runtime() -> &'static tokio::runtime::Runtime {
    static RUNTIME: OnceLock<tokio::runtime::Runtime> = OnceLock::new();
    RUNTIME.get_or_init(|| {
        tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .expect("failed to start the async runtime")
    })
}

/// Runs `task` on the background runtime, then `then` with its output on the
/// GTK main thread.
pub fn spawn<T: Send + 'static>(
    task: impl Future<Output = T> + Send + 'static,
    then: impl FnOnce(T) + 'static,
) -> tokio::task::AbortHandle {
    let handle = runtime().spawn(task);
    let abort = handle.abort_handle();
    glib::spawn_future_local(async move {
        if let Ok(output) = handle.await {
            then(output);
        }
    });
    abort
}

/// The cache of downloaded content. The error is already translated.
pub fn open_cache(services: &Services, i18n: &Localizer) -> Result<Arc<DiskBlockCache>, String> {
    let settings = services.local.get_settings().execute();
    let limit = settings.map_err(|e| i18n.app_error(&e))?.cache_limit;
    astradrive_composition::stream::open_cache(i18n, limit)
}

/// Makes the background process start a round now, to pick up a change in
/// the settings (offline items, cache limit).
pub async fn wake_host() {
    if let Some(client) = astradrive_adapter_dbus::Client::connect().await {
        let _ = client.sync_now().await;
    }
}

/// Keeps `value` alive as long as `widget` exists.
pub fn keep_alive<T: 'static>(widget: &impl IsA<gtk::Widget>, value: Rc<T>) {
    widget.connect_destroy(move |_| {
        let _ = &value;
    });
}

/// A page with its own header bar, as libadwaita navigation expects.
pub fn navigation_page(
    title: &str,
    header: &adw::HeaderBar,
    content: &impl IsA<gtk::Widget>,
) -> adw::NavigationPage {
    let toolbar = adw::ToolbarView::new();
    toolbar.add_top_bar(header);
    toolbar.set_content(Some(content));
    adw::NavigationPage::builder()
        .title(title)
        .child(&toolbar)
        .build()
}
