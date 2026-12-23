# ADR-D-2026-12-24: no compare index for a catalog without a numbered variant

Status: Proposed, acted on (2026-12-24, optimisation package G2; no separate confirmation of the dropped error).

## Context

The compare index is cached against the catalog's structural version, so every Move, Recycle or Undo makes the next presentation rebuild it on the UI thread: `get_full_path` for every entry and a sort. C# builds it the same way. `build_index` only pairs a stem `X (n)` with `X`, so a catalog without any ` (n)` stem always gives an empty index.

## Decision

Difference from C#: `D-compare-index-skip`.

`get_compare_pair` asks `ReviewCatalog::has_numbered_variant_stem` (stems only, no allocation) first and keeps an empty index for that version when it is false.

One observable difference: a catalog path that `GetFullPath` rejects (C# lets the exception escape, Rust reports `PresentFailure::ComparePair`) is not reported when the catalog holds no ` (n)` stem. With a variant present the error is reported as before.

## Consequences

A folder with at least one ` (n)` file pays the same as before. Proof: `get_compare_pair_without_a_numbered_stem_does_not_build_the_index`, `get_compare_pair_invalid_catalog_path_is_an_error`. Not measured. Undo: revert the commit.
