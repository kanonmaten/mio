//! The Windows side of [`super`]: the service control manager instead of systemd, the services' own
//! log files instead of `journalctl`, `SetThreadExecutionState` instead of PowerDevil, a value
//! under `HKCU\…\Run` instead of a `.desktop` file, and `winget` instead of `pacman`.
//!
//! Two capabilities are deliberately missing rather than half-built, and both say so in Swedish:
//! [`Elevation`] (Windows has no passwordless equivalent of the `status` polkit rule the overview
//! polls every few seconds) and [`PortOwner`] (a guard that cannot verify a port must refuse, not
//! pass).

use std::any::Any;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::Stdio;

use windows_sys::Win32::Foundation::{ERROR_SUCCESS, GetLastError};
use windows_sys::Win32::System::Power::{ES_CONTINUOUS, ES_SYSTEM_REQUIRED, SetThreadExecutionState};
use windows_sys::Win32::System::Registry::{
    HKEY, HKEY_CURRENT_USER, KEY_READ, KEY_WRITE, REG_SZ, RegCloseKey, RegDeleteValueW, RegOpenKeyExW, RegQueryValueExW, RegSetValueExW,
};
use windows_sys::Win32::System::Services::{
    CloseServiceHandle, OpenSCManagerW, OpenServiceW, QueryServiceStatusEx, SC_MANAGER_CONNECT, SC_STATUS_PROCESS_INFO, SERVICE_QUERY_STATUS,
    SERVICE_RUNNING, SERVICE_START_PENDING, SERVICE_STATUS_PROCESS, SERVICE_STOP_PENDING, SERVICE_STOPPED,
};

use super::{Logs, LoginEntry, PortOwner, Power, ServiceControl, Services, Updates};
use crate::journal::{Entry, LogUnit, Read};
use crate::status::UnitState;
use crate::updates::Part;

/// `%APPDATA%`, the per-user folder Windows gives every program its own settings under.
pub fn config_home() -> Option<PathBuf> {
    std::env::var_os("APPDATA").map(PathBuf::from).filter(|path| path.is_absolute())
}

/// `%ProgramData%`: where a service's files go, since it cannot write under a user's profile.
pub fn program_data() -> Option<PathBuf> {
    std::env::var_os("ProgramData").map(PathBuf::from).filter(|path| path.is_absolute())
}

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}

// ---------------------------------------------------------------- the service control manager

/// The Windows service that runs a Mio unit: `mio-gateway.service` is the service `mio-gateway`.
fn service_name(unit: crate::command::Unit) -> &'static str {
    match unit {
        crate::command::Unit::Gateway => "mio-gateway",
        crate::command::Unit::Transcription => "mio-transcription",
    }
}

pub struct ServiceManager;

pub static SERVICE_CONTROL: ServiceManager = ServiceManager;

impl ServiceControl for ServiceManager {
    fn read(&self) -> Services {
        // No Windows service has a nightly timer equivalent of `mio-pianissimo-update.timer` yet,
        // so the overview shows no timer here rather than an invented one.
        Services {
            gateway: query(service_name(crate::command::Unit::Gateway)),
            transcription: query(service_name(crate::command::Unit::Transcription)),
            update_timer: None,
        }
    }
}

/// One service's state, or `NotInstalled` when the service manager says there is no such service.
/// Anything else (no access, no service manager) is `Unknown`: the panel must not claim a service
/// is missing when it only failed to ask.
fn query(name: &str) -> UnitState {
    // SAFETY: the manager handle is closed on every path below and never leaves this function.
    unsafe {
        let manager = OpenSCManagerW(std::ptr::null(), std::ptr::null(), SC_MANAGER_CONNECT);
        if manager.is_null() {
            return UnitState::Unknown;
        }
        let service = OpenServiceW(manager, wide(name).as_ptr(), SERVICE_QUERY_STATUS);
        if service.is_null() {
            // ERROR_SERVICE_DOES_NOT_EXIST is 1060; anything else is "could not ask".
            let missing = GetLastError() == 1060;
            CloseServiceHandle(manager);
            return if missing { UnitState::NotInstalled } else { UnitState::Unknown };
        }
        let mut status = SERVICE_STATUS_PROCESS::default();
        let mut needed = 0u32;
        let asked = QueryServiceStatusEx(
            service,
            SC_STATUS_PROCESS_INFO,
            (&raw mut status).cast(),
            std::mem::size_of::<SERVICE_STATUS_PROCESS>() as u32,
            &mut needed,
        );
        CloseServiceHandle(service);
        CloseServiceHandle(manager);
        if asked == 0 {
            return UnitState::Unknown;
        }
        match status.dwCurrentState {
            SERVICE_RUNNING => UnitState::Running,
            SERVICE_START_PENDING => UnitState::Starting,
            SERVICE_STOP_PENDING => UnitState::Stopping,
            SERVICE_STOPPED => match status.dwWin32ExitCode {
                // 0 is a clean stop and 1077 (ERROR_SERVICE_NEVER_STARTED) a service that was
                // installed but never started; 1067 (ERROR_PROCESS_ABORTED) is a crash.
                0 | 1077 => UnitState::Stopped,
                _ => UnitState::Failed,
            },
            _ => UnitState::Unknown,
        }
    }
}

