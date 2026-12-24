//! Uppdateringar: which parts of Mio are behind the repo, and the script that updates them.
//!
//! Each installer records the commit it was installed from (`commit` next to the program). A part
//! is behind when its directory changed between that commit and the repo's upstream. The updates
//! run in the default terminal as the user, because the installers ask for `sudo` themselves and must never run
//! as root from files the user can edit.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use unicode_width::UnicodeWidthChar as _;

use crate::platform;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Part {
    Repo,
    Gateway,
    Pianissimo,
    Model,
    Panel,
    System,
}

impl Part {
    pub const ALL: [Part; 6] = [Part::Repo, Part::Gateway, Part::Pianissimo, Part::Model, Part::Panel, Part::System];

    pub fn id(self) -> &'static str {
        match self {
            Part::Repo => "repo",
            Part::Gateway => "gateway",
            Part::Pianissimo => "pianissimo",
            Part::Model => "model",
            Part::Panel => "panel",
            Part::System => "system",
        }
    }

    pub fn title(self) -> &'static str {
        match self {
            Part::Repo => "Mio-repot",
            Part::Gateway => "AI-gatewayen",
            Part::Pianissimo => "Pianissimos serverkod",
            Part::Model => "Pianissimo-modellen",
            Part::Panel => "Mio Kontroll",
            Part::System => "Systempaket",
        }
    }

    /// Parts whose installed version cannot be read on this computer, which are offered anyway
    /// because running their step is harmless and is how they get current.
    pub fn always_offered(self) -> bool {
        // `control/install.ps1` writes no commit file, so the panel can only be reinstalled.
        self == Part::Panel && cfg!(windows)
    }

    /// The repo directory and the installed commit file of the parts built from the repo.
    fn installed_from(self) -> Option<(&'static str, &'static str)> {
        match self {
            Part::Gateway => Some(("server", "opt/mio-gateway/commit")),
            Part::Pianissimo => Some(("transcription-server", "opt/mio-transcription/commit")),
            Part::Panel => Some(("control", "usr/local/lib/mio-control/commit")),
            _ => None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RepoState {
    pub head: String,
    /// New commits on the upstream branch after `git fetch`.
    pub behind: u32,
    /// Tracked files have changes; `git pull --ff-only` is refused then.
    pub dirty: bool,
    /// `git fetch` failed (offline); `behind` is from the last fetch.
    pub fetch_failed: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PartState {
    UpToDate,
    Behind,
    NotInstalled,
    /// Installed, but which version is not known (installed before the commit was recorded).
    Unknown(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UpdateState {
    pub repo: Result<RepoState, String>,
    /// Gateway, Pianissimo and Panel.
    pub parts: Vec<(Part, PartState)>,
    pub system: Result<u32, String>,
}

impl UpdateState {
    pub fn part(&self, part: Part) -> Option<&PartState> {
        self.parts.iter().find(|(each, _)| *each == part).map(|(_, state)| state)
    }

    /// What "Uppdatera allt" runs: the pull, every part not known to be current, the model (it
    /// checks itself and does nothing when current) and the system packages when there are any.
    pub fn everything(&self) -> Vec<Part> {
        let mut steps = vec![Part::Repo];
        for (part, state) in &self.parts {
            if matches!(state, PartState::Behind | PartState::Unknown(_)) {
                steps.push(*part);
            }
        }
        if !matches!(self.part(Part::Pianissimo), None | Some(PartState::NotInstalled)) {
            steps.push(Part::Model);
        }
        if matches!(self.system, Ok(count) if count > 0) {
            steps.push(Part::System);
        }
        steps.sort_by_key(|part| Part::ALL.iter().position(|each| each == part));
        steps
    }

    /// Why nothing can be pulled, if so.
    pub fn blocked(&self) -> Option<String> {
        match &self.repo {
            Err(message) => Some(message.clone()),
            Ok(repo) if repo.dirty => Some("Mio-repot har ändringar som inte är sparade i git, så det uppdateras inte. Spara eller ångra dem först.".into()),
            Ok(_) => None,
        }
    }
}

/// What `git rev-parse --local-env-vars` lists: variables with which a calling git points every
/// git below it at its own repository. A pre-push hook in a linked worktree gets `GIT_DIR`, and
/// `-C <repo>` does not override it, so a child git would read or write the caller's repo.
pub(crate) const REPO_ENV: [&str; 15] = [
    "GIT_ALTERNATE_OBJECT_DIRECTORIES",
    "GIT_CONFIG",
    "GIT_CONFIG_PARAMETERS",
    "GIT_CONFIG_COUNT",
    "GIT_OBJECT_DIRECTORY",
    "GIT_DIR",
    "GIT_WORK_TREE",
    "GIT_IMPLICIT_WORK_TREE",
    "GIT_GRAFT_FILE",
    "GIT_INDEX_FILE",
    "GIT_NO_REPLACE_OBJECTS",
    "GIT_REPLACE_REF_BASE",
    "GIT_PREFIX",
    "GIT_SHALLOW_FILE",
    "GIT_COMMON_DIR",
];

/// `git -C <repo>` without input or error output, and without an inherited repository.
fn git_command(repo: &Path) -> Command {
    let mut command = Command::new("git");
    for name in REPO_ENV {
        command.env_remove(name);
    }
    command.arg("-C").arg(repo).stdin(Stdio::null()).stderr(Stdio::null());
    platform::hide_console_window(&mut command);
    command
}

fn git(repo: &Path, arguments: &[&str]) -> Option<String> {
    let output = git_command(repo).args(arguments).output().ok()?;
    output.status.success().then(|| String::from_utf8_lossy(&output.stdout).trim().to_owned())
}

fn is_commit(text: &str) -> bool {
    text.len() == 40 && text.bytes().all(|byte| byte.is_ascii_hexdigit())
}

/// Reads the repo and the installed commits. `root` is `/` except in tests.
pub fn probe(repo: &Path, root: &Path, fetch: bool) -> UpdateState {
    let repo_state = read_repo(repo, fetch);
    let target = git(repo, &["rev-parse", "@{upstream}"]).or_else(|| git(repo, &["rev-parse", "HEAD"]));
    let parts = platform::updates()
        .parts()
        .iter()
        .filter(|part| part.installed_from().is_some())
        .map(|part| {
            let state = if part.always_offered() {
                PartState::Unknown("installerad av install.ps1; kör steget för att byta program".into())
            } else {
                part_state(*part, repo, root, target.as_deref())
            };
            (*part, state)
        })
        .collect();
    UpdateState { repo: repo_state, parts, system: platform::updates().pending() }
}

fn read_repo(repo: &Path, fetch: bool) -> Result<RepoState, String> {
    let head = git(repo, &["rev-parse", "HEAD"]).ok_or_else(|| format!("Hittar inte Mio-repot i {}.", repo.display()))?;
    let fetch_failed = fetch && git(repo, &["fetch", "--quiet"]).is_none();
    let behind = git(repo, &["rev-list", "--count", "HEAD..@{upstream}"]).and_then(|count| count.parse().ok()).unwrap_or(0);
    let dirty = git(repo, &["status", "--porcelain", "--untracked-files=no"]).is_none_or(|changes| !changes.is_empty());
    Ok(RepoState { head, behind, dirty, fetch_failed })
}

fn part_state(part: Part, repo: &Path, root: &Path, target: Option<&str>) -> PartState {
    let Some((directory, stamp)) = part.installed_from() else { return PartState::Unknown(String::new()) };
    let stamp = root.join(stamp);
    let installed_dir = stamp.parent().map(Path::to_path_buf).unwrap_or_default();
    let Ok(text) = std::fs::read_to_string(&stamp) else {
        return if installed_dir.exists() {
            PartState::Unknown("installerad före versionsmärkningen; uppdatera en gång så syns den".into())
        } else {
            PartState::NotInstalled
        };
    };
    let installed = text.trim();
    let Some(target) = target.filter(|_| is_commit(installed)) else {
        return PartState::Unknown("okänd version".into());
    };
    let status = git_command(repo).args(["diff", "--quiet", installed, target, "--", directory]).status();
    match status.map(|status| status.code()) {
        Ok(Some(0)) => PartState::UpToDate,
        Ok(Some(1)) => PartState::Behind,
        _ => PartState::Unknown("installerad från en commit som inte finns i repot".into()),
    }
}

pub fn count_packages(text: &str) -> u32 {
    text.lines().filter(|line| !line.trim().is_empty()).count() as u32
}

/// Single-quotes `text` for bash.
pub fn shell_quote(text: &str) -> String {
    format!("'{}'", text.replace('\'', r"'\''"))
}

/// Single-quotes `text` for PowerShell, where a `'` inside is written doubled.
pub fn powershell_quote(text: &str) -> String {
    format!("'{}'", text.replace('\'', "''"))
}

/// How many packages `winget upgrade` lists. The summary comes right after the last row, and its
/// wording changes with the language and version, so a row is told by its columns: text starts where
/// the header's first three columns do. The count ends at the first other line, since a second table
/// lists packages that `winget upgrade --all` leaves alone.
pub fn count_winget_packages(text: &str) -> u32 {
    let lines: Vec<&str> = text.lines().collect();
    let Some(dashes) = lines.iter().position(|line| line.trim_start().starts_with("---")) else { return 0 };
    let Some(header) = dashes.checked_sub(1).map(|index| lines[index]) else { return 0 };
    // winget draws its progress on the header's own line, with a carriage return before the header.
    let header = header.rsplit('\r').next().unwrap_or(header);
    // Columns are where the terminal shows them, so a wide character moves the next word two cells.
    let starts = |line: &str| -> Vec<usize> {
        let mut before = ' ';
        let mut column = 0;
        line.chars()
            .filter_map(|character| {
                let starts = (before == ' ' && character != ' ').then_some(column);
                before = character;
                column += character.width().unwrap_or(0);
                starts
            })
            .collect()
    };
    let columns: Vec<usize> = starts(header).into_iter().take(3).collect();
    lines[dashes + 1..]
        .iter()
        .take_while(|line| {
            let words = starts(line);
            columns.iter().all(|column| words.contains(column))
        })
        .count() as u32
}

/// The script the user's default terminal runs, in this platform's own shell.
pub fn script(repo: &Path, steps: &[Part], keep_autostart: bool) -> String {
    platform::updates().script(repo, steps, keep_autostart)
}

/// The rows the page shows: what this computer's installers can update at all.
pub fn parts() -> &'static [Part] {
    platform::updates().parts()
}

/// What the package step does on this computer, for the row that shows it.
pub fn package_note() -> &'static str {
    platform::updates().package_note()
}

/// How the update steps run on this computer, for the page's own description.
pub fn terminal_note() -> &'static str {
    platform::updates().terminal_note()
}

/// Opens `script` in the terminal the user picked as their default.
pub fn launch(script: &str) -> Result<(), String> {
    platform::updates().launch(script)
}

/// The repo the panel was built from; `control/install.sh` builds in place. On Windows the `\\?\`
/// prefix `canonicalize` adds is stripped, because PowerShell cannot resolve relative paths from a
/// verbatim location (MIO-106).
pub fn built_from() -> PathBuf {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    without_verbatim_prefix(path.canonicalize().unwrap_or(path))
}

/// `canonicalize` on Windows answers with the `\\?\` verbatim prefix. PowerShell 5.1 accepts it in
/// `Set-Location` but then has no drive for the location (`$PWD.Drive` is null), so the update
/// script's relative `& '.\control\install.ps1'` hands the installer a verbatim path whose
/// `Join-Path` throws and the update stops at that step. Strip the prefix; `\\?\UNC\server\share`
/// is the verbatim spelling of the UNC path `\\server\share`.
#[cfg(windows)]
fn without_verbatim_prefix(path: PathBuf) -> PathBuf {
    use std::ffi::OsString;
    use std::os::windows::ffi::{OsStrExt, OsStringExt};

    let wide: Vec<u16> = path.as_os_str().encode_wide().collect();
    const VERBATIM: [u16; 4] = [b'\\' as u16, b'\\' as u16, b'?' as u16, b'\\' as u16];
    if !wide.starts_with(&VERBATIM) {
        return path;
    }
    const UNC: [u16; 4] = [b'U' as u16, b'N' as u16, b'C' as u16, b'\\' as u16];
    if wide[4..].starts_with(&UNC) {
        let mut stripped = vec![b'\\' as u16, b'\\' as u16];
        stripped.extend_from_slice(&wide[8..]);
        return PathBuf::from(OsString::from_wide(&stripped));
    }
    PathBuf::from(OsString::from_wide(&wide[4..]))
}

#[cfg(not(windows))]
fn without_verbatim_prefix(path: PathBuf) -> PathBuf {
    path
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    fn run(directory: &Path, arguments: &[&str]) {
        let status = git_command(directory).args(arguments)
            .env("GIT_AUTHOR_NAME", "t").env("GIT_AUTHOR_EMAIL", "t@t").env("GIT_COMMITTER_NAME", "t").env("GIT_COMMITTER_EMAIL", "t@t")
            .stdout(Stdio::null()).stderr(Stdio::null()).status().unwrap();
        assert!(status.success(), "git {arguments:?}");
    }

    #[cfg(unix)]
    fn commit(directory: &Path, file: &str, text: &str) -> String {
        let path = directory.join(file);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
        run(directory, &["add", "."]);
        run(directory, &["commit", "-q", "-m", file]);
        git(directory, &["rev-parse", "HEAD"]).unwrap()
    }

    #[cfg(unix)]
    #[test]
    fn a_part_is_behind_only_when_its_directory_changed_upstream() {
        behind_scenario();
    }

    /// A pre-push hook in a linked worktree runs with `GIT_DIR` (and friends) set to that repo,
    /// and `verify` runs these tests from it. The scenario is rerun in a child process with that
    /// environment pointing at a decoy repo, which must come out untouched.
    #[cfg(unix)]
    #[test]
    fn git_ignores_a_repo_inherited_from_a_calling_git() {
        const CHILD: &str = "MIO_TEST_INHERITED_GIT_DIR";
        if std::env::var_os(CHILD).is_some() {
            behind_scenario();
            return;
        }
        let temp = tempfile::tempdir().unwrap();
        let decoy = temp.path().join("decoy");
        std::fs::create_dir_all(&decoy).unwrap();
        run(&decoy, &["init", "-q", "-b", "main"]);
        let before = commit(&decoy, "README", "decoy");
        let output = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "updates::tests::git_ignores_a_repo_inherited_from_a_calling_git", "--test-threads=1"])
            .env(CHILD, "1")
            .env("GIT_DIR", decoy.join(".git"))
            .env("GIT_WORK_TREE", &decoy)
            .env("GIT_INDEX_FILE", decoy.join(".git/index"))
            .output()
            .unwrap();
        assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stdout));
        assert_eq!(git(&decoy, &["rev-parse", "HEAD"]), Some(before));
        assert_eq!(git(&decoy, &["config", "--get", "core.bare"]).as_deref(), Some("false"));
        assert_eq!(git(&decoy, &["status", "--porcelain"]).as_deref(), Some(""));
    }

    #[cfg(unix)]
    fn behind_scenario() {
        let temp = tempfile::tempdir().unwrap();
        let (origin, clone, root) = (temp.path().join("origin"), temp.path().join("clone"), temp.path().join("root"));
        std::fs::create_dir_all(&origin).unwrap();
        run(&origin, &["init", "-q", "-b", "main"]);
        let first = commit(&origin, "server/a.rs", "1");
        commit(&origin, "control/a.rs", "1");
        run(temp.path(), &["clone", "-q", origin.to_str().unwrap(), clone.to_str().unwrap()]);
        let installed = git(&clone, &["rev-parse", "HEAD"]).unwrap();
        for (stamp, commit) in [("opt/mio-gateway/commit", &first), ("usr/local/lib/mio-control/commit", &installed)] {
            std::fs::create_dir_all(root.join(stamp).parent().unwrap()).unwrap();
            std::fs::write(root.join(stamp), format!("{commit}\n")).unwrap();
        }
        // Upstream moves on in the gateway only.
        commit(&origin, "server/a.rs", "2");

        let state = probe(&clone, &root, true);
        let repo = state.repo.clone().unwrap();
        assert_eq!((repo.behind, repo.dirty, repo.fetch_failed), (1, false, false));
        assert_eq!(state.part(Part::Gateway), Some(&PartState::Behind));
        assert_eq!(state.part(Part::Panel), Some(&PartState::UpToDate));
        assert_eq!(state.part(Part::Pianissimo), Some(&PartState::NotInstalled));
        assert!(state.blocked().is_none());

        std::fs::write(clone.join("control/a.rs"), "local").unwrap();
        let state = probe(&clone, &root, false);
        assert!(state.repo.as_ref().unwrap().dirty);
        assert!(state.blocked().unwrap().contains("ändringar"));
        assert!(probe(&temp.path().join("nowhere"), &root, false).repo.is_err());
    }

    #[test]
    fn everything_runs_what_is_not_current_in_order() {
        let state = UpdateState {
            repo: Ok(RepoState { head: "x".into(), behind: 2, dirty: false, fetch_failed: false }),
            parts: vec![
                (Part::Gateway, PartState::Behind),
                (Part::Pianissimo, PartState::UpToDate),
                (Part::Panel, PartState::Unknown("okänd version".into())),
            ],
            system: Ok(3),
        };
        assert_eq!(state.everything(), [Part::Repo, Part::Gateway, Part::Model, Part::Panel, Part::System]);
        let quiet = UpdateState { parts: vec![(Part::Pianissimo, PartState::NotInstalled)], system: Ok(0), ..state };
        assert_eq!(quiet.everything(), [Part::Repo]);
    }

    #[test]
    fn powershell_quoting_doubles_the_quote() {
        assert_eq!(powershell_quote("it's"), "'it''s'");
        assert_eq!(powershell_quote("C:\\Mio"), "'C:\\Mio'");
    }

    /// The generated script must never embed a `\\?\` verbatim path: PowerShell 5.1 accepts it in
    /// `Set-Location` but then cannot resolve the script's relative paths (MIO-106).
    #[test]
    fn the_script_never_embeds_a_verbatim_path() {
        let text = script(&built_from(), &[Part::Repo, Part::Panel], true);
        assert!(!text.contains("\\\\?\\"), "script embeds a verbatim path:\n{text}");
    }

    #[cfg(windows)]
    #[test]
    fn built_from_has_no_verbatim_prefix() {
        let path = built_from();
        assert!(path.is_absolute());
        assert!(!path.to_string_lossy().starts_with("\\\\?\\"), "built_from() = {}", path.display());
    }

    #[cfg(windows)]
    #[test]
    fn the_verbatim_prefix_is_stripped() {
        use std::ffi::OsString;
        use std::os::windows::ffi::OsStringExt;
        let path = |text: &str| PathBuf::from(OsString::from_wide(&text.encode_utf16().collect::<Vec<_>>()));
        assert_eq!(without_verbatim_prefix(path(r"\\?\C:\Mio")), path(r"C:\Mio"));
        assert_eq!(without_verbatim_prefix(path(r"\\?\UNC\server\share\Mio")), path(r"\\server\share\Mio"));
        assert_eq!(without_verbatim_prefix(path(r"C:\Mio")), path(r"C:\Mio"));
        assert_eq!(without_verbatim_prefix(path(r"\\server\share\Mio")), path(r"\\server\share\Mio"));
    }

    /// The layout of winget 1.x: columns padded with spaces, and the summary right below the rows.
    #[test]
    fn winget_rows_are_counted_without_the_summary_below_them() {
        let output = concat!(
            "\r   - \r   \\ \rNamn            ID              Version Tillgänglig Källa\r\n",
            "-----------------------------------------------------------\r\n",
            "Mozilla Firefox Mozilla.Firefox 140.0   142.0       winget\r\n",
            "Kök för två     Git.Git         2.45.0  2.46.0      winget\r\n",
            "微信            Tencent.WeChat  3.9.10  3.9.12      winget\r\n",
            "3 uppgraderingar tillgängliga.\r\n",
            "\r\n",
            "Följande paket har en uppgradering men måste anges uttryckligen:\r\n",
            "Namn    ID              Version Tillgänglig Källa\r\n",
            "---------------------------------------------------\r\n",
            "Discord Discord.Discord 1.0.1   1.0.2       winget\r\n",
        );
        assert_eq!(count_winget_packages(output), 3);
        assert_eq!(count_winget_packages("Det gick inte att hitta några installerade paket som kan uppgraderas.\n"), 0);
        assert_eq!(count_winget_packages(""), 0);
    }

    /// The Windows script is only ever run by a person, so this asks PowerShell itself whether it
    /// parses, which is the closest CI on the Windows machine can get without running winget.
    #[cfg(windows)]
    #[test]
    fn the_windows_script_is_valid_powershell() {
        let text = script(Path::new(r"C:\Mio kopia"), &[Part::Repo, Part::Panel, Part::System], false);
        let path = std::env::temp_dir().join(format!("mio-kontroll-test-{}.ps1", std::process::id()));
        std::fs::write(&path, text.as_bytes()).unwrap();
        let output = std::process::Command::new("powershell.exe")
            .args(["-NoLogo", "-NoProfile", "-Command", "$null = [scriptblock]::Create((Get-Content -Raw -LiteralPath $env:MIO_TEST_SCRIPT))"])
            .env("MIO_TEST_SCRIPT", &path)
            .output()
            .unwrap();
        let _ = std::fs::remove_file(&path);
        assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    }

    /// The panel step run for real, against an installer that fails and one that works. A failed
    /// installer used to end in "Klart" (MIO-111). The process name is swapped for one that does not
    /// exist, so a panel that is open on this computer cannot hold the test.
    #[cfg(windows)]
    #[test]
    fn a_failed_panel_install_stops_the_windows_script() {
        let text = script(Path::new(r"C:\Mio"), &[Part::Panel], true);
        assert!(text.contains("while (Get-Process -Name 'mio-control'"), "{text}");
        for (code, ends_with_success) in [(1, false), (0, true)] {
            let repo = tempfile::tempdir().unwrap();
            std::fs::create_dir(repo.path().join("control")).unwrap();
            // The real installer runs cargo before it can succeed, which is what sets the code.
            std::fs::write(repo.path().join("control").join("install.ps1"), format!("cmd /c exit 0\r\nif ({code}) {{ exit {code} }}\r\n")).unwrap();
            let text = script(repo.path(), &[Part::Panel], true).replace("'mio-control'", "'mio-control-finns-inte'").replace("  Read-Host", "  # Read-Host");
            let path = repo.path().join("steg.ps1");
            std::fs::write(&path, [b"\xEF\xBB\xBF".as_slice(), text.as_bytes()].concat()).unwrap();
            let output = std::process::Command::new("powershell.exe")
                .args(["-NoLogo", "-NoProfile", "-ExecutionPolicy", "Bypass", "-File"])
                .arg(&path)
                .output()
                .unwrap();
            let shown = String::from_utf8_lossy(&output.stdout);
            assert_eq!(shown.contains("==> Klart"), ends_with_success, "{shown}");
            assert_eq!(shown.contains("Stoppade vid ett fel"), !ends_with_success, "{shown}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn the_script_stops_at_the_first_error_and_quotes_the_path() {
        let script = script(Path::new("/home/a b/it's/Mio"), &[Part::Repo, Part::Gateway, Part::Panel, Part::System], false);
        assert!(script.starts_with("set -euo pipefail\n"));
        assert!(script.contains("cd '/home/a b/it'\\''s/Mio'\n"));
        let order: Vec<usize> = ["git pull --ff-only", "./server/install.sh --utan-nyckel", "./control/install.sh --utan-autostart", "sudo pacman -Syu"]
            .iter()
            .map(|needle| script.find(needle).expect(needle))
            .collect();
        assert!(order.is_sorted());
        assert!(!script.contains("transcription-server"));
        assert!(script.contains("starta den igen"));
        assert!(script.contains("read -r _ || true' EXIT"), "waits for Enter in any terminal");
        let output = Command::new("bash").args(["-n", "-c", &script]).status().unwrap();
        assert!(output.success(), "bash accepts the script");
        assert_eq!(count_packages("linux 6.1 -> 6.2\n\nmesa 1 -> 2\n"), 2);
    }
}
