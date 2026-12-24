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
    GatewayStatus, GpuStatus, NVIDIA_SMI_QUERY, Overview, PORT_TAKEN, PianissimoHealth, RecentStarts, TailscaleStatus, UnitState,
};
use crate::watch::WINDOW_SECONDS;

/// Output of a user program with a time limit, or `None` if it is missing or fails.
fn program_output(program: &str, arguments: &[&str], timeout: Duration) -> Option<String> {
    let mut command = Process::new(program);
    command.args(arguments).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null());
    // The status poll runs this every few seconds, and each call would flash a window.
    platform::hide_console_window(&mut command);
    let mut child = command.spawn().ok()?;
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

/// `GET /health` on the gateway without a token, for when the helper is missing. The panel never
/// sees the token, and /health has required it since MIO-104, so the gateway's own 401 counts as
/// answering too: it proves an HTTP server with the gateway's auth gate is listening, at least as
/// specific as the old check that any 200 counted.
pub fn gateway_health(port: u16) -> Option<bool> {
    match crate::http::get(port, "/health", None, Duration::from_secs(2)) {
        Ok(response) => Some(matches!(response.status, 200 | 401)),
        Err(_) => Some(false),
    }
}

/// What the helper's status commands found out.
#[derive(Debug, PartialEq)]
enum HelperAnswer {
    /// The service answered with an HTTP status and a body.
    Http(u64, Value),
    /// Nothing listens on the service's port.
    NotListening,
    /// Another program listens on the service's port, so no token was sent.
    PortTaken,
    /// The service took the connection, but gave no usable answer in time.
    Unreadable,
    /// No helper, or one that refused this panel.
    NoHelper,
}

fn helper_answer(command: &Command) -> HelperAnswer {
    match run_helper(command, None) {
        Ok(output) => parse_helper_answer(&output),
        Err(_) => HelperAnswer::NoHelper,
    }
}

/// A service registered before MIO-117 sends no `reason`; its silence counts as nobody listening.
fn parse_helper_answer(output: &[u8]) -> HelperAnswer {
    let answer: Value = serde_json::from_slice(output).unwrap_or(Value::Null);
    match (answer.get("httpStatus").and_then(Value::as_u64), answer.get("reason").and_then(Value::as_str)) {
        (Some(status), _) => HelperAnswer::Http(status, answer.get("body").cloned().unwrap_or(Value::Null)),
        (None, Some("untrusted")) => HelperAnswer::PortTaken,
        (None, Some("unreadable")) => HelperAnswer::Unreadable,
        (None, _) => HelperAnswer::NotListening,
    }
}

/// Pianissimo's health while its process runs; `None` when it could not be read.
fn pianissimo_from(answer: HelperAnswer) -> Option<PianissimoHealth> {
    let only = |status: &str| Some(PianissimoHealth { status: status.into(), ..PianissimoHealth::default() });
    match answer {
        HelperAnswer::Http(_, body) => PianissimoHealth::parse(&body),
        // The process runs, but listens only when it is about to load the model.
        HelperAnswer::NotListening => only("loading"),
        HelperAnswer::PortTaken => only(PORT_TAKEN),
        HelperAnswer::Unreadable | HelperAnswer::NoHelper => None,
    }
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
            HelperAnswer::Http(status, body) => (Some(status == 200), (status == 200).then(|| GatewayStatus::parse(&body))),
            HelperAnswer::NotListening | HelperAnswer::PortTaken | HelperAnswer::Unreadable => (Some(false), None),
            // Without the helper the token-free /health still says whether it answers; since
            // MIO-104 its 401 counts too (see gateway_health).
            HelperAnswer::NoHelper => (gateway_health(gateway_port), previous.gateway.clone()),
        }
    } else {
        (None, None)
    };
    let pianissimo = if transcription_running {
        pianissimo_from(helper_answer(&Command::ReadPianissimoHealth))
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read as _, Write as _};
    use std::net::TcpListener;

    /// Serves one request with `status` and gives back the request head it read.
    fn answer_once(status: u16) -> (u16, std::thread::JoinHandle<String>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let handle = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut request = [0u8; 1024];
            let read = stream.read(&mut request).unwrap();
            let body = b"{}";
            write!(stream, "HTTP/1.1 {status} S\r\nContent-Length: {}\r\n\r\n", body.len()).unwrap();
            stream.write_all(body).unwrap();
            String::from_utf8_lossy(&request[..read]).into_owned()
        });
        (port, handle)
    }

    #[test]
    fn pianissimo_is_only_loading_when_nobody_listens() {
        let status = |output: &str| pianissimo_from(parse_helper_answer(output.as_bytes())).map(|health| health.status);
        assert_eq!(status(r#"{"httpStatus":200,"body":{"status":"ready"}}"#).as_deref(), Some("ready"));
        assert_eq!(status(r#"{"httpStatus":503,"body":{"status":"failed"}}"#).as_deref(), Some("failed"));
        assert_eq!(status(r#"{"httpStatus":null,"reason":"refused"}"#).as_deref(), Some("loading"));
        assert_eq!(status(r#"{"httpStatus":null,"reason":"untrusted"}"#).as_deref(), Some(PORT_TAKEN));
        assert_eq!(status(r#"{"httpStatus":null,"reason":"unreadable"}"#), None);
        assert_eq!(status(r#"{"httpStatus":401,"body":{"detail":"unauthorized"}}"#), None);
        assert_eq!(pianissimo_from(HelperAnswer::NoHelper), None);
    }

    #[test]
    fn without_the_helper_the_auth_gates_401_counts_as_the_gateway_answering() {
        // MIO-104: /health requires the token, which the panel never sees, so the fallback counts
        // the gateway's own 401 as proof that it answers.
        let (port, request) = answer_once(401);
        assert_eq!(gateway_health(port), Some(true));
        let head = request.join().unwrap();
        assert!(head.starts_with("GET /health HTTP/1.1\r\n"));
        assert!(!head.to_ascii_lowercase().contains("authorization"), "the panel never sends the token");
        let (port, _) = answer_once(200);
        assert_eq!(gateway_health(port), Some(true));
        let (port, _) = answer_once(503);
        assert_eq!(gateway_health(port), Some(false));
    }
}
