# ADR-INV: journal durability default, Recycle error UI, native-test CI job

- **Status:** Accepted by the project lead on 2026-10-23 ("use the proposals").
- **Sources:** `invariants` M2, L3; `test-quality` M1; `BACKLOG` G24 (Q1, Q2, Q7).

## Q1: `JournalDurability` default stays `Fast`
Context: with `Fast` the Prepared line is flushed, not synced (`pr-core/src/file_actions/journal.rs` `append_lines`); a power loss can leave a move with no journal trace. C# behaves the same (ADR 0007, IO03).
Decision: keep `Fast` as default (parity, review speed first); `PowerLossSafe` stays a Settings option. No `Different` row. G19 adds tests pinning both modes.

## Q2: Recycle keeps the C# shell flags; add a waiting notice
Context: `FOF_NOERRORUI` is deliberately absent (C# `ShellFileRecycler.cs:20`); an ownerless shell error dialog can hold the INV-4 gate until dismissed.
Decision: keep the flags (parity). Add a status notice "waiting for a system dialog" when a Recycle runs longer than 10 s (a new Codex group, follows G12). No `Different` row.

## Q7: native tests get a separate nightly CI job
Context: CI runs `cargo test` without `--ignored`; 1157 tests never run (`test-quality` M1).
Decision: add a `native` job on `windows-latest`, nightly, running `cargo test --workspace --locked -- --include-ignored` with the pinned DLLs staged as in P-50. It does not gate PRs yet (revisit after two weeks). The workflow is a draft in `docs/drafts/` first (`.github/workflows` changes need the lead).
