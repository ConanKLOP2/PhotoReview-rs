# Bench host: a leaf crate with the Windows `EngineHost` (P-60)

Status: PROPOSED, acted on, no user confirmation yet (P-60). Date: 2026-10-31. Source question: `ST-PARITY-SYNC4` "Questions waiting for the owner", item 2.

## Context

`pr-bench` has the engine backend (`EngineBackend<H: EngineHost>`) but its binary used `UnwiredEngineHost`: the WIC decoder, payload codec, `WindowsMemoryProbe` and `WindowsRecycleBin` live in `pr-platform-win`, which depends on `pr-app`, which depends on `pr-bench` (D-W8B1-1). A profile run failed with `the benchmark engine is not wired into this build`. A `pr-app` feature cannot work (`pr-app` may not depend on `pr-platform-win`); the alternative was moving the binary out of `pr-bench`.

## Decision

New leaf crate `pr-bench-win` (nothing depends on it, no cycle, no `unsafe`):

- `WindowsEngineHost` implements `EngineHost` with the real WIC decoder, payload codec, memory probe, physical RAM, process `FileLog` and `COMPUTERNAME`. The real `WindowsRecycleBin` is built only when `PHOTOREVIEW_RS_BENCH_REAL_RECYCLE_BIN=1`; otherwise the benchmark's temp-copy deleter is used.
- Binary `pr-bench-win` runs the same `pr_bench::cli::run`. The `pr-bench` binary stays unchanged (unwired host). Profile runs and `tools/bench-compare.ps1 -CandidateExe` use `pr-bench-win.exe`.

## Consequences

No measurement was made. W10-B2 (attended, own copies of photos, real bin off) is still required before any performance claim. If the owner prefers moving the binary, the crate's `lib.rs` moves into `pr-bench` only after the cycle is cut.
