# Mandatory Rules for PhotoReviewRs (Rust port of PhotoReview)

## Language and files

- Chat answers, decision requests and PR bodies are Vietnamese. Code, comments, tests, commit messages, branch names and agent files (`AGENTS.md`, `CLAUDE.md`, skills, `tools/dev/docs`) are English. UI text comes from the language catalogs (`en`, `vi`). Every other document keeps the language it already has (`docs/PLAN.md` and `docs/MULTI-AGENT-PLAN.md` are Vietnamese): do not translate a file as a side effect.
- `CLAUDE.md` only points here (its one repeat is the language rule); every other rule lives in this file once. Keep this file short: long procedures and dated incident notes go to `docs/` and are linked from [`docs/INDEX.md`](docs/INDEX.md).
- Do not commit scratch output (logs, `*_SUMMARY.md`, test-result dumps, local plans). Project reports go to `docs/reviews/`, status to `task_on_progress.md`.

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
- Numbers that come from files, headers (EXIF, RAW), the journal or the user are untrusted: use the operation C# uses at that point: `checked_*`/`try_from` where C# checks or throws, `saturating_*` or a clamp where it saturates or clamps, `wrapping_*` or an explicit `as` (with a comment naming the C# line) where it deliberately wraps or truncates. Never a bare `+ - *` or a silent truncating `as`; where C# has no guard, still guard and record a `Different` row (see "Port workflow").

## Tests

- A test must fail when the guarded code is broken (mutate to check; `cargo-mutants` for journal/file-action code).
- Tests and checks never touch real machine state: no real registry, `%LOCALAPPDATA%\PhotoReviewRs` or other user-profile files, settings, logs, browser profile, network or user photo folders (the Recycle Bin rule below is the strictest case). Use `pr_test_support::TempRoot` and fakes. A test that CI or the nightly runs never moves the real cursor, sends keys to the foreground window or captures the user's screen. The only exception is a real-OS test of the next bullet, run by hand or in the nightly, with isolated config and data roots; one that moves the real cursor or takes the screen carries the `attended:` reason and never runs in CI or the nightly.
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
5. **Render and look.** Before a visual change is reported as done, someone opens an image or the live window. If nobody could, write "not visually verified" (in a Vietnamese PR body: "chưa kiểm chứng bằng mắt") in the PR body and `task_on_progress.md`.
6. **Say what was not checked.** A UI PR body or review report lists the scenes, sizes, scales, modes and languages that were not checked.

Native window tests are `#[ignore]`d and `ci.yml` does not run them; `.github/workflows/native-nightly.yml` runs the binaries it lists (not a required check). Keep GUI tests to a minimum (owner 2026-12-09: costly, little value): test logic at view-model level, do not add window, screenshot or whole-shell binaries, and do not add them to the nightly list; since 2026-12-09 the nightly runs only file-system, WIC, pipe-security and data-safety binaries.

Not met on 2026-12-05 (do not claim otherwise): no shared size x scale x language matrix over all dialogs and overlays (the per-surface language x scale loops stop at 150 %); no test of the main window or toolbar at 320x240; Compare and full screen have only hidden-window or offscreen tests, no whole-shell or shown-window smoke test; no test writes screenshots; many native UI test binaries are not in the nightly.

## Git

- `master` is the only source of truth; never commit on it (the main checkout included). Work in `git worktree add .claude/worktrees/<name> -b <branch> origin/master`; never leave edits in the main checkout; one branch and one PR per task, no stacked PRs; parallel agents each get their own worktree.
- After each completed change: commit and push a branch for review.
- Update a branch by merging `origin/master` into it. Never rebase a pushed branch, never force-push, never run `git reset --hard`, `git checkout -- .` or `git clean` on work that is not yours, never use a bare `git stash` (the stash stack is shared by all worktrees), never skip hooks (`--no-verify`). Do not change the git identity, repository settings, branch protection or rulesets without asking. (`post-merge.sh` deletes the remote branch of a merged PR with a lease: that is a delete, not a force-push.)
- Commits: English, a short imperative subject in the style of the history (`fix(scope): what changed (#PR)`); a multi-line message goes into a file used with `git commit -F <file>` (quoting breaks across shells); end it with the attribution line the session gives. Stage only this task's files by name: no `git add -A` or `git add .` (the checkout holds untracked files that are not yours). Read `git diff --cached` before committing.
- A squash-merged branch head is NOT an ancestor of master (merge-base check says no). Confirm the content is in master (`git diff <head> origin/master` shows only unrelated files), then delete branch and worktree.
- Worktrees: every worktree builds in its own cargo target dir (`tools/wave.ps1` does it); a shared one hands one worktree another one's stale artifacts.

