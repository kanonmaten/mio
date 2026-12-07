//! How the panel calls the root helper: `pkexec <helper> <group> …` on Linux, with the payload on
//! stdin. On Windows there is no equivalent yet — see [`crate::platform::Elevation`].

use crate::command::Command;
use crate::platform;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HelperError {
    /// The helper or the program that elevates is not installed.
    Missing,
    /// The password dialog was closed or the user is not allowed.
    NotAuthorized,
    /// This platform has no way to run the helper yet. Loud on purpose: the panel must not look
    /// like it saved something when it did not.
    Unsupported,
    /// The helper refused or the command failed; the message is the helper's, in Swedish.
    Failed(String),
}

impl std::fmt::Display for HelperError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            HelperError::Missing => formatter.write_str("Mio Kontrolls hjälpare är inte installerad. Kör control/install.sh."),
            HelperError::NotAuthorized => formatter.write_str("Avbrutet: lösenordet godkändes inte."),
            HelperError::Unsupported => formatter.write_str(
                "Mio Kontroll kan ännu inte köra något som kräver administratörsrättigheter på Windows. \
                 På Linux frågar panelen om lov via polkit; Windows har ingen motsvarighet som går att \
                 fråga var femte sekund för statusen. Inget ändrades.",
            ),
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
