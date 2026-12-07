//! The one place the platform decides how the gateway's files are kept private.
//!
//! Under systemd every file is created 0600 and the state directory 0700, so the counters, the
//! usage ledger, `gateway.env` and the backup key with its copies are readable by the service
//! account only. Windows has no mode bits: a new file there carries the access control list (ACL)
//! it inherits from its directory, so the protection is the ACL `server/install.ps1` puts on
//! `%ProgramData%\mio-gateway` — the service account, Administrators and SYSTEM, with the
//! inheritance from `C:\ProgramData` removed, since every local user can read that one.
//!
//! This module applies the mode bits where the platform has them and adds nothing where it does
//! not, so nothing here claims a protection the platform cannot apply. A gateway started by hand
//! on Windows, in a directory the installer never touched, writes files other local users can
//! read, and `docs/DECISIONS.md` says so.

use std::fs::{DirBuilder, File, OpenOptions};
use std::io;
use std::path::Path;

/// A file that must not exist yet, so a key or a copy can never overwrite one (0600 on Unix).
pub fn create_new_private(path: &Path) -> io::Result<File> {
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    options.open(path)
}

/// A file that is replaced when it exists: the counter and usage files, and `gateway.env` (0600
/// on Unix).
pub fn replace_private(path: &Path) -> io::Result<File> {
    let mut options = OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    options.open(path)
}

/// The backup directory, and its parents (0700 on Unix).
pub fn create_directory(path: &Path) -> io::Result<()> {
    let mut builder = DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder.create(path)
}

/// Flushes the directory entry of a file that was just renamed into place, so the rename survives
/// a power cut. Unix opens the directory and syncs it; Windows cannot open a directory as a file,
/// so there is nothing to wait for there. NTFS keeps the rename consistent through its journal, but
/// that is a weaker promise: a power cut right after the call can still lose the newest counters or
/// backup on Windows. Everything this protects is replaced anyway — the counters on the next
/// reservation, the backup on the next night.
#[cfg(unix)]
pub fn sync_directory(path: &Path) -> io::Result<()> {
    File::open(path)?.sync_all()
}

#[cfg(windows)]
pub fn sync_directory(_directory: &Path) -> io::Result<()> {
    Ok(())
}
