# ADR-D-2026-12-24: read only the requested bytes; remember more RAW containers

Status: Accepted (2026-12-24, performance package G5; standing "run end to end" instruction, no separate user confirmation).

## Context

- `SourceBytesCache` and `RawDecoder::read_preview_range` opened the source with the C# default 1 MiB buffer. A read smaller than the buffer fills the whole buffer, so a preview under 1 MiB also read the bytes after it (up to 1 MiB or the end of the file).
- `RawDecoder` remembered 256 container headers, as C# does. A folder of more than 256 RAW files, walked in order, evicted each entry before it was needed again.

## Decision

- Both readers ask for a buffer of `min(1 MiB, requested bytes)`, at least 1. A request of 1 MiB or more is opened as before.
- `CONTAINER_INFO_CACHE_CAPACITY` is 8192 (C#: 256). The key (path, length, last write time) and the identity re-checks are unchanged.

## Consequences

- The bytes handed to callers, the errors and their order are the same as before.
- A preview under 1 MiB asks the file system for its own length only. The operating system may still read ahead (sequential scan hint); the effect on disk traffic is not measured.
- After a short read (a slow share), the buffered reader can still ask for up to one more buffer, now at most the range length.
- The container cache can grow to 8192 small records (estimated a few MB, not measured).
- Differences from C#: `RawDecoder.ReadPreviewRange` and `SourceBytesCache` buffer size, and the capacity of the container cache.
