# Developing

## Prerequisites

- Rust `1.99.0` with `rustfmt`, `clippy`, and target `x86_64-pc-windows-msvc`, as pinned in `rust-toolchain.toml`.
- Visual Studio Build Tools with MSVC and the Windows SDK for Windows builds and native tests.
- Git, GitHub CLI (`gh`), and Bash for the documented scripts and PR workflow.
- Optional: `cargo-mutants` for scoped mutation checks; `dotnet` is used by `tools/oracle.ps1` to build the C# oracle.

## Build and quality commands

CI runs these workspace checks on Rust-relevant changes:

```powershell
cargo fmt -p <pkg> --check
cargo clippy --workspace --all-targets --locked -- -D warnings
$env:RUSTDOCFLAGS='-D warnings'; cargo doc --workspace --no-deps --locked
cargo build --workspace --release --locked
cargo test -p pr-core --locked
cargo test -p pr-shell -p pr-turbojpeg -p pr-bench-win -p pr-perf -p pr-test-support --locked
cargo test --workspace --exclude pr-app --exclude pr-core --exclude pr-platform-win --exclude pr-shell --exclude pr-turbojpeg --exclude pr-bench-win --exclude pr-perf --exclude pr-test-support --locked
cargo test -p pr-platform-win --locked
cargo test -p pr-app --lib --bins --locked
cargo test -p pr-app --doc --locked
```

Set `CARGO_PROFILE_DEV_DEBUG=line-tables-only`, `CARGO_INCREMENTAL=0`, and a private `CARGO_TARGET_DIR` for each worktree before local builds. A per-crate local check is `cargo test -p pr-core` (the task rules also recommend `cargo clippy -p pr-core --all-targets -- -D warnings`).

CI sets `RUSTFLAGS=-D warnings` and `CARGO_INCREMENTAL=0`; jobs and test steps have timeouts as hang guards. CI enumerates workspace package names and runs `cargo fmt -p <pkg> --check` once per package. A single `cargo fmt --all --check` can exceed the Windows command-line limit and fail with OS error 206 when `pr-platform-win` and `pr-app` contain enough test files; this reason is documented directly in `.github/workflows/ci.yml`.

## Native and ignored tests

Real-OS tests are marked `#[ignore]` with a `native` or `slow` reason. Use `pr_test_support::TempRoot` and fakes for filesystem tests; never run code that sweeps, empties or deletes from the user's real Recycle Bin. To include ignored tests for a package, use:

```powershell
cargo test -p <pkg> -- --include-ignored
```

## C# oracle and synced assets

The **Golden Generator** role in `docs/MULTI-AGENT-PLAN.md` runs the oracle; porters never edit `tests/golden/`. The C# baseline is the "Current spec baseline" line at the top of `docs/SYNC-LEDGER.md` (currently `506dbeb0`). `tools/oracle.ps1` uses `%TEMP%\pr-oracle\<sha>` as its work directory. It archives the C# repository at the selected commit into `src`, builds the C# assemblies into `core`, builds `tools/oracle-cs` into `oracle`, then invokes `oracle-cs.exe` for each selected command.

For command `<name>`, the script passes `tests/golden-inputs/<name>.json` as input and `tests/golden/<name>.json` as output, along with the C# commit. `tools/oracle-cs/Program.cs` parses those four command arguments and dispatches the command to its implementation in `tools/oracle-cs/Commands/`. The JSON golden records `generator`, `csharp_commit` and `cases`.

To add a command, add its input file under `tests/golden-inputs/`, add a command implementation under `tools/oracle-cs/Commands/`, and add its dispatch arm in `tools/oracle-cs/Program.cs`; generate the golden with `tools/oracle.ps1 -Command <name>`. Add the Rust test that consumes and checks those cases. In `crates/pr-test-support/src/golden.rs`, `golden::repo_root()` locates the workspace and `golden::load(name)` deserializes the golden into `Golden`, including `cases`. The caller performs the comparison: `lru_trace_golden_matches_csharp` in `crates/pr-core/tests/bounded_lru.rs` reads each case using `i64_of`/`bool_of`, runs the same operations in Rust, and checks results with `assert_eq!`.

`tools/sync-from-csharp.ps1 -Check` verifies synced assets. Resync with `tools/sync-from-csharp.ps1` and record the baseline in `docs/SYNC-LEDGER.md`. Shared fixtures are under `tests/fixtures/`.

