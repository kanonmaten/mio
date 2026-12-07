use std::ffi::OsString;
use std::io::Write;
use std::process::ExitCode;
use std::sync::Arc;

use mio_gateway::backup::BackupStore;
use mio_gateway::config::load_config;
use mio_gateway::server::Gateway;
use mio_gateway::state_store::FileCounterStore;
use mio_gateway::transport::HttpsTransport;
use mio_gateway::usage::FileUsageStore;

// The service control manager is the Windows counterpart of systemd: same binary, same settings
// file, no console. See `server/README.md` and MIO-82.
#[cfg(windows)]
mod service;

/// The two ways a run can fail. The service reports them as its exit code, because the SCM has no
/// use for text; `server/README.md` maps the numbers back to these sentences.
#[derive(Clone, Copy)]
enum Failure {
    Configuration,
    Start,
}

impl Failure {
    fn message(self) -> &'static str {
        match self {
            Self::Configuration => "Mio-servern är avstängd: kontrollera serverns miljövariabler enligt README.",
            Self::Start => "Mio-servern kunde inte starta. Kontrollera port och inställningar.",
        }
    }

    /// 1 when the settings are wrong, 2 when the listener or the runtime failed. Only the Windows
    /// service reports an exit code; a console run prints the sentence instead.
    #[cfg(windows)]
    fn service_exit_code(self) -> u32 {
        match self {
            Self::Configuration => 1,
            Self::Start => 2,
        }
    }
}

/// Where a run reads its settings: the process environment in a console run, or the installer's
/// environment file when the Windows service started the gateway. Both are the same list of
/// `MIO_`-variables as the systemd unit's `EnvironmentFile=`.
///
/// `text` answers the values that are text (provider, model, port) and `path` the file system paths
/// — `MIO_STATE_FILE`, `MIO_USAGE_FILE`, `MIO_BACKUP_DIRECTORY` and systemd's `STATE_DIRECTORY`,
/// which the unit sets with `Environment=` and `install.ps1` writes into the file on Windows. The two
/// are apart because a Linux environment may hold a path as bytes that are not UTF-8: `var_os` keeps
/// such a path, which the first version of this split lost.
struct Settings<'a> {
    text: &'a dyn Fn(&str) -> Option<String>,
    path: &'a dyn Fn(&str) -> Option<OsString>,
}

/// What ends a run: SIGINT and SIGTERM under systemd, Ctrl+C in a Windows console, and the stop or
/// shutdown the service control manager sends when Windows runs the gateway as a service. The
/// caller hands in a *constructor* rather than a value, because registering the signal handlers
/// needs the tokio runtime that `serve` creates.
#[cfg(unix)]
struct Stop {
    interrupt: tokio::signal::unix::Signal,
    terminate: tokio::signal::unix::Signal,
}

#[cfg(unix)]
impl Stop {
    fn new() -> std::io::Result<Self> {
        use tokio::signal::unix::{SignalKind, signal};
        Ok(Self { interrupt: signal(SignalKind::interrupt())?, terminate: signal(SignalKind::terminate())? })
    }

    async fn requested(self) {
        let (mut interrupt, mut terminate) = (self.interrupt, self.terminate);
        tokio::select! {
            _ = interrupt.recv() => {}
            _ = terminate.recv() => {}
        }
    }
}

#[cfg(windows)]
struct Stop {
    /// `Some` only when the SCM started this process: the control handler stores one permit there,
    /// so a stop that arrives before the gateway reaches its `select!` still ends the run at once.
    service: Option<Arc<tokio::sync::Notify>>,
}

#[cfg(windows)]
impl Stop {
    /// A console run, where Ctrl+C stops the gateway as SIGINT does under systemd.
    fn new() -> std::io::Result<Self> {
        Ok(Self { service: None })
    }

    fn service(notify: Arc<tokio::sync::Notify>) -> Self {
        Self { service: Some(notify) }
    }

