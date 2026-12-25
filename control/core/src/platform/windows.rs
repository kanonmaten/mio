//! The Windows side of [`super`]: the service control manager instead of systemd, the services' own
//! log files instead of `journalctl`, `SetThreadExecutionState` instead of PowerDevil, a value
//! under `HKCU\…\Run` instead of a `.desktop` file, `winget` instead of `pacman`, and the service
//! behind `\\.\pipe\mio-control` instead of `pkexec`.
//!
//! Both capabilities that used to be gaps answer now that a Windows service runs the privileged
//! side ([MIO-88](https://linear.app/kanonmaten/issue/MIO-88)): [`crate::platform::Elevation`]
//! asks that service instead of prompting, and [`PortOwner`] reads the listening process's SID from
//! the kernel's socket table instead of `/proc/net/tcp`. A guard that cannot check a port still
//! refuses, which is what the pipe's access list does too.

use std::any::Any;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::Stdio;

use std::os::windows::ffi::OsStringExt as _;

use windows_sys::Win32::Foundation::{CloseHandle, ERROR_INSUFFICIENT_BUFFER, ERROR_SUCCESS, GetLastError, LocalFree};
use windows_sys::Win32::NetworkManagement::IpHelper::{
    GetExtendedTcpTable, MIB_TCP6ROW_OWNER_PID, MIB_TCPROW_OWNER_PID, TCP_TABLE_OWNER_PID_LISTENER,
};
use windows_sys::Win32::Networking::WinSock::{AF_INET, AF_INET6};
use windows_sys::Win32::Security::Authorization::{ConvertSidToStringSidW, ConvertStringSidToSidW};
use windows_sys::Win32::Security::{
    GetLengthSid, GetTokenInformation, LookupAccountNameW, PSID, TOKEN_QUERY, TOKEN_USER, TokenUser,
};
use windows_sys::Win32::System::Power::{ES_CONTINUOUS, ES_SYSTEM_REQUIRED, SetThreadExecutionState};
use windows_sys::Win32::System::Registry::{
    HKEY, HKEY_CURRENT_USER, KEY_READ, KEY_WRITE, REG_SZ, RegCloseKey, RegDeleteValueW, RegOpenKeyExW, RegQueryValueExW, RegSetValueExW,
};
use windows_sys::Win32::System::Services::{
    CloseServiceHandle, OpenSCManagerW, OpenServiceW, QUERY_SERVICE_CONFIGW, QueryServiceConfigW, QueryServiceStatusEx, SC_MANAGER_CONNECT,
    SC_STATUS_PROCESS_INFO, SERVICE_QUERY_CONFIG, SERVICE_QUERY_STATUS, SERVICE_RUNNING, SERVICE_START_PENDING, SERVICE_STATUS_PROCESS,
    SERVICE_STOP_PENDING, SERVICE_STOPPED,
};
use windows_sys::Win32::System::Threading::{OpenProcess, OpenProcessToken, PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW};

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
/// Only the gateway is a service; Pianissimo is the scheduled task [`PIANISSIMO_TASK`], and its
/// arm stays because this takes a unit rather than a service.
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
        // The gateway is a Windows service; Pianissimo is a scheduled task, so it is asked for by
        // name instead of through the service control manager. A panel that only asked the manager
        // found no `mio-transcription` and said "Inte installerad" forever while Pianissimo ran
        // (MIO-95). No Windows timer runs the nightly model update either, so the overview shows
        // no timer here rather than an invented one.
        Services {
            gateway: query(service_name(crate::command::Unit::Gateway)),
            transcription: scheduled_task(PIANISSIMO_TASK),
            update_timer: None,
        }
    }
}

/// The state of the scheduled task `name`, read with the same `schtasks.exe` that starts and stops
/// it. A task that is not there reads as `NotInstalled`; a question that failed, or a status word
/// this does not know, reads as `Unknown`, because the panel must not claim a service is missing or
/// running when it only failed to ask.
fn scheduled_task(name: &str) -> UnitState {
    let mut command = std::process::Command::new(system32("schtasks.exe"));
    command.args(["/Query", "/TN", name, "/FO", "CSV", "/NH"]).stdin(Stdio::null());
    super::hide_console_window(&mut command);
    let asked = command.output();
    match asked {
        Ok(output) => task_state(&output),
        // No supported Windows lacks `schtasks.exe`, so this answers "cannot ask" rather than
        // "not installed".
        Err(_) => UnitState::Unknown,
    }
}

/// What `schtasks /Query /TN <name> /FO CSV /NH` answered. The task being absent is exit status 1
/// with nothing on stdout; everything else is a question that went unanswered. `schtasks` uses the
/// same exit status for "access is denied", but the task this asks about is the one the user's own
/// installer registered as the user, so a denial is not a state the panel can be in.
fn task_state(output: &std::process::Output) -> UnitState {
    if !output.status.success() {
        let absent = output.status.code() == Some(1) && output.stdout.is_empty();
        return if absent { UnitState::NotInstalled } else { UnitState::Unknown };
    }
    let text = String::from_utf8_lossy(&output.stdout);
    match task_status_word(&text) {
        Some(word) => task_state_from_word(word),
        None => UnitState::Unknown,
    }
}