`tools/wave.ps1` starts/cleans wave worktrees or runs the per-wave gate (`-Gate`, optionally `-Crate`).

## CI jobs and docs-only pull requests

`.github/workflows/ci.yml` defines:

| Job | Work |
|---|---|
| `changes` | Detects whether Rust checks are needed. |
| `repo-checks` | Runs `tools/sync-from-csharp.ps1 -Check`, the release tooling selftests and the other PowerShell selftests on Windows, and the cargo-deny audit on every push, manual and scheduled run, and on a pull request only when Cargo files, `deny.toml` or `ci.yml` changed (formerly the separate `deny` job). |
| `unsafe-audit` | Every `unsafe` block has a SAFETY comment; the advisory actionlint workflow lint runs in the same Ubuntu job and never fails it (formerly the separate `actionlint` job). |
| `tools-selftest` | The shell selftests (`tools/dev/test`, `tools/dev/hooks`, `tools/autopilot/test`) on Ubuntu 24.04, except `pipeline-selftest.sh` (Windows only; run by hand). |
| `lint` | Per-package format, workspace Clippy and rustdoc (`-D warnings`). |
| `release build` | Locked workspace release build, parallel to `lint`. |
| `test (core)` | `pr-core` tests. |
| `test (crates-shell)` | `pr-shell`, `pr-turbojpeg`, `pr-bench-win`, `pr-perf`, `pr-test-support` tests. |
| `test (crates-rest)` | Workspace tests excluding `pr-app`, `pr-core`, `pr-platform-win` and the `crates-shell` crates. |
| `test (win)` | `pr-platform-win`, `pr-app` unit/doc/binary tests, plus app shard 2. |
| `test (app)` | `pr-app` integration test shards 0, 1 and 3. |
| `build-test` | Required aggregate gate (`repo-checks` is the other required check of the `master-ci` ruleset); checks the result of `changes` and applicable Rust jobs. |

The `pr-app` integration files are sorted by name and assigned round-robin to four shards. `changes` runs `tools/dev/ci-changes.sh`. When a pull request changes only `docs/`, `tools/`, `.claude/`, `.agents/`, Markdown files or the `native-nightly.yml` / `release.yml` workflows, it sets `rust=false`, so `lint`, `release build` and `test` are skipped. `repo-checks`, `unsafe-audit` and `tools-selftest` still run, and required `build-test` still runs and succeeds only if they and `changes` succeeded and all Rust jobs were skipped. A push to `master` is filtered the same way, compared with the last successful `master` push run (so code of a red, cancelled or replaced run is still checked), except that `docs/PARITY.md` and `tools/dev/make-synthetic-raw.py`, which Rust tests read, run everything there. Manual runs, a change of `ci-changes.sh`, and any other file (CI workflow, Cargo files, crates, assets, fixtures, toolchain) set `rust=true`.

`.github/workflows/native-nightly.yml` is a separate, **non-required** workflow (`schedule` 18:30 UTC daily plus `workflow_dispatch`, `windows-latest`, `contents: read`, one run at a time, 75 min limit). It is not in `needs` of `build-test`, so a red night never blocks a pull request. It runs the `#[ignore = "native"]` tests that need only the file system with `-- --include-ignored --test-threads=1`, `PHOTOREVIEW_RS_ISOLATE_CONFIG=1` and `PHOTOREVIEW_RS_DATA_ROOT` in `$RUNNER_TEMP` (never `%LOCALAPPDATA%\PhotoReview`, never the real Recycle Bin):

