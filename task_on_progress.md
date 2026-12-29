# Task on progress

**Rule: one line per unit here (status, PR number); details belong in the PR body and `docs/PARITY.md`; new sections only for decisions or incidents.**
Keep this file under about 10 KB; cut old status lines (git history keeps them).

## How to resume (read this first)
1. Read `AGENTS.md`, this file and `docs/LESSONS.md`; then `docs/INDEX.md` for the map. Several machines: `docs/MULTI-MACHINE.md` (claims, shared files).
2. Open questions are rows `P-nn` in `docs/PROPOSED-DECISIONS.md` (unconfirmed proposals that were acted on; a row whose Status column says OPEN still waits for the owner). Contracts: `contracts/README.md`. Autopilot: `tools/autopilot/README.md`. Plan and status of the port: `docs/PARITY.md` (`bash tools/dev/parity.sh stats`).
3. Standing user instruction: run the port end to end, auto-fix and auto-merge (squash) every PR, never stop to ask; log open questions as a `P-nn` row and act on the recommended option. Replies in Vietnamese.
4. Some workflow agents are refused `gh pr merge`, branch deletion or publish commands by the permission classifier; the main session then pushes and opens the PR (rules: `tools/autopilot/README.md`).
5. Before planning a unit run `git fetch` and `git log origin/master`: a unit already there is done.

## Current state (2026-12-28)