/// The status column of one `schtasks /FO CSV /NH` line, which is the last quoted field:
/// `"\Mio Pianissimo","08/12/2026 23:59:00","Ready"` answers `Ready`.
fn task_status_word(text: &str) -> Option<&str> {
    let line = text.lines().rev().find(|line| !line.trim().is_empty())?;
    let without_quote = line.trim_end().strip_suffix('"')?;
    let start = without_quote.rfind("\",\"")? + 3;
    without_quote.get(start..)
}

/// The words the scheduler prints for a task, in the UI language of the computer it runs on. The
/// panel is Swedish, so the English and Swedish words are here; a Windows in another language
/// answers `Unknown` until its words are added, which is honest rather than a guess in either
/// direction. A word that never appears costs nothing, and a missing one is visible as "Okänt".
fn task_state_from_word(word: &str) -> UnitState {
    match word.to_lowercase().as_str() {
        "running" | "körs" => UnitState::Running,
        "queued" | "köad" => UnitState::Starting,
        "ready" | "klar" | "redo" | "disabled" | "inaktiverad" => UnitState::Stopped,
        _ => UnitState::Unknown,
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

/// The process the service manager runs `name` in, when the service is running as LocalSystem.
///
/// This is how the panel tells the real service from another process that took its pipe name. The
/// panel runs without elevation, and Windows does not let such a process open one that runs as
/// SYSTEM, so asking the process for its token always fails against the real service
/// ([MIO-109](https://linear.app/kanonmaten/issue/MIO-109)). The service manager answers any
/// signed-in user, and only an administrator can change what it says about a service.
pub(crate) fn system_service_process(name: &str) -> Option<u32> {
    // SAFETY: both handles are closed on every path below and never leave this function, and the
    // account name is read while the buffer that holds it is alive.
    unsafe {
        let manager = OpenSCManagerW(std::ptr::null(), std::ptr::null(), SC_MANAGER_CONNECT);
        if manager.is_null() {
            return None;
        }
        let service = OpenServiceW(manager, wide(name).as_ptr(), SERVICE_QUERY_STATUS | SERVICE_QUERY_CONFIG);
        CloseServiceHandle(manager);
        if service.is_null() {
            return None;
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
        let mut size = 0u32;
        // A null buffer asks for the size. u64s keep the structure at the front aligned.
        QueryServiceConfigW(service, std::ptr::null_mut(), 0, &mut size);
        let mut buffer = vec![0u64; (size as usize).div_ceil(8)];
        let config = buffer.as_mut_ptr().cast::<QUERY_SERVICE_CONFIGW>();
        let configured = size as usize >= std::mem::size_of::<QUERY_SERVICE_CONFIGW>() && QueryServiceConfigW(service, config, size, &mut needed) != 0;
        CloseServiceHandle(service);
        if asked == 0 || !configured || status.dwCurrentState != SERVICE_RUNNING || status.dwProcessId == 0 {
            return None;
        }
        let account = (*config).lpServiceStartName;
        if account.is_null() {
            return None;
        }
        let length = (0..).take_while(|&at| *account.add(at) != 0).count();
        let account = String::from_utf16_lossy(std::slice::from_raw_parts(account, length));
        account.eq_ignore_ascii_case("LocalSystem").then_some(status.dwProcessId)
    }
}

// ---------------------------------------------------------------- the services' own log files

/// Where a service writes its log: `%ProgramData%\Mio\logs\<unit>.log`, one line per entry,
/// oldest first, `2026-11-20T03:12:00Z<TAB>level<TAB>message`. Neither unit the page shows writes it
/// on Windows yet, so the page says so instead of showing an empty list. `mio-control-service` does
/// write `mio-control-service.log` here, which the page does not show.
pub fn log_path(unit: LogUnit) -> Option<PathBuf> {
    let name = unit.unit().trim_end_matches(".service");
    Some(program_data()?.join(r"Mio\logs").join(format!("{name}.log")))
}

/// What the page says when the file isn't there. Pianissimo's task does write a log, in its own
/// format and folder (`transcription-server/run-service.ps1`), so its page names that file.
fn missing_log(unit: LogUnit, path: &Path) -> String {
    match unit {
        LogUnit::Pianissimo => {
            let own = program_data().map(|data| data.join(r"Mio\state\service.log")).unwrap_or_default();
            format!("Panelen kan inte visa Pianissimos logg på Windows än. Öppna filen själv: {}", own.display())
        }
        _ => format!(
            "Ingen loggfil finns. {} skriver ingen logg på Windows än, så det säger inget om den är igång. Panelen letar efter {}.",
            unit.title(),
            path.display()
        ),
    }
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
                    hint: Some(missing_log(unit, &path)),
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
/// gateway's and Pianissimo's own installers are run by hand (see [`install_by_hand`]) and the model
/// has no Windows updater, so their rows are not shown here.
const PARTS: [Part; 3] = [Part::Repo, Part::Panel, Part::System];

impl Updates for Winget {
    fn pending(&self) -> Result<u32, String> {
        let mut command = std::process::Command::new("winget");
        command
            .args(["upgrade", "--disable-interactivity"])
            .stdin(Stdio::null())
            .stderr(Stdio::null());
        super::hide_console_window(&mut command);
        let output = command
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
        "Stegen körs i PowerShell och stannar vid första fel. Panelen byts ut när du har stängt den."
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
                    // Windows keeps a running program's file locked and the installer refuses to
                    // start then, so the step waits until the panel this was launched from is closed.
                    // The installer ends with `exit 1` on a failure, which does not throw here.
                    Part::Panel => vec![
                        "  if (Get-Process -Name 'mio-control' -ErrorAction SilentlyContinue) {".to_owned(),
                        "    Write-Host 'Stäng Mio Kontroll: välj Avsluta i ikonens meny, eller stäng fönstret om ikonen är avstängd. Installationen fortsätter sedan.'".to_owned(),
                        "    while (Get-Process -Name 'mio-control' -ErrorAction SilentlyContinue) { Start-Sleep -Seconds 1 }".to_owned(),
                        "  }".to_owned(),
                        format!(r"  & '.\control\install.ps1'{}", if keep_autostart { "" } else { " -UtanAutostart" }),
                        "  if ($LASTEXITCODE -ne 0) { throw 'Mio Kontroll gick inte att installera.' }".to_owned(),
                    ],
                    Part::System => vec![
                        "  winget upgrade --all --silent --accept-package-agreements --accept-source-agreements".to_owned(),
                        "  if ($LASTEXITCODE -ne 0) { throw 'winget upgrade --all misslyckades.' }".to_owned(),
                    ],
                    // The other parts are not updated from the panel on Windows; `parts` never
                    // offers them here.
                    _ => vec![format!("  throw {}", crate::updates::powershell_quote(&format!("{} går inte att uppdatera på Windows än.", part.title())))],
                },
            );
        }
        if steps.contains(&Part::Panel) {
            lines.push("  Write-Host 'Mio Kontroll är ny. Starta den från Startmenyn.'".to_owned());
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

// ---------------------------------------------------------------- the privileged side

/// `%ProgramFiles%`, where the gateway and Tailscale are installed.
fn program_files() -> PathBuf {
    std::env::var_os("ProgramFiles")
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .unwrap_or_else(|| PathBuf::from(r"C:\Program Files"))
}

/// A program in `%SystemRoot%\System32`, by absolute path, so a service's `PATH` chooses nothing.
fn system32(name: &str) -> PathBuf {
    let root = std::env::var_os("SystemRoot")
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .unwrap_or_else(|| PathBuf::from(r"C:\Windows"));
    root.join("System32").join(name)
}

pub static HINTS: super::Hints = super::Hints {
    gpu_driver: "Installera drivrutinen från nvidia.com/drivers och starta om datorn.",
    tailscale_login: "Öppna Tailscale vid klockan och logga in, och slå på MagicDNS och HTTPS i Tailscales adminpanel.",
    tailscale_missing: "Installera det från tailscale.com/download/windows och logga in.",
};

/// The gateway's installer registers a service, so it needs an elevated window; Pianissimo runs as
/// the user and does not. The panel chooses the key itself, so the gateway's asks for none.
pub fn install_by_hand(unit: crate::command::Unit) -> &'static str {
    match unit {
        crate::command::Unit::Gateway => r"Öppna PowerShell som administratör i Mio-mappen och kör powershell -ExecutionPolicy Bypass -File .\server\install.ps1 -UtanNyckel",
        crate::command::Unit::Transcription => r"Öppna PowerShell i Mio-mappen och kör powershell -ExecutionPolicy Bypass -File .\transcription-server\install.ps1",
    }
}

/// The installer the overview names in a card whose part is missing. On Windows both installers are
/// PowerShell scripts in the repository, run from its root.
pub fn install_command(unit: crate::command::Unit) -> &'static str {
    match unit {
        crate::command::Unit::Gateway => r".\server\install.ps1",
        crate::command::Unit::Transcription => r".\transcription-server\install.ps1",
    }
}

/// The programs the service runs: the gateway comes from `server/install.ps1`, Tailscale from its
/// own installer, and Pianissimo has no Windows model updater (`update-model.sh` is bash), so the
/// panel says that instead of naming a program that is not there.
pub fn programs() -> super::Programs {
    super::Programs {
        gateway: program_files().join("Mio").join("mio-gateway").join("mio-gateway.exe"),
        tailscale: program_files().join("Tailscale").join("tailscale.exe"),
        update_model: None,
    }
}

/// The gateway's binary, as `server/install.ps1` left it; `None` until it has run.
pub fn gateway_program() -> Option<PathBuf> {
    let program = programs().gateway;
    program.is_file().then_some(program)
}

/// Where the service's `MIO_BACKUP_DIRECTORY` puts the nightly backups: the gateway's state folder,
/// which `server/install.ps1` creates under `%ProgramData%` and keeps to the service account.
pub fn backup_directory() -> Option<String> {
    Some(format!("{}\\", program_data()?.join("mio-gateway").join("backups").display()))
}

/// The task `transcription-server/install.ps1` runs Pianissimo as: a scheduled task, not a service,
/// so it is started and stopped with `schtasks.exe` instead of the service control manager.
const PIANISSIMO_TASK: &str = "Mio Pianissimo";

/// The port Pianissimo listens on (`run-service.ps1`).
const PIANISSIMO_PORT: u16 = 8765;

/// `sc.exe` has no restart verb, so a restart is a stop followed by a start. Both programs return as
/// soon as the request is taken, and a start is refused while the service is still stopping, so each
/// run says which state it must reach first (MIO-123).
pub fn unit_runs(action: crate::command::UnitAction, unit: crate::command::Unit) -> Vec<super::ProgramRun> {
    use super::{Goal, ProgramRun};
    use crate::command::{Unit, UnitAction};
    let start = || match unit {
        Unit::Gateway => (system32("sc.exe"), vec!["start", service_name(unit)]),
        Unit::Transcription => (system32("schtasks.exe"), vec!["/Run", "/TN", PIANISSIMO_TASK]),
    };
    let stop = || match unit {
        Unit::Gateway => (system32("sc.exe"), vec!["stop", service_name(unit)]),
        Unit::Transcription => (system32("schtasks.exe"), vec!["/End", "/TN", PIANISSIMO_TASK]),
    };
    let run = |(program, arguments), goal| ProgramRun { program, arguments, goal: Some(goal) };
    match action {
        UnitAction::Start => vec![run(start(), Goal::Running(unit))],
        UnitAction::Stop => vec![run(stop(), Goal::Stopped(unit))],
        UnitAction::Restart => vec![run(stop(), Goal::Stopped(unit)), run(start(), Goal::Running(unit))],
    }
}

/// The unit's own state, except that Pianissimo counts as stopping for as long as its port is
/// taken: the task can have ended while the server it started still holds the port, and a new one
/// could then not listen. A port that cannot be checked leaves the state unknown.
pub fn settled_state(unit: crate::command::Unit) -> UnitState {
    match unit {
        crate::command::Unit::Gateway => query(service_name(unit)),
        crate::command::Unit::Transcription => match scheduled_task(PIANISSIMO_TASK) {
            UnitState::Running => UnitState::Running,
            state => match listening_pids(PIANISSIMO_PORT) {
                Some(pids) if pids.is_empty() => state,
                Some(_) => UnitState::Stopping,
                None => UnitState::Unknown,
            },
        },
    }
}

/// Windows has no timer that runs Pianissimo's updater at night: there is no updater to run.
pub fn timer_runs(_on: bool) -> Option<Vec<super::ProgramRun>> {
    None
}

/// Why a command that only the Linux installers provide cannot run here.
pub fn unavailable(command: super::Unavailable) -> &'static str {
    match command {
        super::Unavailable::UpdateModel => {
            "Pianissimo har ingen modelluppdatering på Windows: uppdatera med transcription-server/install.ps1."
        }
        super::Unavailable::UpdateTimer => {
            "Nattuppdateringen finns inte på Windows. Modellen uppdateras när du kör transcription-server/install.ps1."
        }
    }
}

/// Where `control/install.ps1 -Tjanst` registers the service. A pipe that is not there is either a
/// service that was never installed or one that is stopped, and the two have different fixes.
pub fn helper_missing() -> &'static str {
    "Mio Kontrolls tjänst är inte installerad eller inte startad. Kör control/install.ps1 -Tjanst i en PowerShell som administratör om den aldrig installerats, annars sc.exe start mio-control-service."
}

