# Task on progress

**Rule: one line per unit here (status, PR number); details belong in the PR body and `docs/PARITY.md`; new sections only for decisions or incidents.**
Keep this file under about 10 KB; cut old status lines (git history keeps them).

## How to resume (read this first)
1. Read `AGENTS.md`, this file and `docs/LESSONS.md`; then `docs/INDEX.md` for the map. Several machines: `docs/MULTI-MACHINE.md` (claims, shared files).
2. Open questions are rows `P-nn` in `docs/PROPOSED-DECISIONS.md` (unconfirmed proposals that were acted on; a row whose Status column says OPEN still waits for the owner). Contracts: `contracts/README.md`. Autopilot: `tools/autopilot/README.md`. Plan and status of the port: `docs/PARITY.md` (`bash tools/dev/parity.sh stats`).
3. Standing user instruction: run the port end to end, auto-fix and auto-merge (squash) every PR, never stop to ask; log open questions as a `P-nn` row and act on the recommended option. Replies in Vietnamese.
4. Some workflow agents are refused `gh pr merge`, branch deletion or publish commands by the permission classifier; the main session then pushes and opens the PR (rules: `tools/autopilot/README.md`).
5. Before planning a unit run `git fetch` and `git log origin/master`: a unit already there is done.

## Current state (2026-12-09)

