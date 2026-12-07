//! The Windows service layer (MIO-82): the same binary, started by the service control manager
//! (SCM) instead of systemd.
//!
//! The SCM gives a service no environment and no console, so the settings come from the file
//! `server/install.ps1` writes — read with the same parser as systemd's `EnvironmentFile=`, so one
//! `gateway.env` describes the gateway on both platforms. Nothing is printed: the SCM has no use
//! for text, so a failed start is reported as the service's exit code (see
//! `crate::Failure::service_exit_code`), which `sc.exe query mio-gateway` shows.

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use tokio::sync::Notify;
use windows_service::service::{ServiceControl, ServiceControlAccept, ServiceExitCode, ServiceState, ServiceStatus, ServiceType};
use windows_service::service_control_handler::{self, ServiceControlHandlerResult};
use windows_service::service_dispatcher;
use windows_service::define_windows_service;
use windows_service::Error;

use crate::{Failure, Settings, Stop};

/// `ERROR_FAILED_SERVICE_CONTROLLER_CONNECT`, the dispatcher's answer to a process the SCM did not
/// start, which is how a console run is told apart from a service run.
const ERROR_FAILED_SERVICE_CONTROLLER_CONNECT: i32 = 1063;

// The entry point the SCM calls. Its macro ends in the handler's own value, which must be `()`, so
// the handler reports through `OUTCOME` instead of returning.
define_windows_service!(ffi_service_main, service_main);

/// The name `server/install.ps1` registers with `sc.exe create`, and the name the control handler
/// must be registered under.
const SERVICE_NAME: &str = "mio-gateway";

/// What the service ended with, so the process's own exit code tells a manual run the same as
/// `sc.exe query` tells the user.
static OUTCOME: Mutex<Option<std::result::Result<(), String>>> = Mutex::new(None);

/// Serves as a Windows service when the SCM started this process, and reports what happened. `None`
/// means this process was started from a console, which then serves exactly as it did on Linux.
pub fn run_if_service() -> Option<std::result::Result<(), String>> {
    match service_dispatcher::start(SERVICE_NAME, ffi_service_main) {
        Ok(()) => Some(OUTCOME.lock().ok().and_then(|outcome| outcome.clone()).unwrap_or(Ok(()))),
        // ERROR_FAILED_SERVICE_CONTROLLER_CONNECT (1063) is what the dispatcher answers when
        // nothing dispatched this process: a console run. Any other error means the SCM itself
        // failed, and serving as a console then would hide it.
        Err(Error::Winapi(error)) if error.raw_os_error() == Some(ERROR_FAILED_SERVICE_CONTROLLER_CONNECT) => None,
        Err(_) => Some(Err("Tjänsten kunde inte starta: Windows svarade inte på anropet.".to_owned())),
    }
}

fn service_main(_arguments: Vec<OsString>) {
    if let Ok(mut stored) = OUTCOME.lock() {
        *stored = Some(serve_reporting_to_scm().map_err(|failure| failure.message().to_owned()));
    }
}

/// Subscribes to the SCM's stop and shutdown, tells it the gateway is running, and serves until one
/// of them arrives. Failure is reported as the service's exit code, since nothing can be printed.
fn serve_reporting_to_scm() -> std::result::Result<(), Failure> {
    let stop = Arc::new(Notify::new());
    let handler_stop = Arc::clone(&stop);
    let event_handler = move |event| match event {
        // A stop or a system shutdown ends the run: the gateway drops every open request, and the
        // counters were saved when each was reserved.
        ServiceControl::Stop | ServiceControl::Shutdown => {
            // Stored as a permit, so a stop that arrives before the gateway reaches its select
            // still ends the run at once.
            handler_stop.notify_one();
            ServiceControlHandlerResult::NoError
        }
        // Every service must answer this one, even with nothing to say.
        ServiceControl::Interrogate => ServiceControlHandlerResult::NoError,
        _ => ServiceControlHandlerResult::NotImplemented,
    };
    let status = service_control_handler::register(SERVICE_NAME, event_handler).map_err(|_| Failure::Start)?;
    // StartPending first: the SCM fails the start when a service says nothing for 30 seconds, and
    // Running must not be reported until the gateway actually answers. Binding takes milliseconds,
    // so the ten seconds this asks for are ample.
    let mut pending = status_of(ServiceState::StartPending, ServiceExitCode::NO_ERROR, ServiceControlAccept::empty());
    pending.wait_hint = Duration::from_secs(10);
    status.set_service_status(pending).map_err(|_| Failure::Start)?;
    let running = || {
        let _ = status.set_service_status(status_of(ServiceState::Running, ServiceExitCode::NO_ERROR,
            ServiceControlAccept::STOP | ServiceControlAccept::SHUTDOWN));
    };
    let outcome = match settings() {
        Ok(variables) => {
            let lookup = Settings { text: &|name| variables.get(name).cloned(),
                path: &|name| variables.get(name).map(OsString::from) };
            crate::serve(&lookup, || Ok(Stop::service(Arc::clone(&stop))), running)
        }
        Err(failure) => Err(failure),
    };
    let exit_code = outcome.as_ref().err().map_or(0, |failure| failure.service_exit_code());
    let _ = status.set_service_status(status_of(ServiceState::Stopped, ServiceExitCode::Win32(exit_code),
        ServiceControlAccept::empty()));
    outcome
}

fn status_of(state: ServiceState, exit_code: ServiceExitCode, controls: ServiceControlAccept) -> ServiceStatus {
    ServiceStatus {
        service_type: ServiceType::OWN_PROCESS,
        current_state: state,
        controls_accepted: controls,
        exit_code,
        // A checkpoint that never moves and a wait hint: both only matter for a pending state, and
        // StartPending is the one this service reports.
        checkpoint: 0,
        wait_hint: Duration::default(),
        process_id: None,
    }
}

/// The installer's environment file. `ProgramData` names the per-machine directory without a drive
/// letter, and the ACL `install.ps1` puts on `%ProgramData%\mio-gateway` is what keeps the file to
/// the service account (see [`mio_gateway::private_files`]).
fn settings() -> std::result::Result<BTreeMap<String, String>, Failure> {
    let base = std::env::var_os("ProgramData").filter(|value| !value.is_empty()).ok_or(Failure::Configuration)?;
    let path = PathBuf::from(base).join("mio-gateway").join("gateway.env");
    let text = std::fs::read_to_string(path).map_err(|_| Failure::Configuration)?;
    Ok(mio_gateway::tools::environment_file(&text))
}
