//! What the privileged side does for each command, shared by both entry points: Linux's
//! `mio-control-helper`, which `pkexec` starts as root, and Windows's `mio-control-service`, which
//! the service control manager starts as SYSTEM and the panel reaches over `\\.\pipe\mio-control`.
//! Both call [`execute`], so a command means the same thing on either platform.
//!
//! The rules are the helper's, and they hold whichever program calls this:
//!
//! - commands come only from [`Command::parse`]: no paths, program names or shell words from the
//!   panel;
//! - secrets arrive on stdin and are never printed, logged or put in argv or the environment;
//! - files are written atomically with a `.bak` copy, keeping their owner and mode;
//! - the gateway checks its own file (`mio-gateway kontrollera-konfiguration`) before it is written.
//!
//! Programs and HTTP go through [`System`] so the tests can run against a temporary root and fake
//! programs. What differs between the platforms is behind [`crate::platform`]: where the programs
//! are, which folder the settings files sit below, and what starts and stops a unit.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use crate::ai_settings::key_fingerprint;
use crate::atomic::write_atomic;
use crate::command::{Command, PROVIDER_IDS, Unit};
use crate::env_file::{EnvFile, is_valid_value};
use crate::http::{HttpError, Response};
use crate::platform::{self, Goal, ProgramRun, Programs, Unavailable};
use crate::settings::{
    PROVIDER_SECRET_KEYS, SettingsFile, VOCABULARY_PATH, check_transcription_value, is_secret_key, vocabulary_is_writable,
};
use crate::status::UnitState;
use crate::token::fresh_token;
use serde_json::{Map, Value, json};

/// Largest stdin one command reads: settings, a key, the vocabulary, or a whole request on the
/// Windows pipe.
pub const MAX_INPUT: usize = 256 * 1024;

pub struct Output {
    pub success: bool,
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
}

/// Runs one of the fixed programs above. Arguments are separate words, never a shell line.
pub trait Runner {
    fn run(&self, program: &Path, arguments: &[&str], stdin: Option<&[u8]>) -> std::io::Result<Output>;

    /// How far a stop or a start has come, for the programs that answer before it is done.
    fn unit_state(&self, unit: Unit) -> UnitState;
}

/// How long a service gets to stop or start. The panel waits longer than both together.
const SETTLE_WAIT: Duration = Duration::from_secs(30);
const SETTLE_POLL: Duration = Duration::from_millis(200);

/// Loopback HTTP GET: `(port, path, bearer, account)`. The bearer token goes only to a port that
/// `account` alone listens on.
pub type HttpGet<'a> = &'a dyn Fn(u16, &str, Option<&str>, &str) -> Result<Response, HttpError>;

pub struct System<'a> {
    /// `/` on Linux and `%ProgramData%` on Windows in production; a temporary directory in tests.
    pub root: PathBuf,
    /// The programs this computer runs, by absolute path.
    pub programs: Programs,
    pub runner: &'a dyn Runner,
    pub http: HttpGet<'a>,
    /// Who may listen on Pianissimo's port: its service account on Linux. On Windows it runs as the
    /// user, so there this is the SID the service was installed for (MIO-117).
    pub pianissimo_account: String,
}

/// The real system: programs run with a clean environment and no stdin unless given.
pub struct SystemRunner;

impl Runner for SystemRunner {
    fn run(&self, program: &Path, arguments: &[&str], stdin: Option<&[u8]>) -> std::io::Result<Output> {
        use std::io::Write as _;
        use std::process::Stdio;
        let mut command = std::process::Command::new(program);
        command.args(arguments).env_clear();
        for (name, value) in environment() {
            command.env(name, value);
        }
        let mut child = command
            .stdin(if stdin.is_some() { Stdio::piped() } else { Stdio::null() })
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()?;
        if let (Some(input), Some(mut pipe)) = (stdin, child.stdin.take()) {
            pipe.write_all(input)?;
        }
        let output = child.wait_with_output()?;
        Ok(Output { success: output.status.success(), stdout: output.stdout, stderr: output.stderr })
    }

    fn unit_state(&self, unit: Unit) -> UnitState {
        platform::settled_state(unit)
    }
}

