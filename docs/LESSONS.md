# Lessons from the parallel Codex port

Read this before launching lanes or cleaning up; apply it on every machine and cloud session.
Use repository evidence over recollection; recheck script defaults when they change.

## A. Codex runs

- Inspect `tools/autopilot/codex-run.sh` before choosing a model; set `CODEX_MODEL` and `CODEX_EFFORT` explicitly when needed.
  Why: its explicit `-m` and effort override config defaults; the checked script defaults to `gpt-6.1-sol` / `medium` (owner choice 2026-10-23; `gpt-6-luna` / `low` is no longer the default).
- Inspect live arguments with PowerShell `Get-CimInstance Win32_Process | Select-Object ProcessId, ParentProcessId, CommandLine` before reporting a running model.
  Why: a script default or an agent's report does not establish the arguments of a live process.
- Launch long rounds in the main session's background runner and wait for its completion notice and exit status.
  Why: handing off before the child finishes leaves its lifetime and result unverified; keep the owning session alive.
- Keep Codex's `CARGO_TARGET_DIR` inside its worktree; run cargo-mutants from the lead with a target outside the source worktree.
  Why: `AGENTS.md` requires both; `tools/autopilot/README.md` records per-workspace sandbox SIDs and mutation tree copies.
- Let the lead run Git mutations and PR operations; check permissions before assigning other tools such as dotnet.
  Why: `tools/autopilot/CODEX-RULES.md` assigns commits to the orchestrator; tool access is not established by an agent's claim.
- Keep each resumed session ID with one lane and worktree.
  Why: `tools/autopilot/codex-pipeline.sh` resets `SID` per unit and resumes that unit's conversation.
- Size concurrent Codex lanes for the machine (AGENTS.md "Sizing parallel agents"; two is only the default) and stop at 95% of either quota window; check both machines' usage.
  Why: `docs/MULTI-MACHINE.md` records a shared account and both limits; the pipeline defaults to two jobs and enforces the 95% ceiling on the 5 h window only, `tools/dev/codex-sched.sh` (`MAX_LANES` default 2, `QUOTA_MAX=95`) enforces both windows.
- Inspect `git diff --stat`, encoding, line endings and remaining stubs, then rerun fmt, clippy and tests yourself.
  Why: `done` is a claim; `tools/autopilot/test/pipeline-selftest.sh` includes a gate check rejecting `todo!()`.

## B. Pipeline

- Verify that the integration PR exists; merge `origin/master`, resolve conflicts and rerun gates before opening a missing final PR.
  Why: `tools/autopilot/codex-pipeline.sh` attempts PR creation after push but only logs creation failure; failed/skipped units do not themselves suppress it.
- Check `gh pr list --head <branch> --state merged` and the content diff before declaring a branch unmerged or deleting it.
  Why: squash merging does not preserve branch-head ancestry; `AGENTS.md` requires a content check.
- Retain `FIXUP=1` and propagate `GATE_TEST_RELAXED=1` to every gate after an accepted test correction.
  Why: `fixup_once` sets `FIXUP_GUARD`; `gate_loop` forwards it, but the direct post-mutant fast-gate call does not.
- Expand unit ranges such as `W8-18l..18n` before counting or checking merged work.
  Why: `expand_unit_ids` in `tools/autopilot/lib/codex-lib.py` handles ranges and slash lists; token counting misses units.

## C. Safety and Windows

- Find processes by command line and stop only exact PIDs you started; never kill by image name.
  Why: `AGENTS.md` forbids stopping another lane's compiler, Cargo or mutation process.
- Treat a denied action as final for that agent; report the command and reason to the main session without retrying through another tool.
  Why: `task_on_progress.md` assigns permission-blocked actions to the main session; agents cannot grant themselves permissions.
- Use `cargo fmt -p <pkg>` when Windows rejects workspace formatting with os error 206.
  Why: `tools/autopilot/lib/fmtcheck.sh` also provides a batched fallback for long command lines.
- Pass explicit shared paths between Bash and Python; prefer repo-relative scratch paths within the allowed workspace.
  Why: a shell-specific `/tmp` spelling does not prove that another runtime resolves the same directory.
