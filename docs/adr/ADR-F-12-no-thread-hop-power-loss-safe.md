# ADR-F-12: File actions run on the caller (file-action lane) thread; no pool hop in PowerLossSafe mode

- **Status:** Proposed (draft by DOC-ADR-DRAFTS, 2026-10-23; not accepted by the lead)
- **PARITY row:** `F-12 (PowerLossSafe Prepared on a pool thread)` in `docs/PARITY.md` ("Different")

## Context
C# runs mutations and, in PowerLossSafe mode, the Prepared append on the thread pool. R0003 forbids an async runtime; Rust runs the whole action on the caller's thread and only the order append(durable) < move < append(durable) is ported (`contracts/W3-04.md` open question 6).

## Decision
Run `FileActionService::execute` entirely on the caller's thread (the file-action lane, never the UI thread). The ordering half of `SafeMode_PreparedAndMutationRunOffCallerThread_*` is ported as `safe_mode_prepared_and_mutation_order_only_no_thread_hop`. Keep the `Different` row, or relabel it "same by design" if the lead prefers.

## Consequences
Disk and journal behaviour is unchanged; thread identity differs and is not user-observable. No twin for the C# `(FileOperationType)99` arm or a throwing clock / `File.Exists`. Hopping to a worker thread was not chosen (extra thread and channel for no observable gain).
