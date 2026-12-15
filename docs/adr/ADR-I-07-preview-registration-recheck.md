# I-07: reuse a completed preview during in-flight registration

Date: 2026-10-26

Status: accepted as the root-cause repair for the CI auto-fix workflow. Explicit concurrency difference from C# baseline `7eaee2a2`.

## Context
PR #239 failed `concurrent_requests_for_same_key_decode_once` (SourceReads 2 instead of 1). Rust `service/decode.rs::get_preview_attempt` and C# `PreviewImageService.cs::GetPreviewOnceAsync` check RAM, then fetch or create an in-flight entry. Between the two, an earlier decode can publish its image and remove its entry, so a caller that saw the RAM miss starts a redundant decode. Atomic fetch-or-insert alone does not close this window (the C# window is a source-order inference, not a measured race).

## Decision
When the in-flight lookup finds a vacant slot, check RAM again while holding the registration mutex. A resident image is returned by the same Arc and records a cache hit; no cell, worker, source read or miss is created. If RAM is still empty, creator/joiner, epoch, cancellation and completion behave as before. The mutex covers only lookup, the bounded cache access and insertion, never spawning, I/O, decoding or waiting; no reverse lock order is introduced. Registered as `D-preview-registration-cache-recheck` in PARITY. Rerunning or ignoring the test, or only gating the decoder in the test, were rejected.

## Consequences
Avoids a redundant source read for that interleaving; formats and image data unchanged. No promise of one decode after legitimate eviction, disabled caching, an epoch change or a non-cacheable result. The sixteen-thread test stays unchanged; a deterministic stage regression (RAM miss, publish, register with empty table) expects the same cached Arc, hits 1, misses/source reads 0, no registration left. Selected mutation verification follows after merge.