### Deleting what you created

- `.claude/settings.json` lets `git branch -D`, `git worktree remove`, `git worktree prune`, `git push origin --delete` and `rm -rf target-*` run without a prompt. That removes the prompt, not the care: it is no licence to delete anything you did not create.
- Remove a merged PR with `bash tools/dev/post-merge.sh <PR>` (dry-run, then `--apply`): it checks that the content is in `origin/master`, then removes that PR's worktree (no `--force`), local branch and remote branch. `git branch -D` is needed because a squash-merged head is not an ancestor of master; use it only for your own branch and only after that check. `janitor.sh` (dry-run first) is for a broad inventory; its `--apply` forces removals itself after its own checks, which is the tool's job, not yours.
- "Never delete worktrees by hand" means: no `rm -rf` or `Remove-Item` on a worktree folder, no `git worktree remove --force`, no `git clean`. A plain `git worktree remove <path>` of your own clean, merged worktree is allowed when the tool cannot run.
- `rm -rf target-*` only for the `target-*` dirs of your own unit, and only when no process uses them. Never delete a worktree, target dir or branch that another agent or session may use: list what you are unsure of instead of deleting it.
- Leave the worktree before removing it (do not keep it as the working directory): Windows refuses to delete the folder of a current directory ("Permission denied"). Run the tool from another checkout.

## Ask first, secrets and privacy

- Ask the user and wait for a plain yes in chat before: deleting or overwriting files you did not create (user photos, `%LOCALAPPDATA%\PhotoReviewRs`, anything outside the repo and your own temp dirs); running anything against the user's real data or a live system; publishing (release, tag, GitHub release, Pages) or deploying; changing GitHub settings, rulesets, secrets or Actions configuration; downloading binaries or samples from outside the pinned inputs. A yes covers that action only, not the next one. The Recycle Bin rule under "Tests" is absolute: no yes lifts it.
- Tools that change machine state are dry-run first (`post-merge.sh`, `janitor.sh`): read the plan, then `--apply`.
- Never commit, print or paste (PRs, chat, logs) tokens, cookies, API keys, `.env` or credential files, personal data, real photos or their EXIF/GPS, or real logs and journals from a user's machine, the C# app's data included. Use the synced `tests/fixtures/` or synthetic files. The user's e-mail address and machine paths never go to an external service. Check `git diff --cached` for these before every commit. If one was committed or pushed, stop and tell the user: rotating it and rewriting history are theirs to decide.

## Windows shell traps

- The primary shell is PowerShell 5.1: no `&&`, `||` or ternary (chain with `;` and `if ($?)`). The Bash tool is POSIX (`/c/Users/...` paths) and `cargo` may not be on its PATH (`%USERPROFILE%\.cargo\bin`); Rust is pinned in `rust-toolchain.toml`. Run `tools/*.ps1` with `powershell -NoProfile -ExecutionPolicy Bypass -File`, from the PowerShell tool (the Bash `tar` breaks `oracle.ps1`).
- Never read-modify-write non-ASCII files (`assets/languages/vi.json`, Vietnamese docs) with `Get-Content`/`Set-Content` or an inline script: use the Edit and Write tools. Line endings follow `.gitattributes` (LF; `*.ps1` CRLF). `assets/**` and `tests/fixtures/**` are not converted (`-text`): never re-save them with another line ending. The files listed in `assets/SYNC-MANIFEST.txt` are synced from C#, hash-checked and never hand-edited; the other fixtures come from their own generator (oracle, `tools/dev/make-synthetic-raw.py`, test code).
- Git Bash can rewrite arguments that look like paths (`/switch`, `ref:path`, backslashes). When a path comes out mangled, set `MSYS_NO_PATHCONV=1`, use `git grep <pattern> <ref>`, or pass Windows paths as PowerShell raw strings.
- `cargo fmt -p <crate>` can fail with "os error 206" (path too long) in a deep worktree: check one file with `rustfmt --edition 2024 --check <file>` and let CI format per package.
- Bound every command with a timeout and run long ones in the background; run the tests of the touched area first and the whole workspace once before the PR; after the same failure twice, change the approach.
- A dev machine is shared with other sessions and a CI runner: start from two heavy builds (a workspace build or test, a mutation run) at once and re-size with "Sizing parallel agents", up or down; stop only processes you started.

