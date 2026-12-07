//! Compile and run Mio's portable Swift core with XCTest, without an iOS SDK.
//!
//! Platform boundaries are substituted: Keychain settings, native microphone and
//! converter, UIKit presentation, and Apple's URLSession.bytes API. Transports always
//! fail unless a test injects a fake, so this harness cannot send network/model traffic.
//! Models, repositories, capture pipeline, view models and coordinators use workspace
//! sources. This is not an Xcode, UI, Keychain, converter or Apple transport test.
//!
//! The source rewrites below must stay byte-for-byte what the earlier Python harness
//! produced; the substituted Swift lives in `tools/swift/`.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use regex::Regex;

use crate::util::{
    EXE_SUFFIX, check_status, library_path, library_path_variable, root, run_checked,
    shared_library, swift_executable_name, which,
};

/// The suite normally takes a minute after it compiles; a test that hangs must not hold the gate
/// for ever, and a suite that stopped is a failed run rather than a pass or a skip.
const SUITE_TIMEOUT: Duration = Duration::from_secs(180);

pub const SOURCES: &[&str] = &[
    "Mio/Models/MioNavigationModels.swift",
    "Mio/MioNavigationCoordinator.swift",
    "Mio/MioDayContext.swift",
    "Mio/Services/MioConnectionDiscovery.swift",
    "Mio/Models/MioSessionModels.swift",
    "Mio/Models/TranscriptionModels.swift",
    "Mio/Models/SpeechPauseDetector.swift",
    "Mio/Models/MioContentModels.swift",
    "Mio/Models/MioAssistantModels.swift",
    "Mio/Models/MioAnalysisModels.swift",
    "Mio/Models/MioEverydayContext.swift",
    "Mio/Models/MioDiagnosticsModels.swift",
    "Mio/Models/MioPairing.swift",
    "Mio/Models/MioAnalysisSchedule.swift",
    "Mio/Services/MioProtectedFileWriter.swift",
    "Mio/Services/MioLog.swift",
    "Mio/Services/MioStores.swift",
    "Mio/Services/MioStoreMigration.swift",
    "Mio/Services/MioMetricArchive.swift",
    "Mio/Services/MioDeletionJournal.swift",
    "Mio/Services/MioAssistantRepository.swift",
    "Mio/Services/MioContentRepository.swift",
    "Mio/Services/MioDiagnosticsRepository.swift",
    "Mio/Services/SessionRepository.swift",
    "Mio/Models/MioDirectCommands.swift",
    "Mio/Models/MioCapturePolicies.swift",
    "Mio/Services/MioWakeWordDetector.swift",
    "Mio/Models/MioLessonReview.swift",
    "Mio/Models/MioVocabulary.swift",
    "Mio/Models/MioExamPlanning.swift",
    "Mio/Models/MioDailyDigest.swift",
    "Mio/Models/MioHealthCheck.swift",
    "Mio/Models/MioSigning.swift",
    "Mio/Services/MioBackupService.swift",
    "Mio/MioMaintenanceState.swift",
    "Mio/Models/MioOperationOutcome.swift",
    "Mio/Services/MioSystemActionPort.swift",
    "Mio/MioContentViewModel.swift",
    "Mio/MioQuestionWorkflow.swift",
    "Mio/MioWorkflowCoordinator.swift",
    "Mio/MioAssistantViewModel.swift",
    "Mio/MioAnalysisCoordinator.swift",
    "Mio/Services/LiveTranscriptionPipeline.swift",
    "Mio/Models/MioListeningActivityState.swift",
    "Mio/Models/MioListeningActivityMapping.swift",
    "Mio/Models/MioLessonNotesProgress.swift",
    "Mio/Models/MioWeekPlanner.swift",
    "Mio/Models/MioHandoffModels.swift",
    "Mio/Models/MioSuggestedQuestions.swift",
];