/// The environment a privileged program gets: nothing from whoever called the helper, only what a
/// program needs to start. On Windows that is `SystemRoot`, which the loader and `sc.exe` read.
fn environment() -> Vec<(&'static str, String)> {
    #[cfg(unix)]
    {
        vec![("PATH", "/usr/local/sbin:/usr/local/bin:/usr/bin".to_owned()), ("LANG", "C.UTF-8".to_owned())]
    }
    #[cfg(windows)]
    {
        let root = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".to_owned());
        vec![
            ("SystemRoot", root.clone()),
            ("windir", root.clone()),
            ("PATH", format!("{root}\\System32;{root}")),
        ]
    }
}

/// The production HTTP answer. The status group needs no password on Linux, so without the port
/// check a program running as the user could listen on a stopped service's port and receive its
/// token.
pub fn real_http(port: u16, path: &str, bearer: Option<&str>, account: &str) -> Result<Response, HttpError> {
    if bearer.is_some() && !platform::port_owner().port_owned_by(port, account) {
        // Nobody listens yet while a model loads; only an answering port belongs to someone else.
        let taken = [std::net::IpAddr::from(std::net::Ipv4Addr::LOCALHOST), std::net::Ipv6Addr::LOCALHOST.into()]
            .into_iter()
            .any(|host| std::net::TcpStream::connect_timeout(&(host, port).into(), Duration::from_secs(1)).is_ok());
        if !taken {
            return Err(HttpError::Refused);
        }
        // The right program may have opened its port between the two checks.
        if !platform::port_owner().port_owned_by(port, account) {
            return Err(HttpError::Untrusted);
        }
    }
    crate::http::get(port, path, bearer, Duration::from_secs(5))
}

type Answer = Result<Vec<u8>, String>;

impl System<'_> {
    fn path(&self, relative: &str) -> PathBuf {
        self.root.join(relative)
    }

    fn read_env(&self, file: SettingsFile) -> Result<EnvFile, String> {
        match std::fs::read(self.path(file.path())) {
            Ok(bytes) => Ok(EnvFile::parse(&bytes)),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Err(platform::not_installed(file).to_owned()),
            Err(_) => Err("Kunde inte läsa inställningarna.".to_owned()),
        }
    }

    fn write_env(&self, file: SettingsFile, env: &EnvFile) -> Result<(), String> {
        write_atomic(&self.path(file.path()), &env.to_bytes(), 0o600).map_err(|_| "Kunde inte spara inställningarna.".to_owned())
    }

    fn run(&self, program: &Path, arguments: &[&str], stdin: Option<&[u8]>) -> Result<Output, String> {
        self.runner.run(program, arguments, stdin).map_err(|_| format!("Kunde inte köra {}.", short_name(program)))
    }

    /// Asks the installed gateway whether it would start with `contents`. `strict` also requires
    /// every task to have a reviewed model and its provider's key (the panel's lock against
    /// saving an unreviewed pair).
    fn check_gateway(&self, contents: &[u8], strict: bool) -> Result<Value, String> {
        // Only the real system can be asked whether the gateway is installed: a test runs against
        // a temporary root and fake programs, which are never on disk.
        if !self.programs.gateway.exists() && platform::system_root().is_some_and(|root| root == self.root) {
            return Err(platform::not_installed(SettingsFile::Gateway).to_owned());
        }
        let output = self.run(&self.programs.gateway, &["kontrollera-konfiguration"], Some(contents))?;
        let answer: Option<Value> = serde_json::from_slice(&output.stdout).ok();
        if output.success {
            return answer.ok_or_else(|| "Gatewayen gav ett oväntat svar.".to_owned());
        }
        match answer {
            Some(answer) if !strict => Ok(answer),
            Some(_) => Err("Valet saknar en granskad modell eller leverantörens nyckel. Inget sparades.".to_owned()),
            // The gateway's own message names the setting, never its value.
            None => Err(gateway_message(&output.stderr)),
        }
    }
}

fn short_name(program: &Path) -> String {
    program.file_name().map(|name| name.to_string_lossy().into_owned()).unwrap_or_else(|| program.display().to_string())
}

