//! Fetches the status the overview shows. Every call blocks briefly, so the panel runs it on a
//! background thread. Nothing here needs a password: systemd answers over D-Bus, Tailscale and
//! `nvidia-smi` run as the user, and the token-protected answers come through the helper's
//! passwordless `status` group.

use std::process::{Command as Process, Stdio};
use std::time::Duration;

use serde_json::Value;
use zbus::{Connection, OwnedObjectPath, OwnedVariant};

use crate::command::{Command, UPDATE_TIMER, Unit};
use crate::helper_client::run_helper;
use crate::journal::{LogUnit, recent_starts};
use crate::status::{
    GatewayStatus, GpuStatus, NVIDIA_SMI_QUERY, Overview, PianissimoHealth, RecentStarts, TailscaleStatus, TimerStatus, UnitState,
};
use crate::watch::WINDOW_SECONDS;

const SYSTEMD: &str = "org.freedesktop.systemd1";

// zbus 6 removed the blocking API and freezes only the async one, so the D-Bus reads are async and
// each public read below runs its calls in one `block_on`. That keeps this module blocking as its
// callers expect: `block_on` drives the connection on the calling thread's own zruntime.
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

pub fn unit_state(connection: &Connection, name: &str) -> UnitState {
    zbus::block_on(async {
        let Some(path) = unit_path(connection, name).await else { return UnitState::Unknown };
        let unit = "org.freedesktop.systemd1.Unit";
        UnitState::from_systemd(
            &text(connection, &path, unit, "LoadState").await,
            &text(connection, &path, unit, "ActiveState").await,
            &text(connection, &path, unit, "SubState").await,
        )
    })
}

pub fn timer_status(connection: &Connection) -> Option<TimerStatus> {
    zbus::block_on(async {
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
    })
}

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
    // Built inside a `block_on`, so it runs on this thread's zruntime and the reads that follow
    // can reuse it: zruntime hands it to a helper thread while no `block_on` is running here.
    let connection = zbus::block_on(Connection::system()).ok();
    let units = |unit: Unit| connection.as_ref().map_or(UnitState::Unknown, |connection| unit_state(connection, unit.name()));
    let gateway_unit = units(Unit::Gateway);
    let transcription_unit = units(Unit::Transcription);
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
        update_timer: connection.as_ref().and_then(timer_status),
        gateway_unit,
        transcription_unit,
    }
}