/// What to tell the user when one of the two settings files is missing: Windows installs them with
/// the PowerShell scripts, from a shell that has to be elevated.
pub fn not_installed(file: crate::settings::SettingsFile) -> &'static str {
    match file {
        crate::settings::SettingsFile::Gateway => {
            "AI-gatewayen är inte installerad. Kör server/install.ps1 i en PowerShell som administratör först."
        }
        crate::settings::SettingsFile::Transcription => {
            "Pianissimo är inte installerat. Kör transcription-server/install.ps1 i en PowerShell som administratör först."
        }
    }
}

// ---------------------------------------------------------------- administrator rights

pub struct ControlService;

pub static ELEVATION: ControlService = ControlService;

impl crate::platform::Elevation for ControlService {
    /// Runs `command` through the service that already has the rights, over `\\.\pipe\mio-control`;
    /// the payload travels in the pipe and never in argv. [`crate::pipe`] documents the framing,
    /// which both ends share, and refuses a caller the service did not expect.
    fn run(&self, command: &crate::command::Command, stdin: Option<&[u8]>) -> Result<Vec<u8>, crate::helper_client::HelperError> {
        crate::pipe::call(command, stdin)
    }
}

// ---------------------------------------------------------------- the socket table

pub struct ServiceSid;

pub static PORT_OWNER: ServiceSid = ServiceSid;

