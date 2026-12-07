//! One directory-independent entry point for the steps the PC can run; no deployment or real
//! model requests.
//!
//! Linux is the host the receipt documents: it has uv, Pianissimo's Python, a Swift toolchain with
//! corelibs Foundation and the gateway's Unix file modes. A step this host cannot run is reported
//! SKIPPED with the reason and makes the result PARTIAL, never a pass.

use std::fs::File;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use regex::Regex;
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};

use crate::cli::{Parsed, Spec};
use crate::util::{exit_code, resolve, root, splitlines, swift_executable_name, utc_now_iso, which};

const SPEC: Spec = Spec {
    command: "verify",
    about: "One directory-independent Linux entry point; no deployment or real model requests.",
    flags: &[
        ("--skip-swift", "Run other gates; report a PARTIAL result with Swift SKIPPED."),
        ("--skip-control", "Run other gates; report a PARTIAL result with the control panel SKIPPED."),
        ("--measure-session-store", "Also run the synthetic long-history storage benchmark."),
    ],
    options: &[("--logs-dir", "Output directory; default: a new /tmp/mio-verify-* directory.")],
};

/// Each step gets ten minutes, as before.
const STEP_TIMEOUT: Duration = Duration::from_secs(600);

fn output_text(command: &mut Command) -> Result<String, String> {
    let output = command.output().map_err(|error| error.to_string())?;
    if !output.status.success() {
        return Err(crate::util::check_status(command, output.status).unwrap_err());
    }
    Ok(String::from_utf8_lossy(&output.stdout).trim().to_owned())
}

fn hex(digest: impl AsRef<[u8]>) -> String {
    digest.as_ref().iter().map(|byte| format!("{byte:02x}")).collect()
}

/// A path for a name from `git ls-files -z`, which hands out bytes. Unix takes them as they are;
/// Windows paths are UTF-16, so the name is read as the UTF-8 text git wrote.
#[cfg(unix)]
fn path_from_git(name: &[u8]) -> PathBuf {
    use std::os::unix::ffi::OsStrExt;
    PathBuf::from(std::ffi::OsStr::from_bytes(name))
}

#[cfg(windows)]
fn path_from_git(name: &[u8]) -> PathBuf {
    PathBuf::from(String::from_utf8_lossy(name).into_owned())
}

/// Git provenance plus SHA-256 over every tracked and untracked, not ignored file.
pub fn provenance(root: &Path) -> Result<Map<String, Value>, String> {
    let commit = output_text(Command::new("git").args(["rev-parse", "HEAD"]).current_dir(root))?;
    let status = Command::new("git")
        .args(["status", "--porcelain"])
        .current_dir(root)
        .output()
        .map_err(|error| error.to_string())?;
    if !status.status.success() {
        return Err("git status --porcelain failed".to_owned());
    }
    let files = Command::new("git")
        .args(["ls-files", "--cached", "--others", "--exclude-standard", "-z"])
        .current_dir(root)
        .output()
        .map_err(|error| error.to_string())?;
    if !files.status.success() {
        return Err("git ls-files failed".to_owned());
    }
    let mut names: Vec<&[u8]> = files.stdout.split(|byte| *byte == 0).filter(|name| !name.is_empty()).collect();
    names.sort_unstable();
    names.dedup();
    let mut digest = Sha256::new();
    let mut code_digest = Sha256::new();
    for name in names {
        let path = root.join(path_from_git(name));
        digest.update(name);
        digest.update(b"\0");
        let content = match std::fs::symlink_metadata(&path) {
            Ok(metadata) if metadata.file_type().is_symlink() => {
                let target = std::fs::read_link(&path).map_err(|error| error.to_string())?;
                [b"symlink\0".as_slice(), target.as_os_str().as_encoded_bytes()].concat()
            }
            _ if path.is_file() => std::fs::read(&path).map_err(|error| error.to_string())?,
            _ => b"deleted".to_vec(),
        };
        digest.update(&content);
        digest.update(b"\0");
        let markdown = path
            .extension()
            .is_some_and(|extension| extension.to_string_lossy().to_lowercase() == "md");
        if !markdown {
            code_digest.update(name);
            code_digest.update(b"\0");
            code_digest.update(&content);
            code_digest.update(b"\0");
        }
    }
    let mut receipt = Map::new();
    receipt.insert("baseCommit".into(), Value::from(commit));
    receipt.insert("dirtyWorktree".into(), Value::from(!status.stdout.is_empty()));
    receipt.insert("worktreeSHA256".into(), Value::from(hex(digest.finalize())));
    receipt.insert("codeConfigurationSHA256".into(), Value::from(hex(code_digest.finalize())));
    Ok(receipt)
}