- `pr-core`: every binary with ignored tests (`io_physical`, `io_physical_seams`, `file_actions_destination_policy`, `file_actions_journal`, `file_actions_journal_compaction`, `io_journal_compaction_files`, `journal_*`, `rename_*`, `session_store`, `w2_fs_mutation_killers` and the rest listed in the workflow).
- `pr-platform-win`: the file-system, Recycle path, WIC (including `wic_coefficient_admission`) and named-pipe (`forward_*`) binaries, plus the data-safety proof `dialogs_recovery_data_safety`, as listed in the workflow.
- `pr-imaging`: `cache_disk_store`, `cache_key`, `preview_service_disk`, `thumbnail_cache` (no DLL needed; `icacls` on their own temp items).
- `pr-shell`: `composition_graph` (session writer flushed on dispose).
- `pr-app`: `folder_load_load`, `windowing_placement_store` (real files and `icacls` on their own temp items).
- Skipped because the runner has no pinned DLLs (`tools/dev/stage-native.ps1` copies them from the local C# checkout; the workflow downloads nothing, decision P-55): `pr-libraw` and `pr-turbojpeg` native binaries (`release.yml` runs them on the pinned DLLs before staging the release folder), `pr-imaging-raw/raf_reader`, the other `pr-imaging` binaries that load a DLL (`cache_preview_file`, `memory_headroom`), `wic_imaging_twins_preview`, `wic_preview_service_broken_entry`.
- Not run by the nightly since 2026-12-09 (owner decision: costly, little value; do not add them): the window families of `pr-platform-win` (`dialogs_*` except `dialogs_recovery_data_safety`, `host_*`, `shell_*`, `gfx_*`, `render_*`, `win32_*`, `w8_*`) and `pr-shell` (`ui_smoke*`, `startup_*`). Run by hand with `tools/dev/native-tests.sh`.

Running the hand-run families (P-80 option A, step 3, 2026-11-03). `bash tools/dev/native-tests.sh --list` shows, for the default crate `pr-platform-win` (or `bash tools/dev/native-tests.sh --list pr-shell`), every integration test file that has an `#[ignore = "native...` attribute with its count, and whether the machine has an interactive input desktop (it calls `SetCursorPos` through PowerShell; without one the two NativeDialog tooltip tests cannot pass). Without `--list`, it runs `cargo test -p <crate> --locked --test <file> -- --include-ignored --test-threads=1` once per file (900 s timeout each, `NATIVE_TIMEOUT` to change), sets `PHOTOREVIEW_RS_ISOLATE_CONFIG=1` and a throw-away `PHOTOREVIEW_RS_DATA_ROOT`, and prints a pass/fail table; it exits 1 if any file fails. It runs ALL native files of the crate, including those the nightly already runs. It does not cover `slow`, `manual` or `oracle` reasons, unit tests in `src/`, or the DLL families (stage `libraw.dll` / `turbojpeg.dll` first with `tools/dev/stage-native.ps1`; they are not staged for you). Desktop tests create hidden windows only. Details: [tools/dev/docs/native-tests.md](../tools/dev/docs/native-tests.md). Status of the WIC step: [G17 section 7](reviews/G17-IGNORED-TESTS-2026-11-03.md).

## Mutation checks

Use this scoped command pattern (replace the placeholders for the owned crate/file/function/test):

```powershell
cargo mutants -p <crate> --baseline skip --timeout 90 -j 1 --file '**/<path>.rs' -F '<regex>' -- --test <file>
```

Keep mutation runs scoped to risky pure logic and use `-j 1` with a dedicated `CARGO_TARGET_DIR` outside the worktree. Time-box the run (about 15 minutes per unit, red tier 30, under `AGENTS.md`; full text in [MUTATION-AND-SIZING.md](MUTATION-AND-SIZING.md)) and report `tested / total, caught, missed, unviable, timeouts`, including mutants not run. Never stop another process or clean/delete a target directory another process may use. Apply the mutation testing rules in [AGENTS.md](../AGENTS.md) and [CODEX-RULES.md](../tools/autopilot/CODEX-RULES.md).

## Autopilot entry points

The [autopilot README](../tools/autopilot/README.md) documents these tools:

| Script | Purpose |
|---|---|
| `codex-pipeline.sh` | Drives the Codex unit pipeline and integration gate. |
| `codex-run.sh` | Runs a Codex call for a pipeline step. |
| `codex-gate.sh` | Runs deterministic source and policy gates. |
| `codex-pack.sh` | Builds a unit's context pack. |
| `codex-usage.sh` | Reports Codex usage/quota. |
| `claim.sh` | Claims, lists, releases and collects unit claims. |
| `unit-pr.sh` | Creates a small PR from a completed integration unit. |
| `tools/dev/status.sh` | Displays pipeline state, quota, claims, PRs and worktrees (see `tools/dev/README.md`). |

## Multi-machine work and PRs

Follow [MULTI-MACHINE.md](MULTI-MACHINE.md) for machine identity, ownership, claims and hand-off. See [AGENTS.md](../AGENTS.md) for worktree, branch, PR, auto-merge and cleanup rules.
