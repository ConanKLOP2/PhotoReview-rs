# ADR-D-actions-unknown-operation: config.json load: an unknown action Operation drops the whole actions list (C# turns it into Move)

- **Status:** Proposed (draft by DOC-ADR-DRAFTS, 2026-10-23; not accepted by the lead)
- **PARITY row:** `D-actions-unknown-operation` in `docs/PARITY.md` ("Different")

## Context
C# #533 (`7eaee2a2`) makes an unknown `Operation` in a typed or imported action list an error, but `config.json` load still turns it into `Move` (`LenientEnumConverter`). Rust rejects it everywhere and, on `config.json` load, drops the whole actions list and keeps the previous ones.

## Decision
Keep the Rust behaviour: an unknown or undefined `Operation` never becomes `Move` (a wrong guess would move files). Revisit only if the lead wants the C# lenient load.

## Consequences
A typo in one action loses the whole list. No file is moved by a misread operation. Numeric strings are a second gap (see `docs/SYNC-LEDGER.md`). Tests: `settings_field_map::*`, `action_list_json::deserialize_undefined_operation_number_is_malformed`, `deserialize_unknown_operation_name_is_malformed`.