pub const TESTS: &[&str] = &[
    "MioTests/MioCloudTests.swift",
    "MioTests/MioPairingTests.swift",
    "MioTests/MioAnalysisScheduleTests.swift",
    "MioTests/MioContentModelsTests.swift",
    "MioTests/MioWakeWordDetectorTests.swift",
    "MioTests/MioDirectNoteTests.swift",
    "MioTests/MioEverydayCaptureTests.swift",
    "MioTests/MioLessonNotesV2Tests.swift",
    "MioTests/MioVocabularyTests.swift",
    "MioTests/MioExamPlanningTests.swift",
    "MioTests/MioSimplicityTests.swift",
    "MioTests/MioBackupTests.swift",
    "MioTests/MioNavigationTests.swift",
    "MioTests/MioWeekPlannerTests.swift",
    "MioTests/MioHandoffTests.swift",
    "MioTests/MioConnectionDiscoveryTests.swift",
    "MioTests/MioHealthRefreshTests.swift",
    "MioTests/MioAnswerNoteTests.swift",
    "MioTests/MioLessonFreshnessTests.swift",
    "MioTests/MioContextTests.swift",
    "MioTests/MioDiagnosticsTests.swift",
    "MioTests/MioStoreMigrationTests.swift",
    "MioTests/MioTaskDiscoveryTests.swift",
    "MioTests/MioCoordinatorContextTests.swift",
    "MioTests/MioAnalysisTests.swift",
    "MioTests/MioAssistantTests.swift",
    "MioTests/MioContentRepositoryTests.swift",
    "MioTests/MioSessionRepositoryTests.swift",
    "MioTests/MioSessionModelsTests.swift",
    "MioTests/MioCaptureLifecycleTests.swift",
    "MioTests/AudioReliabilityTests.swift",
    "MioTests/MioSpeechPauseDetectorTests.swift",
    "MioTests/MioSpeakerAndResumeTests.swift",
    "MioTests/MioQuestionWorkflowTests.swift",
    "MioTests/MioWorkflowTests.swift",
    "MioTests/MioWorkflowRaceTests.swift",
    "MioTests/MioDeletionRecoveryTests.swift",
    "MioTests/MioProtectedFileWriterTests.swift",
    "MioTests/MioIntegrationTests.swift",
    "MioTests/MioBackgroundPresenceTests.swift",
];

// testCurrentSessionSnapshotWinsOverEarlierPersistedCopy was once UI-only; it is now included
// with the UIKit boundaries substituted.

const CLOUD_BOUNDARY: &str = include_str!("../swift/cloud-boundary.swift");
const CAPTURE_BOUNDARY: &str = include_str!("../swift/capture-boundary.swift");
/// What corelibs Foundation lacks on Windows (`utsname`, `uname`); the app sources stay unchanged.
#[cfg(windows)]
const WINDOWS_PLATFORM: &str = include_str!("../swift/windows-platform.swift");

fn read(root: &Path, relative: &str) -> Result<String, String> {
    std::fs::read_to_string(root.join(relative)).map_err(|error| format!("{relative}: {error}"))
}

fn find_from(source: &str, needle: &str, from: usize) -> Result<usize, String> {
    source[from..]
        .find(needle)
        .map(|offset| from + offset)
        .ok_or_else(|| "substring not found".to_owned())
}

/// The index just past the brace that closes the one at `opening`.
pub fn balanced_end(source: &str, opening: usize) -> Result<usize, String> {
    let bytes = source.as_bytes();
    let (mut index, mut depth) = (opening + 1, 1);
    while depth > 0 {
        match bytes.get(index) {
            Some(b'{') => depth += 1,
            Some(b'}') => depth -= 1,
            Some(_) => {}
            None => return Err("unbalanced braces in Swift source".to_owned()),
        }
        index += 1;
    }
    Ok(index)
}

/// Find a named function's balanced body in these controlled Swift sources.
pub fn function_source<'a>(source: &'a str, name: &str) -> Result<&'a str, String> {
    let pattern = Regex::new(&format!(r"(?:static )?func {}\(", regex::escape(name))).expect("valid pattern");
    let found = pattern
        .find(source)
        .ok_or_else(|| format!("Expected Swift function is missing: {name}"))?;
    let opening = find_from(source, "{", found.end())?;
    Ok(&source[found.start()..balanced_end(source, opening)?])
}

