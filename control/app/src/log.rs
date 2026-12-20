//! Errors the panel cannot show in its own window. On Windows the binary runs without a console
//! (see main.rs), so they are appended to a log file next to the verification receipts; on Unix
//! they go to stderr as before. The service journals are deliberately not used — the panel adds
//! nothing to them (journal.rs). Logging must never take the panel down.

#[cfg(windows)]
use std::path::{Path, PathBuf};

/// `%LOCALAPPDATA%\mio-control\mio-control.log`, next to the `verifiering` receipts.
#[cfg(windows)]
fn default_path() -> Option<PathBuf> {
    std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .map(|state| state.join("mio-control").join("mio-control.log"))
}

/// Appends one timestamped line, ignoring any failure to write.
#[cfg(windows)]
fn append(path: &Path, message: &str) {
    use std::io::Write as _;
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let line = format!("{} mio-control: {message}\n", chrono::Local::now().format("%Y-%m-%d %H:%M:%S"));
    if let Ok(mut file) = std::fs::OpenOptions::new().create(true).append(true).open(path) {
        let _ = file.write_all(line.as_bytes());
    }
}

/// Reports an error the window cannot show. Never fails.
pub fn error(message: &str) {
    #[cfg(windows)]
    if let Some(path) = default_path() {
        append(&path, message);
    }
    #[cfg(not(windows))]
    eprintln!("mio-control: {message}");
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;

    #[test]
    fn append_creates_the_file_and_adds_timestamped_lines() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("mio-control.log");
        append(&path, "första felet");
        append(&path, "andra felet");
        let text = std::fs::read_to_string(&path).unwrap();
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines.len(), 2);
        assert!(lines[0].ends_with(" mio-control: första felet"), "{}", lines[0]);
        assert!(lines[1].ends_with(" mio-control: andra felet"), "{}", lines[1]);
        assert!(lines[0].len() > " mio-control: första felet".len(), "timestamp first: {}", lines[0]);
    }

    #[test]
    fn append_creates_missing_parent_directories() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("ny").join("mapp").join("mio-control.log");
        append(&path, "felet");
        assert!(std::fs::read_to_string(&path).unwrap().contains("mio-control: felet"));
    }

    #[test]
    fn an_unwritable_path_is_ignored() {
        let temp = tempfile::tempdir().unwrap();
        let blocker = temp.path().join("blocker");
        std::fs::write(&blocker, "inte en katalog").unwrap();
        append(&blocker.join("mio-control.log"), "felet");
    }
}
