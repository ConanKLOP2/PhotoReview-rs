# Task on progress

**Rule: one line per unit here (status, PR number); details belong in the PR body and `docs/PARITY.md`; new sections only for decisions or incidents.**
Keep this file under about 10 KB; cut old status lines (git history keeps them).

## How to resume (read this first)
1. Read `AGENTS.md`, this file and `docs/LESSONS.md`; then `docs/INDEX.md` for the map. Several machines: `docs/MULTI-MACHINE.md` (claims, shared files).
2. Open questions are rows `P-nn` in `docs/PROPOSED-DECISIONS.md` (unconfirmed proposals that were acted on; a row whose Status column says OPEN still waits for the owner). Contracts: `contracts/README.md`. Autopilot: `tools/autopilot/README.md`. Plan and status of the port: `docs/PARITY.md` (`bash tools/dev/parity.sh stats`).
3. Standing user instruction: run the port end to end, auto-fix and auto-merge (squash) every PR, never stop to ask; log open questions as a `P-nn` row and act on the recommended option. Replies in Vietnamese.
4. Some workflow agents are refused `gh pr merge`, branch deletion or publish commands by the permission classifier; the main session then pushes and opens the PR (rules: `tools/autopilot/README.md`).
5. Before planning a unit run `git fetch` and `git log origin/master`: a unit already there is done.

## Current state (2027-01-02)

