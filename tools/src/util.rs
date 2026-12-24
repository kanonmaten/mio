//! Small helpers that reproduce the Python standard-library behaviour the gate relied on.

use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus};
use std::time::{SystemTime, UNIX_EPOCH};

/// What an executable is called here: `core-tests` on Unix, `core-tests.exe` on Windows.
pub const EXE_SUFFIX: &str = if cfg!(windows) { ".exe" } else { "" };

/// The Swift shared library the portable harness links against.
pub fn shared_library(stem: &str) -> String {
    if cfg!(windows) { format!("{stem}.dll") } else { format!("lib{stem}.so") }
}

/// Where a command can send output nobody reads: `/dev/null` on Unix, `NUL` on Windows.
pub fn null_device() -> &'static str {
    if cfg!(windows) { "NUL" } else { "/dev/null" }
}

/// The variable a loader searches for shared libraries: `LD_LIBRARY_PATH` on Unix, `PATH` on
/// Windows, which has no separate variable for it.
pub fn library_path_variable() -> &'static str {
    if cfg!(windows) { "PATH" } else { "LD_LIBRARY_PATH" }
}

/// `directories` ahead of the current value of the loader variable, in the platform's separator.
pub fn library_path(directories: &[PathBuf]) -> Result<std::ffi::OsString, String> {
    let existing = std::env::var_os(library_path_variable()).unwrap_or_default();
    let mut parts: Vec<PathBuf> = directories.to_vec();
    parts.extend(std::env::split_paths(&existing));
    std::env::join_paths(parts).map_err(|error| error.to_string())
}

/// The repository root: the parent of this crate's directory.
pub fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("tools/ lives inside the repository")
        .to_path_buf()
}

/// The Swift compiler the harnesses use; `SWIFT_EXECUTABLE` overrides `swiftc`.
pub fn swift_executable_name() -> String {
    std::env::var("SWIFT_EXECUTABLE").unwrap_or_else(|_| "swiftc".to_owned())
}

/// `shutil.which`: a name with a separator is checked as a path, otherwise `PATH` is searched.
/// Windows names its programs with an extension (`cargo.exe`), so there `name` is also tried with
/// each extension in `PATHEXT`, the way a shell resolves it.
pub fn which(name: &str) -> Option<PathBuf> {
    which_where(name, |_| true)
}

/// [`which`] among the programs `accept` lets through.
fn which_where(name: &str, accept: impl Fn(&Path) -> bool) -> Option<PathBuf> {
    if name.is_empty() {
        return None;
    }
    if is_path_name(name) {
        let path = Path::new(name);
        return is_executable(path).then(|| path.to_path_buf());
    }
    let paths = std::env::var_os("PATH")?;
    candidates(name)
        .iter()
        .find_map(|candidate| {
            std::env::split_paths(&paths).map(|directory| directory.join(candidate)).find(|path| is_executable(path) && accept(path))
        })
}

/// A name the shell would look up as a path: either separator counts on Windows, so a full
/// `C:\…\swiftc.exe` from `SWIFT_EXECUTABLE` is taken as given.
fn is_path_name(name: &str) -> bool {
    name.contains('/') || (cfg!(windows) && name.contains('\\'))
}

/// The names to look for: the one given, and on Windows the same with `PATHEXT`'s extensions.
#[cfg(unix)]
fn candidates(name: &str) -> Vec<String> {
    vec![name.to_owned()]
}

#[cfg(windows)]
fn candidates(name: &str) -> Vec<String> {
    let extensions = std::env::var("PATHEXT").unwrap_or_else(|_| ".COM;.EXE;.BAT;.CMD".to_owned());
    let mut names = vec![name.to_owned()];
    names.extend(extensions.split(';').filter(|extension| !extension.is_empty()).map(|extension| format!("{name}{extension}")));
    names
}

/// Whether the shell would run this file. Unix has an execute bit; Windows has none, and decides
/// by extension (the tools looked up here — swiftc, uv, cargo — are .exe there).
fn is_executable(path: &Path) -> bool {
    let Ok(metadata) = path.metadata() else { return false };
    if !metadata.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        metadata.permissions().mode() & 0o111 != 0
    }
    #[cfg(windows)]
    {
        let extension = path.extension().and_then(OsStr::to_str).map(str::to_ascii_lowercase);
        matches!(extension.as_deref(), Some("exe" | "com" | "cmd" | "bat"))
    }
}