// ---------------------------------------------------------------- the services' own log files

/// Where a service writes its log: `%ProgramData%\Mio\logs\<unit>.log`, one line per entry,
/// oldest first, `2026-11-20T03:12:00Z<TAB>level<TAB>message`. Nothing on Windows writes this file
/// yet, so the page says so instead of showing an empty list.
pub fn log_path(unit: LogUnit) -> Option<PathBuf> {
    let name = unit.unit().trim_end_matches(".service");
    Some(program_data()?.join("Mio/logs").join(format!("{name}.log")))
}

/// Entries the page shows when it opens, like `journalctl -n 300` on Linux.
const FIRST_READ: usize = 300;
/// How much of the file one read takes at most, so a log that grows for months stays cheap.
const MAX_READ: u64 = 256 * 1024;

/// The byte offset already read, which is this platform's cursor.
fn cursor_of(offset: u64) -> String {
    format!("byte:{offset}")
}

fn after_offset(after: Option<&str>) -> Option<u64> {
    after.and_then(|cursor| cursor.strip_prefix("byte:")).and_then(|offset| offset.parse().ok())
}

/// The level word a service writes in the middle column, as a syslog priority.
fn priority(level: &str) -> Option<u8> {
    match level.trim().to_ascii_lowercase().as_str() {
        "trace" | "debug" => Some(7),
        "info" | "notice" => Some(6),
        "warn" | "warning" => Some(4),
        "error" | "err" => Some(3),
        "fatal" | "critical" => Some(2),
        _ => None,
    }
}

/// One line of a service's log as an entry, or `None` for a line the panel does not understand.
pub fn parse_line(line: &str) -> Option<(u64, u8, String)> {
    let mut fields = line.splitn(3, '\t');
    let time = fields.next()?;
    let level = priority(fields.next()?)?;
    let message = fields.next()?.trim_end_matches(['\r', '\n']);
    Some((crate::format::iso_seconds(time)?, level, message.to_owned()))
}

/// Entries from a chunk of the log that starts at byte `start`, with each entry's cursor being the
/// byte offset after it. A tail read that begins mid-line drops that partial line, and a first read
/// keeps only the newest [`FIRST_READ`] entries.
pub fn parse_chunk(buffer: &[u8], start: u64, from_cursor: bool, tail: bool) -> (Vec<Entry>, u64) {
    let mut offset = start;
    let mut parsed: Vec<(u64, Entry)> = Vec::new();
    let mut skip_partial = tail && start > 0;
    for line in buffer.split_inclusive(|byte| *byte == b'\n') {
        let begins_at = offset;
        offset += line.len() as u64;
        if skip_partial {
            // The first line of a tail began before `start`, so it is only its end.
            skip_partial = false;
            continue;
        }
        let text = String::from_utf8_lossy(line);
        if let Some((time, priority, message)) = parse_line(&text) {
            parsed.push((begins_at, Entry { cursor: cursor_of(offset), time, priority, message }));
        }
    }
    let _ = from_cursor;
    if tail {
        let keep = parsed.len().saturating_sub(FIRST_READ);
        parsed.drain(..keep);
    }
    (parsed.into_iter().map(|(_, entry)| entry).collect(), offset)
}

pub struct LogFiles;

pub static LOGS: LogFiles = LogFiles;