- C# spec baseline: see the first line of [`docs/SYNC-LEDGER.md`](docs/SYNC-LEDGER.md).
- `tools/autopilot/test/pipeline-selftest.sh` (Windows only, not in CI): 127 ok, 2 FAIL (`W8-90j` red-test fixup scenario) on `master` f2260ea9, 2026-12-04. Not diagnosed.
- After a merge: `bash tools/dev/post-merge.sh <PR>` (dry-run, then `--apply`) verifies the content and removes that PR's worktree and branches.
- UI review 2026-12-07: captured images judged by agents, nobody looked at the live app (`ui_review_dialogs_shots`, `ui_review_main_shots`, run only with `UI_REVIEW_OUT`). Fixes merged #828..#838; open items in the ADRs of 2026-12-07/08. Not rechecked: native tests `apply_blank_name_warns_and_keeps_the_dialog_open`, `a_panic_in_the_closed_callback_of_a_modeless_dialog_is_resumed_by_the_loop_owner`.
- 2026-12-22 Lightroom-style features (rating, library, compare, edit): [`docs/LIGHTROOM-PLAN.md`](docs/LIGHTROOM-PLAN.md), all merged; R7 (#929, ratings inside a JPEG, off by default) was approved by the owner on 2026-12-24.
- 2026-12-24 workspace layout ([plan](docs/WORKSPACE-PLAN.md), Classic stays the default; owner check open), stronger Develop ([plan](docs/DEVELOP-PLAN.md)) and multi-select ([plan](docs/MULTISELECT-PLAN.md)): #931..#985, P-517..P-520. Not tried: real RAW files, the real Recycle Bin, network shares, thousands of photos, 150 % and 200 %.
- 2026-12-25 less CPU and RAM ([ADR](docs/adr/ADR-D-2026-12-25-less-cpu-and-ram.md)): #988..#1018, with the "Save CPU and RAM" switch. P-521 (trim the preview cache after 60 s minimised): #1291, working set measured in the app (PR body), not looked at by eye. Open: P-523, P-524, P-526, P-527, the measurements listed in the ADR.
- 2026-12-26 second Lightroom round (masks, spots, brush, clarity, haze, texture, lens, RAW from sensor data, library, versions, blend, panorama): state per step in [`docs/LIGHTROOM-PLAN.md`](docs/LIGHTROOM-PLAN.md#second-round); decisions P-528..P-545. All merged (#1057..#1082); an audit of the joined work found ten defects, fixed after it. Native Windows tests passed on GitHub.
- 2026-12-26 third Lightroom round (curve, grading, grain, range masks, perspective, export formats and dialog, watermark, photo texts, settings to XMP, lens database, DNG profile): state per step in [`docs/LIGHTROOM-PLAN.md`](docs/LIGHTROOM-PLAN.md#third-round); #1091..#1124 merged, with the fixes of an audit of the joined work; P-543..P-545 answered, P-546..P-555 new.
- 2026-12-27 local AI tools ([ADR](docs/adr/ADR-D-2026-12-26-local-ai.md)), Auto and portrait tools ([ADR](docs/adr/ADR-D-2026-12-27-portrait-and-auto.md)), workspace polish; P-556..P-572. The four model files are published as the pre-release `ai-models-v1` (owner, 2026-12-27; licences and credits checked at the sources). Before selling the app: legal advice on training data ([release notes](docs/RELEASING.md#ai-tools)). Still open: 125 % to 200 % and Vietnamese in small windows.
- 2026-12-27 assistant access (MCP, [guide](docs/ASSISTANT-ACCESS.md), P-573..P-577, P-584, P-586, P-587): in the release workflow, staging and packing; the real exe was driven over stdio by a small test client on temporary photos. Panel looked at only in Vietnamese at 1400x860, 100 %. Not verified: no Claude client connected, release workflow not run ([owner check](docs/RELEASING.md#assistant-server)).
- 2026-12-27 photo analysis through the Claude API ([guide](docs/PHOTO-ANALYSIS.md), P-578..P-583, P-585, P-588, P-589). Panel looked at only in Vietnamese at 1400x860, 100 %. Not verified: no request with a valid key, cost estimates never compared with a bill ([owner checks](docs/RELEASING.md#photo-analysis)).
- 2026-12-27 assistant and analysis round: conditional text writes, suggested titles and captions, month limit, bursts ([ADR](docs/adr/ADR-D-2026-12-27-bursts.md)), stored descriptions, titles and captions, change log and Undo, MCP prompts. Written without a local build (CI compiles and tests). Not verified: no valid API key used, no Claude client connected, new panels not looked at ([owner checks](docs/RELEASING.md#assistant-server)).
- 2026-12-28 round of the second screen, stacks, slideshow, print, book, gallery, import, follow, backup, video, people, upscale, proof, calibration, DCP, DNG, HDR and places: #1223..#1277, then the camera profile (DCP) choice and the upscale model listing; fixes before it #1218..#1222. Rows `D-*` at the end of `docs/PARITY.md`, P-605..P-622. Nothing tried on hardware or looked at by eye ([owner checks](docs/RELEASING.md#owner-checks-of-the-second-screen-output-video-and-colour-round)). The upscale model is not published (the owner decides after trying it). Ignored native unit tests under `src/` (video player): a nightly step was added in R5, not run yet.
- Audit of that round (four findings from reading code): all fixed (#1280).
- Never verified by a person, for all of it: real camera RAW and DNG files, any result opened in Lightroom Classic, 150 % and 200 % scaling, network drives, real photos for the slider strengths.
- Owner: check US patent 8,340,461 before a commercial release (haze removal; Google Patents says expired, not checked at the USPTO).
- 2026-12-29 [Lightroom gaps plan](docs/LIGHTROOM-GAPS-PLAN.md) written (#1292). All units below merged; none looked at by eye or tried on real photos.
- W1 export file name pattern and target folder: #1293 (P-628).
- W2/W3 export rating/label/keywords, output sharpening, `{date}` for CR3/RAF/HEIC: #1294 (P-629..P-632); no real RAW/HEIC file tried.
- W4 saved-filter conditions for title, caption, creator: #1295 (P-633, P-634).
- W5 perspective in presets, paste and batches (W6 was already the behaviour): #1296 (P-635, P-636).
- W7 Develop keys for grading/grain/perspective, curve reset: #1297 (P-637..P-639).
- X2 automatic upright: #1298 (P-640..P-642); synthetic tests only.
- 2027-01-02 review round 5 (branch `feat/r5-int`, no PR yet): culling, Develop, library, export and text items; P-664..P-681, [ADR](docs/adr/ADR-D-2027-01-02-review-round-5.md). Build, clippy and tests pass. Nothing tried in the running app or on real photos; no mutation run; ignored native tests and the new nightly step not run.

### Performance and fix round (2026-12-29/30, all merged)

Gates ran per touched package, not workspace-wide; known Windows 10 failures: `golden_session_key_cases`, `whole_file_missing_device_trailing_dot_and_separator`, `locale_recovery_time_formatter_*`. Not tried by eye in the running app.

- #1299 faster sharpening, grain, tables, haze analysis and warp redraws; output bytes unchanged.
- #1300 six failure-case bugs (failed-import sidecars, hostile metadata, long names, partial backups); P-643.
- #1301 preload reads each photo once and decodes on the preload worker.
- #1302 export and backup gaps (claimed base names, long patterns, retry numbers, stale temps); P-644..P-646.
- #1303 a false UTF-16 mark no longer hides the journal history; P-649.
- #1304 fewer workspace panel reads per refresh; the light-refresh wiring has no test.
- #1305 tooltip sync keeps unchanged leading tools; P-657, P-658.
- #1306 faster mask weights and EXIF rotation, lazy reshaped cache; P-662.
- #1307 `get_full_path` shortcut for `~` paths already in final spelling (junction, 8.3 and missing-folder paths somewhat slower); shares and FAT not tried.
- #1308 faster cold brush-mask raster, same bytes; not measured on fewer cores or with preload running.
- #1309 guide-line squares outside the image area are not filled (faster when zoomed); same pixels.
- Release measurement of `7bd91a57` (synthetic JPEGs, open only, no stepping): [ADR table](docs/adr/ADR-D-2026-12-25-less-cpu-and-ram.md#release-measurement-2026-12-30).

## Open (details in the PR bodies and `docs/reviews/BACKLOG.md`)

- Owner decisions: P-423 (benchmark Gate 0, attended W10-B2 run), P-467 (item 1; item 3 only done for TurboJPEG), P-482.
- Security: LibRaw process isolation (needs design), DLLs loaded by `libraw.dll` or third-party modules from the app directory, no limit on a hung preview decode on a viewer slot. Ignored native test `wic_icc_transform_failure_carries_the_localized_sentence` fails (blocked W4-11c OQ1). No real release dispatch yet.
- UI: attended visual check beyond main window and Settings (ST-LOOP50), per-element shapes, hard-coded colours, native dialog scrollbar, fonts, Mica, upstream catalog keys, UI Automation provider, touch, keyboard tooltip, live high-contrast (UI-UX-REVIEW, IOS-THEME).
- Mutation leftovers: 679:13/680:13 (P-402, not to be reopened), selector 376:22, `shell_input/native.rs` 147:5 (hardware), `qpc_frequency` fallbacks (P-448).
- Owner-blocked: attended runs, RAW corpus, release review.
- `status.sh` 'failed' units W8-04e, 10b, 08b, 18q, 18u, 19j are stale local state, all in `master`.
- Disk C: has filled up during parallel builds before; delete finished `target-*` dirs.
