//! Fetches the status the overview shows. Every call blocks briefly, so the panel runs it on a
//! background thread. Nothing here needs a password: the units come from the platform's service
//! manager or systemd, Tailscale and `nvidia-smi` run as the user, and the token-protected answers
//! come through the helper's passwordless `status` group.

use std::process::{Command as Process, Stdio};
use std::time::Duration;

use serde_json::Value;

use crate::command::Command;
use crate::helper_client::run_helper;
use crate::journal::{LogUnit, recent_starts};
use crate::platform;
use crate::status::{
    GatewayStatus, GpuStatus, NVIDIA_SMI_QUERY, Overview, PianissimoHealth, RecentStarts, TailscaleStatus, UnitState,
};
use crate::watch::WINDOW_SECONDS;

/// Output of a user program with a time limit, or `None` if it is missing or fails.
fn program_output(program: &str, arguments: &[&str], timeout: Duration) -> Option<String> {
    let mut child = Process::new(program).args(arguments).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null()).spawn().ok()?;
    let deadline = std::time::Instant::now() + timeout;
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) if std::time::Instant::now() >= deadline => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(20)),
            Err(_) => return None,
        }
    }
    let output = child.wait_with_output().ok()?;
    output.status.success().then(|| String::from_utf8_lossy(&output.stdout).into_owned())
}

pub fn tailscale() -> TailscaleStatus {
    let timeout = Duration::from_secs(3);
    let Some(status) = program_output("tailscale", &["status", "--json"], timeout) else {
        let installed = program_output("tailscale", &["version"], timeout).is_some();
        return TailscaleStatus { installed, ..TailscaleStatus::default() };
    };
    let status: Value = serde_json::from_str(&status).unwrap_or(Value::Null);
    let serve = program_output("tailscale", &["serve", "status", "--json"], timeout)
        .and_then(|serve| serde_json::from_str(&serve).ok())
        .unwrap_or(Value::Null);
    TailscaleStatus::parse(&status, &serve)
}

pub fn gpu() -> Option<GpuStatus> {
    let csv = program_output("nvidia-smi", &[NVIDIA_SMI_QUERY, "--format=csv,noheader,nounits"], Duration::from_secs(3))?;
    GpuStatus::parse(&csv)
}

/// `GET /health` on the gateway needs no token.
pub fn gateway_health(port: u16) -> Option<bool> {
    match crate::http::get(port, "/health", None, Duration::from_secs(2)) {
        Ok(response) => Some(response.status == 200),
        Err(_) => Some(false),
    }
}

/// `(HTTP status, body)` from the helper's status commands; `Ok(None)` when the service did
/// not answer, `Err` when the helper itself could not run (not installed yet).
fn helper_answer(command: &Command) -> Result<Option<(u64, Value)>, crate::helper_client::HelperError> {
    let answer: Value = serde_json::from_slice(&run_helper(command, None)?).unwrap_or(Value::Null);
    Ok(answer.get("httpStatus").and_then(Value::as_u64).map(|status| (status, answer.get("body").cloned().unwrap_or(Value::Null))))
}

/// Reads everything once. `previous` supplies what a failed read leaves as it was.
/// `gateway_port` is only used when the helper is missing; the helper knows the configured port.
pub fn overview(gateway_port: u16, previous: &Overview) -> Overview {
    let services = platform::service_control().read();
    let gateway_unit = services.gateway.clone();
    let transcription_unit = services.transcription.clone();
    let gateway_running = gateway_unit == UnitState::Running;
    let transcription_running = transcription_unit == UnitState::Running;
    let (gateway_health, gateway) = if gateway_running {
        match helper_answer(&Command::ReadGatewayStatus) {
            Ok(Some((status, body))) => (Some(status == 200), (status == 200).then(|| GatewayStatus::parse(&body))),
            Ok(None) => (Some(false), None),
            // Without the helper the token-free /health still says whether it answers.
            Err(_) => (gateway_health(gateway_port), previous.gateway.clone()),
        }
    } else {
        (None, None)
    };
    let pianissimo = if transcription_running {
        match helper_answer(&Command::ReadPianissimoHealth) {
            Ok(Some((_, body))) => PianissimoHealth::parse(&body),
            Ok(None) => Some(PianissimoHealth { status: "loading".into(), ..PianissimoHealth::default() }),
            Err(_) => None,
        }
    } else {
        None
    };
    // Not installed means nothing to watch; the journal is read as the user, without a password.
    let since = crate::format::now_seconds().saturating_sub(WINDOW_SECONDS);
    let starts = |state: &UnitState, unit: LogUnit| (*state != UnitState::NotInstalled).then(|| recent_starts(unit, since)).flatten();
    let recent_starts = RecentStarts {
        gateway: starts(&gateway_unit, LogUnit::Gateway),
        pianissimo: starts(&transcription_unit, LogUnit::Pianissimo),
    };
    Overview {
        recent_starts,
        gateway_health,
        gateway,
        pianissimo,
        tailscale: Some(tailscale()),
        gpu: gpu(),
        update_timer: services.update_timer,
        gateway_unit,
        transcription_unit,
    }
}
