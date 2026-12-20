//! Running a root-helper command or reading the gateway's model list without freezing the
//! window. Both go through [`Backend`], which tests replace with fakes.

use std::sync::Arc;

use gpui_kit::{App, Global, Task};
use mio_control_core::command::{Command, Unit};
use mio_control_core::helper_client::{HelperError, run_helper};
use mio_control_core::platform;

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

pub fn catalog(cx: &App) -> Task<Result<Vec<u8>, String>> {
    let catalog = backend(cx).catalog;
    cx.background_executor().spawn(async move { catalog() })
}

pub fn openrouter_models(cx: &App) -> Task<Result<Vec<u8>, String>> {
    let fetch = backend(cx).openrouter_models;
    cx.background_executor().spawn(async move { fetch() })
}
