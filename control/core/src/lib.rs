//! Mio Kontroll's core: everything that does not need a window, so it is tested on Linux and in CI.
//!
//! The system-facing work that differs between Linux and Windows sits behind [`platform`], one
//! trait per capability. The tray picks its own backend in `app/src/tray/`, and what needs no trait
//! (such as the helper being Linux only) stays beside the code that uses it.

pub mod ai_settings;
pub mod atomic;
pub mod backup;
pub mod command;
pub mod computer;
pub mod credit;
pub mod env_file;
pub mod format;
pub mod helper_client;
pub mod http;
pub mod journal;
pub mod pairing;
pub mod platform;
// The named pipe the Windows service listens on, with both ends in it so neither has to guess.
#[cfg(windows)]
pub mod pipe;
pub mod privileged;
pub mod probe;
pub mod settings;
pub mod setup;
pub mod single;
pub mod socket_owner;
pub mod status;
// The default terminal is a freedesktop matter; Windows runs scripts through PowerShell instead
// (`platform::windows`).
#[cfg(unix)]
pub mod terminal;
pub mod token;
pub mod transcription_settings;
pub mod updates;
pub mod tray_icon;
pub mod verification;
pub mod watch;
