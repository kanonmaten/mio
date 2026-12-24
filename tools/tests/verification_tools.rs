//! Verify diagnostics cannot silently pass when Swift reports concurrency warnings, and that the
//! workflow contracts catch a missing safety-critical setting.

use mio_verify::concurrency::concurrency_warnings;
use mio_verify::project::{powershell_reads_as_utf8, workflow_contract_issues};
use serde_json::{Value, json};

#[test]
fn actor_sendability_and_swift6_notes_fail_the_gate() {
    let fixtures = [
        "App.swift:5: warning: main actor-isolated value cannot be referenced here\n",
        "App.swift:8: warning: capture of 'work' with non-Sendable type in a closure\n",
        "App.swift:10: warning: passing argument may introduce data races\n",
        "App.swift:12: warning: unsafe operation\n  note: this is an error in the Swift 6 language mode\n",
    ];
    for fixture in fixtures {
        assert_eq!(concurrency_warnings(fixture).len(), 1, "{fixture}");
    }
}

#[test]
fn ordinary_sdk_deprecation_and_clean_output_do_not_fail_concurrency() {
    assert!(concurrency_warnings("App.swift:2: warning: oldAPI was deprecated in iOS 26\n").is_empty());
    assert!(concurrency_warnings("Build succeeded\n").is_empty());
}

#[cfg(not(target_os = "macos"))]
#[test]
fn native_mode_cannot_claim_ios_checks_off_macos() {
    let output = std::process::Command::new(env!("CARGO_BIN_EXE_mio-verify"))
        .args(["concurrency", "--native"])
        .output()
        .expect("mio-verify runs");
    assert_eq!(output.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&output.stdout).contains("No native check ran"));
}

#[test]
fn skipped_control_panel_is_partial_and_relaxes_the_rust_floor() {
    use mio_verify::gate::{result_label, rust_floor};
    assert_eq!(result_label(false, false, false), "PASS (Linux synthetic gates)");
    assert_eq!(result_label(false, false, true), "PARTIAL");
    assert_eq!(result_label(false, true, true), "PARTIAL");
    assert_eq!(result_label(true, false, true), "FAIL");
    assert_eq!(rust_floor(false), (1, 92, 0));
    assert_eq!(rust_floor(true), (1, 88, 0));
}

#[test]
fn verify_accepts_skip_control_as_a_plain_flag() {
    let run = |arguments: &[&str]| {
        std::process::Command::new(env!("CARGO_BIN_EXE_mio-verify"))
            .args(arguments)
            .output()
            .expect("mio-verify runs")
    };
    let help = run(&["verify", "--skip-control", "--help"]);
    assert_eq!(help.status.code(), Some(0));
    assert!(String::from_utf8_lossy(&help.stdout).contains("[--skip-control]"));
    assert_eq!(run(&["verify", "--skip-control=yes"]).status.code(), Some(2));
}

fn job(commands: &[&str]) -> Value {
    let steps: Vec<Value> = commands.iter().map(|command| json!({"run": command})).collect();
    json!({"runs-on": "xcode-27", "steps": steps})
}

#[test]
fn ipa_workflow_requires_parallel_ipa_and_test_jobs() {
    let mut workflow = json!({"jobs": {
        "ipa": job(&[
            r#"xcodebuild -configuration Release CURRENT_PROJECT_VERSION="$GITHUB_RUN_NUMBER" build"#,
            "zip Mio-unsigned.ipa; echo > Mio-buildinfo.txt",
        ]),
        "test": job(&[
            "xcodebuild -only-testing:MioTests test-without-building",
            "xcodebuild -only-testing:MioUITests test-without-building",
            r#"cargo run --locked --manifest-path "$GITHUB_WORKSPACE/tools/Cargo.toml" -- concurrency --native"#,
        ]),
    }});
    assert!(workflow_contract_issues("build-unsigned-ipa.yml", &workflow).is_empty());
    // A plan job on Linux may choose the tests; the IPA job may wait for it (MIO-28), but never for
    // the tests.
    workflow["jobs"]["plan"] = json!({"runs-on": "ubuntu-24.04", "steps": [{"run": "echo run=true"}]});
    workflow["jobs"]["test"]["needs"] = json!("plan");
    workflow["jobs"]["ipa"]["needs"] = json!("plan");
    assert!(workflow_contract_issues("build-unsigned-ipa.yml", &workflow).is_empty());
    workflow["jobs"]["ipa"]["needs"] = json!(["plan"]);
    assert!(workflow_contract_issues("build-unsigned-ipa.yml", &workflow).is_empty());
    workflow["jobs"]["ipa"]["needs"] = json!("test");
    assert_eq!(workflow_contract_issues("build-unsigned-ipa.yml", &workflow), ["IPA- och testjobb på xcode-27"]);
    workflow["jobs"]["ipa"]["needs"] = json!(["plan", "test"]);
    assert_eq!(workflow_contract_issues("build-unsigned-ipa.yml", &workflow), ["IPA- och testjobb på xcode-27"]);
    workflow["jobs"]["ipa"].as_object_mut().expect("job").remove("needs");
    workflow["jobs"]["extra"] = job(&["true"]);
    assert_eq!(workflow_contract_issues("build-unsigned-ipa.yml", &workflow), ["IPA- och testjobb på xcode-27"]);
    workflow["jobs"].as_object_mut().expect("jobs").remove("extra");
    workflow["jobs"]["test"]["steps"].as_array_mut().expect("steps").pop();
    workflow["jobs"]["ipa"]["runs-on"] = json!("macos-latest");
    workflow["jobs"]["ipa"]["steps"][0]["run"] = json!("xcodebuild -configuration Release build");
    let issues = workflow_contract_issues("build-unsigned-ipa.yml", &workflow);
    for expected in ["byggnummer från körningens nummer", "IPA- och testjobb på xcode-27", "native strict-concurrencydiagnostik"] {
        assert!(issues.iter().any(|issue| issue == expected), "{expected} missing from {issues:?}");
    }
}

