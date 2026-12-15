# D59: Preserve an inner COM HRESULT on NotSupported decode errors

- **Status:** Accepted
- **Date:** 2026-10-17
- **Decision owner:** User

## Context
C# `RawDecoder.IsRecoverablePreviewFailure` and `IsCorruptDataFailure` inspect a `COMException` wrapped in `NotSupportedException`. Rust kept only the ICC transform message in `DecodeError::NotSupported`, so resource exhaustion could be treated as recoverable and a smaller preview returned.

## Decision
Add `inner_hresult: Option<i32>` to `DecodeError::NotSupported`. WIC ICC transform failures keep the original COM HRESULT when the cause is COM; `InvalidCast` and `InvalidArgument` leave it absent. It survives localized-text wrapping, source-byte wrapping and preview-service error reconstruction.

## Consequences
`RawDecoder` classifies nested resource exhaustion as non-recoverable and nested WIC bad-image codes as corrupt data, as in the C# oracle. The new public field and the changed `icc_transform_failed` arity are source-breaking; all in-repo callers were updated. Verified by WIC decoder tests and `raw-decoder-fallback` golden tests (three nested-HRESULT cases).