/// `bash`, which the workflow lint pipes every `run:` script into.
///
/// Git for Windows installs it outside `PATH` when only Git's `cmd` directory is on it, so the
/// usual install locations are tried before giving up. Windows' own `bash.exe` is skipped: it starts
/// WSL, which fails without a Linux distribution and otherwise sees other paths.
pub fn bash() -> Option<PathBuf> {
    if let Some(found) = which_where("bash", |path| !(cfg!(windows) && starts_wsl(path))) {
        return Some(found);
    }
    if !cfg!(windows) {
        return None;
    }
    let program_files = ["ProgramFiles", "ProgramW6432"]
        .iter()
        .filter_map(std::env::var_os)
        .map(|root| PathBuf::from(root).join("Git"));
    let local = std::env::var_os("LOCALAPPDATA").map(|root| PathBuf::from(root).join("Programs").join("Git"));
    for installed in program_files.chain(local) {
        for relative in ["bin/bash.exe", "usr/bin/bash.exe"] {
            let candidate = installed.join(relative);
            if is_executable(&candidate) {
                return Some(candidate);
            }
        }
    }
    None
}

/// Whether this `bash` lies where Windows keeps its WSL launchers.
fn starts_wsl(path: &Path) -> bool {
    path.to_string_lossy().split(['/', '\\']).any(|part| ["system32", "sysnative", "windowsapps"].contains(&part.to_ascii_lowercase().as_str()))
}

/// Python's `str.splitlines()`: it also breaks on \v, \f, \x1c–\x1e, U+0085, U+2028 and U+2029,
/// and treats \r\n as one break. The trailing-whitespace check numbers lines the same way.
pub fn splitlines(text: &str) -> Vec<&str> {
    let mut lines = Vec::new();
    let mut start = 0;
    let mut characters = text.char_indices().peekable();
    while let Some((index, character)) = characters.next() {
        if matches!(
            character,
            '\n' | '\r' | '\x0b' | '\x0c' | '\x1c' | '\x1d' | '\x1e' | '\u{85}' | '\u{2028}' | '\u{2029}'
        ) {
            lines.push(&text[start..index]);
            let mut end = index + character.len_utf8();
            if character == '\r' && text[end..].starts_with('\n') {
                characters.next();
                end += 1;
            }
            start = end;
        }
    }
    if start < text.len() {
        lines.push(&text[start..]);
    }
    lines
}

/// Python's `str.isspace()` for one character: Unicode White_Space plus \x1c–\x1f.
pub fn is_python_space(character: char) -> bool {
    character.is_whitespace() || ('\x1c'..='\x1f').contains(&character)
}

/// `line != line.rstrip()`.
pub fn has_trailing_whitespace(line: &str) -> bool {
    line.chars().next_back().is_some_and(is_python_space)
}

/// `str.strip()`.
pub fn python_strip(text: &str) -> &str {
    text.trim_matches(is_python_space)
}

/// `datetime.now(timezone.utc).isoformat()`, e.g. `2026-11-17T07:43:34.734705+00:00`.
pub fn utc_now_iso() -> String {
    let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default();
    let seconds = now.as_secs() as i64;
    let micros = now.subsec_micros();
    let (year, month, day) = civil_from_days(seconds.div_euclid(86_400));
    let of_day = seconds.rem_euclid(86_400);
    let time = format!("{:02}:{:02}:{:02}", of_day / 3600, of_day % 3600 / 60, of_day % 60);
    // isoformat() leaves out the fraction when it is exactly zero.
    let fraction = if micros == 0 { String::new() } else { format!(".{micros:06}") };
    format!("{year:04}-{month:02}-{day:02}T{time}{fraction}+00:00")
}

/// Days since 1970-01-01 to a proleptic Gregorian date (Howard Hinnant's algorithm).
fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let day_of_era = z.rem_euclid(146_097);
    let year_of_era = (day_of_era - day_of_era / 1460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let shifted_month = (5 * day_of_year + 2) / 153;
    let day = (day_of_year - (153 * shifted_month + 2) / 5 + 1) as u32;
    let month = if shifted_month < 10 { shifted_month + 3 } else { shifted_month - 9 } as u32;
    let year = year_of_era + era * 400 + i64::from(month <= 2);
    (year, month, day)
}

/// A command the way Python's CalledProcessError prints it: `['swiftc', '--version']`.
pub fn command_repr(command: &Command) -> String {
    let quote = |part: &OsStr| format!("'{}'", part.to_string_lossy());
    let parts: Vec<String> = std::iter::once(command.get_program())
        .chain(command.get_args())
        .map(quote)
        .collect();
    format!("[{}]", parts.join(", "))
}

/// `subprocess.run(..., check=True)` with inherited output.
pub fn run_checked(command: &mut Command) -> Result<(), String> {
    let status = command.status().map_err(|error| error.to_string())?;
    check_status(command, status)
}