fn gateway_message(stderr: &[u8]) -> String {
    let text = String::from_utf8_lossy(stderr);
    // A gateway installed before 2026-11-17 lacks the check; it must be reinstalled first.
    if text.contains("Okänt kommando") {
        return "Gatewayen på datorn är för gammal för panelen. Kör installeraren för server/ och försök igen. Inget sparades."
            .to_owned();
    }
    let line = text.lines().find(|line| !line.trim().is_empty()).unwrap_or("Gatewayen godkände inte inställningarna.");
    let line = line.strip_prefix("FEL: ").unwrap_or(line);
    format!("Gatewayen godkände inte inställningarna: {line} Inget sparades.")
}

fn json_bytes(value: &Value) -> Vec<u8> {
    let mut bytes = serde_json::to_vec(value).unwrap_or_default();
    bytes.push(b'\n');
    bytes
}

/// A provider key as pasted: one line of printable ASCII without spaces. The length bound is the
/// one the gateway's env file stores (`MAX_VALUE_BYTES`), so a key a provider hands out can be
/// saved; Bedrock's short-lived bearer keys run to a few thousand bytes (MIO-69).
fn provider_key(input: &[u8]) -> Result<String, String> {
    let text = std::str::from_utf8(input).map_err(|_| "Nyckeln måste vara text.".to_owned())?;
    let key = text.strip_suffix('\n').unwrap_or(text);
    let key = key.strip_suffix('\r').unwrap_or(key).trim();
    if key.is_empty() || !key.bytes().all(|byte| byte.is_ascii_graphic()) {
        return Err("Nyckeln ser inte ut som en API-nyckel (en rad utan mellanslag).".to_owned());
    }
    if key.len() > crate::env_file::MAX_VALUE_BYTES {
        return Err("Nyckeln är för lång för att sparas i gatewayens fil.".to_owned());
    }
    Ok(key.to_owned())
}

/// Runs `command`. `Ok` is what the privileged side prints or writes back on success.
pub fn execute(system: &System, command: &Command, stdin: &[u8]) -> Answer {
    match command {
        Command::ReadSettings(file) => read_settings(system, *file),
        Command::ReadGatewayStatus => gateway_status(system),
        Command::ReadPianissimoHealth => pianissimo_health(system),
        Command::ReadVocabulary => match std::fs::read(system.path(VOCABULARY_PATH)) {
            Ok(bytes) => Ok(bytes),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
            Err(_) => Err("Kunde inte läsa ordlistan.".to_owned()),
        },
        Command::WriteSettings(file) => write_settings(system, *file, stdin),
        Command::WriteSecret(key) => {
            let value = provider_key(stdin)?;
            let mut env = system.read_env(SettingsFile::Gateway)?;
            if env.get(SettingsFile::Gateway.token_key()).as_deref() == Some(value.as_str()) {
                return Err("Nyckeln får inte vara samma som gatewayens token.".to_owned());
            }
            env.set(key, &value).map_err(|error| error.to_string())?;
            system.check_gateway(&env.to_bytes(), false)?;
            system.write_env(SettingsFile::Gateway, &env)?;
            Ok(json_bytes(&json!({ "saved": key })))
        }
        Command::RotateToken(file) => {
            let mut env = system.read_env(*file)?;
            let token = fresh_token().map_err(|_| "Kunde inte skapa en slumpad token.".to_owned())?;
            env.set(file.token_key(), &token).map_err(|error| error.to_string())?;
            if *file == SettingsFile::Gateway {
                system.check_gateway(&env.to_bytes(), false)?;
            }
            system.write_env(*file, &env)?;
            Ok(json_bytes(&json!({ "rotated": file.token_key() })))
        }
        Command::WriteVocabulary => {
            let text = vocabulary_is_writable(stdin)?;
            let path = system.path(VOCABULARY_PATH);
            if !path.exists() {
                return Err(platform::not_installed(SettingsFile::Transcription).to_owned());
            }
            write_atomic(&path, text.as_bytes(), 0o640).map_err(|_| "Kunde inte spara ordlistan.".to_owned())?;
            Ok(json_bytes(&json!({ "saved": "ordlista" })))
        }
        Command::Unit(action, unit) => runs_checked(system, &platform::unit_runs(*action, *unit)),
        Command::UpdateTimer(on) => match platform::timer_runs(*on) {
            Some(runs) => runs_checked(system, &runs),
            None => Err(platform::unavailable(Unavailable::UpdateTimer).to_owned()),
        },
        Command::UpdateModel => match &system.programs.update_model {
            Some(program) => run_checked(system, program, &[]),
            None => Err(platform::unavailable(Unavailable::UpdateModel).to_owned()),
        },
        Command::SetupServe => setup_serve(system),
        Command::TrialModel { provider, model } => trial_model(system, provider, model),
        Command::PairingData => pairing_data(system),
    }
}