impl PortOwner for ServiceSid {
    /// Whether `port` is listened on, and only by the process that runs as `account`.
    ///
    /// The Windows counterpart of reading `/proc/net/tcp` and `/etc/passwd`: `GetExtendedTcpTable`
    /// names the listening process, and that process's token names its account. A port it cannot
    /// check answers `false`, because a `true` hands a service's token to whatever is listening.
    fn port_owned_by(&self, port: u16, account: &str) -> bool {
        let Some(expected) = account_sid(account) else { return false };
        // A table that could not be read is not an empty one: without both address families there is
        // no answer, and no answer is "no".
        let Some(listeners) = listening_pids(port) else { return false };
        !listeners.is_empty() && listeners.iter().all(|pid| process_sid(*pid).as_deref() == Some(expected.as_slice()))
    }
}

/// The SID of `account`. A Mio service runs as the virtual account `NT SERVICE\<name>` on Windows,
/// so that name is tried first; the plain name covers a computer where the account is a user. A SID
/// in text form is taken as it is: Pianissimo runs as the user, whom the service knows by SID only.
fn account_sid(account: &str) -> Option<Vec<u8>> {
    if account.starts_with("S-1-") {
        return sid_from_text(account);
    }
    lookup_sid(&format!("NT SERVICE\\{account}")).or_else(|| lookup_sid(account))
}

