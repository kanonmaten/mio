//! What Mio Kontroll asks of the computer itself, and how Linux and Windows answer it differently.
//!
//! One small trait per capability, with one implementation per platform in [`unix`] and
//! [`windows`]: a systemd unit is a Windows service, the journal is the service's own log file, a
//! `.desktop` file in `~/.config/autostart` is a value under `HKCU\…\Run`, `checkupdates` and
//! `pacman` are `winget`, PowerDevil is `SetThreadExecutionState`. The pages, the model and the
//! tests only ever see these traits, so no `cfg` reaches them.
//!
//! The Linux side is the behaviour Mio Kontroll had before Windows was added; the Windows side
//! implements what that platform can do, and where it cannot do something the same thing the
//! Linux side does, it says so instead of guessing (see [`Elevation`]).

use std::any::Any;
use std::path::{Path, PathBuf};

use crate::command::Command;
use crate::helper_client::HelperError;
use crate::journal::{LogUnit, Read};
use crate::status::{TimerStatus, UnitState};
use crate::updates::Part;

#[cfg(unix)]
pub mod unix;
#[cfg(windows)]
pub mod windows;

#[cfg(not(any(unix, windows)))]
compile_error!("Mio Kontroll's platform boundary has an implementation for Linux and Windows only.");

// `cfg(unix)` also matches macOS and the BSDs, whose systemd, journal and polkit calls would be
// wrong in a way that compiles. Say so instead of letting them pick the Linux backend.
#[cfg(all(unix, not(target_os = "linux")))]
compile_error!("Mio Kontroll has a Linux implementation, not a general unix one: macOS and the BSDs are not supported.");

/// The state of every unit the overview shows, read in one go.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Services {
    pub gateway: UnitState,
    pub transcription: UnitState,
    /// The nightly model update, when the computer has one.
    pub update_timer: Option<TimerStatus>,
}

/// The two services Mio runs on the computer: systemd units on Linux, Windows services on Windows.
pub trait ServiceControl: Sync {
    /// Reads both units and the nightly timer. Nothing here needs a password.
    fn read(&self) -> Services;
}

/// The services' log, as the user, without a password.
pub trait Logs: Sync {
    /// The last entries of `unit`, or what came after `after` in follow mode.
    fn read(&self, unit: LogUnit, after: Option<&str>) -> Result<Read, String>;
    /// When `unit` was started since `since`; `None` when that cannot be known, because an empty
    /// list would otherwise read as "it never restarted".
    fn recent_starts(&self, unit: LogUnit, since: u64) -> Option<Vec<u64>>;
}

/// Keeping the computer awake while the panel runs.
pub trait Power: Sync {
    /// Holds sleep off until the returned value is dropped, which is also what a crashed panel
    /// does when the system ends what it held.
    fn inhibit(&self) -> Result<Box<dyn Any + Send + Sync>, String>;
}

/// The entry that starts Mio Kontroll at login.
pub trait LoginEntry: Sync {
    /// Whether the entry is there now.
    fn is_enabled(&self) -> bool;
    /// Writes or removes it.
    fn set(&self, on: bool) -> Result<(), String>;
}

/// Where this computer's software updates come from, and how they are run.
pub trait Updates: Sync {
    /// Packages waiting to be installed.
    fn pending(&self) -> Result<u32, String>;
    /// What the package step does, in one sentence, for the row that shows it.
    fn package_note(&self) -> &'static str;
    /// How the update steps run, in one sentence, for the page's own description.
    fn terminal_note(&self) -> &'static str;
    /// The parts this computer's installers can update at all.
    fn parts(&self) -> &'static [Part];
    /// The script the user's terminal runs for `steps`. It stops at the first error and waits for
    /// Enter, so the output stays visible.
    fn script(&self, repo: &Path, steps: &[Part], keep_autostart: bool) -> String;
    /// Opens `script` in the terminal the user picked as their default.
    fn launch(&self, script: &str) -> Result<(), String>;
}