impl Logs for LogFiles {
    /// Reads from the cursor a previous poll ended at, so follow mode seeks instead of rereading
    /// the whole file, and the first read takes the newest lines only.
    fn read(&self, unit: LogUnit, after: Option<&str>) -> Result<Read, String> {
        use std::io::{Read as _, Seek as _, SeekFrom};

        let Some(path) = log_path(unit) else {
            return Err("Hittar ingen mapp för loggarna (ProgramData saknas).".to_owned());
        };
        let mut file = match std::fs::File::open(&path) {
            Ok(file) => file,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return Ok(Read {
                    entries: Vec::new(),
                    hint: Some(format!(
                        "Ingen loggfil finns än. På Windows skriver varje tjänst sin logg till {}, och ingen Windows-tjänst för Mio är installerad än.",
                        path.display()
                    )),
                });
            }
            Err(_) => return Err(format!("Kunde inte läsa {}.", path.display())),
        };
        let length = file.metadata().map_err(|_| format!("Kunde inte läsa {}.", path.display()))?.len();
        let from_cursor = after_offset(after).is_some();
        let start = match after_offset(after) {
            Some(offset) => offset.min(length),
            None => length.saturating_sub(MAX_READ),
        };
        file.seek(SeekFrom::Start(start)).map_err(|_| format!("Kunde inte läsa {}.", path.display()))?;
        let mut buffer = Vec::new();
        file.take(MAX_READ).read_to_end(&mut buffer).map_err(|_| format!("Kunde inte läsa {}.", path.display()))?;
        let (entries, _) = parse_chunk(&buffer, start, from_cursor, !from_cursor);
        Ok(Read { entries, hint: None })
    }

    /// Windows has no equivalent of PID 1's "Starting …" message, so the panel cannot count
    /// restarts here and the crash-loop notification stays quiet rather than guessing.
    fn recent_starts(&self, _unit: LogUnit, _since: u64) -> Option<Vec<u64>> {
        None
    }
}

// ---------------------------------------------------------------- keeping the computer awake

pub struct ExecutionState;

pub static POWER: ExecutionState = ExecutionState;

/// Holds sleep off on the thread that asked, until it is dropped.
///
/// `SetThreadExecutionState` is per thread, so this must be called on the thread that stays alive
/// for as long as the panel runs: the one GPUI's event loop runs on.
pub struct Awake;

impl Drop for Awake {
    fn drop(&mut self) {
        // SAFETY: only clears the flag this process set, and takes no pointer.
        unsafe {
            SetThreadExecutionState(ES_CONTINUOUS);
        }
    }
}

impl Power for ExecutionState {
    fn inhibit(&self) -> Result<Box<dyn Any + Send + Sync>, String> {
        // SAFETY: takes no pointer and only affects this thread's execution state.
        let previous = unsafe { SetThreadExecutionState(ES_CONTINUOUS | ES_SYSTEM_REQUIRED) };
        if previous == 0 {
            return Err("Windows tog inte emot begäran om att hålla datorn vaken.".to_owned());
        }
        Ok(Box::new(Awake))
    }
}

// ---------------------------------------------------------------- the login entry

/// `HKCU\Software\Microsoft\Windows\CurrentVersion\Run`, where the login entry lives.
const RUN_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
/// The value name, which is what the user sees in Aktivitetshanteraren → Autostart.
const RUN_VALUE: &str = "Mio Kontroll";

pub struct RunKey;

pub static LOGIN_ENTRY: RunKey = RunKey;

/// The command the login entry runs: this program, quoted because a path may hold spaces.
pub fn login_command() -> Option<String> {
    let program = std::env::current_exe().ok()?;
    Some(format!("\"{}\"", program.display()))
}

/// The Win32 error for "the key does not exist", which is not a failure to remove a value from it.
const ERROR_FILE_NOT_FOUND: u32 = 2;

/// Opens the Run key, keeping the error so a key that is missing can be told from one that cannot
/// be opened at all.
fn open_run_key_checked(access: u32) -> Result<HKEY, u32> {
    let mut key: HKEY = std::ptr::null_mut();
    // SAFETY: the name is a NUL-terminated UTF-16 buffer that outlives the call.
    let opened = unsafe { RegOpenKeyExW(HKEY_CURRENT_USER, wide(RUN_KEY).as_ptr(), 0, access, &mut key) };
    if opened == ERROR_SUCCESS { Ok(key) } else { Err(opened) }
}

fn open_run_key(access: u32) -> Option<HKEY> {
    open_run_key_checked(access).ok()
}

impl LoginEntry for RunKey {
    fn is_enabled(&self) -> bool {
        let Some(key) = open_run_key(KEY_READ) else { return false };
        let mut size = 0u32;
        // A first call asks for the length only, which is how a missing value is told apart.
        // SAFETY: the value name outlives the call; a null buffer with a zero length is a size query.
        let asked = unsafe {
            RegQueryValueExW(key, wide(RUN_VALUE).as_ptr(), std::ptr::null_mut(), std::ptr::null_mut(), std::ptr::null_mut(), &mut size)
        };
        // SAFETY: the handle came from RegOpenKeyExW and is closed once.
        unsafe {
            RegCloseKey(key);
        }
        asked == ERROR_SUCCESS && size > 0
    }

