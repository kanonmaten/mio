//! What several of the page tests need to stand in for: a login entry the panel can read and set.

use std::path::PathBuf;

use mio_control_core::platform::LoginEntry;

/// The login entry as a file in a temporary folder, which is what the panel writes on Linux.
pub struct FileLoginEntry(pub PathBuf);

impl LoginEntry for FileLoginEntry {
    fn is_enabled(&self) -> bool {
        self.0.exists()
    }

    fn set(&self, on: bool) -> Result<(), String> {
        let fail = |error: std::io::Error| error.to_string();
        if on {
            if let Some(parent) = self.0.parent() {
                std::fs::create_dir_all(parent).map_err(fail)?;
            }
            std::fs::write(&self.0, "[Desktop Entry]
").map_err(fail)
        } else {
            match std::fs::remove_file(&self.0) {
                Err(error) if error.kind() != std::io::ErrorKind::NotFound => Err(fail(error)),
                _ => Ok(()),
            }
        }
    }
}

/// No login entry at all: a test that never opens Datorn.
pub struct NoLoginEntry;

impl LoginEntry for NoLoginEntry {
    fn is_enabled(&self) -> bool {
        false
    }

    fn set(&self, _on: bool) -> Result<(), String> {
        Ok(())
    }
}