/// Runs one of the fixed programs and returns what it printed, or what it said when it failed.
fn run_checked(system: &System, program: &Path, arguments: &[&str]) -> Answer {
    let output = system.run(program, arguments, None)?;
    let mut text = output.stdout;
    text.extend_from_slice(&output.stderr);
    if output.success {
        Ok(text)
    } else {
        Err(format!("{} misslyckades: {}", short_name(program), String::from_utf8_lossy(&text).trim()))
    }
}

/// Runs each of `runs` in order and stops at the first that fails. Linux answers a unit action with
/// one call; Windows needs a stop and a start for a restart, and a scheduled task for Pianissimo.
fn runs_checked(system: &System, runs: &[ProgramRun]) -> Answer {
    let mut text = Vec::new();
    for run in runs {
        let arguments: Vec<&str> = run.arguments.clone();
        let output = system.run(&run.program, &arguments, None)?;
        text.extend_from_slice(&output.stdout);
        text.extend_from_slice(&output.stderr);
        if run.goal.map_or(output.success, |goal| reaches(system.runner, goal, output.success)) {
            continue;
        }
        return Err(match run.goal {
            Some(Goal::Stopped(unit)) if output.success => {
                format!("{} stannade inte i tid. Försök igen, eller starta om datorn.", sentence_name(unit))
            }
            Some(Goal::Running(unit)) if output.success => {
                format!("{} startade inte. Se loggen, eller starta om datorn.", sentence_name(unit))
            }
            _ => format!("{} misslyckades:\n{}", short_name(&run.program), String::from_utf8_lossy(&text).trim()),
        });
    }
    Ok(text)
}

fn sentence_name(unit: Unit) -> &'static str {
    match unit {
        Unit::Gateway => "AI-gatewayen",
        Unit::Transcription => "Pianissimo",
    }
}

/// Waits until `goal` is reached. A program that refused (`accepted` is false) is fine when the unit
/// is already there or on its way, for example a stop of a service that is not running.
fn reaches(runner: &dyn Runner, goal: Goal, accepted: bool) -> bool {
    let deadline = Instant::now() + SETTLE_WAIT;
    loop {
        let (unit, there, passing) = match goal {
            Goal::Running(unit) => (unit, [UnitState::Running, UnitState::Running], UnitState::Starting),
            // A service that ended with an error has stopped too.
            Goal::Stopped(unit) => (unit, [UnitState::Stopped, UnitState::Failed], UnitState::Stopping),
        };
        let state = runner.unit_state(unit);
        if there.contains(&state) {
            return true;
        }
        let late = Instant::now() >= deadline;
        // No answer about the state leaves the program's own word. An accepted stop is still in
        // progress when the program answers, so the next step waits as long as it may first.
        if state == UnitState::Unknown && (late || matches!(goal, Goal::Running(_))) {
            return accepted;
        }
        if (!accepted && state != passing) || late {
            return false;
        }
        std::thread::sleep(SETTLE_POLL);
    }
}