    async fn requested(self) {
        match self.service {
            // A service has no console to press Ctrl+C in; the SCM's stop is the only way out.
            Some(service) => service.notified().await,
            None => {
                let _ = tokio::signal::ctrl_c().await;
            }
        }
    }
}

/// Runs the gateway until `stop` asks it to end. `listening` runs once the listener is bound and the
/// settings are read: the Windows service reports Running from there, so the SCM only sees a started
/// service when it really answers.
fn serve(settings: &Settings, stop: impl FnOnce() -> std::io::Result<Stop>, listening: impl FnOnce()) -> Result<(), Failure> {
    let config = load_config(settings.text).map_err(|_| Failure::Configuration)?;
    let port = config.port;
    let mut gateway = Gateway::new(config, Arc::new(HttpsTransport::new().map_err(|_| Failure::Start)?))
        .map_err(|_| Failure::Configuration)?;
    let setting = |name: &str| (settings.path)(name).filter(|value| !value.is_empty());
    // MIO_STATE_FILE keeps the daily counters across restarts (set by the systemd unit, and by
    // install.ps1's environment file on Windows).
    if let Some(path) = setting("MIO_STATE_FILE") {
        gateway = gateway.with_store(Arc::new(FileCounterStore::new(path)));
    }
    // MIO_USAGE_FILE keeps the monthly usage counter for Mio Kontroll's credit meter.
    if let Some(path) = setting("MIO_USAGE_FILE") {
        gateway = gateway.with_usage_store(Arc::new(FileUsageStore::new(path)));
    }
    // The nightly backup from the phone: copies and key in the state directory. MIO_BACKUP_DIRECTORY
    // wins; otherwise systemd's STATE_DIRECTORY (StateDirectory=mio-gateway) is used.
    if let Some(directory) = ["MIO_BACKUP_DIRECTORY", "STATE_DIRECTORY"].iter().find_map(|name| setting(name)) {
        gateway = gateway.with_backup_store(Arc::new(BackupStore::new(directory)));
    }
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().map_err(|_| Failure::Start)?;
    runtime.block_on(async {
        // HTTPS terminates at the local reverse proxy. Never expose this HTTP listener publicly.
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", port)).await.map_err(|_| Failure::Start)?;
        let stop = stop().map_err(|_| Failure::Start)?;
        listening();
        // A service has no stdout, and `println!` panics when the write fails, so the greeting is
        // only best effort: it is there for a console run and must not stop a service.
        let _ = writeln!(std::io::stdout(), "Mio-servern kör på loopback bakom din HTTPS-proxy.");
        // Stopping drops every open request; the counters were saved when each was reserved.
        tokio::select! {
            () = gateway.serve(listener) => {}
            _ = stop.requested() => {}
        }
        Ok(())
    })
}

/// A run from a console: settings from the environment, Ctrl+C or a signal to stop. The same on
/// every platform, and exactly what ran before MIO-82.
fn serve_from_environment() -> Result<(), Failure> {
    serve(&Settings { text: &|name| std::env::var(name).ok(), path: &|name| std::env::var_os(name) }, Stop::new, || {})
}

fn report(outcome: Result<(), String>) -> ExitCode {
    match outcome {
        Ok(()) => ExitCode::SUCCESS,
        Err(message) => {
            eprintln!("{message}");
            ExitCode::FAILURE
        }
    }
}

fn main() -> ExitCode {
    // Started by the service control manager: serve as a service and never touch the console paths
    // below. `None` means this process was started by something else.
    #[cfg(windows)]
    if let Some(outcome) = service::run_if_service() {
        return report(outcome);
    }
    let arguments: Vec<String> = std::env::args().skip(1).collect();
    let outcome = match mio_gateway::tools::run(&arguments) {
        Some(outcome) => outcome.map_err(|message| format!("FEL: {message}")),
        None if arguments.is_empty() => serve_from_environment().map_err(|failure| failure.message().to_owned()),
        None => Err("FEL: Okänt kommando.".to_owned()),
    };
    report(outcome)
}