## Codex lanes (optional, no routing rule)

- Read docs/LESSONS.md before launching Codex lanes: it lists the traps that already cost hours.
- A unit that fails the pipeline gate gets one automatic Codex fixup round (`FIXUP=1` by default; see `tools/autopilot/README.md`) before human or Claude triage.
- The Codex Windows sandbox writes only to its working directory: run Codex cargo builds with `CARGO_TARGET_DIR` inside the worktree and `cargo-mutants` with its target directory outside the worktree (the pipeline driver is the exception: it builds in `<worktree>/target` and mutates in `<worktree>/target-mut`, see `codex-pipeline.sh`).

## Ready-made tools (`tools/dev`): use them before writing your own command

The table is in [`tools/dev/README.md`](tools/dev/README.md); each tool has a docs file and a selftest. Run them from the repo root as `bash tools/dev/<tool>.sh`. Do not improvise these jobs with ad-hoc commands (the ad-hoc versions are what cost lanes and disk before):

- Before every PR: `bash tools/dev/pre-pr.sh` (add `--test` for the changed crates); paste its "NOT RUN" list into the PR body.
- State and numbers: `status.sh` (quota, disk, processes, claims), `parity.sh stats|unit|reconcile` (PARITY rows), `dashboard.sh`. Never count units from commit subjects.
- Cleanup: `janitor.sh` (dry-run first; never kill `cargo`/`rustc`/`codex` by hand; for worktrees see "Deleting what you created" under Git).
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
  cause in its own PR (root cause first), do not re-run until it passes. The C# repo ConanKLOP2/PhotoReview has the policy: [AGENT-HYGIENE.md](https://github.com/ConanKLOP2/PhotoReview/blob/master/docs/AGENT-HYGIENE.md), section 5 rules 2 (red `master`) and 7 (flaky-test policy). Offline, from the main checkout: `git -C ../PhotoReview show <baseline>:docs/AGENT-HYGIENE.md` (baseline in `docs/SYNC-LEDGER.md`).
