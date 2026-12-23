# Preload remembers files that failed for good

- **Status:** Accepted (autonomy rule; not confirmed by the user)
- **Date:** 2026-12-24

## Context
`PreloadScheduler.cs` keeps a failed path in the queued set of one run only. A kick that starts a new run (the previous one had finished) decodes the file again: every navigation that brings a corrupt file into the window pays one read, one decode and one Error line for it.

## Decision
Rust differs from C#: the scheduler keeps, across runs, the cache key under which a file failed **for good**, and preload skips the file while its key is unchanged. The viewer is not affected: it decodes on demand.

- Permanent (`preload::policy::is_permanent_failure`, an allow-list): `MissingCodec`, `Format`, `InvalidData`, `BadImageFormat`, `NotSupported`; `Com` only with a WIC HRESULT about the file (`UNKNOWNIMAGEFORMAT`, `COMPONENTNOTFOUND`, `BADIMAGE`, `BADHEADER`, `FRAMEMISSING`, `BADSTREAMDATA`), and the same test for a COM HRESULT wrapped in `NotSupported`. COM also carries device, network and resource failures, so other codes are retried.
- Retried as before: busy, I/O (memory admission included), out of memory, cancellation, panic, cache key errors, a decode that left nothing cached, and every variant not named above.
- Forgotten when: the key differs (length, write time, decode box, backend), the preview is found cached, `clear_preloaded_keys` (settings reload, backend change, clear cache) or `remove_preloaded_keys_for_path` for that path.

## Consequences
The key of a candidate comes from the folder scan's metadata, so a file repaired on disk is preloaded again once the catalog entry carries the new length or write time, or its path is evicted; until then only the viewer decodes it. A codec installed while the app runs is picked up by preload after a folder reload, a cache clear or a restart. Same log line, once per failure instead of once per run. PARITY I-11 (scheduler) needs a `Different` note.