/// A SID in text form (`S-1-5-21-…`) as its binary form.
fn sid_from_text(text: &str) -> Option<Vec<u8>> {
    let text = wide(text);
    let mut sid: PSID = std::ptr::null_mut();
    // SAFETY: the string outlives the call; the SID it allocates is copied, then freed once.
    unsafe {
        if ConvertStringSidToSidW(text.as_ptr(), &mut sid) == 0 || sid.is_null() {
            return None;
        }
        let bytes = std::slice::from_raw_parts(sid.cast::<u8>(), GetLengthSid(sid) as usize).to_vec();
        LocalFree(sid);
        Some(bytes)
    }
}

/// One account name as a SID in binary form, or `None` when this computer does not know the name.
fn lookup_sid(name: &str) -> Option<Vec<u8>> {
    let name = wide(name);
    let (mut size, mut domain_size, mut kind) = (0u32, 0u32, 0i32);
    // SAFETY: a null SID buffer with a zero size asks for the length only. The second call below
    // fills buffers of exactly the sizes this one reported.
    unsafe {
        LookupAccountNameW(std::ptr::null(), name.as_ptr(), std::ptr::null_mut(), &mut size, std::ptr::null_mut(), &mut domain_size, &mut kind);
    }
    if size == 0 {
        return None;
    }
    let mut sid = vec![0u8; size as usize];
    let mut domain = vec![0u16; domain_size as usize];
    // SAFETY: `sid` and `domain` are as large as the sizes the call above wrote.
    let found = unsafe {
        LookupAccountNameW(std::ptr::null(), name.as_ptr(), sid.as_mut_ptr().cast(), &mut size, domain.as_mut_ptr(), &mut domain_size, &mut kind)
    };
    // A SID is at least 8 bytes: revision, sub-authority count and the identifier authority.
    (found != 0 && size >= 8).then(|| {
        sid.truncate(size as usize);
        sid
    })
}

/// The processes listening on `port`, over IPv4 and IPv6, from the kernel's own table. `None` when
/// either family could not be read, because half a table cannot answer for the port.
fn listening_pids(port: u16) -> Option<Vec<u32>> {
    let mut pids = tcp_table(AF_INET as u32, port)?;
    pids.extend(tcp_table(AF_INET6 as u32, port)?);
    Some(pids)
}

/// One address family's listening sockets, asking the table for its size first.
fn tcp_table(family: u32, port: u16) -> Option<Vec<u32>> {
    let mut size = 0u32;
    // SAFETY: a null buffer asks for the size the table needs and writes nothing else.
    let asked = unsafe { GetExtendedTcpTable(std::ptr::null_mut(), &mut size, 0, family, TCP_TABLE_OWNER_PID_LISTENER, 0) };
    if asked != ERROR_INSUFFICIENT_BUFFER || size == 0 {
        return None;
    }
    let mut buffer = vec![0u8; size as usize];
    // SAFETY: the buffer is as large as the call above said the table needs.
    let filled = unsafe { GetExtendedTcpTable(buffer.as_mut_ptr().cast(), &mut size, 0, family, TCP_TABLE_OWNER_PID_LISTENER, 0) };
    if filled != 0 {
        return None;
    }
    if family == AF_INET as u32 {
        Some(
            rows::<MIB_TCPROW_OWNER_PID>(&buffer)
                .into_iter()
                .filter(|row| local_port(row.dwLocalPort) == port)
                .map(|row| row.dwOwningPid)
                .collect(),
        )
    } else {
        Some(
            rows::<MIB_TCP6ROW_OWNER_PID>(&buffer)
                .into_iter()
                .filter(|row| local_port(row.dwLocalPort) == port)
                .map(|row| row.dwOwningPid)
                .collect(),
        )
    }
}

