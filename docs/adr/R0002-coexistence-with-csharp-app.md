# R0002: Coexistence with the C# app

**Status:** Accepted (2026-10-14)

## Context

The C# PhotoReview stays in daily use while this port is built. Both apps move/copy/delete real photos, keep an
operation journal and run startup reconcile/recovery over it (C# INV-6, ADR 0003). Two apps acting on one journal
could retry, undo or dismiss each other's operations.

## Decision

- Separate root `%LOCALAPPDATA%\PhotoReviewRs` for config, journal, sessions, logs, caches and window placement
  (`pr_core::app_paths`, port of `AppPaths.cs` with only the root and env var names changed).
- Separate env vars `PHOTOREVIEW_RS_DATA_ROOT` / `PHOTOREVIEW_RS_ISOLATE_CONFIG`.
- Separate single-instance prefix `PhotoReviewRs` and exe `PhotoReviewRs.exe`.
- File **formats** (config.json, operations.jsonl, session files) stay identical to C# so oracle tests can diff them.
- First run may import the C# `config.json` **read-only**; nothing is ever written back to the C# folder.

## Consequences

- Undo/Recovery in one app does not see the other app's actions; the user must finish pending recovery in the app
  that started it. To be stated in the release notes.
- Disk caches are not shared (more disk use, one cold start per app); accepted for safety.
- Guarded by `pr_core` tests `new_never_points_into_csharp_app_root` and `instance_prefix_differs_from_csharp_prefix`.

## First-run import (wired 2026-12-05, P-490)

- Imported only when all hold: the Rust `config.json` is certainly absent (an existing, corrupt, locked or unstattable one means a normal load); `LOCALAPPDATA` is set; the configuration is not isolated (`PHOTOREVIEW_RS_DATA_ROOT` with `PHOTOREVIEW_RS_ISOLATE_CONFIG`); a test did not replace the paths (unless it names a source itself); the C# file can be read and is a JSON object. Settings > Import and reloads never trigger it.
- Only `config.json` is read. Nothing in `%LOCALAPPDATA%\PhotoReview` is written, copied, renamed or deleted.
- The consent rule of `X-sec-import-consent` applies ([SH-2](ADR-D-2026-12-03-security-hardening.md)): external editors, Move / Copy actions with a network destination and remembered network folders are not written by the import. After the main window opens a Yes/No question (default No) lists them; Yes adds them (a failed save shows an error box and the question is not repeated). A `--smoke` run, a second instance that exits, or No leaves them out; Settings > Import of the C# `config.json` can add them later.
- Consequences for release notes: a new user inherits the other C# settings (actions, shortcuts, local destinations, confirmation options); a user who already ran the Rust app has a config and is not imported; deleting the Rust `config.json` imports again; if the C# file stays unreadable through the retries, defaults are written and the import is not retried.
- A manual `--smoke` run on a real profile performs the import, and shows the modal "settings repaired" box if the C# file needs repairs (as C# does for its own file): set both isolation variables for smoke runs.