#[test]
fn windows_workflow_keeps_the_verifier_the_gateway_and_our_checks() {
    let mut workflow = json!({"jobs": {"windows": {
        "runs-on": "windows-latest",
        "steps": [
            {"run": "cargo clippy --locked --manifest-path tools/Cargo.toml --all-targets -- -D warnings"},
            {"run": "cargo test --locked --manifest-path tools/Cargo.toml"},
            {"run": "cargo clippy --locked --manifest-path server/Cargo.toml --all-targets -- -D warnings"},
            {"run": "cargo test --locked --manifest-path server/Cargo.toml"},
            {"run": "./tools/target/debug/mio-verify.exe project"},
            {"run": "./tools/target/debug/mio-verify.exe verify --skip-swift"},
        ],
    }}});
    assert!(workflow_contract_issues("verify-windows.yml", &workflow).is_empty());

    workflow["jobs"]["windows"]["runs-on"] = json!("ubuntu-24.04");
    workflow["jobs"]["windows"]["steps"] = json!([{"run": "echo skipped"}]);
    let issues = workflow_contract_issues("verify-windows.yml", &workflow);
    assert_eq!(issues.len(), 5);
    for expected in [
        "Windows-köraren",
        "verifierarens lint och tester",
        "gatewayens lint och tester",
        "strukturkontrollen på Windows",
        "grinden på Windows",
    ] {
        assert!(issues.iter().any(|issue| issue == expected), "{expected} missing from {issues:?}");
    }

    // Two steps that only together mention the verifier and `project` must not satisfy it.
    workflow["jobs"]["windows"]["runs-on"] = json!("windows-latest");
    workflow["jobs"]["windows"]["steps"] = json!([
        {"run": "cargo clippy --locked --manifest-path tools/Cargo.toml"},
        {"run": "cargo test --locked --manifest-path tools/Cargo.toml"},
        {"run": "cargo clippy --locked --manifest-path server/Cargo.toml"},
        {"run": "cargo test --locked --manifest-path server/Cargo.toml"},
        {"run": "echo mio-verify"},
        {"run": "echo project"},
    ]);
    assert_eq!(
        workflow_contract_issues("verify-windows.yml", &workflow),
        ["strukturkontrollen på Windows", "grinden på Windows"]
    );

    // The gateway's two commands must not stand in for the verifier's.
    workflow["jobs"]["windows"]["steps"] = json!([
        {"run": "cargo clippy --locked --manifest-path server/Cargo.toml"},
        {"run": "cargo test --locked --manifest-path server/Cargo.toml"},
        {"run": "./tools/target/debug/mio-verify.exe project"},
        {"run": "./tools/target/debug/mio-verify.exe verify --skip-swift"},
    ]);
    assert_eq!(
        workflow_contract_issues("verify-windows.yml", &workflow),
        ["verifierarens lint och tester"]
    );

    // And one workspace's test must not stand in for its lint.
    workflow["jobs"]["windows"]["steps"] = json!([
        {"run": "cargo test --locked --manifest-path tools/Cargo.toml"},
        {"run": "cargo clippy --locked --manifest-path server/Cargo.toml"},
        {"run": "cargo test --locked --manifest-path server/Cargo.toml"},
        {"run": "./tools/target/debug/mio-verify.exe project"},
        {"run": "./tools/target/debug/mio-verify.exe verify --skip-swift"},
    ]);
    assert_eq!(
        workflow_contract_issues("verify-windows.yml", &workflow),
        ["verifierarens lint och tester"]
    );
}

#[test]
fn a_powershell_script_with_swedish_text_needs_a_byte_order_mark() {
    assert!(powershell_reads_as_utf8(b"Write-Host 'ok'"));
    assert!(powershell_reads_as_utf8("\u{feff}Write-Host 'går'".as_bytes()));
    assert!(!powershell_reads_as_utf8("Write-Host 'går'".as_bytes()));
    // The mark alone is not enough: this "å" is Latin-1.
    assert!(!powershell_reads_as_utf8(b"\xef\xbb\xbfWrite-Host 'g\xe5r'"));
}

#[test]
fn linux_workflow_requires_the_shared_gate_and_evidence_artifact() {
    let mut workflow = json!({"jobs": {"verify": {
        "runs-on": "ubuntu-24.04",
        "container": "swift:6.4.3-noble",
        "steps": [
            {"run": r#"cargo run --locked --manifest-path "$GITHUB_WORKSPACE/tools/Cargo.toml" -- verify --logs-dir "$RUNNER_TEMP/mio-verification""#},
            {"uses": "actions/upload-artifact@v7"},
        ],
    }}});
    assert!(workflow_contract_issues("verify-linux.yml", &workflow).is_empty());

    workflow["jobs"]["verify"]["container"] = json!("ubuntu:latest");
    workflow["jobs"]["verify"]["steps"][0]["run"] = json!("echo skipped");
    workflow["jobs"]["verify"]["steps"].as_array_mut().expect("steps").pop();
    let issues = workflow_contract_issues("verify-linux.yml", &workflow);
    assert_eq!(issues.len(), 3);
    for expected in [
        "Ubuntu 24.04 och Swift 6.4.3 Noble",
        "den gemensamma verifieraren med sparad loggplats",
        "uppladdning av verifieringsbevis",
    ] {
        assert!(issues.iter().any(|issue| issue == expected), "{expected} missing from {issues:?}");
    }
}