/// Running the root helper's fixed commands.
pub trait Elevation: Sync {
    /// Runs one command through the platform's way of asking for administrator rights, with the
    /// payload on stdin and never in argv.
    fn run(&self, command: &Command, stdin: Option<&[u8]>) -> Result<Vec<u8>, HelperError>;
}

/// Who listens on a loopback port, for the guard that stops a squatter from catching a token.
pub trait PortOwner: Sync {
    /// Whether `port` is listened on, and only by `account`, on this computer.
    ///
    /// A guard that cannot tell must answer `false`: passing a port it cannot verify would hand
    /// the service's token to whatever is listening.
    fn port_owned_by(&self, port: u16, account: &str) -> bool;
}

/// The services' state and the nightly timer on this computer.
pub fn service_control() -> &'static dyn ServiceControl {
    #[cfg(unix)]
    {
        &unix::SERVICE_CONTROL
    }
    #[cfg(windows)]
    {
        &windows::SERVICE_CONTROL
    }
}

/// The services' log on this computer.
pub fn logs() -> &'static dyn Logs {
    #[cfg(unix)]
    {
        &unix::LOGS
    }
    #[cfg(windows)]
    {
        &windows::LOGS
    }
}

/// Keeping this computer awake.
pub fn power() -> &'static dyn Power {
    #[cfg(unix)]
    {
        &unix::POWER
    }
    #[cfg(windows)]
    {
        &windows::POWER
    }
}

/// This computer's login entry.
pub fn login_entry() -> &'static dyn LoginEntry {
    #[cfg(unix)]
    {
        &unix::LOGIN_ENTRY
    }
    #[cfg(windows)]
    {
        &windows::LOGIN_ENTRY
    }
}

/// This computer's updates.
pub fn updates() -> &'static dyn Updates {
    #[cfg(unix)]
    {
        &unix::UPDATES
    }
    #[cfg(windows)]
    {
        &windows::UPDATES
    }
}

/// This computer's way of asking for administrator rights.
pub fn elevation() -> &'static dyn Elevation {
    #[cfg(unix)]
    {
        &unix::ELEVATION
    }
    #[cfg(windows)]
    {
        &windows::ELEVATION
    }
}

/// This computer's socket table.
pub fn port_owner() -> &'static dyn PortOwner {
    #[cfg(unix)]
    {
        &unix::PORT_OWNER
    }
    #[cfg(windows)]
    {
        &windows::PORT_OWNER
    }
}

/// Where the panel keeps its preferences: `$XDG_CONFIG_HOME/mio-control/installningar`, or
/// `%APPDATA%\mio-control\installningar`.
pub fn preferences_path() -> Option<PathBuf> {
    #[cfg(unix)]
    {
        unix::config_home().map(|config| config.join("mio-control/installningar"))
    }
    #[cfg(windows)]
    {
        windows::config_home().map(|config| config.join("mio-control/installningar"))
    }
}

/// Where the gateway's program is installed, when this computer has one.
pub fn gateway_program() -> Option<&'static str> {
    #[cfg(unix)]
    {
        Some(unix::GATEWAY)
    }
    #[cfg(windows)]
    {
        None
    }
}

/// What to tell the user when the gateway's program is not on this computer.
pub fn gateway_missing_hint() -> &'static str {
    #[cfg(unix)]
    {
        "AI-gatewayen är inte installerad. Kör server/install.sh först."
    }
    #[cfg(windows)]
    {
        "AI-gatewayen har ingen Windows-version än, så panelen kan inte lista modellerna."
    }
}

/// Where the nightly backup the app sends to the gateway is kept, for the overview to show.
///
/// The copies live where the gateway runs, which is this computer on Linux. Windows has no gateway
/// of its own yet, so there is no folder to name and the overview leaves the row out rather than
/// pointing at a path nothing writes.
pub const BACKUP_DIRECTORY: Option<&str> = if cfg!(windows) { None } else { Some("/var/lib/mio-gateway/backups/") };