    fn set(&self, on: bool) -> Result<(), String> {
        let fail = |_| "Kunde inte ändra start vid inloggning.".to_owned();
        if on {
            let command = login_command().ok_or_else(|| "Hittar inte panelens egen sökväg.".to_owned())?;
            let key = open_run_key(KEY_WRITE).ok_or_else(|| "Kunde inte öppna registrets autostartnyckel.".to_owned())?;
            let data = wide(&command);
            let bytes = data.len() * std::mem::size_of::<u16>();
            // SAFETY: the data buffer is a NUL-terminated UTF-16 string of exactly `bytes`, and the
            // handle is closed once below.
            let written = unsafe {
                RegSetValueExW(key, wide(RUN_VALUE).as_ptr(), 0, REG_SZ, data.as_ptr().cast(), bytes as u32)
            };
            // SAFETY: the handle came from RegOpenKeyExW and is closed once.
            unsafe {
                RegCloseKey(key);
            }
            if written != ERROR_SUCCESS {
                return Err(fail(()));
            }
        } else {
            // A key that is not there has nothing to remove; any other failure means the value may
            // still be in it, so saying "removed" would be a lie.
            let key = match open_run_key_checked(KEY_WRITE) {
                Ok(key) => key,
                Err(ERROR_FILE_NOT_FOUND) => return Ok(()),
                Err(_) => return Err(fail(())),
            };
            // SAFETY: the value name outlives the call, and the handle is closed once.
            let removed = unsafe { RegDeleteValueW(key, wide(RUN_VALUE).as_ptr()) };
            // SAFETY: the handle came from RegOpenKeyExW and is closed once.
            unsafe {
                RegCloseKey(key);
            }
            if removed != ERROR_SUCCESS && removed != ERROR_FILE_NOT_FOUND {
                return Err(fail(()));
            }
        }
        Ok(())
    }
}

// ---------------------------------------------------------------- winget and PowerShell

pub struct Winget;

pub static UPDATES: Winget = Winget;

/// The parts of Mio this computer can update: the repo, the panel and the system packages. The
/// gateway, Pianissimo and the model are installed by the Linux scripts, which have no Windows
/// version yet, so their rows are not shown here rather than offering a button that cannot work.
const PARTS: [Part; 3] = [Part::Repo, Part::Panel, Part::System];

impl Updates for Winget {
    fn pending(&self) -> Result<u32, String> {
        let output = std::process::Command::new("winget")
            .args(["upgrade", "--disable-interactivity"])
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .output()
            .map_err(|_| "winget saknas. Installera Appinstallationsprogrammet (App Installer) från Microsoft Store.".to_owned())?;
        if !output.status.success() {
            return Err("winget kunde inte läsa paketlistan just nu.".into());
        }
        Ok(crate::updates::count_winget_packages(&String::from_utf8_lossy(&output.stdout)))
    }

