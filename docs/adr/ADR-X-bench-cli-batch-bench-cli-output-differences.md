# ADR-X-bench-cli-batch: pr-bench CLI: invariant numbers, one-line failures, UTF-8 output, per-profile setup failures

- **Status:** Proposed (draft by DOC-ADR-DRAFTS, 2026-10-23; not accepted by the lead)
- **PARITY row:** `X-bench-cli-batch` in `docs/PARITY.md` ("Different")

## Context
The Rust `pr-bench` CLI ports `PhotoReview.Benchmark.Cli` with four intentional differences: the DONE line uses invariant `F1` (C# uses the current culture, `12,3ms` on vi-VN); an unhandled failure prints one line and returns `0xE0434352` without a stack trace; console output is UTF-8; profile setup failures are per-profile failures (C# lets them escape the loop `try`).

## Decision
Accept the four differences (W7-03d open questions 2, 7, 8, 11): invariant dot because scripts scan the output and AGENTS.md makes machine-read text invariant; one line and the same exit code (a backend panic is exit 101); UTF-8; per-profile failure and continue.

## Consequences
DONE lines differ on non-dot cultures (W10-B1 compares JSON summaries, not console text). The `cli-process` golden was never generated (D70). Reading the Windows locale separator and reproducing the stack trace were not chosen.