/// The rows of a `MIB_*TABLE_OWNER_PID`: a count of `u32`, then that many rows. The buffer is not
/// aligned for the rows, so each one is read out of place rather than borrowed.
fn rows<T: Copy>(buffer: &[u8]) -> Vec<T> {
    let Some(count) = buffer.get(..4).and_then(|head| head.try_into().ok()).map(u32::from_ne_bytes) else {
        return Vec::new();
    };
    let size = std::mem::size_of::<T>();
    let mut found = Vec::with_capacity(count as usize);
    for index in 0..count as usize {
        let Some(row) = buffer.get(4 + index * size..4 + (index + 1) * size) else { break };
        // SAFETY: `row` is exactly one row, read as bytes, with the alignment the read allows.
        found.push(unsafe { std::ptr::read_unaligned(row.as_ptr().cast::<T>()) });
    }
    found
}

/// The port in a TCP row's `dwLocalPort`, which the kernel stores in network byte order in the low
/// half of the word.
fn local_port(field: u32) -> u16 {
    (field as u16).to_be()
}

/// The session this process belongs to. Services and scheduled tasks run in session 0, where nobody
/// is signed in, and that is the session the pipe refuses: a process there is not a person at the
/// keyboard, so it is not served even when its token carries the user's SID.
///
/// Only the pipe's test asks: the guard itself reads the client's session from the pipe handle.
#[cfg(test)]
pub(crate) fn current_session() -> Option<u32> {
    use windows_sys::Win32::System::RemoteDesktop::ProcessIdToSessionId;
    use windows_sys::Win32::System::Threading::GetCurrentProcessId;

    let mut session = 0u32;
    // SAFETY: writes one `u32` into a local that outlives the call.
    (unsafe { ProcessIdToSessionId(GetCurrentProcessId(), &mut session) } != 0).then_some(session)
}

/// The user of `pid`'s token, as a SID in binary form. Most processes cannot be asked, and then
/// there is no answer to compare, which is not the same as "it is the service".
fn process_sid(pid: u32) -> Option<Vec<u8>> {
    with_process_sid(pid, sid_bytes)
}

/// The user of `pid`'s token in its text form (`S-1-5-21-…`), which is the form the service's own
/// `--anvandare` argument is in, so the two can be compared without copying a SID around.
pub(crate) fn process_sid_text(pid: u32) -> Option<String> {
    with_process_sid(pid, |sid, _| sid_text(sid))
}

/// The image file `pid` was started from, as an absolute Win32 path. A process cannot choose its
/// own image path, so this names the binary that is actually running — which is what the pipe's
/// client check compares with the panel path the installer registered. `None` when the process
/// cannot be asked, which the check reads as a refusal, not as a match.
pub(crate) fn process_image_path(pid: u32) -> Option<PathBuf> {
    // SAFETY: the process handle is closed on every path, and each buffer outlives its call.
    unsafe {
        let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if process.is_null() {
            return None;
        }
        // A path can be longer than MAX_PATH, so the buffer grows until the call fits.
        let mut capacity = 260u32;
        loop {
            let mut buffer = vec![0u16; capacity as usize];
            let mut size = capacity;
            let asked = QueryFullProcessImageNameW(process, 0, buffer.as_mut_ptr(), &mut size);
            if asked != 0 {
                CloseHandle(process);
                buffer.truncate(size as usize);
                return Some(PathBuf::from(std::ffi::OsString::from_wide(&buffer)));
            }
            let error = GetLastError();
            if error != ERROR_INSUFFICIENT_BUFFER || capacity >= 32_768 {
                CloseHandle(process);
                return None;
            }
            capacity *= 2;
        }
    }
}

/// `text` read by Windows as a SID and written back out by Windows, which is the only form an
/// access list may be built from: an argument that is not a SID has no answer here, and neither has
/// one carrying anything besides a SID. `--anvandare "S-1-5-21-…)(A;;FA;;;WD"` is refused, where a
/// prefix check would have let it add an entry for Everyone.
pub(crate) fn canonical_sid(text: &str) -> Option<String> {
    let text = wide(text);
    let mut sid: PSID = std::ptr::null_mut();
    // SAFETY: the string outlives the call, and the SID it allocates is freed once below.
    unsafe {
        if ConvertStringSidToSidW(text.as_ptr(), &mut sid) == 0 || sid.is_null() {
            return None;
        }
        let canonical = sid_text(sid);
        LocalFree(sid);
        canonical
    }
}

/// The SID of whoever runs this process, in text form: what `control/install.ps1 -Tjanst` puts on
/// the service's command line, and what the pipe's access list names. The test of the pipe needs
/// the same value the installer would write.
#[cfg(test)]
pub(crate) fn current_user_sid() -> Option<String> {
    process_sid_text(std::process::id())
}