- Inspect worktree registrations, locks, dirty files and unique history before cleanup; unlock an abandoned `initializing` registration before removing it.
  Why: `tools/autopilot/codex-pipeline.sh` retains recovery refs during reset; never unlock a live worktree operation.
- Resolve and verify the absolute cleanup target before deep-path removal; preserve recovery evidence and use the permitted native filesystem tool.
  Why: `tools/autopilot/README.md` documents Windows long paths; a path-length failure is not permission to widen deletion.
- Write local permission settings as valid UTF-8 without BOM and verify that the host loads their rules.
  Why: `task_on_progress.md` relies on that local file for permissions; parsing success alone does not prove host acceptance.
- Run PowerShell scripts with `powershell -NoProfile -ExecutionPolicy Bypass -File`.
  Why: `tools/autopilot/README.md` records the execution-policy requirement and PowerShell 5.1 shell differences.
- Parse command structure in hooks and guards; distinguish executable arguments from quoted commit-message text.
  Why: matching text such as `cargo fmt --all` anywhere can reject a message that merely discusses the command.

## D. Verification

- Reconcile agent reports against local pipeline state, `gh pr list --state merged`, `git log` and the final diff.
  Why: state is machine-local, squash changes ancestry, and commit subjects can describe several units or documentation only.
- Preserve failures in `crates/pr-app/tests/it/misc_app_log.rs` and `crates/pr-imaging/tests/cache_preview_file.rs`; reproduce alone to diagnose load effects.
  Why: both binaries exist, but their alleged timing flakiness is not established by the sources; fix the cause rather than rerun until green.
- Run ignored native tests explicitly in a desktop session and report them separately from ordinary CI.
  Why: `#[ignore]` tests are skipped by default; `crates/pr-platform-win/tests/shell_overlay_tooltips.rs` marks desktop requirements.
- Use an interactive desktop for cursor-dependent tooltip tests in `crates/pr-platform-win/tests/dialogs_native_dialog_events_native.rs`.
  Why: its `cursor_over_first_row` helper requires `SetCursorPos` to succeed; a headless result is not desktop verification.
- Correct a test only when the C# oracle proves it wrong; cite the exact source/test and changed Rust functions.
  Why: the pipeline's fixup prompt requires those citations and forbids weakening tests or adding ignores.

## F. Mutation sweeps

- Count an infrastructure failure (build died, paging file too small, LNK1102, E0463, a log overwritten by a sibling mutant) as NOT RUN, never as tested or unviable.
  Why: `tested = caught + missed + unviable + timeout` must hold.
- Treat "proven equivalent" as a claim until the run covers the whole domain or every input class; a lattice of sampled exponents and mantissas is run-supported, open.
  Why: equivalence claims for `layout.rs` 361:12 and 349:15 were wrong (overflow near f64::MAX); class-complete lattices were not accepted as closure (P-395).
- Never write a wait loop whose success pattern differs in case from the real output; give every `until grep` a timeout and a fallback read.
  Why: a loop waiting on `NOT run` never matched the real `NOT RUN` output.
- Open the evidence PRs first and the PARITY/PROPOSED-DECISIONS PR after they merge.
  Why: `pre-pr.sh` doc-links fails on links to `docs/reviews/*` files that are not yet on master.
- Pin the machine budget before a long sweep: one `cargo-mutants -j 1` per agent, and expect memory exhaustion when several agents link `pr-platform-win` at once.
  Why: a sweep got 335 of 1000 mutants because of the time box and commit-memory exhaustion. Exclude `target-*` from Windows Defender and lower test debug info before the next sweep (owner action tracked in BACKLOG).

## G. Performance

- Measure a tuning constant (cache size, thread count, queue depth) before reasoning about it; benchmark in `pr-bench`.
- Bound every batch (count or time) so a fuller batch cannot break the tail latency of the UI thread and the thumbnail/preview pipeline.
- Keep housekeeping (checkpoint, flush, cache cleanup) off the thread that serves the user and wake it by signal, not a fixed sleep.
- A fast path that relies on a data invariant needs a runtime check and a fallback to the plain path.
- Do not copy extreme tricks (hand-written assembly, bypassing the storage layer): data-loss risk and maintenance cost.
