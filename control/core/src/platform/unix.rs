//! The Linux side of [`super`]: systemd over D-Bus, `journalctl`, PowerDevil, `pkexec`, a
//! `.desktop` file in `~/.config/autostart`, `checkupdates` with `pacman`, and the default
//! terminal. This is the behaviour Mio Kontroll had before Windows was added, moved behind the
//! traits unchanged.

use std::any::Any;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::Stdio;

use zbus::{Connection, OwnedObjectPath, OwnedVariant};

use super::{Logs, LoginEntry, PortOwner, Power, ServiceControl, Services, Updates};
use crate::command::UPDATE_TIMER;
use crate::helper_client::HelperError;
use crate::journal::{LogUnit, Read, parse_output, parse_starts, arguments, start_arguments};
use crate::status::TimerStatus;
use crate::updates::{Part, count_packages};

/// The programs the helper runs, by absolute path, so a modified `PATH` cannot choose them.
pub const SYSTEMCTL: &str = "/usr/bin/systemctl";
pub const TAILSCALE: &str = "/usr/bin/tailscale";
/// Where `server/install.sh` puts the gateway.
pub const GATEWAY: &str = "/opt/mio-gateway/mio-gateway";
/// Where `transcription-server/install.sh` puts the model updater.
pub const UPDATE_MODEL: &str = "/opt/mio-transcription/update-model.sh";

pub static HINTS: super::Hints = super::Hints {
    gpu_driver: "Installera drivrutinen (CachyOS: chwd) och starta om datorn.",
    tailscale_login: "Kör sudo tailscale up i en terminal och slå på MagicDNS och HTTPS i Tailscales adminpanel.",
    tailscale_missing: "Installera det med sudo pacman -S tailscale och sudo systemctl enable --now tailscaled.",
};

/// The installer the overview names in a card whose part is missing: the shell scripts in the
/// repository, run from its root, which is what the README says too.
pub fn install_command(unit: crate::command::Unit) -> &'static str {
    match unit {
        crate::command::Unit::Gateway => "./server/install.sh",
        crate::command::Unit::Transcription => "./transcription-server/install.sh",
    }
}

/// The same programs as [`Programs`], for the privileged side.
pub fn programs() -> super::Programs {
    super::Programs {
        gateway: PathBuf::from(GATEWAY),
        tailscale: PathBuf::from(TAILSCALE),
        update_model: Some(PathBuf::from(UPDATE_MODEL)),
    }
}

/// The gateway's binary, as `server/install.sh` left it; `None` until it has run.
pub fn gateway_program() -> Option<PathBuf> {
    let program = PathBuf::from(GATEWAY);
    program.is_file().then_some(program)
}

/// Where the systemd unit's `StateDirectory` puts the nightly backups: one folder under it.
pub fn backup_directory() -> Option<String> {
    Some("/var/lib/mio-gateway/backups/".to_owned())
}

/// `systemctl <verb> <unit>`: one call, because systemd has a verb for each of the three.
pub fn unit_runs(action: crate::command::UnitAction, unit: crate::command::Unit) -> Vec<super::ProgramRun> {
    vec![super::ProgramRun { program: PathBuf::from(SYSTEMCTL), arguments: vec![action.verb(), unit.name()], goal: None }]
}

/// `systemctl enable|disable --now mio-pianissimo-update.timer`.
pub fn timer_runs(on: bool) -> Option<Vec<super::ProgramRun>> {
    let verb = if on { "enable" } else { "disable" };
    Some(vec![super::ProgramRun { program: PathBuf::from(SYSTEMCTL), arguments: vec![verb, "--now", UPDATE_TIMER], goal: None }])
}

/// The installers here provide both, so nothing asks this.
pub fn unavailable(_command: super::Unavailable) -> &'static str {
    "Det kommandot går inte på den här datorn."
}

/// Where `control/install.sh` puts the helper, which is what a missing install means here.
pub fn helper_missing() -> &'static str {
    "Mio Kontrolls hjälpare är inte installerad. Kör control/install.sh."
}

