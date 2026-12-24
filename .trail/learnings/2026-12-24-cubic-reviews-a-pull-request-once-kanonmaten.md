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
---

## Decided
Cubic reviews a pull request once, when it is opened or leaves draft. Later pushes are reviewed only on request, with an incremental review that counts the new lines. Reviews of a public repo draw on a shared pool measured in reviewed lines, and a full review counts the whole diff again, so ask for a full one only when Cubic skipped the first.

## Tried and ruled out
- CodeRabbit, which reviewed only on request here, about once every 48 minutes. Never comment to it: it is no longer used.
- Reviewing the whole diff on every push: three large pull requests emptied the pool, and the check stood in progress for over an hour on four of them.
- Sending more requests while the check is in progress: it uses up more of the pool. Wait instead.

## Watch out
- Changelog lines next to each other conflict between parallel pull requests. Spread the entries out, or merge main into the branch and keep both sides.

In the code:
- `@cubic-dev-ai incremental review` after a push, `@cubic-dev-ai review this PR` only when the review was skipped.
- cubic.yaml: `incremental_commits: false`, `check_drafts: false`.
