# ADR-F-06: A panic in the group compensation propagates instead of returning an unknown-state result

- **Status:** Proposed (draft by DOC-ADR-DRAFTS, 2026-10-23; not accepted by the lead)
- **PARITY row:** `F-06 (unexpected exception in the group compensation)` in `docs/PARITY.md` ("Different")

## Context
C# `FileActionService.ExecuteGroupAsync` catches any non-OOM exception around compensation and returns an unknown-state result. In Rust every fake failure is an `io::Error` handled per member, so only a panic in a `FileSystem` implementation could reach that arm (`contracts/W3-04.md` open question 2).

## Decision
Option B of W3-04: no `catch_unwind` arm. A panic propagates; the RAII guard releases the gate, the transaction's `Drop` releases the live marker, and the Prepared journal line stays for reconcile. The two C# tests are ported by asserting this with `catch_unwind` inside the test.

## Consequences
Disk and journal outcome equal C#; the caller sees a panic instead of a result. Consistent with R0003 (panics are bugs). Option A (production `catch_unwind`, exact C# parity) was not chosen. The lead's explicit choice of B is not recorded beyond the PARITY row.