- C# spec baseline: see the first line of [`docs/SYNC-LEDGER.md`](docs/SYNC-LEDGER.md). Last merged work: C# sync #795, #797..#801; tests and CI #802..#807; P-467 item 2 #808; `codex-sched.sh` locks #809.
- `tools/autopilot/test/pipeline-selftest.sh` (Windows only, not in CI): 127 ok, 2 FAIL (`W8-90j` red-test fixup scenario) on `master` f2260ea9, 2026-12-04. Not diagnosed.
- After a merge: `bash tools/dev/post-merge.sh <PR>` (dry-run, then `--apply`) verifies the content and removes that PR's worktree and branches.
- UI review 2026-12-07 (report): 557 captured images judged by agents, nobody looked at the live app; capture tools `ui_review_dialogs_shots` (pr-platform-win) and `ui_review_main_shots` (pr-shell), run only with `UI_REVIEW_OUT`. Fixes (P-493, P-494) merged as #828..#837; red tests #831, wheel-zoom e2e #835, folder-open race #838. Open items and unchecked scenes are in the ADRs of 2026-12-07/08 and the PR bodies. Two native tests were reported red before these fixes and not rechecked here: `apply_blank_name_warns_and_keeps_the_dialog_open`, `a_panic_in_the_closed_callback_of_a_modeless_dialog_is_resumed_by_the_loop_owner`.
- Native nightly holds no GUI binary (#839); CI skips Rust jobs for agent/docs-only changes (`tools/dev/ci-changes.sh`).
- `AGENTS.md` "UI changes and UI review": six rules for UI work and what the tests do not meet yet.
- `AGENTS.md` now opens with the language rule and has sections on deleting what you created, secrets and Windows shell traps; the mutation and sizing text moved to `docs/MUTATION-AND-SIZING.md`.
- 2026-12-22 Lightroom-style features (rating, library, compare, edit): [`docs/LIGHTROOM-PLAN.md`](docs/LIGHTROOM-PLAN.md), all merged; R7 (#929, ratings inside a JPEG, off by default) was approved by the owner on 2026-12-24.
- 2026-12-24 workspace layout (switchable, Classic stays the default): [`docs/WORKSPACE-PLAN.md`](docs/WORKSPACE-PLAN.md) W1..W17, #931..#952. Open: the owner's check (checklist in the panels ADR). Stronger Develop ([`docs/DEVELOP-PLAN.md`](docs/DEVELOP-PLAN.md), D1..D16) and multi-select with batch actions ([`docs/MULTISELECT-PLAN.md`](docs/MULTISELECT-PLAN.md), S1..S13), P-517..P-520: done 2026-12-24, #953..#985, each audited as a whole. Open: real RAW files, the real Recycle Bin, network shares, thousands of photos, 150 % and 200 % (nobody tried them).
- 2026-12-25 less CPU and RAM ([ADR](docs/adr/ADR-D-2026-12-25-less-cpu-and-ram.md)): #988..#1002, a second wave #1003..#1006, #1008; round two #1009..#1018 with the "Save CPU and RAM" switch (3,000 small photos: 22 s of CPU time and 6.4 GB without it, 2 s and 0.3 GB with it). Open: P-523, P-524, P-526, P-527, the measurements listed in the ADR. 2026-12-29: P-521 (trim the preview RAM cache after 60 s minimised) implemented; the real window and its working set are not verified.
- 2026-12-26 second Lightroom round (masks, spots, brush, clarity, haze, texture, lens, RAW from sensor data, library, versions, blend, panorama): state per step in [`docs/LIGHTROOM-PLAN.md`](docs/LIGHTROOM-PLAN.md#second-round); decisions P-528..P-545. All merged (#1057..#1082); an audit of the joined work found ten defects, fixed after it. Native Windows tests passed on GitHub.
- 2026-12-26 third Lightroom round (curve, grading, grain, range masks, perspective, export formats and dialog, watermark, photo texts, settings to XMP, lens database, DNG profile): state per step in [`docs/LIGHTROOM-PLAN.md`](docs/LIGHTROOM-PLAN.md#third-round); #1091..#1124 merged, with the fixes of an audit of the joined work; P-543..P-545 answered, P-546..P-555 new.
- 2026-12-27 local AI tools ([ADR](docs/adr/ADR-D-2026-12-26-local-ai.md)), Auto and portrait tools ([ADR](docs/adr/ADR-D-2026-12-27-portrait-and-auto.md)), workspace polish; P-556..P-572. The four model files are published as the pre-release `ai-models-v1` (owner, 2026-12-27; licences and credits checked at the sources). Before selling the app: legal advice on training data ([release notes](docs/RELEASING.md#ai-tools)). Still open: 125 % to 200 % and Vietnamese in small windows.
- 2026-12-27 assistant access (MCP, [guide](docs/ASSISTANT-ACCESS.md), P-573..P-577, P-584, P-586, P-587): in the release workflow, staging and packing; the real exe was driven over stdio by a small test client on temporary photos. Panel looked at only in Vietnamese at 1400x860, 100 %. Not verified: no Claude client connected, release workflow not run ([owner check](docs/RELEASING.md#assistant-server)).
- 2026-12-27 photo analysis through the Claude API ([guide](docs/PHOTO-ANALYSIS.md), P-578..P-583, P-585, P-588, P-589). Panel looked at only in Vietnamese at 1400x860, 100 %. Not verified: no request with a valid key, cost estimates never compared with a bill ([owner checks](docs/RELEASING.md#photo-analysis)).
- 2026-12-27 assistant and analysis round: conditional text writes, suggested titles and captions, month limit, bursts ([ADR](docs/adr/ADR-D-2026-12-27-bursts.md)), stored descriptions, titles and captions, change log and Undo, MCP prompts. Written without a local build (CI compiles and tests). Not verified: no valid API key used, no Claude client connected, new panels not looked at ([owner checks](docs/RELEASING.md#assistant-server)).
- 2026-12-28 round of the second screen, stacks, slideshow, print, book, gallery, import, follow, backup, video, people, upscale, proof, calibration, DCP, DNG, HDR and places: #1223..#1277, then the camera profile (DCP) choice and the upscale model listing; fixes before it #1218..#1222. Rows `D-*` at the end of `docs/PARITY.md`, P-605..P-622. Nothing tried on hardware or looked at by eye ([owner checks](docs/RELEASING.md#owner-checks-of-the-second-screen-output-video-and-colour-round)). The upscale model is not published (the owner decides after trying it). Ignored native unit tests under `src/` (video player) run in no CI job.
- Audit of that round (four findings from reading code): fixed by the change of branch `fix/round-audit`, none left open:
  - fixed: closing the window did not wait for pending writes of `stacks.json` and of people renames, merges or rejects.
  - fixed: import wrote full photo paths to the log.
  - fixed: the web gallery and proof profile dialogs opened over a running slideshow.
  - fixed: paste undo could run beside a heavy job.
- Never verified by a person, for all of it: real camera RAW and DNG files, any result opened in Lightroom Classic, 150 % and 200 % scaling, network drives, real photos for the slider strengths.
- Owner: check US patent 8,340,461 before a commercial release (haze removal; Google Patents says expired, not checked at the USPTO).
- 2026-12-29 W1 export file name pattern and target folder (P-628), branch `feat/export-name-and-folder`: implemented, not committed, no PR; dialog not visually verified.
- 2026-12-29 W4 saved-filter conditions for title, caption and creator (P-633, P-634), branch `feat/search-photo-texts`: implemented, not committed, no PR; panel not visually verified.
- 2026-12-29 export rating/label/keywords, output sharpening and `{date}` for CR3/RAF/HEIC (P-629..P-632), branch `feat/export-metadata-and-sharpen`: implemented, not committed, no PR; dialog not visually verified, sharpening not judged on photos, no real CR3/RAF/HEIC tried.
- 2026-12-29 W7 develop keys for grading/grain/perspective, curve double click (P-637..P-639): not committed; not visually verified.
- 2026-12-29 W5 perspective in presets, paste and batches (P-635), W6 already the behaviour (P-636), branch `feat/perspective-batch`: not committed, no PR; not visually verified.
- 2026-12-29 X2 automatic upright (P-640..P-642): not committed; synthetic tests only.

## Open (details in the PR bodies and `docs/reviews/BACKLOG.md`)

- Owner decisions: P-423 (benchmark Gate 0, attended W10-B2 run), P-467 (item 1; item 3 only done for TurboJPEG), P-482.
- Security: LibRaw process isolation (needs design), DLLs loaded by `libraw.dll` or third-party modules from the app directory, no limit on a hung preview decode on a viewer slot. Ignored native test `wic_icc_transform_failure_carries_the_localized_sentence` fails (blocked W4-11c OQ1). No real release dispatch yet.
- UI: attended visual check beyond main window and Settings (ST-LOOP50), per-element shapes, hard-coded colours, native dialog scrollbar, fonts, Mica, upstream catalog keys, UI Automation provider, touch, keyboard tooltip, live high-contrast (UI-UX-REVIEW, IOS-THEME).
- Mutation leftovers: 679:13/680:13 (P-402, not to be reopened), selector 376:22, `shell_input/native.rs` 147:5 (hardware), `qpc_frequency` fallbacks (P-448).
- Owner-blocked: attended runs, RAW corpus, release review.
- `status.sh` 'failed' units W8-04e, 10b, 08b, 18q, 18u, 19j are stale local state, all in `master`.
- Disk C: has filled up during parallel builds before; delete finished `target-*` dirs.