- C# spec baseline: see the first line of [`docs/SYNC-LEDGER.md`](docs/SYNC-LEDGER.md). Last merged work: C# sync #795, #797..#801; tests and CI #802..#807; P-467 item 2 #808; `codex-sched.sh` locks #809.
- Autopilot pipeline and merge locks are noclobber files now: PR #810 (merged).
- C# #541/#552 (baseline `506dbeb0`, 19 ported tests): PR #811 (merged). `cargo test -p pr-core --locked --no-fail-fast` on it: 2432 passed, 1 failed (`golden_session_key_cases`, Windows 10 `CON` path drift; no `src` change).
- `tools/autopilot/test/pipeline-selftest.sh` (Windows only, not in CI): 127 ok, 2 FAIL (`W8-90j` red-test fixup scenario) on `master` f2260ea9, 2026-12-04. Not diagnosed.
- P-487..P-492 wiring gaps fixed and merged: #817, #820, #821, #822, #823, #825 (details in the PR bodies and `docs/PROPOSED-DECISIONS.md`). Flaky `pr-core` `mut_writer2_killers` fixed in #826 (test defect, no product change).
- After a merge: `bash tools/dev/post-merge.sh <PR>` (dry-run, then `--apply`) verifies the content and removes that PR's worktree and branches.
- UI review 2026-12-07 (report): 557 captured images judged by agents, nobody looked at the live app; capture tools `ui_review_dialogs_shots` (pr-platform-win) and `ui_review_main_shots` (pr-shell), run only with `UI_REVIEW_OUT`. Fixes (P-493, P-494) merged as #828..#837; red tests #831, wheel-zoom e2e #835, folder-open race #838. Open items and unchecked scenes are in the ADRs of 2026-12-07/08 and the PR bodies. Two native tests were reported red before these fixes and not rechecked here: `apply_blank_name_warns_and_keeps_the_dialog_open`, `a_panic_in_the_closed_callback_of_a_modeless_dialog_is_resumed_by_the_loop_owner`.
- Native nightly: #814 added eight UI binaries; #839 (2026-12-09) removed all GUI binaries again (owner: costly, little value; AGENTS.md says to keep GUI tests minimal). CI skips the Rust jobs on `master` pushes and agent/workflow-only changes that no Rust job reads (`tools/dev/ci-changes.sh`, #818).
- `AGENTS.md` "UI changes and UI review": six rules for UI work and what the tests do not meet yet.
- `AGENTS.md` now opens with the language rule and has sections on deleting what you created, secrets and Windows shell traps; the mutation and sizing text moved to `docs/MUTATION-AND-SIZING.md`.
- 2026-12-09 serde_json 1.0.157 and serde 1.0.230 (RUSTSEC-2026-0649/0650/0659 and yanked serde 1.0.229): master CI was red on the dependency audit (#842).
- 2026-12-22 Lightroom-style features (rating, library, compare, edit): [`docs/LIGHTROOM-PLAN.md`](docs/LIGHTROOM-PLAN.md), all merged; R7 (#929, ratings inside a JPEG, off by default) was approved by the owner on 2026-12-24.
- 2026-12-24 workspace layout (switchable, Classic stays the default): [`docs/WORKSPACE-PLAN.md`](docs/WORKSPACE-PLAN.md) W1..W17, #931..#952. Open: the owner's check (checklist in the panels ADR). Stronger Develop ([`docs/DEVELOP-PLAN.md`](docs/DEVELOP-PLAN.md), D1..D16) and multi-select with batch actions ([`docs/MULTISELECT-PLAN.md`](docs/MULTISELECT-PLAN.md), S1..S13), P-517..P-520: done 2026-12-24, #953..#985, each audited as a whole. Open: real RAW files, the real Recycle Bin, network shares, thousands of photos, 150 % and 200 % (nobody tried them).
- 2026-12-25 less CPU and RAM ([ADR](docs/adr/ADR-D-2026-12-25-less-cpu-and-ram.md)): #988..#1002, a second wave #1003..#1006, #1008; round two #1009..#1018 with the "Save CPU and RAM" switch (3,000 small photos: 22 s of CPU time and 6.4 GB without it, 2 s and 0.3 GB with it). Open: P-521, P-523, P-524, P-526, P-527, the measurements listed in the ADR.
- Keywords: Workspace panel, Ctrl+K and the keyword filter (K3, branch `feat/p5-k3`): code and tests written, not compiled or run locally (CI), not visually verified.
- Sharpness and noise, and Effects (vignette) panels (U1, branch `feat/p5-u1`): code and tests written, not compiled or run locally (CI), not visually verified; `develop_tone_perf` not run in release (speed not measured); filter constants not tuned on real photos.
- Colour mix panel (U2, branch `feat/p5-u2`): code and tests written, not compiled or run locally (CI), not visually verified; time of the mix at 4 MP not measured.
- 2026-12-26 second Lightroom round (masks, spots, brush, clarity, haze, texture, lens, RAW from sensor data, library, versions, blend, panorama): state per step in [`docs/LIGHTROOM-PLAN.md`](docs/LIGHTROOM-PLAN.md#second-round); decisions P-528..P-545. Not yet merged when written: RAW panel, brush tool, mask detail, masks in versions.
- Never verified by a person, for all of it: real camera RAW files, network drives, 150 % and 200 % scaling, real photos for the slider strengths.
- Owner: check US patent 8,340,461 before a commercial release (haze removal); P-543..P-545 are not built.

## Open (details in the PR bodies and `docs/reviews/BACKLOG.md`)

- Owner decisions: P-423 (benchmark Gate 0, attended W10-B2 run), P-467 (item 1; item 3 only done for TurboJPEG), P-473, P-474, P-475, P-476, P-482.
- Security: LibRaw process isolation (needs design), DLLs loaded by `libraw.dll` or third-party modules from the app directory, no limit on a hung preview decode on a viewer slot. Ignored native test `wic_icc_transform_failure_carries_the_localized_sentence` fails (blocked W4-11c OQ1). No real release dispatch yet.
- UI: attended visual check beyond main window and Settings (ST-LOOP50), per-element shapes, hard-coded colours, native dialog scrollbar, fonts, Mica, upstream catalog keys, UI Automation provider, touch, keyboard tooltip, live high-contrast (UI-UX-REVIEW, IOS-THEME).
- Mutation leftovers: 679:13/680:13 (P-402, not to be reopened), selector 376:22, `shell_input/native.rs` 147:5 (hardware), `qpc_frequency` fallbacks (P-448).
- Owner-blocked: attended runs, RAW corpus, release review.
- `status.sh` 'failed' units W8-04e, 10b, 08b, 18q, 18u, 19j are stale local state, all in `master`.
- Disk C: has filled up during parallel builds before; delete finished `target-*` dirs.