pub fn portable_cloud_source(root: &Path) -> Result<String, String> {
    let source = read(root, "Mio/Services/MioCloudService.swift")?;
    let settings_start = find_from(&source, "@MainActor\nenum MioCloudSettings", 0)?;
    let service_start = find_from(&source, "enum MioCloudService", settings_start)?;
    let settings = &source[settings_start..service_start];
    // Preserve the real URL validation used by default coordinator closures.
    let endpoint = function_source(settings, "endpoint")?;
    let token_validation = function_source(settings, "validateToken")?;
    let platform_settings = format!(
        r#"@MainActor enum MioCloudSettings {{
    static let serverKey = "mio.cloud.server"
    static var serverAddress: String {{ UserDefaults.standard.string(forKey: serverKey) ?? "" }}
    static var isPaired: Bool {{ (try? endpoint(for: serverAddress)) != nil }}
    {endpoint}
    private {token_validation}
    static func connection() throws -> MioCloudConnection {{ throw MioCloudError.disabled }}
    static var credentialsReadable: Bool {{ true }}
    static func waitUntilCredentialsReadable() async throws {{ }}
}}
"#
    );
    let mut source = format!("{}{platform_settings}{}", &source[..settings_start], &source[service_start..]);
    source = source.replace("import Security", "import FoundationNetworking");
    // This Apple-only configuration property is get-only in corelibs Foundation.
    source = source.replace("        configuration.waitsForConnectivity = false\n", "");
    source.push('\n');
    source.push_str(CLOUD_BOUNDARY);
    // Only the Windows harness needs the platform shim; the Linux output stays byte-identical.
    #[cfg(windows)]
    source.push_str(WINDOWS_PLATFORM);
    Ok(source)
}

/// Keep real VM/pipeline logic; substitute only Apple capture/settings/device APIs.
pub fn portable_capture_source(root: &Path) -> Result<String, String> {
    let mut source = read(root, "Mio/MioViewModel.swift")?;
    for name in ["AVFoundation", "SwiftUI", "UIKit"] {
        source = source.replace(&format!("import {name}\n"), "");
    }
    source = source.replace(
        "return Self.durationFormatter.string(from: TimeInterval(seconds))",
        "return String(seconds)",
    );
    let marker = "    private static let durationFormatter: DateComponentsFormatter = {";
    let start = find_from(&source, marker, 0)?;
    let end = find_from(&source, "    }()", start)? + "    }()".len();
    source.replace_range(start..end, "");
    Ok(format!("\n{CAPTURE_BOUNDARY}{source}"))
}

/// The XCTMain registration for one test file: every `func test…()`, async ones wrapped.
pub fn test_registration(relative: &str, source: &str) -> Result<String, String> {
    let class = Regex::new(r"final class (\w+): XCTestCase").expect("valid pattern");
    let class_name = class
        .captures(source)
        .ok_or_else(|| format!("XCTest class missing in {relative}"))?[1]
        .to_owned();
    let test = Regex::new(r"func (test\w+)\(\)([^\{]*)\{").expect("valid pattern");
    let entries: Vec<String> = test
        .captures_iter(source)
        .map(|captures| {
            let (name, signature) = (&captures[1], &captures[2]);
            let mut function = format!("{class_name}.{name}");
            if signature.contains("async") {
                function = format!("asyncTest({function})");
            }
            format!("(\"{name}\", {function})")
        })
        .collect();
    Ok(format!("testCase([\n{}\n])", entries.join(",\n")))
}

/// Writes the generated Swift into `build` and returns (portable module file, test files, runner).
pub fn write_sources(root: &Path, build: &Path) -> Result<(std::path::PathBuf, Vec<std::path::PathBuf>, std::path::PathBuf), String> {
    let io = |error: std::io::Error| error.to_string();
    let cloud = build.join("MioCloudPortable.swift");
    std::fs::write(&cloud, portable_cloud_source(root)? + &portable_capture_source(root)?).map_err(io)?;
    let mut copied = Vec::new();
    let mut registrations = Vec::new();
    for relative in TESTS {
        let source = read(root, relative)?;
        registrations.push(test_registration(relative, &source)?);
        let path = build.join(Path::new(relative).file_name().expect("test file name"));
        std::fs::write(&path, source).map_err(io)?;
        copied.push(path);
    }
    let runner = build.join("main.swift");
    std::fs::write(&runner, format!("import XCTest\nXCTMain([\n{}\n])\n", registrations.join(",\n"))).map_err(io)?;
    Ok((cloud, copied, runner))
}