/// Runs `ask` on the SID of `pid`'s token, inside the buffer that owns it. Every handle opened here
/// is closed before it returns, so `ask` never sees one.
fn with_process_sid<T>(pid: u32, ask: impl FnOnce(PSID, &[u8]) -> Option<T>) -> Option<T> {
    // SAFETY: the token and process handles are closed on every path, and `ask` runs while the
    // buffer the SID points into is still alive.
    unsafe {
        let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if process.is_null() {
            return None;
        }
        let mut token = std::ptr::null_mut();
        let opened = OpenProcessToken(process, TOKEN_QUERY, &mut token);
        CloseHandle(process);
        if opened == 0 {
            return None;
        }
        let mut size = 0u32;
        // A null buffer asks for the size of the token's user answer.
        GetTokenInformation(token, TokenUser, std::ptr::null_mut(), 0, &mut size);
        let mut buffer = vec![0u8; size as usize];
        let asked = GetTokenInformation(token, TokenUser, buffer.as_mut_ptr().cast(), size, &mut size);
        CloseHandle(token);
        if asked == 0 || size == 0 {
            return None;
        }
        let user: TOKEN_USER = std::ptr::read_unaligned(buffer.as_ptr().cast::<TOKEN_USER>());
        ask(user.User.Sid, &buffer)
    }
}

/// A copy of the SID at `sid`, which points into `buffer`, or `None` when it does not.
fn sid_bytes(sid: PSID, buffer: &[u8]) -> Option<Vec<u8>> {
    if sid.is_null() {
        return None;
    }
    // SAFETY: the SID points into `buffer`, which outlives this call.
    let length = unsafe { GetLengthSid(sid) } as usize;
    let start = (sid as usize).checked_sub(buffer.as_ptr() as usize)?;
    buffer.get(start..start.checked_add(length)?).map(<[u8]>::to_vec)
}

/// A SID in the text form Windows' own tools print: `S-1-5-21-…`.
fn sid_text(sid: PSID) -> Option<String> {
    if sid.is_null() {
        return None;
    }
    let mut text = std::ptr::null_mut();
    // SAFETY: the SID is valid, and the string the call allocates is freed once below.
    unsafe {
        if ConvertSidToStringSidW(sid, &mut text) == 0 || text.is_null() {
            return None;
        }
        let owned = std::ffi::OsString::from_wide(std::slice::from_raw_parts(text, length_of(text)));
        LocalFree(text.cast());
        owned.into_string().ok()
    }
}