/// A finished command's exit code. A command killed by a signal has no code, and Python's
/// convention — which the gate's messages and results follow — is to report the negative signal
/// number. Windows has no signal number, so there a killed command counts as 1.
pub fn exit_code(status: ExitStatus) -> i32 {
    match status.code() {
        Some(code) => code,
        None => {
            #[cfg(unix)]
            {
                use std::os::unix::process::ExitStatusExt;
                -status.signal().unwrap_or(1)
            }
            #[cfg(windows)]
            {
                1
            }
        }
    }
}

pub fn check_status(command: &Command, status: ExitStatus) -> Result<(), String> {
    if status.success() {
        return Ok(());
    }
    let repr = command_repr(command);
    Err(match status.code() {
        Some(code) => format!("Command '{repr}' returned non-zero exit status {code}."),
        None => {
            #[cfg(unix)]
            {
                use std::os::unix::process::ExitStatusExt;
                format!("Command '{repr}' died with signal {}.", status.signal().unwrap_or(0))
            }
            #[cfg(windows)]
            {
                format!("Command '{repr}' died without an exit code.")
            }
        }
    })
}

/// Turns a possibly relative path into an absolute one, resolving symlinks in the existing
/// part, like `Path.resolve()` on a path that may not exist yet.
pub fn resolve(path: &Path) -> PathBuf {
    let absolute = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir().unwrap_or_default().join(path)
    };
    if let Ok(resolved) = absolute.canonicalize() {
        return without_verbatim_prefix(resolved);
    }
    match (absolute.parent(), absolute.file_name()) {
        (Some(parent), Some(name)) => resolve(parent).join(name),
        _ => absolute,
    }
}

/// `canonicalize` returns `\\?\C:\…` paths on Windows; they are correct but unreadable in a log.
fn without_verbatim_prefix(path: PathBuf) -> PathBuf {
    if !cfg!(windows) {
        return path;
    }
    match path.to_string_lossy().strip_prefix(r"\\?\") {
        Some(rest) if rest.as_bytes().get(1) == Some(&b':') => PathBuf::from(rest),
        _ => path,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn windows_own_bash_is_wsl_and_gits_is_not() {
        for wsl in [r"C:\Windows\System32\bash.exe", r"C:\WINDOWS\system32\bash.EXE", r"C:\Users\namn\AppData\Local\Microsoft\WindowsApps\bash.exe"] {
            assert!(starts_wsl(Path::new(wsl)), "{wsl}");
        }
        for git in [r"C:\Program Files\Git\bin\bash.exe", r"C:\Users\namn\AppData\Local\Programs\Git\usr\bin\bash.exe", "/usr/bin/bash"] {
            assert!(!starts_wsl(Path::new(git)), "{git}");
        }
    }

    #[test]
    fn splitlines_matches_python() {
        assert_eq!(splitlines(""), Vec::<&str>::new());
        assert_eq!(splitlines("a\n"), ["a"]);
        assert_eq!(splitlines("a\r\nb\rc\n\nd"), ["a", "b", "c", "", "d"]);
        assert_eq!(splitlines("a\u{2028}b\u{85}c\x0cd"), ["a", "b", "c", "d"]);
    }

    #[test]
    fn trailing_whitespace_uses_python_spaces() {
        assert!(has_trailing_whitespace("x "));
        assert!(has_trailing_whitespace("x\u{a0}"));
        assert!(has_trailing_whitespace("x\x1f"));
        assert!(!has_trailing_whitespace("x\u{200b}"));
        assert!(!has_trailing_whitespace(""));
    }

    #[test]
    fn civil_dates() {
        assert_eq!(civil_from_days(0), (1970, 1, 1));
        assert_eq!(civil_from_days(20_774), (2026, 11, 17));
        assert_eq!(civil_from_days(11_016), (2000, 2, 29));
    }

    #[test]
    fn a_path_with_separators_is_looked_up_directly() {
        // The binary running these tests is executable by definition on both hosts.
        let me = std::env::current_exe().expect("test binary exists");
        assert_eq!(which(&me.to_string_lossy()), Some(me));
        assert_eq!(which("mio-verify-no-such-tool-6f3c"), None);
        assert_eq!(which(""), None);
    }

    #[test]
    fn executables_and_libraries_are_named_for_the_platform() {
        assert_eq!(EXE_SUFFIX, if cfg!(windows) { ".exe" } else { "" });
        assert_eq!(shared_library("Mio"), if cfg!(windows) { "Mio.dll" } else { "libMio.so" });
        assert_eq!(library_path_variable(), if cfg!(windows) { "PATH" } else { "LD_LIBRARY_PATH" });
        assert_eq!(null_device(), if cfg!(windows) { "NUL" } else { "/dev/null" });
        assert!(!library_path(&[PathBuf::from("/tmp/mio")]).expect("joined").is_empty());
    }
}
