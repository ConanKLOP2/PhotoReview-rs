# Mandatory Rules for PhotoReviewRs (Rust port of PhotoReview)

This repo rewrites the C# PhotoReview (https://github.com/ConanKLOP2/PhotoReview) in Rust with **identical behaviour**.
The C# app keeps running and evolving in parallel. The C# repo is the **spec and oracle**: when behaviour is unclear,
the C# code at the baseline in [`docs/SYNC-LEDGER.md`](docs/SYNC-LEDGER.md) decides, not intuition.

## Priorities (same as the C# app)

1. **Minimize disk reads:** read each file once, reuse bytes, cache, read sequentially.
2. **Use RAM generously:** 32 GB machine, target at least 16 GB where useful; a folder under 16 GB is loaded entirely into RAM when safe.
3. **Review speed first:** photo switching, rendering and review actions beat everything else.

## Running next to the C# app (docs/adr/R0002, never break this)

- Data lives under `%LOCALAPPDATA%\PhotoReviewRs` (`pr_core::identity`). Never read or write the C# app's journal,
  sessions, cache or log. The only C# file ever read is `config.json`, once, read-only, for the first-run import.
- Mutex/pipe prefix `PhotoReviewRs`, exe `PhotoReviewRs.exe`, env vars `PHOTOREVIEW_RS_*`.
- Journal/session/config **formats** stay identical to C# (oracle tests diff them); only their location differs.

## Port workflow

- Every ported unit names its C# source in its module doc (`Port of PhotoReview.Core/AppPaths.cs`).
- Update its row in [`docs/PARITY.md`](docs/PARITY.md) in the same PR (status + the test that proves it).
- An intentional behaviour difference needs an ADR in `docs/adr/` and a `Different` row in PARITY.md.
- Assets under `assets/languages/` and `tests/fixtures/` are synced from C#: never hand-edit; run
  `tools/sync-from-csharp.ps1` and log the new baseline in `docs/SYNC-LEDGER.md`.
- Never edit, commit or check out branches in the C# repo from here. Read it with `git -C ../PhotoReview show <sha>:<path>`.

## Maintain work status

- `task_on_progress.md` at the root: read at start, update after substantial changes and before handoff (date, state,
  next steps, test results; never unverified claims). Update when a documented PR is merged/closed.
- The file is kept short (about 7 KB on 2026-10-26, target under 10 KB; history lives verbatim in `docs/archive/`): read it whole at the start.
  If it ever grows long again, read only its "How to resume" section and the newest status section (find them with `Grep` on `^## `).
  This refines the "read at start" rule above and the line in `CLAUDE.md`.

## Coding conventions

- `cargo fmt`, `cargo clippy --workspace --all-targets -- -D warnings`: zero warnings, CI enforces it.
- New `#[allow(...)]` needs a one-line justification comment.
- Every `unsafe` block has a `// SAFETY:` comment (FFI only: WIC/COM, Shell, TurboJPEG, LibRaw, and the test-only Win32 ProcessStatus helper). Exception: the 9 production `unsafe` lines of `pr-core` and 6 of `pr-imaging` already in `tools/dev/unsafe-audit.baseline` are grandfathered; no new `unsafe` there without an ADR ([P-64](docs/adr/ADR-D-2026-10-31-unsafe-policy.md)).
- `pr-core` must not depend on UI or Windows-only crates; Windows code lives in `pr-platform-win` and decoder crates.
- Paths: compare case-insensitively the way C# `OrdinalIgnoreCase` does; machine-read files (journal, log, CSV) use
  invariant formatting, never the user's locale. UI text comes from the language catalogs.
- Errors: no `unwrap()`/`expect()` in production paths that touch the file system or user data.

## Tests

