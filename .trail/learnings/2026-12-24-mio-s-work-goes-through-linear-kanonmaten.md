---
title: "Mio's work goes through Linear issues and pull requests that GitHub auto-merges after Cubic's check, with no approval required"
author: Kanonmaten
date: 2026-12-24
branch: mio-137-docs-facts
id: l-48541f63
scope: repo
status: active
replaces: l-2a1d9d9e
src: agent
touches:
  - cubic.yaml
  - CLAUDE.md
  - docs/DECISIONS.md
---

## Decided
User's choices 2026-11-21 and 22, with the reviewer changed 2026-12-07. Planning (features, bugs, phone and PC tests) lives in Linear, team Mio with key MIO (KAN until 2026-11-22; old links work). Every change goes on a branch named after the issue, through a pull request titled with the key. Claude turns on auto-merge when opening it. GitHub merges once the Linux jobs, the IPA job, the simulator tests and Cubic's check have passed for the last commit and no review thread is open. No approval is required, because Cubic never requests changes and a solo developer would only wait on themselves. One SemVer version covers the whole repo.

## Tried and ruled out
- Pushing straight to main: no review before main.
- The user pressing Merge on every pull request: too many clicks.
- Claude merging by hand: a pull request waited when the session ended, and nothing enforced waiting for the simulator tests.
- CodeRabbit as the reviewer: it reviewed this repo only on request, about once every 48 minutes. Cubic replaced it.
- Letting the iOS jobs skip when the app is untouched: a required check that skips stalls auto-merge, so they run on every pull request.

## Watch out
- A review thread left open by anyone but Cubic blocks the merge until it is resolved.
- The Windows check is not among the required ones, so a change that breaks the gateway or the panel on Windows can merge.

In the code:
- `gh pr merge <n> --auto --squash --delete-branch`; `--disable-auto` to hold one.
- cubic.yaml has Cubic's settings; .coderabbit.yaml is gone.
- .github/workflows/build-unsigned-ipa.yml and verify-windows.yml.
