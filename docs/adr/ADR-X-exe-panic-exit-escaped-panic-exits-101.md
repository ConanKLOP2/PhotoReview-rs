# ADR-X-exe-panic-exit: A panic that escapes ShellStartup::run ends the process with exit code 101

- **Status:** Proposed (draft by DOC-ADR-DRAFTS, 2026-10-23; not accepted by the lead)
- **PARITY row:** `X-exe-panic-exit` in `docs/PARITY.md` ("Different"; proving test "planned")

## Context
`ShellStartup::run` never panics by contract (17e T5) and its panic hook already wrote the forced log. C# ended an unhandled exception with the CLR crash code. R0003 names three places for `catch_unwind`; D-W8B6-41 adds none to `main`.

## Decision
No fourth `catch_unwind`: an escaped panic ends the process with Rust's default exit code 101 after the hook's log (D-W8B6-54).

## Consequences
The exit code differs from the CLR code; no dialog beyond the log. The `run_main` exit-code seam stays testable without a window. The proving test is not yet written.