/// How many UTF-16 units a NUL-terminated string has, not counting the terminator.
///
/// # Safety
///
/// `text` must point at a NUL-terminated UTF-16 string.
unsafe fn length_of(text: *const u16) -> usize {
    let mut length = 0;
    // SAFETY: the caller guarantees the terminator, which is what ends the loop.
    unsafe {
        while *text.add(length) != 0 {
            length += 1;
        }
    }
    length
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_missing_log_names_the_file_that_unit_really_writes() {
        let path = Path::new(r"C:\ProgramData\Mio\logs\x.log");
        let pianissimo = missing_log(LogUnit::Pianissimo, path);
        assert!(pianissimo.ends_with(r"Mio\state\service.log"), "{pianissimo}");
        let gateway = missing_log(LogUnit::Gateway, path);
        assert!(gateway.starts_with("Ingen loggfil finns. AI-gatewayen skriver ingen logg"), "{gateway}");
        assert!(gateway.contains("x.log"));
    }

    /// The guard against a real listener and a real token: this computer's own user listens on a
    /// port this test just bound.
    #[test]
    fn a_real_listener_is_owned_by_whoever_bound_it() {
        let Ok(name) = std::env::var("USERNAME") else { return };
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        assert!(PORT_OWNER.port_owned_by(port, &name), "{name} listens on {port}");
        assert!(!PORT_OWNER.port_owned_by(port, "no-such-account-for-mio"));
        // A name nobody has never owns anything, and neither does a wrong case of a real one.
        assert!(!PORT_OWNER.port_owned_by(port, &format!("{name}x")));
        // Pianissimo's owner is given as a SID, and another SID or a broken one is refused.
        let sid = current_user_sid().unwrap();
        assert!(PORT_OWNER.port_owned_by(port, &sid), "{sid} listens on {port}");
        assert!(!PORT_OWNER.port_owned_by(port, "S-1-5-18"));
        assert!(!PORT_OWNER.port_owned_by(port, "S-1-inte-en-sid"));
    }

    #[test]
    fn a_silent_port_is_told_apart_from_one_somebody_else_took() {
        use crate::{http::HttpError, privileged::real_http};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        assert_eq!(real_http(port, "/health", Some("token"), "S-1-5-18").unwrap_err(), HttpError::Untrusted);
        drop(listener);
        assert_eq!(real_http(port, "/health", Some("token"), "S-1-5-18").unwrap_err(), HttpError::Refused);
        // Taken over IPv6 alone is taken too.
        if let Ok(listener) = std::net::TcpListener::bind("[::1]:0") {
            let port = listener.local_addr().unwrap().port();
            assert_eq!(real_http(port, "/health", Some("token"), "S-1-5-18").unwrap_err(), HttpError::Untrusted);
        }
    }

    /// Both address families are read, and `dwLocalPort` is network-ordered in an IPv6 row as in an
    /// IPv4 one. A listener on `::1` alone is the case that shows a wrong byte order there: no IPv4
    /// row could hide the mistake, so the port would read as free while something held it.
    #[test]
    fn a_listener_on_ipv6_only_is_owned_too() {
        let Ok(name) = std::env::var("USERNAME") else { return };
        // Not a soft skip like the two tests above: a host that cannot bind `::1` cannot answer the
        // question this test asks, and a quiet pass there would leave the byte order unproven.
        let listener = std::net::TcpListener::bind("[::1]:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        assert!(PORT_OWNER.port_owned_by(port, &name), "{name} listens on [::1]:{port}");
    }

    #[test]
    fn a_port_nobody_listens_on_is_never_owned() {
        // Bound and released, so the port is as free as a test can make it.
        let port = std::net::TcpListener::bind("127.0.0.1:0").map(|listener| listener.local_addr().unwrap().port()).unwrap();
        let name = std::env::var("USERNAME").unwrap_or_default();
        assert!(!PORT_OWNER.port_owned_by(port, &name));
    }

    #[test]
    fn an_account_this_computer_does_not_know_never_owns_a_port() {
        assert!(lookup_sid("SYSTEM").is_some());
        assert_eq!(lookup_sid("no-such-account-for-mio"), None);
        assert_eq!(account_sid("no-such-account-for-mio"), None);
        // `NT SERVICE\<name>` is what the service control manager makes, and a name without the
        // service does not resolve; the plain name is then tried instead of answering at random.
        assert_eq!(lookup_sid("NT SERVICE\\no-such-account-for-mio"), None);
    }

    /// The words `schtasks` prints, mapped to the state the card and the dot draw. A word from a
    /// Windows in another UI language is not a state this may claim, so it answers `Unknown`.
    #[test]
    fn a_scheduled_task_reads_as_the_state_schtasks_reports() {
        use std::os::windows::process::ExitStatusExt as _;

        let answered = |code: u32, stdout: &str| std::process::Output {
            status: std::process::ExitStatus::from_raw(code),
            stdout: stdout.as_bytes().to_vec(),
            stderr: Vec::new(),
        };
        let line = |word: &str| format!("\"\\Mio Pianissimo\",\"08/12/2026 23:59:00\",\"{word}\"\r\n");
        assert_eq!(task_state(&answered(0, &line("Running"))), UnitState::Running);
        assert_eq!(task_state(&answered(0, &line("Ready"))), UnitState::Stopped);
        assert_eq!(task_state(&answered(0, &line("Disabled"))), UnitState::Stopped);
        assert_eq!(task_state(&answered(0, &line("Queued"))), UnitState::Starting);
        // The Swedish words the scheduler prints on a Swedish Windows, and a language whose words
        // are not in the table: a guess in either direction is what this must not do.
        assert_eq!(task_state(&answered(0, &line("Körs"))), UnitState::Running);
        assert_eq!(task_state(&answered(0, &line("Klar"))), UnitState::Stopped);
        assert_eq!(task_state(&answered(0, &line("Inaktiverad"))), UnitState::Stopped);
        assert_eq!(task_state(&answered(0, &line("Bereit"))), UnitState::Unknown);
        // No such task: exit status 1 and nothing on stdout. Any other failure is unanswered, and so
        // is a success with no status field.
        assert_eq!(task_state(&answered(1, "")), UnitState::NotInstalled);
        assert_eq!(task_state(&answered(2, "")), UnitState::Unknown);
        assert_eq!(task_state(&answered(0, "\r\n")), UnitState::Unknown);
    }

    /// The real query, for a task no Mio installer makes: `schtasks.exe` is found, it answers that
    /// the task is missing, and the panel says "not installed" rather than "unknown".
    #[test]
    fn a_task_mio_never_installs_reads_as_not_installed() {
        assert_eq!(scheduled_task("no-such-task-for-mio"), UnitState::NotInstalled);
    }

    /// The image check's own foundation: this process's image path is the binary it runs, and a
    /// process that cannot be asked answers nothing rather than a guess.
    #[test]
    fn a_process_image_path_is_the_binary_that_runs() {
        let own = std::env::current_exe().expect("this binary's path");
        let found = process_image_path(std::process::id()).expect("own image path");
        // current_exe may carry a \\?\ prefix that QueryFullProcessImageNameW does not, and Windows
        // paths compare without case, so both are folded the same way here.
        let fold = |path: &Path| path.to_string_lossy().trim_start_matches("\\\\?\\").to_lowercase();
        assert_eq!(fold(&found), fold(&own));
        // u32::MAX is not a multiple of four, so Windows can never hand it out as a process id.
        assert_eq!(process_image_path(u32::MAX), None);
    }
}