pub fn run(arguments: &[String]) -> u8 {
    if let Some(argument) = arguments.first() {
        if argument == "-h" || argument == "--help" {
            println!("usage: mio-verify swift-core\n\nCompile and run Mio's portable Swift core with XCTest, without an iOS SDK.");
            return 0;
        }
        eprintln!("mio-verify swift-core: error: unrecognized arguments: {}", arguments.join(" "));
        return 2;
    }
    let Some(swiftc) = which(&swift_executable_name()) else {
        eprintln!("Swift compiler unavailable; set SWIFT_EXECUTABLE to a compatible swiftc. No tests ran.");
        return 2;
    };
    if !cfg!(any(target_os = "linux", target_os = "windows")) {
        eprintln!("This harness uses Linux or Windows FoundationNetworking; run native XCTest through Xcode on Apple hosts. No tests ran.");
        return 2;
    }
    let Some(xctest) = XcTest::find(&swiftc) else {
        eprintln!(
            "XCTest for Swift on Windows was not found next to the toolchain (Platforms/*/Windows.platform/Developer/Library/XCTest-*). No portable Swift tests ran."
        );
        return 2;
    };
    match verify(&swiftc, &xctest) {
        Ok(Outcome::Passed) => 0,
        // A suite that stopped is a failure, not a check this host cannot run.
        Ok(Outcome::Unfinished) => 1,
        Err(error) => {
            eprintln!("Portable Swift core verification failed: {error}");
            1
        }
    }
}

/// A suite that ran and passed, or one that was still running when the deadline struck.
enum Outcome {
    Passed,
    Unfinished,
}

/// Where XCTest lives. Apple's XCTest comes with the SDK; Swift for Windows ships it in the
/// platform directory outside the default search path, so the module, the library and the runtime
/// DLLs must all be named, and the DLLs must be on `PATH` when the tests run.
struct XcTest {
    include: Option<PathBuf>,
    libraries: Option<PathBuf>,
    runtime: Vec<PathBuf>,
}

impl XcTest {
    /// Swift for Windows keeps XCTest and the `Testing` DLL it needs beside the toolchain.
    #[cfg(windows)]
    fn find(swiftc: &Path) -> Option<XcTest> {
        // The installer sets SDKROOT to …/Windows.platform/Developer/SDKs/Windows.sdk; the compiler
        // path is the fallback, and either one points at the platform's `Developer/Library`.
        let library = std::env::var_os("SDKROOT")
            .map(PathBuf::from)
            .and_then(|sdk| platform_library(&sdk))
            .or_else(|| platform_library(swiftc))?;
        let include = versioned(&library, "XCTest-")?.join("usr/lib/swift/windows");
        let libraries = architecture_directory(&include)?;
        // The suite needs XCTest's DLLs and the `Testing` DLL they load; with either one missing it
        // would fail in the loader, so say the check cannot run instead.
        let mut runtime = Vec::with_capacity(2);
        for prefix in ["XCTest-", "Testing-"] {
            let directory = versioned(&library, prefix)?.join(runtime_directory());
            if !directory.is_dir() {
                return None;
            }
            runtime.push(directory);
        }
        Some(XcTest { include: Some(include), libraries: Some(libraries), runtime })
    }

    /// Everywhere else the compiler's own search paths already hold XCTest.
    #[cfg(not(windows))]
    fn find(_swiftc: &Path) -> Option<XcTest> {
        Some(XcTest { include: None, libraries: None, runtime: Vec::new() })
    }
}

/// `…/Windows.platform/Developer/Library`, from the SDK in `SDKROOT` or from the compiler's own
/// installation (`Toolchains/<version>/usr/bin/swiftc`).
#[cfg(windows)]
fn platform_library(path: &Path) -> Option<PathBuf> {
    if let Some(developer) = path
        .ancestors()
        .find(|ancestor| ancestor.file_name().is_some_and(|name| name == "Developer"))
    {
        return Some(developer.join("Library"));
    }
    let install = path.ancestors().find(|ancestor| ancestor.join("Platforms").is_dir())?;
    // Several Swift versions can be installed side by side; the platform files must belong to the
    // compiler that compiles the tests, or the module and the library disagree.
    if let Some(version) = toolchain_version(path) {
        let matching = install.join("Platforms").join(version).join("Windows.platform/Developer/Library");
        if matching.is_dir() {
            return Some(matching);
        }
    }
    let platforms = std::fs::read_dir(install.join("Platforms")).ok()?;
    let mut found: Vec<PathBuf> = platforms
        .filter_map(|entry| entry.ok().map(|entry| entry.path().join("Windows.platform/Developer/Library")))
        .filter(|library| library.is_dir())
        .collect();
    found.sort();
    found.pop()
}

/// `…/Toolchains/6.4.3+Asserts/usr/bin/swiftc.exe` → `6.4.3`.
#[cfg(windows)]
fn toolchain_version(swiftc: &Path) -> Option<String> {
    let name = swiftc
        .ancestors()
        .filter_map(Path::file_name)
        .map(|name| name.to_string_lossy().into_owned())
        .find(|name| name.starts_with(|first: char| first.is_ascii_digit()) && name.contains('.'))?;
    Some(name.split('+').next().unwrap_or(&name).to_owned())
}

