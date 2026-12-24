//! `mio-control-service`: the Windows service that does what Linux's `pkexec` helper does, for the
//! panel that has no administrator rights of its own
//! ([MIO-88](https://linear.app/kanonmaten/issue/MIO-88)).
//!
//! It runs as SYSTEM, created by `control/install.ps1 -Tjanst` with the invoking user's SID on its
//! command line:
//!
//! ```text
//! mio-control-service.exe --anvandare S-1-5-21-…-1001
//! ```
//!
//! The SID is not the whole of its access control. The pipe is created with an access list naming
//! that SID and SYSTEM, and a client whose own token is anyone else is refused, as is one in
//! Session 0. The service also serves only the panel binary `control/install.ps1 -Tjanst`
//! registered: the image path of the connecting process and the SHA-256 of that file must match
//! `%ProgramData%\Mio\mio-control-klient`, which only SYSTEM and Administrators can write, so a
//! same-user process that is not the panel is refused before anything is read from the pipe
//! ([MIO-102](https://linear.app/kanonmaten/issue/MIO-102)). Without the argument, without a SID
//! Windows accepts, or without a readable registration, the service refuses to start: a pipe for
//! "everyone" is worse than a service that is not running. The framing and both ends of the pipe are
//! in [`mio_control_core::pipe`]; what each command does is in [`mio_control_core::privileged`], the
//! same code the Linux helper runs, so a command means the same thing on both platforms.
//!
//! `--utan-tjanst` runs the same loop in a console instead of registering with the service control
//! manager, which is how a normal user can try it without installing anything.

#[cfg(windows)]
mod service {
    use std::ffi::{OsString, c_void};
    use std::process::ExitCode;
    use std::sync::{Mutex, OnceLock};
    use std::time::Duration;

    use mio_control_core::pipe::{self, Server};
    use mio_control_core::platform;
    use mio_control_core::privileged::{System, SystemRunner, execute, real_http};
    use windows_service::define_windows_service;
    use windows_service::service::{ServiceControl, ServiceControlAccept, ServiceExitCode, ServiceState, ServiceStatus, ServiceType};
    use windows_service::service_control_handler::{self, ServiceControlHandlerResult};
    use windows_service::service_dispatcher;
    use windows_service::Error;

    /// The name `control/install.ps1 -Tjanst` registers with `sc.exe create`, and the name the
    /// control handler must be registered under.
    const SERVICE_NAME: &str = "mio-control-service";

    /// `ERROR_FAILED_SERVICE_CONTROLLER_CONNECT`, the dispatcher's answer to a process the SCM did
    /// not start.
    const ERROR_FAILED_SERVICE_CONTROLLER_CONNECT: i32 = 1063;

    // The entry point the SCM calls. Its macro ends in the handler's own value, which must be `()`,
    // so the handler reports through `OUTCOME` instead of returning.
    define_windows_service!(ffi_service_main, service_main);

    /// What the service ended with, so the process's exit code says the same as its log line.
    static OUTCOME: Mutex<Option<Result<(), String>>> = Mutex::new(None);

    /// The stop event, set by the control handler and waited on by the accept loop. It is created
    /// before the handler is registered, so a stop that arrives at once still ends the loop.
    static STOP: OnceLock<usize> = OnceLock::new();

    pub fn main() -> ExitCode {
        // A console run serves exactly as a service run does, which is how the pipe can be tried
        // without installing anything.
        if std::env::args().any(|argument| argument == "--utan-tjanst") {
            return match run() {
                Ok(()) => ExitCode::SUCCESS,
                Err(message) => {
                    eprintln!("{message}");
                    ExitCode::FAILURE
                }
            };
        }
        match service_dispatcher::start(SERVICE_NAME, ffi_service_main) {
            Ok(()) => match OUTCOME.lock().ok().and_then(|outcome| outcome.clone()) {
                Some(Ok(())) | None => ExitCode::SUCCESS,
                Some(Err(message)) => {
                    eprintln!("{message}");
                    ExitCode::FAILURE
                }
            },
            // Nothing dispatched this process: it was started from a console, not by the SCM.
            Err(Error::Winapi(error)) if error.raw_os_error() == Some(ERROR_FAILED_SERVICE_CONTROLLER_CONNECT) => {
                eprintln!("Tjänsten startas av Windows, inte från en terminal. Starta den med: sc.exe start {SERVICE_NAME}");
                ExitCode::from(2)
            }
            Err(_) => {
                eprintln!("Tjänstehanteraren svarade inte. Starta tjänsten med: sc.exe start {SERVICE_NAME}");
                ExitCode::from(2)
            }
        }
    }

    fn service_main(_arguments: Vec<OsString>) {
        if let Ok(mut stored) = OUTCOME.lock() {
            *stored = Some(serve_reporting_to_scm());
        }
    }

