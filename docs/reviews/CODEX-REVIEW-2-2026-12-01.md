# Codex review, second pass, 2026-12-01

Two more read-only Codex lanes (gpt-6.1-sol, medium) read areas the first pass did not cover, on master `f6b75b68`; each finding was re-checked by hand against the code and the C# baseline `5e5a9ce5`. Static review only: no build, no test, no run.

## Lane C: `pr-app` presenters, viewmodels, services, viewing, viewport, startup, misc, localization

- **Fixed (low):** `FileHashService` did not unregister a cancelled flight from `in_flight` (`misc/file_hash.rs` about 457: the cleanup was skipped when `flight.cancel` was set). Each cancelled duplicate check left one entry per path until that same path was hashed again; the 16 MiB LRU does not bound this map. C# removes the entry on every completion (`FileHashService.cs` 66-72), so this was a Rust-only divergence. Fix: always remove when `Arc::ptr_eq` matches (a newer flight for the same path is never removed). The killer test `a_w8_lane_a_file_hash_killers::get_keeps_a_cancelled_flight_registered_after_the_worker_ends` pinned the old behaviour with a wrong comment ("C# keeps it"); it is inverted (`get_unregisters_a_cancelled_flight_after_the_worker_ends`, no fixed delay) and fails on the old code (checked).
- Recovery check and retry, token-based Compare, viewport size callback and geometry: no further finding with evidence.

## Lane D: `pr-shell`, `pr-app` windowing/input/menus/overlay, `pr-l10n`, `pr-imaging-raw`, manual update HTTP

- **Logged, not changed (P-474, low):** `pr-l10n/src/loader.rs` about 305-320 stats a language file (limit 1 MiB), then `read_all_text` reads it whole before checking the length, so a file replaced by a multi-GiB one in between (or a failed stat) is read unbounded, on the UI thread for reload/switch. Same stat, `ReadAllText`, check order in C# `LanguageLoader.ReadFolder`. Needs a concurrent writer in the app's own `Languages` folder.
- Startup, composition, single instance, shutdown, recovery wiring, windowing, input, menus, overlay, RAW parser/header: no finding with evidence. The manual update flow only fetches metadata and opens the release page (no installer download or run), has an HTTPS check, a destination URL check and a per-chunk body limit.

## Limits

"No finding" is not a safety certificate. Behaviour that depends on codec output, shell extensions, the real update server and Windows re-entrancy still needs execution tests. First pass: [CODEX-REVIEW-2026-12-01.md](CODEX-REVIEW-2026-12-01.md).
