//! The tray through `Shell_NotifyIcon`, which is what the Windows notification area shows.
//!
//! `tray-icon`'s icon and its `muda` menu only work on a thread that pumps Win32 messages, so the
//! tray lives on its own thread with its own loop. Clicks and updates cross to and from GPUI over
//! channels: nothing Win32 is touched from the window's thread.

use std::sync::Arc;
use std::time::Duration;

use async_channel::{Sender, TryRecvError};
use muda::{Menu, MenuEvent, MenuItem, PredefinedMenuItem};
use mio_control_core::tray_icon::{TrayStatus, render_argb};
use tray_icon::{Icon, MouseButton, MouseButtonState, TrayIcon, TrayIconBuilder, TrayIconEvent};
use windows_sys::Win32::UI::WindowsAndMessaging::{DispatchMessageW, MSG, PM_REMOVE, PeekMessageW, TranslateMessage};

use super::{MenuEntry, TrayCommand, TrayHost, TrayState};

/// Windows' notification area keeps about this much of a tooltip before it stops drawing.
const TOOLTIP_BYTES: usize = 120;
/// The icon side the notification area scales from.
const ICON_SIZE: u32 = 32;
/// How long one turn of the tray loop sleeps when nothing happened.
const IDLE: Duration = Duration::from_millis(30);

/// The menu item ids, which are what a click comes back as.
const OPEN: &str = "open";
const RESTART_GATEWAY: &str = "restart-gateway";
const RESTART_PIANISSIMO: &str = "restart-pianissimo";
const PAUSE: &str = "pause";
const RESUME: &str = "resume";
const PAIRING: &str = "pairing";
const QUIT: &str = "quit";

/// The tray on the window's side of the channel.
struct NotificationArea {
    updates: Sender<TrayState>,
}

impl TrayHost for NotificationArea {
    fn update(&self, state: &TrayState) {
        // A closed channel means the tray thread ended; there is then nothing to tell.
        let _ = self.updates.send_blocking(state.clone());
    }
}

/// Starts the tray thread and waits until it has created its icon, so a failure is reported to the
/// app instead of being swallowed on another thread.
pub fn spawn(commands: Sender<TrayCommand>) -> Result<Arc<dyn TrayHost>, String> {
    let (updates, receiver) = async_channel::unbounded();
    let (ready, started) = std::sync::mpsc::channel();
    std::thread::Builder::new()
        .name("mio-tray".into())
        .spawn(move || run(commands, receiver, ready))
        .map_err(|error| error.to_string())?;
    started.recv().map_err(|_| "systemfältet startade inte.".to_owned())??;
    Ok(Arc::new(NotificationArea { updates }))
}

/// The tray icon and the two channels: state in, clicks out.
fn run(commands: Sender<TrayCommand>, updates: async_channel::Receiver<TrayState>, ready: std::sync::mpsc::Sender<Result<(), String>>) {
    let mut state = TrayState::default();
    let built = draw(state.status).and_then(|icon| {
        TrayIconBuilder::new()
            .with_tooltip(tooltip(&state))
            .with_menu(Box::new(menu(&state)))
            // The left click opens the window; the menu belongs to the right one.
            .with_menu_on_left_click(false)
            .with_icon(icon)
            .build()
            .map_err(|error| error.to_string())
    });
    let icon = match built {
        Ok(icon) => icon,
        Err(error) => {
            let _ = ready.send(Err(error));
            return;
        }
    };
    let _ = ready.send(Ok(()));
    loop {
        match updates.try_recv() {
            Ok(next) => {
                state = next;
                apply(&icon, &state);
            }
            Err(TryRecvError::Closed) => return,
            Err(TryRecvError::Empty) => {}
        }
        // A left click on the icon itself opens the window, as it does on Linux.
        while let Ok(event) = TrayIconEvent::receiver().try_recv() {
            if let TrayIconEvent::Click { button: MouseButton::Left, button_state: MouseButtonState::Up, .. } = event
                && commands.send_blocking(TrayCommand::Show).is_err()
            {
                return;
            }
        }
        while let Ok(event) = MenuEvent::receiver().try_recv() {
            if let Some(command) = command_for(event.id.0.as_str())
                && commands.send_blocking(command).is_err()
            {
                return;
            }
        }
        pump_messages();
        std::thread::sleep(IDLE);
    }
}