/// What the two installers say when their file is missing.
pub fn not_installed(file: crate::settings::SettingsFile) -> &'static str {
    match file {
        crate::settings::SettingsFile::Gateway => "AI-gatewayen är inte installerad. Kör server/install.sh först.",
        crate::settings::SettingsFile::Transcription => "Pianissimo är inte installerat. Kör transcription-server/install.sh först.",
    }
}

/// `$XDG_CONFIG_HOME`, or `~/.config`.
pub fn config_home() -> Option<PathBuf> {
    std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".config")))
}

// ---------------------------------------------------------------- systemd

const SYSTEMD: &str = "org.freedesktop.systemd1";

pub struct Systemd;

pub static SERVICE_CONTROL: Systemd = Systemd;

// zbus 6 removed the blocking API and freezes only the async one, so the D-Bus reads are async and
// each read below runs its calls in one `block_on`. That keeps this module blocking as its callers
// expect: `block_on` drives the connection on the calling thread's own zruntime.
async fn property(connection: &Connection, path: &OwnedObjectPath, interface: &str, name: &str) -> Option<OwnedVariant> {
    let reply = connection
        .call_method(Some(SYSTEMD), path, Some("org.freedesktop.DBus.Properties"), "Get", &(interface, name))
        .await
        .ok()?;
    reply.body().deserialize::<OwnedVariant>().ok()
}

async fn text(connection: &Connection, path: &OwnedObjectPath, interface: &str, name: &str) -> String {
    property(connection, path, interface, name).await.and_then(|value| String::try_from(value).ok()).unwrap_or_default()
}

/// The object path of a unit; `LoadUnit` answers even for units that do not exist.
async fn unit_path(connection: &Connection, name: &str) -> Option<OwnedObjectPath> {
    let reply = connection
        .call_method(Some(SYSTEMD), "/org/freedesktop/systemd1", Some("org.freedesktop.systemd1.Manager"), "LoadUnit", &(name,))
        .await
        .ok()?;
    reply.body().deserialize::<OwnedObjectPath>().ok()
}

async fn unit_state(connection: &Connection, name: &str) -> crate::status::UnitState {
    use crate::status::UnitState;
    let Some(path) = unit_path(connection, name).await else { return UnitState::Unknown };
    let unit = "org.freedesktop.systemd1.Unit";
    UnitState::from_systemd(
        &text(connection, &path, unit, "LoadState").await,
        &text(connection, &path, unit, "ActiveState").await,
        &text(connection, &path, unit, "SubState").await,
    )
}

async fn timer_status(connection: &Connection) -> Option<TimerStatus> {
    let timer = unit_path(connection, UPDATE_TIMER).await?;
    if text(connection, &timer, "org.freedesktop.systemd1.Unit", "LoadState").await == "not-found" {
        return None;
    }
    let last = property(connection, &timer, "org.freedesktop.systemd1.Timer", "LastTriggerUSec")
        .await
        .and_then(|value| u64::try_from(value).ok())
        .filter(|usec| *usec > 0);
    let result = match unit_path(connection, "mio-pianissimo-update.service").await {
        Some(path) => {
            let result = text(connection, &path, "org.freedesktop.systemd1.Service", "Result").await;
            (!result.is_empty()).then_some(result)
        }
        None => None,
    };
    Some(TimerStatus {
        enabled: text(connection, &timer, "org.freedesktop.systemd1.Unit", "UnitFileState").await == "enabled",
        last_run_usec: last,
        last_result: result.filter(|_| last.is_some()),
    })
}

impl ServiceControl for Systemd {
    fn read(&self) -> Services {
        // Built inside a `block_on`, so it runs on this thread's zruntime and the reads that follow
        // can reuse it: zruntime hands it to a helper thread while no `block_on` is running here.
        let connection = zbus::block_on(Connection::system()).ok();
        let Some(connection) = connection.as_ref() else {
            return Services { gateway: crate::status::UnitState::Unknown, transcription: crate::status::UnitState::Unknown, update_timer: None };
        };
        zbus::block_on(async {
            Services {
                gateway: unit_state(connection, crate::command::Unit::Gateway.name()).await,
                transcription: unit_state(connection, crate::command::Unit::Transcription.name()).await,
                update_timer: timer_status(connection).await,
            }
        })
    }
}

