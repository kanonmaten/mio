---
title: "Cubic reviews a pull request once and later pushes only on request, because reviews share a pool of lines"
author: Kanonmaten
date: 2026-12-24
branch: mio-137-docs-facts
id: l-e75897a3
scope: repo
status: active
replaces: l-f39c042d
src: agent
touches:
  - cubic.yaml
  - docs/DECISIONS.md
  - tools/src/gate.rs
  - tools/src/util.rs
  - server/install.ps1
  - transcription-server/install.ps1
  - control/install.ps1
---

## Decided
Cubic reviews a pull request once, when it is opened or leaves draft. Later pushes are reviewed only on request, with an incremental review that counts the new lines. Reviews of a public repo draw on a shared pool measured in reviewed lines, and a full review counts the whole diff again, so ask for a full one only when Cubic skipped the first.
The PC runs Windows 11, so scripts and the panel must work in the PowerShell that ships with it (5.1), and a passing local check there says little about the gateway, the panel or Pianissimo. Run their own test suites by hand and let the pull request build the iOS app before trusting a change.

## Tried and ruled out
- CodeRabbit, which reviewed only on request here, about once every 48 minutes. Never comment to it: it is no longer used.
- Reviewing the whole diff on every push: three large pull requests emptied the pool, and the check stood in progress for over an hour on four of them.
- Sending more requests while the check is in progress: it uses up more of the pool. Wait instead.
- Trusting the full local check on Windows: it skips the gateway, the panel and Pianissimo and still ends without an error, only marked as partial.
- Trusting the portable Swift tests for view code: they do not compile the SwiftUI views. Reading main-actor state from a plain closure passed locally and failed in the iOS build.
- Looking up bash on PATH: Windows finds the WSL launcher first, which fails when no Linux is installed.

## Watch out
- Changelog lines next to each other conflict between parallel pull requests. Spread the entries out, or merge main into the branch and keep both sides.

In the code:
- `@cubic-dev-ai incremental review` after a push, `@cubic-dev-ai review this PR` only when the review was skipped.
- cubic.yaml: `incremental_commits: false`, `check_drafts: false`.
- PowerShell 5.1 reads a script without a byte order mark in the old code page, so Swedish letters break. Save scripts with one.
- With errors set to stop, a program that only writes to stderr ends the script, even when it succeeded.
- `sc` is an alias for Set-Content there and writes a file instead of asking the service manager. Write `sc.exe`.
- No installer has been run as administrator since these fixes; only parts of them were tried.

- `cargo run --locked --manifest-path tools/Cargo.toml -- verify` ends as PARTIAL on Windows (tools/src/gate.rs).
- `starts_wsl` in tools/src/util.rs skips System32\bash.exe.
- server/install.ps1, transcription-server/install.ps1, control/install.ps1.
- The iOS build is .github/workflows/build-unsigned-ipa.yml.
