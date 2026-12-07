---
title: "A refused upload ends in a reset on Windows, so the test accepts both outcomes"
author: Kanonmaten
date: 2026-12-07
branch: mio-82-gateway-windows
id: l-d4e483e0
scope: repo
status: active
src: agent
touches:
  - server/tests/backup.rs
  - server/tests/common/mod.rs
---

## Decided
- `server/tests/backup.rs` asserts the 413 for the over-the-limit upload on Unix, and on Windows accepts either the 413 or no reply at all; the copy count from `/v2/status` is the invariant that holds on both platforms. `Server::try_request` in `server/tests/common/mod.rs` returns `None` when the connection ended without an answer.
## Tried and ruled out
- Asserting `refused.is_none()` on Windows: the gateway refuses before reading the body, Windows resets the connection with 32 MiB unread, and whether the 413 has already been copied out of the kernel is timing, so the assertion can fail on a loaded machine.
- Reading the body while writing it (split stream and `select!`) would make the outcome deterministic, but it doubles the client in the test helper and covers nothing the copy count does not.
## Watch out
- The 32 MiB RST difference is only in the transport: the export is not stored either way. Do not "fix" it by reading the body before refusing, since that spends the memory the limit exists to save.
