# Task on progress

**Rule: one line per unit here (status, PR number); details belong in the PR body and `docs/PARITY.md`; new sections only for decisions or incidents.**
Keep this file under about 10 KB. When it grows, move old sections verbatim to `docs/archive/` and add a row to the table below.

## How to resume (read this first)
1. Read `AGENTS.md`, this file and `docs/LESSONS.md`; then `docs/INDEX.md` for the map. Several machines: `docs/MULTI-MACHINE.md` (claims, shared files).
2. Open questions are rows `P-nn` in `docs/PROPOSED-DECISIONS.md` (unconfirmed proposals that were acted on; a row whose Status column says OPEN still waits for the owner). Contracts: `contracts/README.md`. Autopilot: `tools/autopilot/README.md`. Plan and status of the port: `docs/PARITY.md` (`bash tools/dev/parity.sh stats`).
3. Standing user instruction: run the port end to end, auto-fix and auto-merge (squash) every PR, never stop to ask; log open questions as a `P-nn` row and act on the recommended option. Replies in Vietnamese.
4. Some workflow agents are refused `gh pr merge`, branch deletion or publish commands by the permission classifier; the main session then pushes and opens the PR (rules: `tools/autopilot/README.md`).
5. Before planning a unit run `git fetch` and `git log origin/master`: a unit already there is done. Older history is in the archives below, never current state.

## Current state (2026-12-09)

- C# spec baseline: see the first line of [`docs/SYNC-LEDGER.md`](docs/SYNC-LEDGER.md). Last merged work: C# sync #795, #797..#801; tests and CI #802..#807; P-467 item 2 #808; `codex-sched.sh` locks #809.
- Autopilot pipeline and merge locks are noclobber files now: PR #810 (merged).
- C# #541/#552 (baseline `506dbeb0`, 19 ported tests): PR #811 (merged). `cargo test -p pr-core --locked --no-fail-fast` on it: 2432 passed, 1 failed (`golden_session_key_cases`, Windows 10 `CON` path drift; no `src` change).
- `tools/autopilot/test/pipeline-selftest.sh` (Windows only, not in CI): 127 ok, 2 FAIL (`W8-90j` red-test fixup scenario) on `master` f2260ea9, 2026-12-04. Not diagnosed.
- P-487..P-492 wiring gaps fixed and merged: #817, #820, #821, #822, #823, #825 (details in the PR bodies and `docs/PROPOSED-DECISIONS.md`). Flaky `pr-core` `mut_writer2_killers` fixed in #826 (test defect, no product change).
- After a merge: `bash tools/dev/post-merge.sh <PR>` (dry-run, then `--apply`) verifies the content and removes that PR's worktree and branches.
- UI review 2026-12-07 ([report](docs/reviews/UI-REVIEW-2026-12-07.md)): 557 captured images judged by agents, nobody looked at the live app; capture tools `ui_review_dialogs_shots` (pr-platform-win) and `ui_review_main_shots` (pr-shell), run only with `UI_REVIEW_OUT`. Fixes (P-493, P-494) merged as #828..#837; red tests #831, wheel-zoom e2e #835, folder-open race #838. Open items and unchecked scenes are in the ADRs of 2026-12-07/08 and the PR bodies. Two native tests were reported red before these fixes and not rechecked here: `apply_blank_name_warns_and_keeps_the_dialog_open`, `a_panic_in_the_closed_callback_of_a_modeless_dialog_is_resumed_by_the_loop_owner`. Older status lines: [archive](docs/archive/task_on_progress-st-2026-12-ui-wiring.md).
- Native nightly: #814 added eight UI binaries; #839 (2026-12-09) removed all GUI binaries again (owner: costly, little value; AGENTS.md says to keep GUI tests minimal). CI skips the Rust jobs on `master` pushes and agent/workflow-only changes that no Rust job reads (`tools/dev/ci-changes.sh`, #818).
- `AGENTS.md` "UI changes and UI review": six rules for UI work and what the tests do not meet yet.
- `AGENTS.md` now opens with the language rule and has sections on deleting what you created, secrets and Windows shell traps; the mutation and sizing text moved to `docs/MUTATION-AND-SIZING.md`.
- 2026-12-09 serde_json 1.0.157 and serde 1.0.230 (RUSTSEC-2026-0649/0650/0659 and yanked serde 1.0.229): master CI was red on the dependency audit (#842).

## Open (details in the PR bodies, `docs/reviews/` and the archive)

- Owner decisions: P-423 (benchmark Gate 0, attended W10-B2 run), P-467 (item 1; item 3 only done for TurboJPEG), P-473, P-474, P-475, P-476, P-482.
- Security: LibRaw process isolation (needs design), DLLs loaded by `libraw.dll` or third-party modules from the app directory, no limit on a hung preview decode on a viewer slot. Ignored native test `wic_icc_transform_failure_carries_the_localized_sentence` fails (blocked W4-11c OQ1). No real release dispatch yet.
- UI: attended visual check beyond main window and Settings (ST-LOOP50), per-element shapes, hard-coded colours, native dialog scrollbar, fonts, Mica, upstream catalog keys, UI Automation provider, touch, keyboard tooltip, live high-contrast ([UI-UX-REVIEW](docs/reviews/UI-UX-REVIEW-2026-12-01.md), [IOS-THEME](docs/reviews/IOS-THEME-2026-12-02.md)).
- Mutation leftovers: 679:13/680:13 (P-402, not to be reopened), selector 376:22, `shell_input/native.rs` 147:5 (hardware), `qpc_frequency` fallbacks (P-448).
- Owner-blocked: attended runs, RAW corpus, release review.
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
| [`task_on_progress-st-2026-12-ui-wiring.md`](docs/archive/task_on_progress-st-2026-12-ui-wiring.md) | 2026-12-04..09 | Status lines of P-487..P-492 wiring fixes, UI review fixes (P-493, P-494), red-test and wheel-zoom fixes |