fn read_settings(system: &System, file: SettingsFile) -> Answer {
    let env = match system.read_env(file) {
        Ok(env) => env,
        Err(_) if !system.path(file.path()).exists() => return Ok(json_bytes(&json!({ "exists": false }))),
        Err(message) => return Err(message),
    };
    let (mut values, mut secrets) = (Map::new(), Map::new());
    for key in env.keys() {
        let value = env.get(&key).unwrap_or_default();
        if is_secret_key(&key) {
            // Only the fingerprint: the value never leaves the privileged side, and the panel needs
            // the fingerprint to tell which key an approval was made with (MIO-78).
            secrets.insert(key, Value::String(if value.is_empty() { String::new() } else { key_fingerprint(&value) }));
        } else {
            values.insert(key, Value::String(value));
        }
    }
    Ok(json_bytes(&json!({ "exists": true, "values": values, "secrets": secrets })))
}

fn gateway_status(system: &System) -> Answer {
    let env = system.read_env(SettingsFile::Gateway)?;
    let port = env.get("PORT").and_then(|port| port.parse::<u16>().ok()).unwrap_or(8_787);
    let token = env.get(SettingsFile::Gateway.token_key()).unwrap_or_default();
    Ok(http_answer((system.http)(port, "/v2/status", Some(&token), "mio-gateway")))
}

fn http_answer(result: Result<Response, HttpError>) -> Vec<u8> {
    match result {
        Ok(response) => {
            let body: Value = serde_json::from_slice(&response.body).unwrap_or(Value::Null);
            json_bytes(&json!({ "httpStatus": response.status, "body": body }))
        }
        Err(error) => json_bytes(&json!({
            "httpStatus": Value::Null, "error": error.to_string(), "reason": match error {
                HttpError::Refused => "refused",
                HttpError::Untrusted => "untrusted",
                HttpError::TimedOut | HttpError::Invalid => "unreadable",
            }
        })),
    }
}

/// Pianissimo listens on 127.0.0.1:8765 (its systemd unit) and wants its token for `/health`.
fn pianissimo_health(system: &System) -> Answer {
    let env = system.read_env(SettingsFile::Transcription)?;
    let token = env.get(SettingsFile::Transcription.token_key()).unwrap_or_default();
    Ok(http_answer((system.http)(8_765, "/health", Some(&token), &system.pianissimo_account)))
}

/// `{"set": {KEY: value}, "remove": [KEY]}` with keys from the file's writable list only.
fn write_settings(system: &System, file: SettingsFile, stdin: &[u8]) -> Answer {
    let request: Value = serde_json::from_slice(stdin).map_err(|_| "Ogiltig ändring.".to_owned())?;
    let allowed = |key: &str| file.writable_keys().contains(&key);
    let set = request.get("set").and_then(Value::as_object).cloned().unwrap_or_default();
    let remove: Vec<String> = match request.get("remove") {
        None => Vec::new(),
        Some(Value::Array(keys)) => keys.iter().map(|key| key.as_str().map(str::to_owned)).collect::<Option<_>>().ok_or("Ogiltig ändring.")?,
        Some(_) => return Err("Ogiltig ändring.".to_owned()),
    };
    if request.as_object().is_none_or(|object| object.keys().any(|key| key != "set" && key != "remove")) {
        return Err("Ogiltig ändring.".to_owned());
    }
    let mut env = system.read_env(file)?;
    let mut changed = Vec::new();
    for (key, value) in &set {
        let value = value.as_str().ok_or("Ogiltig ändring.")?;
        if !allowed(key) {
            return Err(format!("{key} går inte att ändra från panelen."));
        }
        if !is_valid_value(value) {
            return Err(format!("Ogiltigt värde för {key}."));
        }
        if file == SettingsFile::Transcription {
            check_transcription_value(key, value)?;
        }
        env.set(key, value).map_err(|error| error.to_string())?;
        changed.push(key.clone());
    }
    for key in &remove {
        if !allowed(key) || set.contains_key(key) {
            return Err(format!("{key} går inte att ta bort från panelen."));
        }
        if env.remove(key) {
            changed.push(key.clone());
        }
    }
    let check = match file {
        SettingsFile::Gateway => system.check_gateway(&env.to_bytes(), true)?,
        SettingsFile::Transcription => Value::Null,
    };
    if !changed.is_empty() {
        system.write_env(file, &env)?;
    }
    Ok(json_bytes(&json!({ "changed": changed, "check": check })))
}

