# Task on progress

**Rule: one line per unit here (status, PR number); details belong in the PR body and `docs/PARITY.md`; new sections only for decisions or incidents.**
Keep this file under about 10 KB. When it grows, move old sections verbatim to `docs/archive/` and add a row to the table below.

## How to resume (read this first)
1. Read `AGENTS.md`, this file and `docs/LESSONS.md`; then `docs/INDEX.md` for the map. Several machines: `docs/MULTI-MACHINE.md` (claims, shared files).
2. Open questions are rows `P-nn` in `docs/PROPOSED-DECISIONS.md` (unconfirmed proposals that were acted on; a row whose Status column says OPEN still waits for the owner). Contracts: `contracts/README.md`. Autopilot: `tools/autopilot/README.md`. Plan and status of the port: `docs/PARITY.md` (`bash tools/dev/parity.sh stats`).
3. Standing user instruction: run the port end to end, auto-fix and auto-merge (squash) every PR, never stop to ask; log open questions as a `P-nn` row and act on the recommended option. Replies in Vietnamese.
4. Some workflow agents are refused `gh pr merge`, branch deletion or publish commands by the permission classifier; the main session then pushes and opens the PR (rules: `tools/autopilot/README.md`).
5. Before planning a unit run `git fetch` and `git log origin/master`: a unit already there is done. Older history is in the archives below, never current state.

## Current state (2026-12-04)

