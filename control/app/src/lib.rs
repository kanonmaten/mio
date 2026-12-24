//! Mio Kontroll: lives in the tray and opens one window on request.

pub mod ai;
pub mod computer;
pub mod desktop;
mod log;
pub mod logs;
pub mod model;
pub mod network;
pub mod operation;
pub mod overview;
pub mod parts;
pub mod setup;
pub mod shell;
pub mod theme;
pub mod transcription;
pub mod tray;
pub mod updates;
pub mod verify;
pub mod window;
pub mod words;

use gpui_kit::QuitMode;

/// Starts the app. `show_window` opens the window at once; the login entry starts without it.
///
/// Only one panel runs per login: a later start shows the first one's window and ends.
pub fn run(show_window: bool) {
    let (ask, asked) = async_channel::unbounded();
    let show = move || {
        // A closed channel means the app is quitting.
        let _ = ask.send_blocking(());
    };
    if !mio_control_core::single::claim(show) {
        return;
    }
    let preferences = mio_control_core::computer::preferences_path()
        .map(|path| mio_control_core::computer::Preferences::load(&path))
        .unwrap_or_default();
    // The tray keeps the app alive; closing the window must never quit it (user's choice 2026-11-17).
    // Without the tray icon (Datorn) the window is the app, so closing it quits.
    let quit_mode = if preferences.tray { QuitMode::Explicit } else { QuitMode::LastWindowClosed };
    gpui_kit::application()
        .with_assets(gpui_kit::assets::Assets)
        .with_quit_mode(quit_mode)
        .run(move |cx| {
            gpui_kit::init(cx);
            theme::init(cx);
            window::init(cx);
            model::init(cx);
            if preferences.keep_awake
                && let Err(message) = computer::set_awake(true, cx)
            {
                log::error(&message);
            }
            cx.spawn(async move |cx| {
                while asked.recv().await.is_ok() {
                    cx.update(window::show);
                }
            })
            .detach();
            let mut window_shown = false;
            if preferences.tray {
                match tray::spawn(cx) {
                    Ok(commands) => tray::listen(commands, cx),
                    Err(error) => {
                        // Without the icon and without a window the panel would be invisible, now
                        // and when this window is closed.
                        log::error(&format!("systemfältet gick inte att starta: {error}"));
                        cx.set_quit_mode(QuitMode::LastWindowClosed);
                        window::show(cx);
                        window_shown = true;
                    }
                }
            }
            // Desktop notifications come with or without the icon.
            tray::follow_status(cx);
            if !window_shown && (show_window || !preferences.tray) {
                window::show(cx);
            }
        });
}
