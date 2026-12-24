//! The tray icon: the status dot, the tooltip and the menu. What draws it differs — KDE's
//! StatusNotifierItem through `ksni` on Linux, `Shell_NotifyIcon` through `tray-icon` on Windows —
//! so [`TrayHost`] is the only thing the pages and the model know about.

use std::sync::Arc;

use async_channel::{Receiver, Sender};
use gpui_kit::{App, Global};
use mio_control_core::command::{Command, Unit, UnitAction};
use mio_control_core::status::{Alert, UnitState};
use mio_control_core::tray_icon::TrayStatus;

use crate::{desktop, model, operation, window};

#[cfg(unix)]
mod linux;
#[cfg(windows)]
mod windows;

/// What the tray asks the app to do; sent from the tray's own thread to GPUI's foreground.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrayCommand {
    Show,
    Restart(Unit),
    /// Stops the gateway: the phone gets no AI until it is started again.
    PauseAi,
    ResumeAi,
    /// Opens the window on Tailscale och parning and asks for the code.
    ShowPairing,
    Quit,
}

/// What the dot, the tooltip and the menu show; one value per reading of the status.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TrayState {
    pub status: Option<TrayStatus>,
    pub summary: String,
    pub gateway: UnitState,
}

impl Default for TrayState {
    fn default() -> Self {
        Self { status: None, summary: "Läser status …".into(), gateway: UnitState::Unknown }
    }
}

/// One row of the tray menu: a command, or the line between two groups of them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MenuEntry {
    Item { label: &'static str, command: TrayCommand, enabled: bool },
    Separator,
}

impl TrayState {
    /// The menu this state asks for, which both platforms turn into their own rows.
    fn menu(&self) -> [MenuEntry; 8] {
        let gateway_runs = self.gateway == UnitState::Running;
        let gateway_stopped = matches!(self.gateway, UnitState::Stopped | UnitState::Failed);
        let item = |label: &'static str, command: TrayCommand, enabled: bool| MenuEntry::Item { label, command, enabled };
        [
            item("Öppna Mio Kontroll", TrayCommand::Show, true),
            MenuEntry::Separator,
            item("Starta om gatewayen", TrayCommand::Restart(Unit::Gateway), gateway_runs),
            item("Starta om Pianissimo", TrayCommand::Restart(Unit::Transcription), true),
            if gateway_stopped {
                item("Starta AI på datorn", TrayCommand::ResumeAi, true)
            } else {
                item("Pausa AI på datorn", TrayCommand::PauseAi, gateway_runs)
            },
            item("Visa parningskod …", TrayCommand::ShowPairing, true),
            MenuEntry::Separator,
            item("Avsluta", TrayCommand::Quit, true),
        ]
    }
}

/// The tray icon on this platform. `update` may be called from any thread.
pub trait TrayHost: Send + Sync {
    /// Keeps the dot, the tooltip and the menu in step with the status.
    fn update(&self, state: &TrayState);
}

struct TrayHandle(Arc<dyn TrayHost>);

impl Global for TrayHandle {}

/// Starts the tray on its own thread. Without a tray host the app still runs and the window can be
/// opened with `mio-control --visa`; the caller shows the window when this fails, so a panel
/// without an icon is never invisible.
pub fn spawn(cx: &mut App) -> Result<Receiver<TrayCommand>, String> {
    let (sender, receiver) = async_channel::unbounded();
    host(cx, sender).map(|()| receiver)
}

#[cfg(unix)]
fn host(cx: &mut App, commands: Sender<TrayCommand>) -> Result<(), String> {
    let host = linux::spawn(commands)?;
    cx.set_global(TrayHandle(host));
    Ok(())
}

#[cfg(windows)]
fn host(cx: &mut App, commands: Sender<TrayCommand>) -> Result<(), String> {
    let host = windows::spawn(commands)?;
    cx.set_global(TrayHandle(host));
    Ok(())
}

/// Keeps the dot, tooltip and menu in step with the status, and turns alerts into notifications.
pub fn follow_status(cx: &mut App) {
    let status = model::status(cx);
    cx.observe(&status, |status, cx| {
        let overview = status.read(cx).overview().clone();
        if let Some(handle) = cx.try_global::<TrayHandle>() {
            handle.0.update(&TrayState { status: overview.tray_status(), summary: overview.summary(), gateway: overview.gateway_unit.clone() });
        }
    })
    .detach();
    cx.subscribe(&status, |_, alerts: &model::StatusAlerts, _| alerts.0.iter().for_each(desktop::notify)).detach();
}

/// Carries out tray commands on GPUI's foreground executor.
pub fn listen(commands: Receiver<TrayCommand>, cx: &mut App) {
    // Starting or stopping a service can take a minute. Those commands wait for each other in a
    // queue of their own, so the window still opens and Mio Kontroll still quits meanwhile.
    let (services, queued) = async_channel::unbounded::<TrayCommand>();
    cx.spawn(async move |cx| {
        while let Ok(command) = commands.recv().await {
            match command {
                TrayCommand::Show => cx.update(window::show),
                TrayCommand::ShowPairing => cx.update(|cx| {
                    window::show(cx);
                    crate::shell::show_pairing(cx);
                }),
                TrayCommand::Quit => cx.update(|cx| cx.quit()),
                TrayCommand::Restart(_) | TrayCommand::PauseAi | TrayCommand::ResumeAi => {
                    let _ = services.send(command).await;
                }
            }
        }
    })
    .detach();
    run_services(queued, cx);
}

/// Runs the menu's service commands one at a time and says how each went.
fn run_services(commands: Receiver<TrayCommand>, cx: &mut App) {
    cx.spawn(async move |cx| {
        while let Ok(command) = commands.recv().await {
            let helper = match command {
                TrayCommand::Show | TrayCommand::ShowPairing | TrayCommand::Quit => continue,
                TrayCommand::Restart(unit) => (Command::Unit(UnitAction::Restart, unit), "startades om"),
                TrayCommand::PauseAi => (Command::Unit(UnitAction::Stop, Unit::Gateway), "pausades"),
                TrayCommand::ResumeAi => (Command::Unit(UnitAction::Start, Unit::Gateway), "startades"),
            };
            let (command, done) = helper;
            let task = cx.update(|cx| operation::run(command.clone(), None, cx));
            let result = task.await;
            let name = match command {
                Command::Unit(_, Unit::Transcription) => "Pianissimo",
                Command::Unit(UnitAction::Restart, _) => "AI-gatewayen",
                _ => "AI på datorn",
            };
            if result.is_ok() && matches!(command, Command::Unit(UnitAction::Start | UnitAction::Restart, Unit::Gateway)) {
                cx.update(|cx| model::status(cx).update(cx, |status, cx| status.set_gateway_outdated(false, cx)));
            }
            match result {
                Ok(_) => desktop::notify(&Alert { title: format!("{name} {done}"), body: String::new() }),
                Err(error) => desktop::notify(&Alert { title: format!("{name} gick inte att ändra"), body: error.to_string() }),
            }
            cx.update(|cx| model::status(cx).update(cx, |status, cx| status.request_refresh(cx)));
        }
    })
    .detach();
}
