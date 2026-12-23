# Preload remembers files that failed for good

- **Status:** Accepted (autonomy rule; not confirmed by the user)
- **Date:** 2026-12-24

## Context
`PreloadScheduler.cs` keeps a failed path in the queued set of one run only. A kick that starts a new run (the previous one had finished) decodes the file again: every navigation that brings a corrupt file into the window pays one read, one decode and one Error line for it.

## Decision
Rust differs from C#: the scheduler keeps, across runs, the cache key under which a file failed **for good**, and preload skips the file while its key is unchanged. The viewer is not affected: it decodes on demand.

- Permanent (`preload::policy::is_permanent_failure`, an allow-list): `MissingCodec`, `Format`, `InvalidData`, `BadImageFormat`, `NotSupported`; `Com` only with a WIC HRESULT about the file (`UNKNOWNIMAGEFORMAT`, `COMPONENTNOTFOUND`, `BADIMAGE`, `BADHEADER`, `FRAMEMISSING`, `BADSTREAMDATA`), and the same test for a COM HRESULT wrapped in `NotSupported`. COM also carries device, network and resource failures, so other codes are retried.
- A failed read that C# reports with a content type stays that type but is marked transient (`DecodeError::transient`) and is not remembered: a RAW header read while selecting a preview, `LIBRAW_IO_ERROR` and errno codes of LibRaw. The fallback decoder keeps the mark when the primary failed reading.
- The candidate key comes from the folder scan, so a remembered failure is checked against the disk (one stat per failed file): it is recorded only while the disk still has the key's length and write time, and skipped only while it still does. A file that was being copied or written is retried.
- Retried as before: busy, I/O (memory admission included), out of memory, cancellation, panic, cache key errors, a decode that left nothing cached, and every variant not named above.
- Forgotten when: the key differs (length, write time, decode box, backend), the preview is found cached, `clear_preloaded_keys` (settings reload, backend change, clear cache) or `remove_preloaded_keys_for_path` for that path.

## Consequences
A file that changed after the scan and still fails is decoded on every run (as before) until the catalog entry carries its new length and write time. The stat of a remembered file runs where the queue runs, the calling thread for a run's first pass included. A codec installed while the app runs does not change the key and reopening a folder does not clear the memory: preload picks the files up after Clear cache, a settings change that clears the preloaded keys, or a restart. Same log line, once per failure instead of once per run. PARITY I-11 (scheduler) needs a `Different` note.