/// `cargo 1.100.0 (…)` → (1, 100, 0).
fn cargo_version(text: &str) -> Option<(u64, u64, u64)> {
    let captures = Regex::new(r"^cargo (\d+)\.(\d+)\.(\d+)").expect("valid pattern").captures(text)?;
    let part = |index: usize| captures[index].parse::<u64>().ok();
    Some((part(1)?, part(2)?, part(3)?))
}

/// The receipt entry for skipped control panel checks (CI runs them in a parallel job).
pub const CONTROL_GATE: &str = "Mio Kontroll (control/)";

/// Lowest Rust the selected gates need: control/ (gpui-kit 0.10) needs 1.92, the gateway 1.88.
pub fn rust_floor(skip_control: bool) -> (u64, u64, u64) {
    if skip_control { (1, 88, 0) } else { (1, 92, 0) }
}

/// The final result line: any skipped gate makes a passing run PARTIAL, never a plain PASS.
pub fn result_label(failed: bool, skip_swift: bool, skip_control: bool) -> &'static str {
    if failed {
        "FAIL"
    } else if skip_swift || skip_control {
        "PARTIAL"
    } else {
        "PASS (Linux synthetic gates)"
    }
}

/// Why each Linux-only step is here; printed with SKIPPED so the receipt says what was not checked.
const PIANISSIMO_REASON: &str = "Pianissimo's test environment (uv, Python 3.12 and NeMo) lives on Linux";
const GATEWAY_REASON: &str = "the gateway builds on Windows too, but its Windows lint and tests run in the Windows CI job";
const CONTROL_REASON: &str = "Mio Kontroll's GPUI build takes longer than a gate step's ten minutes on Windows";
const SWIFT_REASON: &str = "the portable Swift harnesses use corelibs Foundation from Linux or Windows; macOS is covered by Xcode";
const STORE_REASON: &str = "the storage measurement reads process memory on Linux or macOS";

/// What a step needs from the host.
#[derive(Clone, Copy, PartialEq)]
enum Needs {
    Everywhere,
    Linux,
    LinuxOrWindows,
    LinuxOrMacOs,
}

