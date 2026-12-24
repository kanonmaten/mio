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

use crate::command::{Command, Unit, UnitAction};
use crate::helper_client::HelperError;
use crate::journal::{LogUnit, Read};
use crate::settings::SettingsFile;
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

/// The two parts Mio runs on the computer: systemd units on Linux; on Windows the gateway is a
/// service and Pianissimo a scheduled task, since its runtime is Python and has no service handler.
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

/// The programs the privileged side runs, by absolute path, so `PATH` cannot choose them.
#[derive(Clone, Debug)]
pub struct Programs {
    /// The AI gateway's own binary, which checks its file before it is written.
    pub gateway: PathBuf,
    /// Tailscale, for `serve`, `status` and the pairing host name.
    pub tailscale: PathBuf,
    /// Pianissimo's model updater; `None` where this computer's installer has none.
    pub update_model: Option<PathBuf>,
}

/// One program the privileged side runs, with the fixed words it takes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProgramRun {
    pub program: PathBuf,
    pub arguments: Vec<&'static str>,
    /// What the run is for, when the program answers before it is done. `None` where the program
    /// waits by itself, as `systemctl` does.
    pub goal: Option<Goal>,
}

/// The state a run must reach before the next one may start.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Goal {
    Running(Unit),
    Stopped(Unit),
}

/// A command only Linux's installers provide, so the panel can say why instead of naming a program
/// that is not there.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Unavailable {
    /// Pianissimo's `update-model.sh`.
    UpdateModel,
    /// The systemd timer that runs it every night.
    UpdateTimer,
}

/// The installer the overview names in a card whose part is missing, in the form this computer runs
/// it: a shell script from the repository root on Linux, the PowerShell twin on Windows.
pub fn install_command(unit: Unit) -> &'static str {
    #[cfg(unix)]
    {
        unix::install_command(unit)
    }
    #[cfg(windows)]
    {
        windows::install_command(unit)
    }
}

/// Sentences in the pages that name a program or a command of this operating system.
pub struct Hints {
    /// `nvidia-smi` does not answer.
    pub gpu_driver: &'static str,
    /// Tailscale is installed, but not logged in.
    pub tailscale_login: &'static str,
    pub tailscale_missing: &'static str,
}

pub fn hints() -> &'static Hints {
    #[cfg(unix)]
    {
        &unix::HINTS
    }
    #[cfg(windows)]
    {
        &windows::HINTS
    }
}

/// What to run by hand to install a part, or `None` where the guide's own button runs it.
pub fn install_by_hand(unit: Unit) -> Option<&'static str> {
    #[cfg(unix)]
    {
        let _ = unit;
        None
    }
    #[cfg(windows)]
    {
        Some(windows::install_by_hand(unit))
    }
}

/// The programs this computer's privileged side runs.
pub fn programs() -> Programs {
    #[cfg(unix)]
    {
        unix::programs()
    }
    #[cfg(windows)]
    {
        windows::programs()
    }
}

/// The folder the settings files sit below: `/` on Linux, `%ProgramData%` on Windows, where the
/// installers put them. `None` when this computer cannot tell, which the privileged side treats as
/// "do not start" rather than guessing a folder.
pub fn system_root() -> Option<PathBuf> {
    #[cfg(unix)]
    {
        Some(PathBuf::from("/"))
    }
    #[cfg(windows)]
    {
        windows::program_data()
    }
}

/// On Windows a GUI-subsystem parent — the panel since MIO-107 — gives every console child its own
/// visible window unless CREATE_NO_WINDOW is set. Call this on commands whose output is captured
/// or discarded. The update script's terminal (windows.rs `launch`) intentionally stays visible.
pub fn hide_console_window(command: &mut std::process::Command) {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt as _;
        command.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    #[cfg(not(windows))]
    let _ = command;
}

/// What starts, stops or restarts `unit` on this computer, in the order it must run: one call on
/// Linux, and on Windows a stop before a start, because `sc.exe` has no restart of its own.
pub fn unit_runs(action: UnitAction, unit: Unit) -> Vec<ProgramRun> {
    #[cfg(unix)]
    {
        unix::unit_runs(action, unit)
    }
    #[cfg(windows)]
    {
        windows::unit_runs(action, unit)
    }
}

/// How far a stop or a start of `unit` has come, asked for the runs that have a [`Goal`].
pub fn settled_state(unit: Unit) -> UnitState {
    #[cfg(unix)]
    {
        // `systemctl` waits by itself, so no run here has a goal.
        let _ = unit;
        UnitState::Unknown
    }
    #[cfg(windows)]
    {
        windows::settled_state(unit)
    }
}

/// What turns the nightly model update on or off here, or `None` where this computer has no timer.
pub fn timer_runs(on: bool) -> Option<Vec<ProgramRun>> {
    #[cfg(unix)]
    {
        unix::timer_runs(on)
    }
    #[cfg(windows)]
    {
        windows::timer_runs(on)
    }
}

/// What to answer a command this computer has no program for.
pub fn unavailable(command: Unavailable) -> &'static str {
    #[cfg(unix)]
    {
        unix::unavailable(command)
    }
    #[cfg(windows)]
    {
        windows::unavailable(command)
    }
}

/// What to tell the user when the privileged side itself is not installed here.
pub fn helper_missing() -> &'static str {
    #[cfg(unix)]
    {
        unix::helper_missing()
    }
    #[cfg(windows)]
    {
        windows::helper_missing()
    }
}

/// What to tell the user when one of the two settings files is not there, naming the installer this
/// computer actually runs.
pub fn not_installed(file: SettingsFile) -> &'static str {
    #[cfg(unix)]
    {
        unix::not_installed(file)
    }
    #[cfg(windows)]
    {
        windows::not_installed(file)
    }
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

/// Where this computer's gateway installer puts the program, when it is there.
///
/// The installer differs — `server/install.sh` on Linux, `server/install.ps1` on Windows — but both
/// answer to the same command line, so the panel starts the same binary on either system.
pub fn gateway_program() -> Option<PathBuf> {
    #[cfg(unix)]
    {
        unix::gateway_program()
    }
    #[cfg(windows)]
    {
        windows::gateway_program()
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
        "AI-gatewayen är inte installerad. Kör server\\install.ps1 i en PowerShell som administratör först."
    }
}

/// Where the nightly backup the app sends to the gateway is kept, for the overview to show.
///
/// The copies sit one folder under the gateway's own state: `backups` under
/// `/var/lib/mio-gateway` on Linux, where systemd's `StateDirectory` points, and under
/// `%ProgramData%\mio-gateway` on Windows, where `server/install.ps1` points `MIO_BACKUP_DIRECTORY`.
pub fn backup_directory() -> Option<String> {
    #[cfg(unix)]
    {
        unix::backup_directory()
    }
    #[cfg(windows)]
    {
        windows::backup_directory()
    }
}