/// The one directory named `<prefix><version>`, such as `XCTest-6.4.3`.
#[cfg(windows)]
fn versioned(directory: &Path, prefix: &str) -> Option<PathBuf> {
    let entries = std::fs::read_dir(directory).ok()?;
    let mut found: Vec<PathBuf> = entries
        .filter_map(|entry| entry.ok().map(|entry| entry.path()))
        .filter(|path| {
            path.file_name().is_some_and(|name| name.to_string_lossy().starts_with(prefix)) && path.is_dir()
        })
        .collect();
    found.sort();
    found.pop()
}

/// The architecture inside the platform library that holds this build's `XCTest.lib`
/// (`x86_64`, `aarch64`, `i686`). Another architecture's library would not link, and standing in
/// for a missing one would report a compiler failure instead of a check this host cannot run.
#[cfg(windows)]
fn architecture_directory(directory: &Path) -> Option<PathBuf> {
    let architecture = match std::env::consts::ARCH {
        "aarch64" => "aarch64",
        "x86" => "i686",
        _ => "x86_64",
    };
    let matching = directory.join(architecture);
    matching.join("XCTest.lib").is_file().then_some(matching)
}

/// The DLL directory for this build, beside the platform library: `bin64` on x86_64, `bin64a` on
/// ARM64 and `bin32` on x86.
#[cfg(windows)]
fn runtime_directory() -> &'static str {
    match std::env::consts::ARCH {
        "aarch64" => "usr/bin64a",
        "x86" => "usr/bin32",
        _ => "usr/bin64",
    }
}

fn verify(swiftc: &Path, xctest: &XcTest) -> Result<Outcome, String> {
    let root = root();
    run_checked(Command::new(swiftc).arg("--version"))?;
    let temporary = tempfile::Builder::new()
        .prefix("mio-swift-core-")
        .tempdir()
        .map_err(|error| error.to_string())?;
    let build = temporary.path();
    let (cloud, copied_tests, runner) = write_sources(&root, build)?;
    let module_cache = build.join("module-cache");
    let library = build.join(shared_library("Mio"));
    run_checked(
        Command::new(swiftc)
            .args(["-swift-version", "5", "-module-cache-path"])
            .arg(&module_cache)
            .args(["-enable-testing", "-emit-library", "-emit-module", "-module-name", "Mio", "-emit-module-path"])
            .arg(build.join("Mio.swiftmodule"))
            .arg("-o")
            .arg(&library)
            .args(SOURCES.iter().map(|path| root.join(path)))
            .arg(&cloud),
    )?;
    let executable = build.join(format!("core-tests{EXE_SUFFIX}"));
    let mut link = Command::new(swiftc);
    link.args(["-swift-version", "5", "-module-cache-path"])
        .arg(&module_cache)
        .arg("-I")
        .arg(build)
        .arg("-L")
        .arg(build)
        .arg("-lMio");
    if let Some(include) = &xctest.include {
        link.arg("-I").arg(include);
    }
    if let Some(libraries) = &xctest.libraries {
        link.arg("-L").arg(libraries);
    }
    run_checked(link.args(&copied_tests).arg(&runner).arg("-o").arg(&executable))?;
    let mut directories = vec![build.to_path_buf()];
    directories.extend(xctest.runtime.iter().cloned());
    let path = library_path(&directories)?;
    println!("Portable core + capture lifecycle XCTest; native microphone/converter/network/UI boundaries excluded.");
    let mut suite = Command::new(&executable);
    suite.env(library_path_variable(), path).stdin(Stdio::null());
    let mut child = suite.spawn().map_err(|error| error.to_string())?;
    let deadline = Instant::now() + SUITE_TIMEOUT;
    loop {
        match child.try_wait().map_err(|error| error.to_string())? {
            Some(status) => return check_status(&suite, status).map(|()| Outcome::Passed),
            None if Instant::now() >= deadline => {
                let _ = child.kill();
                let _ = child.wait();
                // The suite started and stopped, so this is a failed check: FAIL, not SKIPPED.
                eprintln!(
                    "The portable suite did not finish within {} s; the run counts as failed. Run it again by hand to see where it stops.",
                    SUITE_TIMEOUT.as_secs()
                );
                return Ok(Outcome::Unfinished);
            }
            None => std::thread::sleep(Duration::from_millis(50)),
        }
    }
}