- Auto-merge: the user's standing request is "auto-fix + auto-merge" for PRs of this repo. Call `set_auto_merge
  enabled=true merge_method=squash` as soon as the PR is bound. If GitHub answers "clean status" (all checks already
  green, nothing to wait for), merge it with `gh pr merge <n> --squash`. If the permission classifier blocks either,
  stop and tell the user the exact command and the settings rule needed (`Bash(gh pr merge:*)`); do not retry
  variants.
- A PR is not "done" until it is merged. After the merge: delete the remote and local branch, remove the worktrees
  and the `target-*` dirs it used (check by diff, AGENTS.md "Git" above), update `task_on_progress.md`.
- Before opening the PR, run what CI runs, on the final head: `cargo fmt -p <package> --check` for every package (CI formats per package; `cargo fmt --all` can fail with os error 206), `cargo clippy --workspace --all-targets --locked -- -D warnings`, `cargo doc --workspace --no-deps --locked` with `RUSTDOCFLAGS=-D warnings`, `cargo build --workspace --release --locked`, and `cargo test --workspace --locked`, all with `RUSTFLAGS=-D warnings` as in CI. `tools/dev/pre-pr.sh` covers only the changed crates (fmt, clippy, tests with `--test`) and lists the rest as NOT RUN: run the workspace commands yourself or name them in the PR body.
- Update `README.md` and `docs/` in the same PR that changes behaviour.
- The PR body is Vietnamese with two sections: **Đã kiểm chứng** (commands run on the final head and their results) and **Chưa kiểm chứng** (what was not run or not seen, including the "NOT RUN" list of `pre-pr.sh` and any of the commands above that were skipped). End it with the attribution line the session gives.
- CI (`.github/workflows/ci.yml`, details in `docs/DEVELOPING.md`): the required checks are `repo-checks` (also the cargo-deny audit) and the gate `build-test`; `unsafe-audit` (also the advisory actionlint) and `tools-selftest` run on every PR and push, and a failure of either fails `build-test`. `lint`, `release build` and `test (core | crates-shell | crates-rest | win | app)` are skipped (`changes` sets `rust=false`, see `tools/dev/ci-changes.sh`) for a PR (diffed against its base) or a `master` push (diffed against the last successful `master` push run) that changes only `docs/`, `tools/`, `.claude/`, `.agents/`, `*.md` or the `native-nightly.yml` / `release.yml` workflows. A change of `tools/dev/ci-changes.sh` (on a `master` push also of `docs/PARITY.md` or `tools/dev/make-synthetic-raw.py`, which Rust tests read), a manual run or any doubt runs them.
- CI runs on `windows-latest`: temp paths can be 8.3 short names (`RUNNER~1`); never compare a path string built from
  `TempRoot` with one the code under test printed, compare a stable tail.

## Build artifact hygiene

- Build with `CARGO_PROFILE_DEV_DEBUG=line-tables-only` and `CARGO_INCREMENTAL=0` in agent worktrees; one
  `CARGO_TARGET_DIR` per worktree, deleted as soon as that unit's verdict is in. No fixed cap on live target dirs (P-29).
- After a PR merges: remove its worktrees, branches and `target-wave-*` dirs.

## Model cap (P-34)
Agents and subagents use Sonnet 5.5 at medium effort or lower (Haiku for mechanical work). Never use Opus or another heavier model without asking the user first. Mutation testing in verify steps is time-boxed (about 15 minutes, only the unit's owned files).

## Mutation testing and parallel agents (learned in Wave 8; every agent follows this)

The full text (costs, flags, the native-flags trap) is in [`docs/MUTATION-AND-SIZING.md`](docs/MUTATION-AND-SIZING.md). The rules that always apply:

- Only on pure branching logic (policies, counters, geometry, state machines, parsers), only on the risky functions (`-F '<regex>'` or `--in-diff`), never on a whole large file or on native/FFI glue; after the port is merged, not while many agents build.
- Always `-j 1` with its own `CARGO_TARGET_DIR` (outside the worktree, except the pipeline driver, see "Codex lanes"), at most three mutation processes at a time, `MUT_JOBS=1` for any pipeline run used as evidence; about 15 minutes per unit (red tier 30). The PR states `tested / total, caught, missed, unviable, timeouts` and which mutants were not run; a partial run is never called a full verdict; a survivor is killed by a test or explained.
- `cargo-mutants` skips `#[ignore]` tests: use `tools/dev/mutants.sh --native` (libtest flags need the cargo separator, see the doc); self-check: the unmutated test command must show `running N tests`, N > 0. Not mutated: `pr-platform-win` `wic/interop.rs` and `recycle_bin*.rs` ([ADR](docs/adr/ADR-D-2026-11-10-mutation-gate-exclusions.md)).
- Never kill what is not yours: no `Stop-Process` on `cargo`, `rustc` or `cargo-mutants`, no `cargo clean` or deleting a target dir that another agent or process uses. Stop only process ids you started.
- Tests use no hard-coded repo-relative or build-directory paths (`pr_test_support::TempRoot`); helper files under `tests/common/` are named `<unit>_fixture.rs`.
- Before a PR, after merging `master`: `cargo clippy -p <crate> --all-targets --locked -- -D warnings`, `cargo fmt -p <crate> --check`, `git grep -n -I '^<<<<<<<'`, and check that your PARITY rows survived the merge (row by row, never take one side of the file).
- The more agents build at once, the lower each one's `CARGO_BUILD_JOBS`; run long commands in the background.

## Sizing parallel agents (no fixed number)

Before starting an agent, work out how many fit on THIS machine right now (free RAM, CPUs, free disk, peak RAM of one build, and the quota for Codex lanes) and re-check before each new one. Never take a number from a document as the answer, and say in the PR or status note which numbers you measured. Steps and formula: [`docs/MUTATION-AND-SIZING.md`](docs/MUTATION-AND-SIZING.md).

## Asking the user to decide

Never ask a bare question: give the current state and why it matters, 2-4 options with detailed pros/cons, one
recommendation with the reason, and what you will do after the choice. Reply in Vietnamese. Record the outcome as an ADR.
