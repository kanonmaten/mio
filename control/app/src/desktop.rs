//! Desktop notifications for alerts while the window is closed.

use std::sync::Arc;

use gpui_kit::{App, Global};
use mio_control_core::status::Alert;

type Notifier = Arc<dyn Fn(&Alert) + Send + Sync>;

/// Where notifications go instead of the desktop; tests set it.
pub struct Desktop(pub Notifier);

impl Global for Desktop {}

/// The notifier to call from a task whose window may have closed by the time it is done.
pub fn notifier(cx: &App) -> Notifier {
    cx.try_global::<Desktop>().map_or_else(|| Arc::new(notify) as Notifier, |desktop| desktop.0.clone())
}

pub fn notify(alert: &Alert) {
    // A missing notification service is not worth interrupting anything for.
    let _ = notify_rust::Notification::new()
        .appname("Mio Kontroll")
        .icon("app.mio.control")
        .summary(&alert.title)
        .body(&alert.body)
        .show();
}
