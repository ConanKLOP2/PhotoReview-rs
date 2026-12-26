# ADR-D-2026-12-26: local adjustments (masks, spots, brush)

Status: Proposed, acted on (2026-12-26; the choices below are not confirmed).

Rust-only: C# has no Develop.

## Stored form

- One immutable file per content, `edit-locals/<sha256>.json`, in the folder of `edits.json`; `develop.locals` holds the key. Equal content gives equal bytes, so no lock is needed to write it, and `edits.json` stays small. A backup of the settings must include `edit-locals`.
- `v` is the smallest number the content needs: 1 gradient and radial masks, 2 spots, 3 brush, 4 sharpness, noise or local contrast of a mask, 5 range masks, 6 picture masks and removals (see [local AI tools](ADR-D-2026-12-26-local-ai.md)), 7 more than 64 spots, 8 surface detail of a mask. An unknown version, key or type, a missing field or an exceeded limit makes the whole content unreadable, never trimmed; numbers out of range are clamped.
- Limits: 256 KiB, 8 masks, 256 spots (64 before 2026-12-27), 16 removals, 8000 brush points and 1000 strokes per photo.
- An entry with locals is stored with `process` 2, so a build that cannot draw them does not show, export or overwrite it. A missing or damaged file does the same, until the user agrees to drop the masks of that photo.
- A file that `edits.json` names nowhere is removed 30 days after it was written, at most 200 per run, under the lock of `edits.json`; a save restores its file under the same lock. Nothing is removed when `edits.json` is missing, damaged or newer.
- Presets and paste never carry locals and never remove them. A workspace "reset all" removes the masks (history brings them back); the Classic reset keeps them.

## Rendering

- Spots come first, before noise reduction, analyses and tone, so every later stage sees the healed photo.
- Masks act in the wide range (four times white) before the global tone, one table per mask built from its own values, in list order. So a mask rebuilds only when it changes and cannot make a negative.
- Sharpness, noise reduction (brightness only) and local contrast of a mask are added to the global value by the weight of the mask at each pixel; radius and threshold stay global. A negative sum stops at 0: nothing is blurred.
- A spot is a clone or a heal with a fixed-cost Poisson correction. The source is found once and stored, so results repeat.
- A brush raster has a long side of 512 to 2048 px; flow does not build up inside a stroke; points closer than a quarter radius are dropped; rasters kept for the screen are capped at 32 MiB.

## Tools

- Workspace Develop only. While the mask or spot tool is open, no key deletes, rates or flags a photo.
- The neutral point sets Temperature and Tint from 5 x 5 pixels of the unedited base in linear light, as absolute values; a clipped or near-black spot is refused.

## Limits

- Spot removal is for round blemishes on fairly even surroundings, not object removal.
- A hard brush edge is softened by about 4 px on a 45 MP export. No edge detection or pen pressure; the brush paints at Fit.
- A healed copy of the photo on screen is kept: about 33 MB for a 3840 x 2160 preview, about 180 MB when the 45 MP original is shown.
- The clean-up cannot protect a file that an older running build references during the removal, when that file is over 30 days old and was unreferenced.
- Speed: a drag at 2 MP with one gradient or radial mask takes about 21 ms per frame on one PC since #1074 (32 to 43 ms before). Measured on the same PC with `develop_tone_perf`, medians, "drag" with the work of the render before kept:

| Case | 2 MP first | 2 MP drag | 45 MP first | 45 MP again |
|---|---|---|---|---|
| Brush, 5 strokes (450 points): painting | 83 ms | 18 ms | 405 ms | 337 ms |
| Brush, 80 strokes (7,950 points): painting | 1,230 ms | 19 ms | 1,861 ms | 413 ms |
| 64 healed spots with a tone | 61 ms | 4 ms | 688 ms | 56 ms |

  Sharpness, noise and local contrast of masks on a whole 45 MP picture (an export): 0.95 s with one mask, 3.9 s with eight; the same values for the whole photo take 0.54 s.
