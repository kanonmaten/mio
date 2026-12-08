//! How the panel calls the privileged side: `pkexec <helper> <group> …` on Linux, and the service
//! over `\.\pipe\mio-control` on Windows, with the payload on stdin either way. What runs behind
//! it is [`crate::platform::Elevation`].

use crate::command::Command;
use crate::platform;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HelperError {
    /// The helper or the program that elevates is not installed.
    Missing,
    /// The password dialog was closed, or the pipe refused the panel.
    NotAuthorized,
    /// The helper refused or the command failed; the message is the helper's, in Swedish.
    Failed(String),
}

impl std::fmt::Display for HelperError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            HelperError::Missing => formatter.write_str(platform::helper_missing()),
            HelperError::NotAuthorized => formatter.write_str("Avbrutet: lösenordet godkändes inte."),
            HelperError::Failed(message) => formatter.write_str(message),
        }
    }
}

impl std::error::Error for HelperError {}

/// Runs `command` through this computer's way of asking for administrator rights. `stdin` carries
/// secrets and other payloads, never argv.
pub fn run_helper(command: &Command, stdin: Option<&[u8]>) -> Result<Vec<u8>, HelperError> {
    platform::elevation().run(command, stdin)
}