/// `tailscale serve` setup: Pianissimo on 443, the gateway on 8443, as the installers do it. Like
/// `transcription-server/install.sh`, it does not replace a 443 mapping that serves something else,
/// and it never turns on funnel.
fn setup_serve(system: &System) -> Answer {
    let gateway_port = system
        .read_env(SettingsFile::Gateway)
        .ok()
        .and_then(|env| env.get("PORT"))
        .and_then(|port| port.parse::<u16>().ok())
        .unwrap_or(8_787);
    let tailscale = &system.programs.tailscale;
    let status = system.run(tailscale, &["serve", "status"], None)?;
    let current = String::from_utf8_lossy(&status.stdout).into_owned();
    let mut output = Vec::new();
    if system.path(SettingsFile::Transcription.path()).exists() {
        if serve_target(&current, 443).is_some_and(|target| target != "http://127.0.0.1:8765") {
            return Err("Tailscale serve används redan för något annat på port 443. Inget ändrades.".to_owned());
        }
        output.extend(run_checked(system, tailscale, &["serve", "--bg", "http://127.0.0.1:8765"])?);
    }
    if system.path(SettingsFile::Gateway.path()).exists() {
        let target = format!("http://127.0.0.1:{gateway_port}");
        output.extend(run_checked(system, tailscale, &["serve", "--bg", "--https=8443", &target])?);
    }
    Ok(output)
}

/// Runs the gateway's trial with the root-only `gateway.env` on stdin. When all three tasks pass
/// and the pair is a candidate, it is added to `MIO_APPROVED_CANDIDATES`, the only way that
/// setting is written (user's choice 2026-11-17: a passed test is the approval).
fn trial_model(system: &System, provider: &str, model: &str) -> Answer {
    let path = system.path(SettingsFile::Gateway.path());
    let contents = std::fs::read(&path).map_err(|_| platform::not_installed(SettingsFile::Gateway).to_owned())?;
    let output = system.run(&system.programs.gateway, &["prova", provider, model], Some(&contents))?;
    if !output.stdout.starts_with(b"{") {
        return Err(gateway_message(&output.stderr));
    }
    if output.success {
        let catalog = system.run(&system.programs.gateway, &["granskade-modeller"], None)?;
        let catalog: Value = serde_json::from_slice(&catalog.stdout).unwrap_or(Value::Null);
        let candidate = catalog.get("candidates").and_then(Value::as_array).is_some_and(|candidates| {
            candidates.iter().any(|entry| entry["provider"] == provider && entry["model"] == model)
        });
        if candidate {
            // `prova` takes time, and the file may change while it runs: a key replaced in Mio
            // Kontroll during the trial must not be overwritten by the snapshot the trial started
            // from. The approval is therefore merged into what the file holds now (MIO-75).
            let current = std::fs::read(&path).map_err(|_| platform::not_installed(SettingsFile::Gateway).to_owned())?;
            let mut env = EnvFile::parse(&current);
            // The approval is bound to the key it was tested with (MIO-78), so replacing the key
            // takes the approval with it. That is the key in the file the trial read, not the one
            // the file may hold now: a key swapped in while `prova` ran was never tested, and
            // approving it would be the hole MIO-78 closes. Without a key nothing is written: the
            // gateway could never match such an entry, and it would only hide that the key is gone.
            let variable = PROVIDER_IDS.iter().zip(PROVIDER_SECRET_KEYS).find(|(id, _)| **id == provider).map(|(_, key)| *key);
            let key = variable.and_then(|variable| EnvFile::parse(&contents).get(variable)).unwrap_or_default();
            if !key.is_empty() {
                let entry = format!("{provider}={model}@{}", key_fingerprint(&key));
                let approved: Vec<String> = env.get("MIO_APPROVED_CANDIDATES").unwrap_or_default()
                    .split(',').map(str::trim).filter(|item| !item.is_empty()).map(str::to_owned).collect();
                if !approved.contains(&entry) {
                    // A passed trial replaces an older approval of the same pair, which was made
                    // with a key that is gone: one entry per pair, and the file says which key the
                    // pair may run with.
                    let base = format!("{provider}={model}");
                    let mut approved: Vec<String> = approved
                        .into_iter()
                        .filter(|item| item.split_once('@').map_or(item.as_str(), |(named, _)| named) != base)
                        .collect();
                    approved.push(entry);
                    env.set("MIO_APPROVED_CANDIDATES", &approved.join(",")).map_err(|error| error.to_string())?;
                    system.check_gateway(&env.to_bytes(), false)?;
                    system.write_env(SettingsFile::Gateway, &env)?;
                }
            }
        }
    }
    // The trial's own answer, passed or not: synthetic text only, no key.
    Ok(output.stdout)
}