- C# spec baseline: see the first line of [`docs/SYNC-LEDGER.md`](docs/SYNC-LEDGER.md). Last merged work: C# sync #795, #797..#801; tests and CI #802..#807; P-467 item 2 #808; `codex-sched.sh` locks #809.
- Autopilot pipeline and merge locks are noclobber files now: PR #810 (merged).
- C# #541/#552 (baseline `506dbeb0`, 19 ported tests): PR #811 (merged). `cargo test -p pr-core --locked --no-fail-fast` on it: 2432 passed, 1 failed (`golden_session_key_cases`, Windows 10 `CON` path drift; no `src` change).
- `tools/autopilot/test/pipeline-selftest.sh` (Windows only, not in CI): 127 ok, 2 FAIL (`W8-90j` red-test fixup scenario) on `master` f2260ea9, 2026-12-04. Not diagnosed.
- Second dead-code and comment sweep (this PR); wiring gaps it found are P-487..P-491 (#815), fixes follow.
- Flaky `pr-core` `mut_writer2_killers` fixed (branch `test/writer2-flaky`, not pushed): test defect, no product change; 50-300 ms bounded waits (and a 1 s hang guard) were shorter than thread start-up on a machine at 100 % CPU (before: 6 of 40 runs failed). 2026-12-05: 60 of 60 runs green with default parallelism, 28 hand-applied `writer.rs` mutants all failed the binary. Review fix (same day): the dispose in-flight test no longer runs under the fixed 2 s shutdown budget (new test seam `set_shutdown_wait_for_tests`, default unchanged; one more test kills its no-op mutant). The 60-run and 28-mutant figures predate this fix.
- P-488 (external editor windows wired in the exe; branch `fix/p488-external-editors`, stacked on P-487, not pushed): desktop run 2026-12-05 of `cargo test -p pr-shell --locked --test startup_external_editors --test ui_parity_map -- --include-ignored --test-threads=1`: 9/9 (4 of them native, C-14) and 6/6; `cargo clippy -p pr-shell --all-targets --locked -- -D warnings` clean. Workspace tests and clippy not run.
- P-489 (Windows number culture published at start-up; branch `fix/p489-number-culture`, stacked on P-488, not pushed): 2026-12-05 `ui_smoke_number_culture` 2/2 (red before the wiring), clippy of `pr-platform-win`, `pr-shell`, `pr-l10n` clean. Workspace tests and clippy not run.
- P-490 (first-run import of the C# `config.json` wired; branch `fix/p490-first-run-import`, stacked on P-489, not pushed): 2026-12-05 `startup_first_run_import_native` 4/4 (3 red before the wiring), clippy and docs of the workspace clean; external editors and network destinations are held back until a Yes (R0002). Review fixes (same day): a failed save after Yes shows an error box; pure tests of `select_import_source` added; rerun `startup_settings_load` 12/12, `import_warnings` 14/14, `pr-shell --lib select_import_source` 3/3, native 4/4, workspace clippy and rustdoc clean. Full workspace tests not run.
- P-491 (`shell-errors.log` wired, Tools menu failures take `ReportMenuFailed`; branch `fix/p491-shell-errors-log`, stacked on P-490, not pushed): 2026-12-05 new tests red then green; `pr-shell` lib 11/11, `startup_composition_root` 15/15, `startup_overlay_vm` 6/6, `ui_smoke_startup` 5/5, `shell_menus_e2e` 22/22, `shell_overlay_main_window` 33/33 (all with ignored); workspace clippy and rustdoc clean. Full workspace tests not run.
- P-492 (Recovery warns about an unreadable journal in production; branch `fix/p492-recovery-warning`, not pushed): 2026-12-05 `startup_recovery_warning_native` red then 1/1; `startup_secondary_dialogs` 8/8, `startup_external_editors` 9/9, `dialogs_recovery_composition` 8/8, `w8_dialogs_killers3` 9/9, `ui_smoke_dialogs` 7/7, `startup_composition_root` 15/15 (all with ignored); workspace clippy and rustdoc clean. Full workspace tests not run.
- After a merge: `bash tools/dev/post-merge.sh <PR>` (dry-run, then `--apply`) verifies the content and removes that PR's worktree and branches.
- UI review 2026-12-07 ([report](docs/reviews/UI-REVIEW-2026-12-07.md)): 557 captured images judged by agents, nobody looked at the live app; capture tools `ui_review_dialogs_shots` (pr-platform-win) and `ui_review_main_shots` (pr-shell), run only with `UI_REVIEW_OUT`; Rust-only look defects P-494 (fixes follow), C#-identical ones P-493 (owner decides).
- UI contrast fixes (P-494 and two C#-identical list-row defects of P-493; branch `fix/ui-ios-contrast`, not pushed): 2026-12-07, [ADR](docs/adr/ADR-D-2026-12-07-ui-review-contrast.md); `pr-app` 3381 and `pr-platform-win` 2950 tests, 258 native tests of the touched surfaces, workspace clippy and rustdoc green; agent looked at capture images only, nobody at the live app. `ui_review_main_shots` pictures can be one state behind or blank on a loaded machine (same on `master`); 20 `settings` page-0 size scenes not re-captured (out of memory).
- UI scroll bar theme (P-493, P-494; branch `fix/ui-scrollbars`, not pushed): 2026-12-08, [ADR](docs/adr/ADR-D-2026-12-07-dialog-scroll-bar-theme.md); review fixes: list view body guarded against the theme, `SCROLLBAR` brush takes the track colour; `pr-platform-win` 2954 of 2955 green (`w8_hostx_killers::win32_loop_os_wait_decodes_handle_messages_timeout_and_failure` failed once, then passed twice alone), 758 tests of the `dialogs_*` and `settings_*` binaries with ignored ones: 756 green, 2 red that are also red without this change (`dialogs_action_profiles_native::apply_blank_name_warns_and_keeps_the_dialog_open`, `dialogs_native_dialog_close::a_panic_in_the_closed_callback_of_a_modeless_dialog_is_resumed_by_the_loop_owner`; open); agent looked at capture images only, nobody at the live app (hover unchecked; a Benchmark table with results was not captured, its selected row and empty area are covered by pixel test only).
- Native nightly runs eight more UI geometry and smoke binaries (#814; trial run on its head green). CI skips the Rust jobs on `master` pushes and agent/workflow-only changes that no Rust job reads (`tools/dev/ci-changes.sh`, #818).
- `AGENTS.md` "UI changes and UI review": six rules for UI work and what the tests do not meet yet.

## Open (details in the PR bodies, `docs/reviews/` and the archive)

- Owner decisions: P-423 (benchmark Gate 0, attended W10-B2 run), P-467 (item 1; item 3 only done for TurboJPEG), P-473, P-474, P-475, P-476, P-482.
- Security: LibRaw process isolation (needs design), DLLs loaded by `libraw.dll` or third-party modules from the app directory, no limit on a hung preview decode on a viewer slot. Ignored native test `wic_icc_transform_failure_carries_the_localized_sentence` fails (blocked W4-11c OQ1). No real release dispatch yet.
- UI: attended visual check beyond main window and Settings (ST-LOOP50), per-element shapes, hard-coded colours, native dialog scrollbar, fonts, Mica, upstream catalog keys, UI Automation provider, touch, keyboard tooltip, live high-contrast ([UI-UX-REVIEW](docs/reviews/UI-UX-REVIEW-2026-12-01.md), [IOS-THEME](docs/reviews/IOS-THEME-2026-12-02.md)).
- Mutation leftovers: 679:13/680:13 (P-402, not to be reopened), selector 376:22, `shell_input/native.rs` 147:5 (hardware), `qpc_frequency` fallbacks (P-448).
- Owner-blocked: attended runs, RAW corpus, release review, the `origin/ci/ci-v3-affected` branch decision (PR #673 closed, 2 commits not in `master`).
- `status.sh` 'failed' units W8-04e, 10b, 08b, 18q, 18u, 19j are stale local state, all in `master`.
- Disk C: has filled up during parallel builds before; delete finished `target-*` dirs.

## Archives (`docs/archive/`, verbatim, history only)
Find any section title with `grep -n '^## ' <file>`. Original section order is kept inside each file.

| File | Period | Holds |
|---|---|---|
| [`task_on_progress-wave5.md`](docs/archive/task_on_progress-wave5.md) | 2026-10-17..18 | Wave 5 (RAW, TurboJPEG, LibRaw): units, mutation ledger, integration |
| [`task_on_progress-wave6.md`](docs/archive/task_on_progress-wave6.md) | 2026-10-18 | Wave 6 (platform units) |
| [`task_on_progress-wave7.md`](docs/archive/task_on_progress-wave7.md) | 2026-10-18 | Wave 7 (benchmarking): readiness inventory, contracts PR and integration |
| [`task_on_progress-wave8-b1-b2.md`](docs/archive/task_on_progress-wave8-b1-b2.md) | 2026-10-18..19 | Wave 8 B1 and B2 entries |
| [`task_on_progress-wave8-status-contracts-reviews.md`](docs/archive/task_on_progress-wave8-status-contracts-reviews.md) | 2026-10-21..23 | PR #164 conflict note, old "How to resume" and "Open debts", Wave 8 status (B1-B3), Wave 8 B4 status, B5 and B6 contracts, Wave 9 sync contracts (EXTERNAL-EDITORS UI, FEAT-RENAME), machine C reviews (INVARIANTS, BACKLOG, PRS, B4, W9-CONTRACTS, TEST-PLAN, INVARIANTS-STORAGE, RECOVERY-FLOW, HOST-DISPATCHER, RECYCLE-POLICY, BACKLOG-CLOSEOUT) |
| [`task_on_progress-wave8-b5-b6.md`](docs/archive/task_on_progress-wave8-b5-b6.md) | 2026-10-23..25 | Wave 8 B6 machine B (3 sections); Wave 8 B5 machine A: W8-18p, 18q, 18r/s, 19j-m, 18t/u/v, 18o, Settings checkpoint, focused verification, merge and secondary port verification |
| [`task_on_progress-wave9-e1-e7.md`](docs/archive/task_on_progress-wave9-e1-e7.md) | 2026-10-25 | Wave 9 external editors W9-E1, E3, E2, E4, E7, E5, E6 |
| [`task_on_progress-wave9-e5-e9-and-repairs.md`](docs/archive/task_on_progress-wave9-e5-e9-and-repairs.md) | 2026-10-25..26 | W9-E8 secondary port, CI preview single-flight repair, E5/E8/E9 integration gates, popup evidence, native menu zoom root repair, shell handler lifetime root repair, rename ownership |
| [`task_on_progress-native-input-fixture.md`](docs/archive/task_on_progress-native-input-fixture.md) | 2026-10-26 | Native pixel/initial-view/frame/latency fixture, baseline comparisons, lifetime dependency and Background wait incident |
| [`task_on_progress-w9-r1-rename-policy.md`](docs/archive/task_on_progress-w9-r1-rename-policy.md) | 2026-10-26 | R1 policy/plan implementation, oracle and focused evidence, intermediate integration gates |
| [`task_on_progress-w9-r1-r4-merged.md`](docs/archive/task_on_progress-w9-r1-r4-merged.md) | 2026-10-27 | Verbatim merged R1-R4 implementation, selected mutation, native/source gate, claim and cleanup status before compaction |
| [`task_on_progress-status-2026-10-28-30.md`](docs/archive/task_on_progress-status-2026-10-28-30.md) | 2026-10-28..11-04 | cx-*, CL-*, W9-R*, FIX-* and ST-PARITY-SYNC* lane status lines, ST-LOOP1..3 (several "Moved" sections) |
| [`task_on_progress-doc-link-audit.md`](docs/archive/task_on_progress-doc-link-audit.md) | 2026-10-26 | Verbatim documentation link audit before compaction |
| [`task_on_progress-st-loop4-5.md`](docs/archive/task_on_progress-st-loop4-5.md) | 2026-11-03..05 | ST-LOOP4 to ST-LOOP7 status lines (#590..#660); ST-LOOP8 and ST-LOOP9 status lines (their open items are listed in ST-LOOP13 above); ST-LOOP10 and ST-LOOP11 status lines (open items now in ST-LOOP13 above) |
| [`task_on_progress-st-loop12-55.md`](docs/archive/task_on_progress-st-loop12-55.md) | 2026-11-10..12-04 | Section "Moved 2026-12-04": sync and P-nn lines, ST-LOOP12..ST-LOOP55 |