- A test must fail when the guarded code is broken (mutate to check; `cargo-mutants` for journal/file-action code).
- No fixed-delay asserts or sleep polling. Real-OS tests are `#[ignore]`d with a `native`/`slow` reason (the reason may also start with `oracle:`, `manual:`, `attended:` or `blocked:`) and clean up after themselves.
- Test names mirror the C# test they port (`method_scenario_expected_result`), with a comment naming the C# test.
- **Hang guard:** never run tests unbounded; CI has job/step timeouts.
- **Recycle Bin:** never run code that deletes from, sweeps or empties the user's real Recycle Bin, including mutation
  checks of such code (C# 2026-09-24 incident). Use fakes; native bin tests only remove their own items.

## UI changes and UI review

Applies to every change of a window, dialog, overlay or menu, and to every UI review report.

1. **Every display mode has a test scene.** Single view, Compare, full screen, each dialog, and each Appearance choice (iOS (follow Windows), iOS light, iOS dark, Classic dark). A mode with its own draw path needs its own scene.
2. **Several sizes and scales.** Check the minimum size (main window: 320x240 DIP of client area), a middle size and a large one, at 100 %, 150 % and 200 %. A window rectangle a test requests must be less than 768 px high: the CI runner's screen caps it (about 788 px of window).
3. **Check geometry, not presence.** A control in the tree is not a visible control: assert that it lies inside the client area or viewport, is not under a scroll bar or another control, and that its text fits. `client_rect`, `child_rect` (children of a `NativeDialog`) and `needed_text_height` in `crates/pr-platform-win/tests/common/dialogs_dialog_fixture.rs` help; the last measures wrapped height only, and none checks overlap, so compare widths and rectangles in the test.
4. **Hostile test data.** Very long file names and paths, hundreds of rows, large numbers, and both shipped languages (`en`, `vi`). Measure text with real fonts: the fake `text_width` / `measure_text_width` of the layout goldens cannot find clipping.
5. **Render and look.** Before a visual change is reported as done, someone opens an image or the live window. If nobody could, write "not visually verified" in the PR body and `task_on_progress.md`.
6. **Say what was not checked.** A UI PR body or review report lists the scenes, sizes, scales, modes and languages that were not checked.

Native window tests are `#[ignore]`d and `ci.yml` does not run them; `.github/workflows/native-nightly.yml` runs the binaries it lists (not a required check). Keep GUI tests to a minimum (owner 2026-12-09: costly, little value): test logic at view-model level, do not add window, screenshot or whole-shell binaries, and do not add them to the nightly list; since 2026-12-09 the nightly runs only file-system, WIC, pipe-security and data-safety binaries.

Not met on 2026-12-05 (do not claim otherwise): no shared size x scale x language matrix over all dialogs and overlays (the per-surface language x scale loops stop at 150 %); no test of the main window or toolbar at 320x240; Compare and full screen have only hidden-window or offscreen tests, no whole-shell or shown-window smoke test; no test writes screenshots; many native UI test binaries are not in the nightly.

## Git

- `master` is the only source of truth; work in `git worktree add .claude/worktrees/<name> -b <branch> origin/master`;
  never leave edits in the main checkout; no bare `git stash`; no stacked PRs.
- After each completed change: commit and push a branch for review.
- A squash-merged branch head is NOT an ancestor of master (merge-base check says no). Confirm the content is in master (`git diff <head> origin/master` shows only unrelated files), then delete branch and worktree.
- Worktrees: every worktree builds in its own cargo target dir (`tools/wave.ps1` does it); a shared one hands one worktree another one's stale artifacts.

## Codex lanes (optional, no routing rule)

- Read docs/LESSONS.md before launching Codex lanes: it lists the traps that already cost hours.
- A unit that fails the pipeline gate gets one automatic Codex fixup round (`FIXUP=1` by default; see `tools/autopilot/README.md`) before human or Claude triage.
- The Codex Windows sandbox writes only to its working directory: run Codex cargo builds with `CARGO_TARGET_DIR` inside the worktree and `cargo-mutants` with its target directory outside the worktree (the pipeline driver is the exception: it builds in `<worktree>/target` and mutates in `<worktree>/target-mut`, see `codex-pipeline.sh`).

## Ready-made tools (`tools/dev`): use them before writing your own command

The table is in [`tools/dev/README.md`](tools/dev/README.md); each tool has a docs file and a selftest. Run them from the repo root as `bash tools/dev/<tool>.sh`. Do not improvise these jobs with ad-hoc commands (the ad-hoc versions are what cost lanes and disk before):

- Before every PR: `bash tools/dev/pre-pr.sh` (add `--test` for the changed crates); paste its "NOT RUN" list into the PR body.
- State and numbers: `status.sh` (quota, disk, processes, claims), `parity.sh stats|unit|reconcile` (PARITY rows), `dashboard.sh`. Never count units from commit subjects.
- Cleanup: `janitor.sh` (dry-run first; never delete worktrees or kill `cargo`/`rustc`/`codex` by hand).
- Failed unit: `triage.sh <unit>`. Mutation: `mutants.sh`. Native tests: `native-tests.sh`. Oracle goldens: `oracle.sh`. `unsafe` hygiene: `unsafe-audit.sh` (CI runs it).
- Claude Code finds the skills in `.claude/skills`, Codex in `.agents/skills` (kept identical, checked by `agents-check.sh`).

## Several machines

When more than one machine works on the port, read [`docs/MULTI-MACHINE.md`](docs/MULTI-MACHINE.md) first: set `PR_MACHINE` (fallback: the local file `tools/autopilot/state/machine`, then the host name), claim every unit with 
`bash tools/autopilot/claim.sh claim <unit>` before the first edit (the pipeline does it for you), work only on the units of your machine, and keep 
the state of `tools/autopilot/state/` local.

## Pull requests: auto-fix and auto-merge (do this every time, without being asked)

- Open ONE PR per wave/change (base `master`, never stacked) with `gh pr create`, then immediately call
  `ccd_pr get_status` (bind with `bind_pr` if it is not bound). Auto-fix must be on (`set_monitor auto_fix=true`);
  never poll CI yourself, the app sends `<ci-monitor-event>`; fix, verify, commit, push on each event.
- Every PR, however small, gets auto-fix AND auto-merge in the same step that creates it (`gh pr create`, then
  `set_auto_merge` straight away): do not wait for the user to ask or to remind you. When the user asks for several
  small PRs (one per unit or dependency group), each one follows these rules and branches from `master`; a PR that
  needs another one first is opened only after that one has merged.
- Keep a PR's own CI evidence honest: if a check fails on a test that is not yours (flaky or a stale local path), fix the
  cause in its own PR (root cause first, see "Flaky tests" in docs/AGENT-HYGIENE of the C# repo), do not re-run until it passes.
- Auto-merge: the user's standing request is "auto-fix + auto-merge" for PRs of this repo. Call `set_auto_merge
  enabled=true merge_method=squash` as soon as the PR is bound. If GitHub answers "clean status" (all checks already
  green, nothing to wait for), merge it with `gh pr merge <n> --squash`. If the permission classifier blocks either,
  stop and tell the user the exact command and the settings rule needed (`Bash(gh pr merge:*)`); do not retry
  variants.
- A PR is not "done" until it is merged. After the merge: delete the remote and local branch, remove the worktrees
  and the `target-*` dirs it used (check by diff, AGENTS.md "Git" above), update `task_on_progress.md`.
- Before opening the PR: `cargo fmt --all --check`, `cargo clippy --workspace --all-targets --locked -- -D warnings`,
  `cargo test --workspace --locked` on the final head; say in the PR body which of these were NOT run.
- CI (`.github/workflows/ci.yml`): jobs `changes`, `repo-checks` (also the cargo-deny audit), `unsafe-audit` (also the advisory actionlint), `tools-selftest`, `lint`, `release build`, `test (core | crates-shell | crates-rest | win | app)` and the required gate `build-test`; a PR (diffed against its base) or a `master` push (diffed against the last successful `master` push run) that changes only `docs/`, `tools/`, `.claude/`, `.agents/`, `*.md` or the `native-nightly.yml` / `release.yml` workflows skips `lint`, `release build` and `test` (`changes` sets `rust=false`). A change of `tools/dev/ci-changes.sh` (on a `master` push also of `docs/PARITY.md` or `tools/dev/make-synthetic-raw.py`, which Rust tests read), a manual run or any doubt runs them. `repo-checks`, `unsafe-audit`, `tools-selftest` and `build-test` still run on every PR and push. Details: `docs/DEVELOPING.md`.
- CI runs on `windows-latest`: temp paths can be 8.3 short names (`RUNNER~1`); never compare a path string built from
  `TempRoot` with one the code under test printed, compare a stable tail.
- Toolchain: Rust is pinned in `rust-toolchain.toml`; `cargo` lives in `%USERPROFILE%\.cargo\bin` and may not be on
  PATH in the Bash tool. Run `tools/*.ps1` with `powershell -NoProfile -ExecutionPolicy Bypass -File`, from the
  PowerShell tool (the Bash `tar` breaks `oracle.ps1`).

## Build artifact hygiene

- Build with `CARGO_PROFILE_DEV_DEBUG=line-tables-only` and `CARGO_INCREMENTAL=0` in agent worktrees; one
  `CARGO_TARGET_DIR` per worktree, deleted as soon as that unit's verdict is in. No fixed cap on live target dirs (P-29).
- After a PR merges: remove its worktrees, branches and `target-wave-*` dirs.

## Model cap (P-34)
Agents and subagents use Sonnet 5.5 at medium effort or lower (Haiku for mechanical work). Never use Opus or another heavier model without asking the user first. Mutation testing in verify steps is time-boxed (about 15 minutes, only the unit's owned files).

## Mutation testing and parallel agents (learned in Wave 8; every agent follows this)

- **Cost:** every mutant rebuilds the crate (about 95% of its time: 50 s on an idle machine, 70-180 s with eight agents building). A 186-mutant file takes 4-9 hours. Plan for it.
- **Where to run it:** only on pure logic with real branching (policies, counters, geometry, state machines, parsers), and only on the risky functions with `-F '<regex>'` or `--in-diff`, never a whole large file. Skip native/FFI/composition glue (window hosts, COM objects, menus, drop targets, sinks); test those with native tests run by hand instead.
- **How:** `cargo mutants -p <crate> --baseline skip --timeout 90 -j 1 --file '**/<path>.rs' -F '<regex>' --cargo-arg=--test=<file>`; always `-j 1` with its OWN `CARGO_TARGET_DIR` (a shared target dir with `-j 3` reports false MISSED results). Several independent processes on different files are fine, at most three at a time. `codex-pipeline.sh` defaults to `MUT_JOBS=4`: set `MUT_JOBS=1` for any run whose verdict is used as evidence. Run mutation AFTER the port is done and merged, not while many agents are building.
- **Not mutated (owner 2026-11-10, P-403, [ADR](docs/adr/ADR-D-2026-11-10-mutation-gate-exclusions.md)):** `pr-platform-win` `wic/interop.rs` and `recycle_bin*.rs` are outside the mutation gate (COM glue, real Recycle Bin); native tests run by hand or nightly cover them. `wic/cache_image.rs` 679:13 and 680:13 stay open (P-402).
- **Time-box and honesty:** about 15 minutes of mutants per unit (yellow tier; red tier up to 30 minutes, as `MUT_BUDGET_YELLOW=900` s and `MUT_BUDGET_RED=1800` s in the pipeline); the PR states `tested / total, caught, missed, unviable, timeouts` and which mutants were not run. A partial run is never described as a full mutation verdict. A survivor is killed by a test or explained as equivalent in the PR.
- **Trap: the correct form of native flags.** cargo-mutants skips `#[ignore]` tests. Libtest flags need the cargo separator: `--cargo-test-arg=<filter> --cargo-test-arg=-- --cargo-test-arg=--include-ignored --cargo-test-arg=--test-threads=1` (or `-- -- --include-ignored` after the cargo-mutants options, or `tools/dev/mutants.sh --native`). A lone `--cargo-test-arg=--include-ignored` or `-- --include-ignored` makes cargo fail with `unexpected argument`, and `--baseline skip` still reports every mutant caught with no test run (found 2026-10-30, `docs/reviews/AUDIT-MUTATION-FLAG-2026-10-30.md`). Self-check: run the unmutated test command once (it must show `running N tests`, N > 0, exit 0) and check that one deliberately broken mutant is reported MISSED/caught correctly; `tools/dev/mutants.sh` does the first check itself.
- **Never kill what is not yours:** no `Stop-Process` on `cargo`, `rustc` or `cargo-mutants`, and no `cargo clean` or deleting a target dir that another agent or a running process uses. Stop only the process ids you started.
- **Tests:** no hard-coded repo-relative or build-directory paths (`../../target-*`, `CARGO_MANIFEST_DIR/..`, `C:\...`); use `pr_test_support::TempRoot`. Helper files under `tests/common/` get a name unique to the unit (`<unit>_fixture.rs`) so parallel agents do not collide on the same file.
- **Before a PR:** after merging `master` into the branch run `cargo clippy -p <crate> --all-targets --locked -- -D warnings` (a new trait method on master can break a fake in your tests), `cargo fmt -p <crate> --check` (CI formats per package) and `git grep -n -I '^<<<<<<<'`; check that your PARITY rows are still there after resolving conflicts (merge row by row, never take one side of the file).
- **Machine load:** the more agents build at once, the lower each agent's `CARGO_BUILD_JOBS` (and `-j`) must be; run long commands in the background.

## Sizing parallel agents (no fixed number)

Before starting an agent, work out how many fit on THIS machine right now, and re-check before each new one:

1. Measure, do not assume: free RAM (`Win32_OperatingSystem.FreePhysicalMemory`), logical CPUs, free disk, and the peak RAM of one build of the crate the agent will touch (watch the first build; peak depends on the crate and on `CARGO_BUILD_JOBS`).
2. `agents = max(1, min(cpus / jobs_per_agent, floor((free_ram - os_reserve) / peak_ram_per_agent), disk_free / disk_per_target))`, where `jobs_per_agent` is its `CARGO_BUILD_JOBS`, `os_reserve` keeps the machine usable (at least 2 GB or 15% of RAM, whichever is larger) and `disk_per_target` is the size of one `target-*` dir. For Codex lanes also cap by the quota (`QUOTA_MAX`, both windows) and, for one shared account, by what the other machine is using.
3. Start another agent only while the result is above the number already running; if free RAM or CPU drops (swap, a slow machine, a mutation run), do not start new agents and let the running ones finish. Lower `CARGO_BUILD_JOBS` before lowering the agent count.
4. Never use a fixed limit from a document as the answer: any number written elsewhere (`MAX_LANES`, `--jobs`, an example) is a default for one machine, not a rule. Say in the PR or the status note which numbers you measured.

## Asking the user to decide

Never ask a bare question: give the current state and why it matters, 2-4 options with detailed pros/cons, one
recommendation with the reason, and what you will do after the choice. Reply in Vietnamese. Record the outcome as an ADR.
