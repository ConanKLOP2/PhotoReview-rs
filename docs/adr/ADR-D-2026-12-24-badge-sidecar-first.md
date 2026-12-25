# ADR-D-2026-12-24-badge-sidecar-first: A badge read opens the sidecar before it asks which photo owns it

- **Status:** Accepted (2026-12-24, performance package G4; standing "run end to end" instruction, no separate user confirmation).
- **Sources:** `docs/LIGHTROOM-PLAN.md`, [ADR-D-2026-12-22](ADR-D-2026-12-22-lightroom-features.md). Rust-only feature, no C# behaviour to match.

## Context
Reading the badge of one photo cost more than the one small file it shows (AGENTS.md priority 1):
1. For a JPEG, `sidecar_target` lists the folder (`<base>.*`) to find the RAW that owns the sidecar, also when there is no `<base>.xmp` at all. A listing walks the whole folder, so indexing a folder of N JPEG files walked it N times.
2. The production writer loaded `metadata-settings.json` for every read, although only the label names are needed, and only to parse a document.
3. (Defect) The values remembered by the write queue were not dropped when a photo was deleted or moved away, so another file that later got that name showed the old badge until it was read.

## Decision
- Every read path (`read_photo_sidecar`: badge and metadata index) opens `<folder>\<base>.xmp` first for a JPEG or a proprietary RAW. Only `NotFound` answers at once; otherwise `sidecar_target` decides as before, and the stream already open is read, so the sidecar is not opened twice. Another open error is followed by one more open once the target is known.
- The settings file is read only when there are sidecar bytes to parse.
- Writes are unchanged: they ask `sidecar_target` every time.
- A photo that leaves its folder takes the remembered values of its sidecar key with it, also the answer of a read that is still on its way. When the last read asked for was under that key, the photo on screen is read again (the other file of a RAW and JPEG pair, or the same photo brought back by Undo).

## Consequences
- A photo without a sidecar costs one failed open: no folder listing, no settings read.
- A JPEG **with** a sidecar still lists the folder, so a folder of rated JPEG files still costs one listing per photo when it is indexed. Since [ADR-D-2026-12-25](ADR-D-2026-12-25-less-cpu-and-ram.md) Windows can filter that listing by name instead of the whole folder being read.
- A JPEG without a sidecar in a folder that cannot be listed now shows nothing; before, the read failed and the values already known stayed.
- A file removed or renamed by another program is not noticed until it is read again, as before.
- Disk timings were not measured.