impl Needs {
    /// The reason this host cannot run the step, or `None` when it can.
    fn skipped(self, reason: &'static str) -> Option<&'static str> {
        let here = match self {
            Needs::Everywhere => true,
            Needs::Linux => cfg!(target_os = "linux"),
            Needs::LinuxOrWindows => cfg!(any(target_os = "linux", target_os = "windows")),
            Needs::LinuxOrMacOs => cfg!(any(target_os = "linux", target_os = "macos")),
        };
        (!here).then_some(reason)
    }
}

/// The executable a step runs, so a step that cannot start names the tool it needed.
#[derive(Clone, Copy, PartialEq)]
enum Tool {
    Cargo,
    Uv,
    /// The verifier itself, already running.
    Verifier,
}

struct Step {
    name: &'static str,
    command: Command,
    tool: Tool,
    /// Why this host cannot run the step; a skipped step is never reported as a pass.
    unavailable: Option<&'static str>,
}

fn step(
    name: &'static str,
    tool: Tool,
    program: impl AsRef<std::ffi::OsStr>,
    arguments: &[&std::ffi::OsStr],
    needs: Needs,
    reason: &'static str,
) -> Step {
    let mut command = Command::new(program);
    command.args(arguments);
    Step { name, command, tool, unavailable: needs.skipped(reason) }
}

/// Whether a step of this kind runs at all on this host.
fn runs_here(needs: Needs) -> bool {
    needs.skipped("").is_none()
}

/// Runs one step into its log and returns its exit code; failures to start or a timeout count as 1.
fn run_step(command: &mut Command, log: &Path) -> Result<i32, String> {
    let output = File::create(log).map_err(|error| error.to_string())?;
    let errors = output.try_clone().map_err(|error| error.to_string())?;
    let started = command.stdin(Stdio::null()).stdout(output).stderr(errors).spawn();
    let failure = match started {
        Ok(mut child) => {
            let deadline = Instant::now() + STEP_TIMEOUT;
            loop {
                match child.try_wait() {
                    Ok(Some(status)) => return Ok(exit_code(status)),
                    Ok(None) if Instant::now() >= deadline => {
                        let _ = child.kill();
                        let _ = child.wait();
                        break "TimeoutExpired";
                    }
                    Ok(None) => std::thread::sleep(Duration::from_millis(50)),
                    Err(_) => break "OSError",
                }
            }
        }
        Err(error) => match error.kind() {
            std::io::ErrorKind::NotFound => "FileNotFoundError",
            std::io::ErrorKind::PermissionDenied => "PermissionError",
            _ => "OSError",
        },
    };
    let mut log = std::fs::OpenOptions::new().append(true).open(log).map_err(|error| error.to_string())?;
    write!(log, "\nVerifier process failed: {failure}\n").map_err(|error| error.to_string())?;
    Ok(1)
}

pub fn run(arguments: &[String]) -> u8 {
    let parsed = match Parsed::parse(&SPEC, arguments) {
        Ok(parsed) => parsed,
        Err(code) => return code,
    };
    match gate(
        parsed.flag("--skip-swift"),
        parsed.flag("--skip-control"),
        parsed.option("--logs-dir").map(PathBuf::from),
        parsed.flag("--measure-session-store"),
    ) {
        Ok(code) => code,
        Err(error) => {
            eprintln!("Verification could not run: {error}");
            1
        }
    }
}

fn gate(skip_swift: bool, skip_control: bool, logs_dir: Option<PathBuf>, measure_session_store: bool) -> Result<u8, String> {
    let root = root();
    let logs = match logs_dir {
        Some(directory) => directory,
        None => tempfile::Builder::new()
            .prefix("mio-verify-")
            .tempdir()
            .map_err(|error| error.to_string())?
            .keep(),
    };
    std::fs::create_dir_all(&logs).map_err(|error| error.to_string())?;
    let logs = resolve(&logs);
    let me = std::env::current_exe().map_err(|error| error.to_string())?;
    let transcription = root.join("transcription-server");
    let server = root.join("server/Cargo.toml");
    let tools = root.join("tools/Cargo.toml");
    let control = root.join("control/Cargo.toml");
    let concurrency_log = logs.join("concurrency-diagnostics.log");
    let session_store = logs.join("session-store.json");
    let os = |text: &'static str| std::ffi::OsStr::new(text);
    let mut gates: Vec<Value> = Vec::new();
    let mut steps = vec![
        step("python-lock", Tool::Uv, "uv", &[os("--directory"), transcription.as_os_str(), os("sync"), os("--locked"), os("--extra"), os("test"), os("--python"), os("3.12")], Needs::Linux, PIANISSIMO_REASON),
        step("structure", Tool::Verifier, &me, &[os("project")], Needs::Everywhere, ""),
        step("verification-tools-lint", Tool::Cargo, "cargo", &[os("clippy"), os("--locked"), os("--manifest-path"), tools.as_os_str(), os("--all-targets"), os("--"), os("-D"), os("warnings")], Needs::Everywhere, ""),
        step("verification-tools", Tool::Cargo, "cargo", &[os("test"), os("--locked"), os("--manifest-path"), tools.as_os_str()], Needs::Everywhere, ""),
        step("gateway-lint", Tool::Cargo, "cargo", &[os("clippy"), os("--locked"), os("--manifest-path"), server.as_os_str(), os("--all-targets"), os("--"), os("-D"), os("warnings")], Needs::Linux, GATEWAY_REASON),
        step("gateway-tests", Tool::Cargo, "cargo", &[os("test"), os("--locked"), os("--manifest-path"), server.as_os_str()], Needs::Linux, GATEWAY_REASON),
    ];
    if !skip_control {
        // The control panel's core, root helper and GPUI app; GPUI tests run headless.
        steps.push(step("control-lint", Tool::Cargo, "cargo", &[os("clippy"), os("--locked"), os("--manifest-path"), control.as_os_str(), os("--workspace"), os("--all-targets"), os("--"), os("-D"), os("warnings")], Needs::Linux, CONTROL_REASON));
        steps.push(step("control-tests", Tool::Cargo, "cargo", &[os("test"), os("--locked"), os("--manifest-path"), control.as_os_str(), os("--workspace")], Needs::Linux, CONTROL_REASON));
    } else {
        gates.push(json!({"gate": CONTROL_GATE, "result": "SKIPPED"}));
    }
    steps.push(step("transcription-fake", Tool::Uv, "uv", &[os("--directory"), transcription.as_os_str(), os("run"), os("--no-sync"), os("python"), os("-m"), os("pytest"), os("tests")], Needs::Linux, PIANISSIMO_REASON));
    if !skip_swift {
        steps.push(step("swift-core", Tool::Verifier, &me, &[os("swift-core")], Needs::LinuxOrWindows, SWIFT_REASON));
        steps.push(step("capture-recovery", Tool::Verifier, &me, &[os("capture-recovery")], Needs::LinuxOrWindows, SWIFT_REASON));
        steps.push(step("concurrency-portable", Tool::Verifier, &me, &[os("concurrency"), os("--log"), concurrency_log.as_os_str()], Needs::LinuxOrWindows, SWIFT_REASON));
    } else {
        gates.push(json!({"gate": "Swift core/capture/concurrency", "result": "SKIPPED"}));
    }
    if measure_session_store {
        steps.push(step("session-store", Tool::Verifier, &me, &[os("session-store"), os("--output"), session_store.as_os_str()], Needs::LinuxOrMacOs, STORE_REASON));
    }
    // Only the steps this host runs decide which executables must exist, and which Rust the
    // selected crates need; a missing tool is named instead of failing somewhere inside a step.
    let tool_runs = |tool: Tool| steps.iter().any(|step| step.tool == tool && step.unavailable.is_none());
    let control_here = !skip_control && runs_here(Needs::Linux);
    let mut required = Vec::new();
    if tool_runs(Tool::Cargo) {
        required.push("cargo".to_owned());
    }
    if tool_runs(Tool::Uv) {
        required.push("uv".to_owned());
    }
    // Provenance reads git in every gate, so git is required even when no step shells out to it.
    required.push("git".to_owned());
    // The Swift steps, and the storage measurement that compiles Swift itself, need the compiler.
    // Naming it here gives "required executables missing: swiftc" instead of a step that fails with
    // what looks like a test error.
    let swift_steps_run = !skip_swift && runs_here(Needs::LinuxOrWindows);
    let measures_with_swift = measure_session_store && runs_here(Needs::LinuxOrMacOs);
    if swift_steps_run || measures_with_swift {
        required.push(swift_executable_name());
    }
    let missing: Vec<String> = required.into_iter().filter(|name| which(name).is_none()).collect();
    if !missing.is_empty() {
        println!("UNAVAILABLE: required executables missing: {}", missing.join(", "));
        return Ok(2);
    }
    let rust_version = output_text(Command::new("cargo").arg("--version"))?;
    if cargo_version(&rust_version).is_none_or(|version| version < (1, 88, 0)) {
        println!("UNAVAILABLE: {rust_version}; the gateway needs Rust 1.88 or later (edition 2024, let chains).");
        return Ok(2);
    }
    if cargo_version(&rust_version).is_none_or(|version| version < rust_floor(!control_here)) {
        println!("UNAVAILABLE: {rust_version}; the control panel (control/) needs Rust 1.92 or later (gpui-kit 0.10).");
        return Ok(2);
    }
    let uv_version = if tool_runs(Tool::Uv) {
        output_text(Command::new("uv").arg("--version"))?
    } else {
        "NOT RUN".to_owned()
    };
    let mut receipt = Map::new();
    receipt.insert("startedAt".into(), Value::from(utc_now_iso()));
    receipt.extend(provenance(&root)?);
    receipt.insert("rust".into(), Value::from(rust_version.clone()));
    receipt.insert("uv".into(), Value::from(uv_version));
    receipt.insert("nativeIOS".into(), Value::from("NOT RUN"));
    receipt.insert("realProvider".into(), Value::from("NOT RUN"));
    let dirty = if receipt["dirtyWorktree"] == Value::Bool(true) { "True" } else { "False" };
    println!(
        "Logs: {}\n{rust_version}; base {}; dirty={dirty}\nSynthetic/local checks only. Xcode, installation and device/provider acceptance remain separate.",
        logs.display(),
        receipt["baseCommit"].as_str().unwrap_or_default()
    );
    let mut failed = false;
    // Any skipped check, by flag or by host, makes a passing run PARTIAL.
    let mut skipped = skip_swift || skip_control || steps.iter().any(|step| step.unavailable.is_some());
    for Step { name, mut command, tool, unavailable } in steps {
        // A check this host cannot perform is reported, never counted as a pass.
        if let Some(reason) = unavailable {
            println!("SKIPPED {name}: {reason}");
            gates.push(json!({"gate": name, "result": "SKIPPED", "reason": reason}));
            continue;
        }
        let log = logs.join(format!("{name}.log"));
        let started = Instant::now();
        println!("RUN {name}");
        // A fresh lockfile environment avoids stale interpreter symlinks and excludes GPU extras.
        command.current_dir(&root).env("UV_PROJECT_ENVIRONMENT", logs.join("python-venv"));
        let code = run_step(&mut command, &log)?;
        let seconds = (started.elapsed().as_secs_f64() * 1000.0).round() / 1000.0;
        // The verifier's own commands answer 2 when they cannot check something on this host; that
        // is a skipped check, never a pass. Tools keep their own codes, so a failing uv stays FAIL.
        let cannot_check = tool == Tool::Verifier && code == 2;
        if cannot_check {
            // The step said it cannot check here. The receipt keeps its own words as the reason,
            // not just the exit code and where the log is.
            let bytes = std::fs::read(&log).unwrap_or_default();
            let text = String::from_utf8_lossy(&bytes);
            let lines = splitlines(&text);
            let reason = lines
                .iter()
                .rev()
                .find(|line| !line.trim().is_empty())
                .map(|line| line.trim().to_owned())
                .unwrap_or_default();
            let tail: Vec<String> = lines[lines.len().saturating_sub(3)..].iter().map(|line| format!("  | {line}")).collect();
            println!("SKIPPED {name}: {reason}");
            println!("{}", tail.join("\n"));
            gates.push(json!({"gate": name, "result": "SKIPPED", "reason": reason, "exitCode": code,
                              "seconds": seconds, "log": format!("{name}.log")}));
            skipped = true;
            continue;
        }
        let result = if code == 0 { "PASS" } else { "FAIL" };
        gates.push(json!({"gate": name, "result": result, "exitCode": code, "seconds": seconds,
                          "log": format!("{name}.log")}));
        println!("{result} {name}: {}", log.display());
        if code != 0 {
            // CI logs are often the only evidence available; show the failing gate's tail.
            let bytes = std::fs::read(&log).unwrap_or_default();
            let text = String::from_utf8_lossy(&bytes);
            let lines = splitlines(&text);
            // Failures may scroll out of the tail; list assertion/error lines first.
            let markers = ["error:", "failed (", "Fatal error", "Simultaneous accesses"];
            let errors: Vec<String> = lines
                .iter()
                .filter(|line| markers.iter().any(|marker| line.contains(marker)))
                .take(60)
                .map(|line| format!("  ! {line}"))
                .collect();
            println!("{}", errors.join("\n"));
            let tail: Vec<String> = lines[lines.len().saturating_sub(40)..].iter().map(|line| format!("  | {line}")).collect();
            println!("{}", tail.join("\n"));
            failed = true;
            break;
        }
    }
    receipt.insert("gates".into(), Value::Array(gates));
    receipt.insert("finishedAt".into(), Value::from(utc_now_iso()));
    let result = result_label(failed, skipped, skipped);
    receipt.insert("result".into(), Value::from(result));
    let receipt_path = logs.join("verification.json");
    let encoded = serde_json::to_string_pretty(&Value::Object(receipt)).map_err(|error| error.to_string())?;
    std::fs::write(&receipt_path, encoded + "\n").map_err(|error| error.to_string())?;
    println!("{result}. Receipt: {}", receipt_path.display());
    Ok(u8::from(failed))
}

#[cfg(test)]
mod tests {
    use super::cargo_version;

    #[test]
    fn rust_version_floor() {
        assert_eq!(cargo_version("cargo 1.100.0 (3acc79c0c 2026-11-05)"), Some((1, 100, 0)));
        assert!(cargo_version("cargo 1.87.2").is_some_and(|version| version < (1, 88, 0)));
        assert_eq!(cargo_version("rustup 1.0"), None);
        assert!(cargo_version("cargo 1.91.1").is_some_and(|version| version < (1, 92, 0)));
    }
}
