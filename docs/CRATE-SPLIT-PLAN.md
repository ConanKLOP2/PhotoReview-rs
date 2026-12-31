# Crate split plan

Status: plan only (2026-12-31, `master` 752155db). No code, `Cargo.toml` or `Cargo.lock` has changed.

## Conclusion

- The slow part is linking test executables, mostly in `pr-platform-win` and `pr-shell`, not compiling the big libraries.
- Use the faster linker locally first. It saves more than any split and moves no code.
- One split is worth preparing: `dialogs/` into its own crate. It speeds up only dialog work and `-p` test runs, so build time alone hardly justifies it.
- Splitting `pr-app` is not worth it now.

## Measurements

Setup: rustc 1.99.0, MSVC `link.exe`, default dev profile (incremental on), 6 cores / 12 threads, 48 GB RAM, source, target and `TEMP` on a **laptop-class hard disk**. Expect smaller link times, and smaller gains from any step here, on an SSD. Two repetitions per cell, spread up to about 40 %.

Clean `cargo build --workspace --all-targets --locked`: **17 min 34 s**. The main libraries are done after about 230 s; about 90 % of the unit-seconds are integration test binaries.

| Crate | Lib, s | Lib test harness, s | Integration binaries (count, summed unit-s) |
|---|---|---|---|
| `pr-core` | 18 | 75 | ~13, ~415 |
| `pr-imaging` (opt-level 1) | 101 | 187 | ~11, ~250 |
| `pr-app` | 114 | 103 | ~26, ~670 |
| `pr-platform-win` | 119 | 117 | ~221, ~6070 |
| `pr-shell` | 30 (+18 exe) | 59 | ~73, ~2030 |

Unit times are wall time under 12 parallel jobs, not CPU time.

Incremental rebuild after a real one-statement edit, seconds (rep 1 / rep 2):

| Edited file | `check --workspace --all-targets` | `build -p pr-shell` | `test --no-run -p <edited crate>` |
|---|---|---|---|
| core `catalog/view_state.rs` | 101 / 126 | 37 / 38 | 42 / 44 |
| imaging `pixels.rs` | 93 / 114 | 56 / 39 | 44 / 59 |
| app `viewmodels/main/print.rs` | 117 / 123 | 27 / 25 | 81 / 95 |
| platform-win `dialogs/form.rs` | 84 / 103 | 13 / 16 | **443 / 541** |
| platform-win `wic/exif_reader.rs` | 99 / 128 | 29 / 40 | **514 / 543** |
| shell `composition/texts.rs` | 27 / 19 | 11 / 13 | **313 / 252** |

Same dialogs edit with `RUSTFLAGS="-C linker=rust-lld.exe -C link-arg=/DEBUG:NONE"`: **176 / 201 s** instead of 443 / 541 s. The first build after changing `RUSTFLAGS` is from scratch (361 s for that target).

## Steps

Each step is one PR (or no PR) from `master`; none is stacked.

### Step 0: local habits (no PR, no risk)

- Set the two linker flags above in your own shell. Measured gain: about 2.5 to 3 times faster `test --no-run` for `pr-platform-win`. CI's test jobs already use them; [`ci.yml`](../.github/workflows/ci.yml) records a much smaller gain (about 20 %) for a cold build in another setup.
- Do not commit them as repository Cargo configuration without a separate decision: that would also change release builds.
- Cost: `/DEBUG:NONE` writes no PDB, so backtraces lose symbol names. Drop the flag while debugging. The two flags were not measured separately on the whole suite.
- While iterating, run one binary (`cargo test -p <crate> --test <name>`) or `--lib`. Not timed, but it links one executable instead of over 200.
- A target directory on an SSD is the owner's choice (machine rules currently exclude the other drives). Not measured.

### Step 1: move `contrast_ratio` out of `dialogs/` (S, low risk)

- `shell_menus/owner_draw_style.rs` (a test module) imports it from `dialogs::native::painter::look`. It is the only reference into `dialogs` from the rest of `pr-platform-win`.
- Move it and `relative_luminance` to `win32` and re-export from `look.rs`.
- Gain: none. It is a prerequisite of step 2, so do it only if step 2 is wanted.

### Step 2: new crate `pr-dialogs-win` (L but mechanical, low to medium risk, needs approval)

**Needs the owner's approval**, because it edits manifests:

- root `Cargo.toml`: add the crate to `[workspace.dependencies]` (`members = ["crates/*"]` already covers it);
- new `crates/pr-dialogs-win/Cargo.toml` with its `windows` features, and dev-dependencies `pr-test-support`, `serde_json`, `pr-platform-win` with `test-support`;
- `crates/pr-shell/Cargo.toml`: depend on it;
- `crates/pr-platform-win/Cargo.toml`: drop `pr-bench` (its only production use is `dialogs/benchmark/results.rs`; the tests that use it are dialog tests);
- `Cargo.lock`.

What moves (textual scan, the compiler has not checked it):