/// What `tailscale serve status` proxies the root path of HTTPS `port` to, if anything:
///
/// ```text
/// https://dator.tail1234.ts.net (tailnet only)
/// |-- / proxy http://127.0.0.1:8765
/// ```
pub fn serve_target(status: &str, port: u16) -> Option<String> {
    let mut in_block = false;
    for line in status.lines().map(str::trim) {
        if let Some(rest) = line.strip_prefix("https://") {
            let host = rest.split_whitespace().next().unwrap_or("");
            let block_port = host.rsplit_once(':').and_then(|(_, port)| port.parse::<u16>().ok()).unwrap_or(443);
            in_block = block_port == port;
        } else if in_block && let Some(target) = line.strip_prefix("|-- / proxy ") {
            return Some(target.trim().to_owned());
        } else if line.is_empty() {
            in_block = false;
        }
    }
    None
}

fn pairing_data(system: &System) -> Answer {
    let gateway = std::fs::read(system.path(SettingsFile::Gateway.path()))
        .map_err(|_| platform::not_installed(SettingsFile::Gateway).to_owned())?;
    let mut files = gateway;
    if let Ok(transcription) = std::fs::read(system.path(SettingsFile::Transcription.path())) {
        files.push(b'\n');
        files.extend(transcription);
    }
    let status = system.run(&system.programs.tailscale, &["status", "--json"], None)?;
    if !status.success {
        return Err("Tailscale är inte inloggat.".to_owned());
    }
    let host = system.run(&system.programs.gateway, &["tailscale-host"], Some(&status.stdout))?;
    let host = String::from_utf8_lossy(&host.stdout).trim().to_owned();
    let valid_host = host.split('.').count() >= 2
        && host.split('.').all(|part| !part.is_empty() && part.bytes().all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-'));
    if !valid_host {
        return Err("Hittar inte datorns Tailscale-namn. Är MagicDNS och HTTPS på i Tailscale?".to_owned());
    }
    let payload = system.run(&system.programs.gateway, &["pairing-payload", &host], Some(&files))?;
    if !payload.success {
        return Err("Hittar ingen gatewaytoken. Kör installeraren för server/ först.".to_owned());
    }
    Ok(payload.stdout)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn serve_status_blocks_are_read_per_port() {
        let both = "https://dator.tail1234.ts.net (tailnet only)\n|-- / proxy http://127.0.0.1:8765\n\nhttps://dator.tail1234.ts.net:8443 (tailnet only)\n|-- / proxy http://127.0.0.1:8787\n";
        assert_eq!(serve_target(both, 443).as_deref(), Some("http://127.0.0.1:8765"));
        assert_eq!(serve_target(both, 8443).as_deref(), Some("http://127.0.0.1:8787"));
        assert_eq!(serve_target("No serve config\n", 443), None);
        assert_eq!(serve_target("https://dator.ts.net (tailnet only)\n|-- / proxy http://127.0.0.1:3000\n", 443).as_deref(), Some("http://127.0.0.1:3000"));
    }

    #[test]
    fn a_pasted_key_loses_its_line_end_and_nothing_else() {
        assert_eq!(provider_key(b"gsk_abc123\n").unwrap(), "gsk_abc123");
        assert_eq!(provider_key(b"gsk_abc123\r\n").unwrap(), "gsk_abc123");
        for bad in [&b""[..], b"\n", b"two words", b"\xff", b"line\nbreak"] {
            assert!(provider_key(bad).is_err(), "{bad:?}");
        }
    }
}