    fn package_note(&self) -> &'static str {
        "Körs med winget upgrade --all i terminalen."
    }

    fn terminal_note(&self) -> &'static str {
        "Stegen körs i PowerShell och stannar vid första fel."
    }

    fn parts(&self) -> &'static [Part] {
        &PARTS
    }

    /// The PowerShell script the user's terminal runs. Like the Linux one it stops at the first
    /// error, says so, and waits for Enter so the output stays visible.
    fn script(&self, repo: &Path, steps: &[Part], keep_autostart: bool) -> String {
        let mut lines = vec![
            "$ErrorActionPreference = 'Stop'".to_owned(),
            "function Step($text) { Write-Host ''; Write-Host \"==> $text\" }".to_owned(),
            "try {".to_owned(),
            format!("  Set-Location -LiteralPath {}", crate::updates::powershell_quote(&repo.display().to_string())),
        ];
        for part in steps {
            lines.push(format!("  Step {}", crate::updates::powershell_quote(part.title())));
            lines.extend(
                match part {
                    Part::Repo => {
                        // A git started from a hook hands its own repository down to every git
                        // below it, so the pull would otherwise read or write that one.
                        let mut repo: Vec<String> = crate::updates::REPO_ENV
                            .iter()
                            .map(|name| format!("  Remove-Item -LiteralPath Env:{name} -ErrorAction SilentlyContinue"))
                            .collect();
                        repo.extend([
                            "  $dirty = (git status --porcelain --untracked-files=no)".to_owned(),
                            "  if ($dirty) { throw 'Mio-repot har ändringar som inte är sparade i git. Inget uppdaterades.' }".to_owned(),
                            "  git pull --ff-only".to_owned(),
                            "  if ($LASTEXITCODE -ne 0) { throw 'git pull --ff-only misslyckades.' }".to_owned(),
                        ]);
                        repo
                    }
                    // The panel's own installer, so the binary the window runs is replaced too.
                    Part::Panel if keep_autostart => vec![r"  & '.\control\install.ps1'".to_owned()],
                    Part::Panel => vec![r"  & '.\control\install.ps1' -UtanAutostart".to_owned()],
                    Part::System => vec![
                        "  winget upgrade --all --silent --accept-package-agreements --accept-source-agreements".to_owned(),
                        "  if ($LASTEXITCODE -ne 0) { throw 'winget upgrade --all misslyckades.' }".to_owned(),
                    ],
                    // The other parts are installed by the Linux scripts and have no Windows
                    // version yet; `parts` never offers them here.
                    _ => vec![format!("  throw {}", crate::updates::powershell_quote(&format!("{} går inte att uppdatera på Windows än.", part.title())))],
                },
            );
        }
        if steps.contains(&Part::Panel) {
            lines.push("  Write-Host 'Mio Kontroll är ny: välj Avsluta i ikonens meny och starta den igen.'".to_owned());
        }
        lines.push("  Step 'Klart'".to_owned());
        lines.push("} catch {".to_owned());
        lines.push("  Write-Host ''".to_owned());
        lines.push("  Write-Host 'Stoppade vid ett fel. Stegen efter det här kördes inte.'".to_owned());
        lines.push("  Write-Host $_".to_owned());
        lines.push("} finally {".to_owned());
        lines.push("  Write-Host ''".to_owned());
        lines.push("  Read-Host 'Tryck på Enter för att stänga fönstret' | Out-Null".to_owned());
        lines.push("  Remove-Item -LiteralPath $PSCommandPath -ErrorAction SilentlyContinue".to_owned());
        lines.push("}".to_owned());
        lines.join("\r\n") + "\r\n"
    }

    fn launch(&self, script: &str) -> Result<(), String> {
        let path = write_script(script).map_err(|error| format!("Skriptet för terminalen gick inte att skriva: {error}"))?;
        std::process::Command::new("powershell.exe")
            .args(["-NoLogo", "-NoProfile", "-ExecutionPolicy", "Bypass", "-File"])
            .arg(&path)
            .spawn()
            .map(|_| ())
            .map_err(|_| "Kunde inte starta PowerShell. Skriptet ligger i din temp-mapp om du vill köra det själv.".to_owned())
    }
}

/// `script` as `<temp>\mio-kontroll-<pid>-<nanos>.ps1`, never over an existing file.
fn write_script(script: &str) -> std::io::Result<PathBuf> {
    let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|time| time.as_nanos()).unwrap_or(0);
    let path = std::env::temp_dir().join(format!("mio-kontroll-{}-{nanos}.ps1", std::process::id()));
    let mut file = std::fs::OpenOptions::new().write(true).create_new(true).open(&path)?;
    // PowerShell reads a script with a byte-order mark as UTF-8 and without one in the system's
    // own code page, which would mangle the Swedish text.
    file.write_all(b"\xEF\xBB\xBF")?;
    file.write_all(script.as_bytes())?;
    Ok(path)
}

// ---------------------------------------------------------------- administrator rights

pub struct Uac;

pub static ELEVATION: Uac = Uac;

impl crate::platform::Elevation for Uac {
    /// Windows has no equivalent of the password-free `status` group: every UAC prompt is a modal
    /// dialog the user has to answer, and the overview asks for the status every five seconds.
    /// Rather than prompt on a timer, or run the helper without asking, this reports the gap.
    fn run(&self, _command: &crate::command::Command, _stdin: Option<&[u8]>) -> Result<Vec<u8>, crate::helper_client::HelperError> {
        Err(crate::helper_client::HelperError::Unsupported)
    }
}

// ---------------------------------------------------------------- the socket table

pub struct NoSocketTable;

pub static PORT_OWNER: NoSocketTable = NoSocketTable;

impl PortOwner for NoSocketTable {
    /// The Linux guard reads `/proc/net/tcp` and `/etc/passwd`. The Windows equivalent needs
    /// `GetExtendedTcpTable` and the owning process's token SID, which is not written yet; a guard
    /// that cannot verify a port must answer `false`, never `true`, because `true` would send a
    /// service's token to whatever is listening on that port.
    fn port_owned_by(&self, _port: u16, _account: &str) -> bool {
        false
    }
}