/// Turns a clicked item into the app's own command.
fn command_for(id: &str) -> Option<TrayCommand> {
    use mio_control_core::command::Unit;
    Some(match id {
        OPEN => TrayCommand::Show,
        RESTART_GATEWAY => TrayCommand::Restart(Unit::Gateway),
        RESTART_PIANISSIMO => TrayCommand::Restart(Unit::Transcription),
        PAUSE => TrayCommand::PauseAi,
        RESUME => TrayCommand::ResumeAi,
        PAIRING => TrayCommand::ShowPairing,
        QUIT => TrayCommand::Quit,
        _ => return None,
    })
}

fn apply(icon: &TrayIcon, state: &TrayState) {
    // Each setter can fail if the icon was removed from the notification area behind our back;
    // there is then nothing useful to do but keep the app running with the icon it had.
    match draw(state.status) {
        Ok(drawn) => {
            let _ = icon.set_icon(Some(drawn));
        }
        Err(error) => crate::log::error(&format!("systemfältets ikon gick inte att rita: {error}")),
    }
    let _ = icon.set_tooltip(Some(tooltip(state)));
    icon.set_menu(Some(Box::new(menu(state))));
}

fn tooltip(state: &TrayState) -> String {
    let text = format!("Mio Kontroll — {}", state.summary);
    match text.char_indices().nth(TOOLTIP_BYTES) {
        Some((end, _)) => text[..end].to_owned(),
        None => text,
    }
}

fn menu(state: &TrayState) -> Menu {
    let menu = Menu::new();
    for entry in state.menu() {
        match entry {
            MenuEntry::Item { label, command, enabled } => {
                let _ = menu.append(&MenuItem::with_id(id_for(command), label, enabled, None));
            }
            MenuEntry::Separator => {
                let _ = menu.append(&PredefinedMenuItem::separator());
            }
        }
    }
    menu
}

fn id_for(command: TrayCommand) -> &'static str {
    use mio_control_core::command::Unit;
    match command {
        TrayCommand::Show => OPEN,
        TrayCommand::Restart(Unit::Gateway) => RESTART_GATEWAY,
        TrayCommand::Restart(Unit::Transcription) => RESTART_PIANISSIMO,
        TrayCommand::PauseAi => PAUSE,
        TrayCommand::ResumeAi => RESUME,
        TrayCommand::ShowPairing => PAIRING,
        TrayCommand::Quit => QUIT,
    }
}

/// The icon in the state's colour, from the same raster the Linux tray uses (ARGB, as
/// StatusNotifierItem wants it), turned into the RGBA `tray-icon` wants.
///
/// `Icon::from_rgba` fails when Windows cannot make the native handle, and a menu with no icon is
/// worse than saying so: the caller reports it rather than showing an invisible tray.
fn draw(status: Option<TrayStatus>) -> Result<Icon, String> {
    let argb = render_argb(ICON_SIZE, status);
    let mut rgba = Vec::with_capacity(argb.len());
    for pixel in argb.as_chunks::<4>().0 {
        rgba.extend_from_slice(&[pixel[1], pixel[2], pixel[3], pixel[0]]);
    }
    Icon::from_rgba(rgba, ICON_SIZE, ICON_SIZE).map_err(|error| error.to_string())
}

/// One turn of this thread's Win32 message queue: the icon's clicks arrive as messages to the
/// window `tray-icon` created here, so they must be dispatched on this thread.
fn pump_messages() {
    // SAFETY: `message` is owned here and only read by the calls below, which take a pointer to it.
    unsafe {
        let mut message = MSG::default();
        while PeekMessageW(&mut message, std::ptr::null_mut(), 0, 0, PM_REMOVE) != 0 {
            TranslateMessage(&message);
            DispatchMessageW(&message);
        }
    }
}
