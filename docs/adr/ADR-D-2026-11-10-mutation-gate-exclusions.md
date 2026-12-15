# ADR-D-2026-11-10-mutation-gate-exclusions: COM glue and Recycle Bin code are outside the mutation gate; two WIC mutants stay open (P-403, P-402)

- **Status:** Accepted. Owner chose option A of `P-403` and option A of `P-402` in `docs/PROPOSED-DECISIONS.md` (2026-11-10).
- **PARITY row:** none (policy); touches the Partial rows of the WIC and Recycle Bin items, no Status cell change.
- **Decision owner:** owner

## Context
Owner rule B: only a caught or unviable mutant, or a whole-domain run proof, closes a mutant. Three groups cannot meet it unattended:
- `crates/pr-platform-win/src/wic/interop.rs` is raw COM glue, observable only against real WIC.
- `recycle_bin*.rs` act on the shell Recycle Bin; `AGENTS.md` (Recycle Bin rule) forbids running code that deletes from, sweeps or empties the user's real bin, including mutation checks.
- `wic/cache_image.rs` 679:13 and 680:13 (delete PROPBAG2 `dwType` / `vt`) are equivalent only by a differential run against the real WIC JPEG encoder (`P6-CACHE-IMAGE-MUT-2026-11-06`).

## Decision
1. **P-403:** `wic/interop.rs` and `recycle_bin*.rs` are excluded from the mutation gate. Evidence is the native tests (`#[ignore]`, allowed prefixes), run by hand with `tools/dev/native-tests.sh` or `.github/workflows/native-nightly.yml`. Native Recycle Bin tests remove only their own items.
2. **P-402:** `cache_image.rs` 679:13 and 680:13 stay open (equivalent only by a differential run against real WIC; changing the encoder is not worth the risk). No row is promoted because of them.

## Consequences
- Rows depending on these files cannot reach Done through mutation evidence; they need a recorded native run.
- A mutation run naming these files is out of policy; other files of the crate stay in the gate.
- Closing these mutants later needs a differential or native proof written down per mutant (rule B).