    /// Subscribes to the SCM's stop and shutdown, tells it the service is running, and serves until
    /// one of them arrives. Nothing can be printed, so a failure is reported as an exit code and a
    /// line in the service's own log.
    fn serve_reporting_to_scm() -> Result<(), String> {
        let stop = pipe::stop_event();
        if stop.is_null() {
            return Err("Kunde inte skapa händelsen som stoppar tjänsten.".to_owned());
        }
        let _ = STOP.set(stop as usize);
        // The handler runs on another thread, and a handle is a number there as much as here: the
        // value travels and the pointer is made again where it is used.
        let stop = stop as usize;
        let handler = move |event| match event {
            ServiceControl::Stop | ServiceControl::Shutdown => {
                // SAFETY: the number is the event created just above, which nothing closes before
                // the loop returns.
                unsafe {
                    pipe::request_stop(stop as *mut c_void);
                }
                ServiceControlHandlerResult::NoError
            }
            // Every service must answer this one, even with nothing to say.
            ServiceControl::Interrogate => ServiceControlHandlerResult::NoError,
            _ => ServiceControlHandlerResult::NotImplemented,
        };
        let status = service_control_handler::register(SERVICE_NAME, handler).map_err(|_| "Tjänsten kunde inte anmäla sig till tjänstehanteraren.".to_owned())?;
        // StartPending first: the SCM fails a start that says nothing for 30 seconds, and the loop
        // below only has to create the pipe before it is running.
        let mut pending = status_of(ServiceState::StartPending, ServiceExitCode::NO_ERROR, ServiceControlAccept::empty());
        pending.wait_hint = Duration::from_secs(10);
        status.set_service_status(pending).map_err(|_| "Tjänstehanteraren tog inte emot statusen.".to_owned())?;
        let running = status_of(
            ServiceState::Running,
            ServiceExitCode::NO_ERROR,
            ServiceControlAccept::STOP | ServiceControlAccept::SHUTDOWN,
        );
        let outcome = match status.set_service_status(running) {
            Ok(()) => run(),
            Err(_) => Err("Tjänstehanteraren tog inte emot statusen.".to_owned()),
        };
        if let Err(message) = &outcome {
            log(message);
        }
        let exit_code = if outcome.is_ok() { 0 } else { 1 };
        let _ = status.set_service_status(status_of(ServiceState::Stopped, ServiceExitCode::Win32(exit_code), ServiceControlAccept::empty()));
        outcome
    }

    fn status_of(state: ServiceState, exit_code: ServiceExitCode, controls: ServiceControlAccept) -> ServiceStatus {
        ServiceStatus {
            service_type: ServiceType::OWN_PROCESS,
            current_state: state,
            controls_accepted: controls,
            exit_code,
            // Only a pending state reads these, and the one pending state here is short.
            checkpoint: 0,
            wait_hint: Duration::default(),
            process_id: None,
        }
    }

    /// The user the installer named, from `--anvandare <SID>`. The prefix check only decides which
    /// message a bad argument gets: `Server::new` parses the SID with Windows and refuses anything
    /// that is not one, so nothing is trusted from here on.
    fn user() -> Result<String, String> {
        let mut arguments = std::env::args().skip(1);
        while let Some(argument) = arguments.next() {
            if argument == "--anvandare" {
                if let Some(sid) = arguments.next().filter(|sid| sid.starts_with("S-1-")) {
                    return Ok(sid);
                }
                return Err("--anvandare måste följas av användarens SID.".to_owned());
            }
        }
        Err("Tjänsten startades utan --anvandare <SID>, så den vet inte vem som får använda den. Kör control/install.ps1 -Tjanst.".to_owned())
    }

    /// Serves one command at a time until the stop event is set.
    fn run() -> Result<(), String> {
        let user = user()?;
        let root = platform::system_root().ok_or_else(|| "Hittar inte %ProgramData%, där inställningarna ligger.".to_owned())?;
        // The panel binary this service serves, as install.ps1 registered it. Without a readable
        // registration the service refuses to start rather than serve any same-user process; after
        // a re-registration the service (or the console run) is started again to load it.
        let client = pipe::RegisteredClient::load(&root)?;
        // A console run has no handler, so it creates its own event and keeps it open here.
        let stop = match STOP.get() {
            Some(handle) => *handle as *mut c_void,
            None => {
                let event = pipe::stop_event();
                if event.is_null() {
                    return Err("Kunde inte skapa händelsen som stoppar tjänsten.".to_owned());
                }
                let _ = STOP.set(event as usize);
                event
            }
        };
        let server = Server::new(&user, stop)?;
        // The access list holds Windows' own form of the SID, so the clients are compared with that
        // rather than with the argument.
        let allowed = server.user().to_owned();
        let programs = platform::programs();
        let handler = |command: &mio_control_core::command::Command, stdin: &[u8]| {
            let system = System { root: root.clone(), programs: programs.clone(), runner: &SystemRunner, http: &real_http, pianissimo_account: allowed.clone() };
            execute(&system, command, stdin)
        };
        loop {
            match server.accept() {
                Ok(Some(mut connection)) => {
                    // One command per connection, and a client that is not the registered panel
                    // gets a refusal and nothing else.
                    if let Err(error) = connection.serve(&allowed, &client, &handler) {
                        log(&format!("En anslutning avbröts: {error}"));
                    }
                }
                Ok(None) => return Ok(()),
                Err(error) => return Err(format!("Tjänsten slutade lyssna: {error}")),
            }
        }
    }

    /// One line in the service's own log, `2026-11-20T03:12:00Z<TAB>level<TAB>message`, which is the
    /// shape `platform::windows`'s log reader expects.
    fn log(message: &str) {
        let Some(root) = platform::system_root() else { return };
        let folder = root.join("Mio").join("logs");
        if std::fs::create_dir_all(&folder).is_err() {
            return;
        }
        let line = format!("{}\terror\t{message}\r\n", mio_control_core::format::iso_time(mio_control_core::format::now_seconds()));
        use std::io::Write as _;
        if let Ok(mut file) = std::fs::OpenOptions::new().create(true).append(true).open(folder.join("mio-control-service.log")) {
            let _ = file.write_all(line.as_bytes());
        }
    }
}

#[cfg(windows)]
fn main() -> std::process::ExitCode {
    service::main()
}

#[cfg(not(windows))]
fn main() -> std::process::ExitCode {
    eprintln!(
        "mio-control-service är Windows-tjänsten som kör Mio Kontrolls kommandon med SYSTEM-rättigheter. \
         På Linux är det mio-control-helper som gäller, genom pkexec."
    );
    std::process::ExitCode::from(2)
}
