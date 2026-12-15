# D60: Fail closed on malformed RawOrientationPatcher test inputs

- **Status:** Accepted
- **Date:** 2026-10-17
- **Decision owner:** Project

## Context
The test-only Rust port of C# `RawOrientationPatcher` backs a corpus portrait-orientation test. For valid inputs it matches the pinned C# baseline `d92d6aae`. On malformed inputs (truncated APP1 Exif span, negative or oversized preview offsets, TIFF-offset overflow) C# can throw; the Rust helper uses checked arithmetic and bounded slices and returns `false`.

## Decision
Keep the helper fail-closed and record it as a test-helper-only difference. Do not reproduce accidental byte edits or C# exceptions. Synthetic tests pin the malformed-input behaviour.

## Consequences
Valid fixtures follow the same patching routes; invalid ones cannot panic or write outside the caller's slice. No production decoder or public API change. `raw_orientation_patcher` tests cover TIFF-at-zero, RAF EXIF, RW2 fallback, CR3 CMT1, malformed CMT1, truncated APP1 and invalid preview offsets.