// ---------------------------------------------------------------- journald

pub struct Journal;

pub static LOGS: Journal = Journal;

impl Logs for Journal {
    fn read(&self, unit: LogUnit, after: Option<&str>) -> Result<Read, String> {
        let output = std::process::Command::new("journalctl")
            .args(arguments(unit, after))
            .stdin(Stdio::null())
            .output()
            .map_err(|_| "journalctl saknas på den här datorn.".to_owned())?;
        let read = parse_output(&String::from_utf8_lossy(&output.stdout), &String::from_utf8_lossy(&output.stderr));
        if output.status.success() || !read.entries.is_empty() {
            Ok(read)
        } else {
            Err(read.hint.unwrap_or_else(|| "journalctl kunde inte läsa journalen.".to_owned()))
        }
    }

    fn recent_starts(&self, unit: LogUnit, since: u64) -> Option<Vec<u64>> {
        let output = std::process::Command::new("journalctl").args(start_arguments(unit, since)).stdin(Stdio::null()).output().ok()?;
        let starts = parse_starts(&String::from_utf8_lossy(&output.stdout), &String::from_utf8_lossy(&output.stderr))?;
        (output.status.success() || !starts.is_empty()).then_some(starts)
    }
}

// ---------------------------------------------------------------- PowerDevil

const POWER_INTERFACE: &str = "org.freedesktop.PowerManagement";
const INHIBIT_PATH: &str = "/org/freedesktop/PowerManagement/Inhibit";
const INHIBIT: &str = "org.freedesktop.PowerManagement.Inhibit";

pub struct PowerDevil;

pub static POWER: PowerDevil = PowerDevil;

/// A held inhibition of sleep. KDE's power management (PowerDevil) keeps it until it is released
/// or the connection closes, so a crashed panel never keeps the computer awake.
pub struct Inhibition {
    connection: Connection,
    cookie: u32,
}

impl Drop for Inhibition {
    fn drop(&mut self) {
        // zbus 6 has no blocking API and no async drop, so the release is one `block_on` here. That
        // still works whatever thread drops this: the connection runs on the zruntime of the thread
        // that made `inhibit()`, and zruntime's helper thread drives it while no `block_on` runs
        // there, so a release from the panel's thread waits for that request and no longer.
        let _ = zbus::block_on(self.connection.call_method(Some(POWER_INTERFACE), INHIBIT_PATH, Some(INHIBIT), "UnInhibit", &(self.cookie,)));
    }
}

impl Power for PowerDevil {
    fn inhibit(&self) -> Result<Box<dyn Any + Send + Sync>, String> {
        let unavailable = |_| "Skrivbordet tar inte emot begäran om att hålla datorn vaken (org.freedesktop.PowerManagement saknas).".to_owned();
        let connection = zbus::block_on(Connection::session()).map_err(unavailable)?;
        let cookie = zbus::block_on(async {
            let reply = connection
                .call_method(Some(POWER_INTERFACE), INHIBIT_PATH, Some(INHIBIT), "Inhibit", &("Mio Kontroll", "Mio transkriberar och svarar telefonen"))
                .await?;
            reply.body().deserialize::<u32>()
        })
        .map_err(unavailable)?;
        Ok(Box::new(Inhibition { connection, cookie }))
    }
}

// ---------------------------------------------------------------- login entry

/// The login entry `control/install.sh` installs, kept identical so the toggle can restore it.
pub const AUTOSTART_ENTRY: &str = include_str!("../../../desktop/app.mio.control-autostart.desktop");

pub struct DesktopEntry {
    /// `$XDG_CONFIG_HOME/autostart/app.mio.control.desktop`.
    pub path: Option<PathBuf>,
}