- 89 source files, about 30,100 lines. `dialogs` needs `win32`, parts of `host`, `appearance`, `wic::availability`, two word helpers of `shell_input::native`, and `pr-app`. Nothing outside it needs it at run time (the shell goes through the `DialogService` trait).
- In the new `lib.rs`, `pub(crate) use pr_platform_win::{appearance, host, shell_input, wic, win32};` keeps the existing `crate::` paths.
- About 77 top-level test files, 33 modules of `tests/it/` and shared fixtures. Regenerate both `it/main.rs` files with `tools/dev/merge-tests.py`.
- Imports in `pr-shell` and in the moved tests (several hundred mechanical lines).

Same PR:

- `tools/dev/unsafe-audit.py`: add the crate to the allowed list; its `unwrap`/`panic!` report counts one crate only and would stop seeing dialogs.
- `tools/dev/unsafe-audit.baseline` (6 paths), `tools/autopilot/lib/codex-lib.py` (it limits new `unsafe` to `pr-platform-win`).
- `native-nightly.yml`: move `dialogs_recovery_data_safety` to the new package.
- `ci.yml`: the `crates-rest` group picks the crate up by itself; check its duration, or move the crate to the `win` group.
- [`ARCHITECTURE.md`](ARCHITECTURE.md), [`PARITY.md`](PARITY.md) paths and contract check paths.

Risk: visibility or feature gaps appear only at compile time; open PRs that touch dialogs will conflict, so merge them first.

Expected gain (**estimates**: link time taken as proportional to the number of executables, about 2.0 to 2.4 s each; not measured):

| Scenario | Now | After |
|---|---|---|
| Edit in dialogs, `test --no-run` of the owning crate | 443 to 541 s | ~160 to 200 s (with step 0, ~65 to 75 s) |
| Other `pr-platform-win` edit, `-p pr-platform-win` | 514 to 543 s | about 35 % less, only because dialog tests leave that command |
| Workspace `test` or `check` after a `pr-platform-win` edit | | no gain: the new crate is downstream and rebuilds |
| Clean build, `build -p pr-shell`, `pr-shell` tests | | no gain |

The benefit is narrow: since 2026-12-01, 28 of 176 commits that touched `pr-platform-win/src` touched dialogs, and only 1 of those changed no crate source outside dialogs. Commits are a coarse proxy for edit loops.

### Step 3: trial, merge more `pr-app` test binaries (size unknown, no manifest change)

- `tools/dev/merge-tests.py --dry-run` keeps many `pr-app` tests separate, mainly because of the global `AppLog`, localizer and theme.
- Guarding or injecting that state would let them join `tests/it`, so fewer executables link. Try a few files and time `test --no-run -p pr-app` (81 to 95 s now) before going further.
- Gain: not measured. Risk: flaky tests from shared global state.

### Later, only if wanted for layering: system / UI split of `pr-platform-win` (XL, medium risk, needs approval)

- System layer without `pr-app` (`win32`, `wic`, `gfx`, `recycle_*`, `explorer_*`, `forward_*`, `instance_*`, `http`, `ai_process` and others, about 27k lines) below a UI crate (`dialogs`, `host`, `render`, `shell_*`, `video`, `output` and others, about 78k lines).
- Estimated: a system edit with `-p` tests drops to about 100 to 130 s; a UI edit to about 340 to 420 s; workspace builds and clean builds barely change.
- Known obstacles: a few `pub(crate)` helpers become public; `pr-mcp` uses `culture`, which implements `pr-app` traits.
- With step 0 in place the saving shrinks in proportion. Do not start it for build time.

## Not worth doing

| Idea | Why not |
|---|---|
| Remove the `pr-app` dependency on `pr-bench` (move two presenter files to a new crate) | `pr-bench` takes about 9 s of the clean build and overlaps other work; 2 of the last 300 commits touched it |
| Invert `pr-platform-win` to `pr-app` | About 450 lines in over 100 files use view models, presenters, menus and layout types, not only traits |
| Split `viewmodels` / `MainViewModel` | One struct with inherent `impl` blocks in 55 files, which must stay in its crate; `workspace` depends on it in both directions |
| Extract the develop engine from `pr-app` (about 6k lines) | An engine edit still rebuilds `pr-app` and everything below it; a view-model edit saves little |
| Two-layer split of `pr-app` alone | `pr-platform-win` uses the upper layer, so it rebuilds anyway |
| Split large files into submodules for build speed | The crate stays the compilation unit; fine for readability only |

`pr-core`, `pr-imaging` and `pr-shell` were not analysed as split candidates.

## Not verified

- No prototype split was built: visibility, feature lists and every "after" number are unchecked.
- Not measured: release build, clippy, rustdoc, test run time, rust-analyzer, CI, an SSD, `CARGO_INCREMENTAL=0`, other `-j` values, `rust-lld` on `check`, `build` or `pr-shell` tests.
- Link time was not measured separately from the rest of each test unit; that the disk is the limit is an inference from low CPU load.

Before approving step 2, re-time the dialogs edit with step 0 in place: if the loop is already acceptable, skip it.
