# Codex review, third pass (pr-platform-win, deep), 2026-12-01

Two read-only Codex lanes (gpt-6.1-sol, medium) read `pr-platform-win` function by function on master `14939345`; every finding was re-checked by hand against the code and the C# baseline `5e5a9ce5`. Static review only: no build, no test, no run by Codex.

## Lane E: root files (IPC, instance keys, Recycle Bin, Explorer), `host/`, `http/`, `win32/`, `gfx/`

- **Fixed (medium):** `display_clock.rs` `worker_main` ended with `retire_worker`, which retires whatever handle is registered. A worker that had already retired itself (idle stop) could take the handle of the replacement started in between, so the next `get_timing` started a third worker while the second still ran (several vblank threads and estimators writing `published`). C# clears `_thread` only inside the lock of the idle branch. Now every worker has an id and retires only its own registration. Unit test `worker_identity_tests::a_retired_worker_does_not_retire_its_replacement`.
- **Fixed (low):** `instance_keys::canonical_key` used Rust `to_uppercase()`, so the sharp s became `SS` and the folders `Strasse` (with sharp s) and `Strasse` (with ss) shared one instance mutex and pipe. C# `ToUpperInvariant` keeps the sharp s. Now `pr_core::text::ignore_case_key`. Test `mutex_name_for_folders_differing_only_by_sharp_s_are_distinct`. Folder names with such letters now key like the C# app.
- Named pipe ACL/SID and cleanup, Recycle Bin and restore, Explorer COM/BSTR/PWSTR/PIDL, WinHTTP callbacks and buffers, window callbacks, GDI, memory probe, culture: no further finding with evidence.

## Lane F: `dialogs/`, `wic/`, `render/`, `shell_input/`, `shell_menus/`, `shell_overlay/`, `shell_startup/`, `shell_viewing/`

- **Fixed (medium):** Recovery "Show source" / "Show destination" held a `Ref` of the path across `show_in_explorer`; if `explorer.exe` failed to start, the error dialog's modal loop dispatched worker results into `update_details`, whose `borrow_mut` panicked and `dialog_proc` closed the Recovery window. C# passes a string, no borrow. Now the path is cloned first. No automated test (needs the native dialog); the change is mechanical.
- **Fixed (low):** `dialogs/native/template.rs` `put_string` wrote an embedded NUL of a caption (from a user language catalog) and then its terminator, so the Windows `DLGTEMPLATE` reader and the writer disagreed on the layout of everything after it. Now the string is cut at the first NUL. Test `put_string_tests::put_string_stops_at_an_embedded_nul`.
- **Logged (P-475, not changed):** `wic/exif_reader.rs` `PropVariant` has a safe `from_bytes` and a derived `Clone`, but `clear()` calls `PropVariantClear` assuming a zeroed or WIC-filled buffer. Safe code can build a `VT_UNKNOWN` with a bogus pointer or clone an owning variant and clear both. No current caller does (only tests and the golden harness build variants from bytes).
- `render/` and the other `shell_*` folders: no finding with evidence.

## Limits

"No finding" is not a safety certificate. Native behaviour (drivers, shell extensions, Win32/COM re-entrancy) still needs attended native tests. Earlier passes: [CODEX-REVIEW-2026-12-01.md](CODEX-REVIEW-2026-12-01.md), [CODEX-REVIEW-2-2026-12-01.md](CODEX-REVIEW-2-2026-12-01.md).