pub static LOGIN_ENTRY: DesktopEntry = DesktopEntry { path: None };

impl DesktopEntry {
    /// The same entry in another folder, which the tests use.
    pub fn at(path: PathBuf) -> Self {
        Self { path: Some(path) }
    }

    fn resolved(&self) -> Option<PathBuf> {
        self.path.clone().or_else(|| Some(config_home()?.join("autostart/app.mio.control.desktop")))
    }
}

impl LoginEntry for DesktopEntry {
    fn is_enabled(&self) -> bool {
        self.resolved().is_some_and(|path| path.exists())
    }

    fn set(&self, on: bool) -> Result<(), String> {
        let Some(path) = self.resolved() else {
            return Err("Hittar ingen hemkatalog för start vid inloggning.".to_owned());
        };
        let result = if on {
            path.parent().map_or(Ok(()), std::fs::create_dir_all).and_then(|()| std::fs::write(&path, AUTOSTART_ENTRY))
        } else {
            match std::fs::remove_file(&path) {
                Err(error) if error.kind() != std::io::ErrorKind::NotFound => Err(error),
                _ => Ok(()),
            }
        };
        result.map_err(|_| "Kunde inte ändra start vid inloggning.".to_owned())
    }
}

// ---------------------------------------------------------------- packages and the terminal

pub struct Arch;

pub static UPDATES: Arch = Arch;

impl Updates for Arch {
    /// `checkupdates` (pacman-contrib) lists one package per line and exits 2 when there are none.
    fn pending(&self) -> Result<u32, String> {
        let output = std::process::Command::new("checkupdates")
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .output()
            .map_err(|_| "checkupdates saknas. Installera pacman-contrib för att se systemuppdateringar.".to_owned())?;
        match output.status.code() {
            Some(0) => Ok(count_packages(&String::from_utf8_lossy(&output.stdout))),
            Some(2) => Ok(0),
            _ => Err("checkupdates kunde inte läsa paketlistan just nu.".into()),
        }
    }

    fn package_note(&self) -> &'static str {
        "Körs med sudo pacman -Syu i terminalen."
    }

    fn terminal_note(&self) -> &'static str {
        "Stegen körs i terminalen, där sudo frågar efter lösenordet, och stannar vid första fel."
    }

    fn parts(&self) -> &'static [Part] {
        &Part::ALL
    }

    /// The script the default terminal runs. It stops at the first error, says so, and waits for
    /// Enter so the output stays visible in any terminal.
    fn script(&self, repo: &Path, steps: &[Part], keep_autostart: bool) -> String {
        let mut lines = vec![
            "set -euo pipefail".to_owned(),
            "step() { printf '\\n==> %s\\n' \"$1\"; }".to_owned(),
            "trap 'printf \"\\nStoppade vid ett fel. Stegen efter det här kördes inte.\\n\"' ERR".to_owned(),
            // Waiting here, on success and on failure alike, keeps the output readable in any
            // terminal without a terminal-specific "hold" flag.
            "trap 'printf \"\\nTryck på Enter för att stänga fönstret.\\n\"; read -r _ || true' EXIT".to_owned(),
            format!("cd {}", crate::updates::shell_quote(&repo.display().to_string())),
        ];
        for part in steps {
            lines.push(format!("step {}", crate::updates::shell_quote(part.title())));
            lines.push(match part {
                Part::Repo => "if ! git diff --quiet || ! git diff --cached --quiet; then echo 'FEL: Mio-repot har ändringar som inte är sparade i git. Inget uppdaterades.'; exit 1; fi\ngit pull --ff-only".to_owned(),
                // The panel chooses provider, key and models itself, so a new installation asks for
                // no key in the terminal. An existing one keeps its file either way.
                Part::Gateway => "./server/install.sh --utan-nyckel".to_owned(),
                Part::Pianissimo => "./transcription-server/install.sh".to_owned(),
                Part::Model => format!("sudo {UPDATE_MODEL}"),
                Part::Panel if keep_autostart => "./control/install.sh".to_owned(),
                Part::Panel => "./control/install.sh --utan-autostart".to_owned(),
                Part::System => "sudo pacman -Syu".to_owned(),
            });
        }
        lines.push("step 'Klart'".to_owned());
        if steps.contains(&Part::Panel) {
            lines.push("echo 'Mio Kontroll är ny: välj Avsluta i ikonens meny och starta den igen.'".to_owned());
        }
        lines.join("\n") + "\n"
    }

    fn launch(&self, script: &str) -> Result<(), String> {
        // The default terminal (Plasma's choice, else xdg-terminal-exec); the script itself waits
        // for Enter, so no terminal-specific hold flag is needed.
        let launch = crate::terminal::launch_script(script)
            .map_err(|error| format!("Skriptet för terminalen gick inte att skriva: {error}"))?;
        std::process::Command::new(&launch.program)
            .args(&launch.args)
            .spawn()
            .map(|_| ())
            .map_err(|_| format!("Standardterminalen gick inte att starta ({}). Välj en under Systeminställningar → Standardprogram, eller kör stegen i en egen terminal.", launch.program))
    }
}

