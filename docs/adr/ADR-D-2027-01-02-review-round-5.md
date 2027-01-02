# ADR-D-2027-01-02-review-round-5: differences from C# added by review round 5

- **Status:** Proposed, acted on (2027-01-02, choices not confirmed by the owner).
- **Rows:** P-664..P-677 in `docs/PROPOSED-DECISIONS.md` (full rules and alternatives there); `D-settings-save-session-only` and `D-r5-*` in `docs/PARITY.md`.
- **Skipped items:** P-678..P-681, open.

## Context
A review of the joined app listed defects and gaps. The verified ones were built on `feat/r5-int`. Most touch Rust-only features; some change what the user sees in behaviour ported from C#.

## Decision
- **Settings save (P-664).** C# reports success when `config.json` cannot be read or backed up and the settings only stay in memory. Rust still applies them to the session and closes the dialog, then warns that they were not saved. The file formats and what is written do not change. The toggle switches that save on their own stay silent, as before.
- **Keys, menus and status line (P-667, P-668).** Auto-advance (off by default), F1, Ctrl+`,`, edit keys in the Classic quick edit, new right-click submenus, key names in menus and hover texts, notes after a rating, Move or Delete, wrapped status lines. A key or action the user bound keeps its meaning.
- **Develop (P-669..P-672)**, **library (P-673)**, **culling batches (P-674)**, **export (P-665, P-675)**, **import (P-666)**, **assistant off switch and key note (P-676)**, **AI log (P-677)**: Rust-only features and their limits.

## Safety
File actions of the new culling commands go through the existing batch path (question, Recycle Bin checks, journal, one Undo) and refuse when a flag on disk no longer says rejected. No journal or `config.json` format changes. Export still never overwrites a file.

## Not verified
Nothing of this round was tried in the running app, looked at by eye (either language, any scale) or run on real photos or a real Recycle Bin. No mutation run. Ignored native tests and the new nightly step were not run.
