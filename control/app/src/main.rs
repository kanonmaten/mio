//! `mio-control [--visa]`: the tray app; `--visa` also opens the window.

// No console window on Windows: the panel is a tray app, and a console-subsystem binary makes
// Windows attach a command prompt to every launch. Errors go to the log file instead (log::error).
// `not(test)` keeps the test harness a console app so `cargo test` output stays visible.
#![cfg_attr(all(windows, not(test)), windows_subsystem = "windows")]

fn main() {
    mio_control::run(std::env::args().any(|argument| argument == "--visa"));
}