// ---------------------------------------------------------------- pkexec

/// Where `control/install.sh` puts the helper; the polkit policy names the same path.
pub const HELPER_PATH: &str = "/usr/local/lib/mio-control/mio-control-helper";

pub struct Pkexec;

pub static ELEVATION: Pkexec = Pkexec;

impl crate::platform::Elevation for Pkexec {
    /// Runs `command` through pkexec. `stdin` carries secrets and other payloads, never argv.
    fn run(&self, command: &crate::command::Command, stdin: Option<&[u8]>) -> Result<Vec<u8>, HelperError> {
        if !Path::new(HELPER_PATH).exists() {
            return Err(HelperError::Missing);
        }
        let mut child = std::process::Command::new("pkexec")
            .arg(HELPER_PATH)
            .args(command.to_args())
            .stdin(if stdin.is_some() { Stdio::piped() } else { Stdio::null() })
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|_| HelperError::Missing)?;
        if let (Some(input), Some(mut pipe)) = (stdin, child.stdin.take()) {
            pipe.write_all(input).map_err(|_| HelperError::Failed("Kunde inte skicka till hjälparen.".into()))?;
        }
        let output = child.wait_with_output().map_err(|_| HelperError::Missing)?;
        match output.status.code() {
            Some(0) => Ok(output.stdout),
            // pkexec: 126 when the dialog was dismissed, 127 when not authorized.
            Some(126 | 127) => Err(HelperError::NotAuthorized),
            _ => {
                let message = String::from_utf8_lossy(&output.stderr).trim().to_owned();
                Err(HelperError::Failed(if message.is_empty() { "Hjälparen misslyckades.".into() } else { message }))
            }
        }
    }
}

// ---------------------------------------------------------------- the socket table

pub struct ProcNet;

pub static PORT_OWNER: ProcNet = ProcNet;

impl PortOwner for ProcNet {
    fn port_owned_by(&self, port: u16, account: &str) -> bool {
        crate::socket_owner::port_owned_by(port, account)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_login_entry_is_written_and_removed() {
        let temp = tempfile::tempdir().unwrap();
        let entry = DesktopEntry::at(temp.path().join("autostart/app.mio.control.desktop"));
        assert!(!entry.is_enabled());
        entry.set(true).unwrap();
        assert!(entry.is_enabled());
        // `control/install.sh` starts the same program, so the toggle can restore it.
        let written = std::fs::read_to_string(temp.path().join("autostart/app.mio.control.desktop")).unwrap();
        assert_eq!(written, AUTOSTART_ENTRY);
        assert!(written.contains("Exec=/usr/local/bin/mio-control
"));
        entry.set(false).unwrap();
        assert!(!entry.is_enabled());
        // Removing it twice is not an error.
        entry.set(false).unwrap();
    }
}
