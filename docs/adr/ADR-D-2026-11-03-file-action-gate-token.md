# ADR-D-2026-11-03-file-action-gate-token: The INV-4 file-action gate is released by a token, not by a public `end()` (P-71)

- **Status:** Accepted. Owner chose option C of `P-71` in `docs/PROPOSED-DECISIONS.md` (2026-11-03).
- **PARITY row:** `D-file-action-gate-token` in `docs/PARITY.md`
- **Decision owner:** owner

## Context
C# `FileActionService.End()` is `Volatile.Write(ref _inProgress, 0)`; any caller can run it at any time, so a stray or duplicate `End()` clears the in-progress flag of a LATER action and lets two file actions run at once (INV-4). The Rust port copied this (`FileActionService::end()` was `pub`, and the trait `FileActionGate` in `undo.rs` exposed `end`). Every internal path already used an RAII guard.

## Decision
In `pr_core::file_actions::undo`:
- `FileActionGate::try_begin(&self) -> Option<GateToken>` (was `bool`); `FileActionGate::end` is removed; `is_busy` is unchanged.
- `GateToken` is not `Clone`, cannot be built without a successful begin, and releases exactly once on drop (also on panic) or via `GateToken::release(self)`. `GateToken::new(release)` exists for gate implementors and test doubles.
- `GateFlag`: 0 = free, otherwise the id of the holding token; a token releases with compare-exchange `id -> 0`, so it can only free its own hold.
- `FileActionService`, `UndoService`, `RecoveryRetryService` use the token directly; `FileActionService::end` and `UndoService::end` are removed. Behaviour of every internal path is unchanged.

## Consequences
- A stale or duplicate release cannot clear another action's flag, by construction.
- Callers of `try_begin()` must keep the `#[must_use]` token alive while the gate should stay taken. Production code only calls `is_busy`.
- Drift from C# (no token, unconditional `End()`); identical for every legal C# sequence. Native Windows tests were not run.
- Not chosen: A keep `end()`; B narrow it to `pub(crate)`.
- Undo: restore `end` and the `bool` return, release by storing 0.
- Tests: `crates/pr-core/tests/file_actions_gate_token.rs` (`a_finished_actions_token_never_frees_a_later_actions_gate`, `failed_begin_yields_no_token_and_the_holder_keeps_the_gate`, `dropping_or_releasing_the_token_runs_the_release_exactly_once`, `a_panic_while_holding_the_token_still_frees_the_gate`, `execute_while_held_is_rejected_without_releasing_the_holder_then_runs_and_frees_the_gate`).
- Sources: `docs/PROPOSED-DECISIONS.md` row `P-71`; `FIX-G30-G12-2026-11-01`; `crates/pr-core/src/file_actions/{undo,service,recovery_retry}.rs`.
