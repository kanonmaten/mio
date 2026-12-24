//! Running a root-helper command or reading the gateway's model list without freezing the
//! window. Both go through [`Backend`], which tests replace with fakes.

use std::sync::Arc;

use gpui_kit::component::notification::Notification;
use gpui_kit::{App, Global, Task};
use mio_control_core::command::{Command, Unit, UnitAction};
use mio_control_core::helper_client::{HelperError, run_helper};
use mio_control_core::platform;
use mio_control_core::status::Alert;

pub type HelperFn = Arc<dyn Fn(&Command, Option<&[u8]>) -> Result<Vec<u8>, HelperError> + Send + Sync>;
pub type CatalogFn = Arc<dyn Fn() -> Result<Vec<u8>, String> + Send + Sync>;

/// Where the panel's privileged and gateway calls go.
#[derive(Clone)]
pub struct Backend {
    pub helper: HelperFn,
    /// `mio-gateway granskade-modeller`: runs as the user, the binary is world-readable.
    pub catalog: CatalogFn,
    /// OpenRouter's public model list, for the models nobody has reviewed yet. No key and no
    /// user data go with the request; a failure only leaves that group of the list empty.
    pub openrouter_models: CatalogFn,
}

impl Global for Backend {}

/// Models that support structured output, the only kind the gateway could ever use.
const OPENROUTER_MODELS: &str = "https://openrouter.ai/api/v1/models?supported_parameters=structured_outputs";

impl Backend {
    pub fn system() -> Self {
        Self {
            helper: Arc::new(|command: &Command, stdin: Option<&[u8]>| run_helper(command, stdin)),
            catalog: Arc::new(|| {
                // The gateway is installed by the platform's installer: `server/install.sh` on Linux, the
                // PowerShell twin on Windows.
                let gateway = platform::gateway_program().ok_or_else(|| platform::gateway_missing_hint().to_owned())?;
                let mut command = std::process::Command::new(gateway);
                command.arg("granskade-modeller").stdin(std::process::Stdio::null());
                platform::hide_console_window(&mut command);
                let output = command
                    .output()
                    .map_err(|_| format!("AI-gatewayen är inte installerad. Kör {} först.", platform::install_command(Unit::Gateway)))?;
                if output.status.success() {
                    Ok(output.stdout)
                } else {
                    Err(format!(
                        "Gatewayen på datorn är för gammal för panelen. Kör {} och försök igen.",
                        platform::install_command(Unit::Gateway)
                    ))
                }
            }),
            openrouter_models: Arc::new(|| {
                // curl is installed with the gateway, by the same installer. HTTPS only, ten seconds.
                let mut command = std::process::Command::new("curl");
                command
                    .args(["--silent", "--fail", "--proto", "=https", "--max-time", "10", OPENROUTER_MODELS])
                    .stdin(std::process::Stdio::null());
                platform::hide_console_window(&mut command);
                let output = command.output().map_err(|_| "curl saknas.".to_owned())?;
                if output.status.success() { Ok(output.stdout) } else { Err("OpenRouters modellista gick inte att hämta.".to_owned()) }
            }),
        }
    }
}

fn backend(cx: &App) -> Backend {
    cx.try_global::<Backend>().cloned().unwrap_or_else(Backend::system)
}

pub fn run(command: Command, stdin: Option<Vec<u8>>, cx: &App) -> Task<Result<Vec<u8>, HelperError>> {
    let helper = backend(cx).helper;
    cx.background_executor().spawn(async move { helper(&command, stdin.as_deref()) })
}

/// What became of a change that a service must be restarted to read.
pub enum Saved {
    Done,
    /// The change is in the file, but the service still runs without it.
    NotRestarted(HelperError),
    NotWritten(HelperError),
}

impl Saved {
    pub fn is_written(&self) -> bool {
        !matches!(self, Saved::NotWritten(_))
    }

    /// What to tell the user: `done` when all went well, and `kept` ("Sparat") as the first words
    /// when only the restart failed, so nobody believes the change was lost.
    pub fn told(self, unit: Unit, done: &str, kept: &str) -> Told {
        let service = match unit {
            Unit::Gateway => "AI-gatewayen",
            Unit::Transcription => "Pianissimo",
        };
        match self {
            Saved::Done => Told::Done(done.to_owned()),
            Saved::NotRestarted(error) => Told::Partly(format!("{kept}, men {service} gick inte att starta om. {error}")),
            Saved::NotWritten(error) => Told::Failed(error.to_string()),
        }
    }
}

/// The result as text, for the window when it is open and the desktop when it is not.
#[derive(Clone)]
pub enum Told {
    Done(String),
    Partly(String),
    Failed(String),
}

impl Told {
    pub fn notification(&self) -> Notification {
        match self {
            Told::Done(text) => Notification::success(text.clone()),
            Told::Partly(text) => Notification::warning(text.clone()),
            Told::Failed(text) => Notification::error(text.clone()),
        }
    }

    pub fn alert(&self) -> Alert {
        let (title, text) = match self {
            Told::Done(text) => ("Ändringen är sparad", text),
            Told::Partly(text) => ("Ändringen är sparad men används inte än", text),
            Told::Failed(text) => ("Ändringen sparades inte", text),
        };
        Alert { title: title.to_owned(), body: text.clone() }
    }
}

/// Runs `write` (nothing when the file already holds the change) and then restarts `unit`. Both are
/// one task that owes nothing to the page: closing the window while the password dialog is open must
/// not leave the service on the old file.
pub fn save_and_restart(write: Option<(Command, Option<Vec<u8>>)>, unit: Unit, cx: &App) -> Task<Saved> {
    let helper = backend(cx).helper;
    cx.background_executor().spawn(async move {
        if let Some((command, stdin)) = &write
            && let Err(error) = helper(command, stdin.as_deref())
        {
            return Saved::NotWritten(error);
        }
        match helper(&Command::Unit(UnitAction::Restart, unit), None) {
            Ok(_) => Saved::Done,
            Err(error) => Saved::NotRestarted(error),
        }
    })
}

pub fn catalog(cx: &App) -> Task<Result<Vec<u8>, String>> {
    let catalog = backend(cx).catalog;
    cx.background_executor().spawn(async move { catalog() })
}

pub fn openrouter_models(cx: &App) -> Task<Result<Vec<u8>, String>> {
    let fetch = backend(cx).openrouter_models;
    cx.background_executor().spawn(async move { fetch() })
}
