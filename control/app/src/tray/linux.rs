//! The tray through StatusNotifierItem, which KDE Plasma shows.

use std::sync::Arc;

use async_channel::Sender;
use ksni::blocking::{Handle, TrayMethods as _};
use mio_control_core::status::UnitState;
use mio_control_core::tray_icon::{TrayStatus, render_argb};

use super::{TrayCommand, TrayHost, TrayState};

struct MioTray {
    state: TrayState,
    commands: Sender<TrayCommand>,
}

impl MioTray {
    fn send(&self, command: TrayCommand) {
        // The receiver lives as long as the app; a closed channel means the app is quitting.
        let _ = self.commands.send_blocking(command);
    }
}

impl ksni::Tray for MioTray {
    fn id(&self) -> String {
        "app.mio.control".into()
    }

    fn title(&self) -> String {
        "Mio Kontroll".into()
    }

    fn activate(&mut self, _x: i32, _y: i32) {
        self.send(TrayCommand::Show);
    }

    fn icon_pixmap(&self) -> Vec<ksni::Icon> {
        [22, 32, 48, 64]
            .into_iter()
            .map(|size| ksni::Icon { width: size, height: size, data: render_argb(size as u32, self.state.status) })
            .collect()
    }

    fn tool_tip(&self) -> ksni::ToolTip {
        ksni::ToolTip { title: "Mio Kontroll".into(), description: self.state.summary.clone(), ..Default::default() }
    }

    fn menu(&self) -> Vec<ksni::MenuItem<Self>> {
        use ksni::menu::StandardItem;
        let item = |label: &str, command: TrayCommand, enabled: bool| -> ksni::MenuItem<Self> {
            StandardItem {
                label: label.into(),
                enabled,
                activate: Box::new(move |tray: &mut Self| tray.send(command)),
                ..Default::default()
            }
            .into()
        };
        // An empty label is a separator here, which is what this menu showed before.
        let mut items = Vec::new();
        for (label, command, enabled) in self.state.menu() {
            if label.is_empty() {
                items.push(ksni::MenuItem::Separator);
            } else {
                items.push(item(label, command, enabled));
            }
        }
        items
    }
}

struct SniHandle(Handle<MioTray>);

impl TrayHost for SniHandle {
    fn update(&self, state: &TrayState) {
        let state = state.clone();
        self.0.update(move |tray| tray.state = state);
    }
}

/// Starts the SNI service on its own thread, as Plasma's tray may start after the app at login.
pub fn spawn(commands: Sender<TrayCommand>) -> Result<Arc<dyn TrayHost>, String> {
    let tray = MioTray { state: TrayState { status: None, summary: "Läser status …".into(), gateway: UnitState::Unknown }, commands };
    tray.assume_sni_available(true).spawn().map(|handle| Arc::new(SniHandle(handle)) as Arc<dyn TrayHost>).map_err(|error| error.to_string())
}
