# ADR-D-2026-12-26: exposure blend and panorama

Status: Proposed, acted on (2026-12-26; the choices below are not confirmed).

Rust-only, workspace Library. Pure Rust in `pr_imaging::merge`, no new dependency.

## Both

- The result is a normal 8-bit JPEG in `Merged` beside the reference photo (`-blend`, `-pano`, numbered), never overwriting; no Undo, like export, because a catalog insert with Undo would need a journal format C# does not have. The EXIF keeps dates, camera and lens only.
- Saved edits of the sources are not applied, except their quarter turn. Sources are only read. All photos must have the same size.
- One question before the work, no preview of the result. One job at a time, exclusive with export; Esc cancels.
- Memory is planned first: budget min(512 MiB, free - 1 GiB), 256 MiB when unknown, refused below 128 MiB or a long side of 1600 px; output 16 or 40 MP. The RAM preview cache is lowered to 256 MiB meanwhile.

## Blend (2 to 7 shots)

- Alignment by homography (Harris corners, binary descriptor, fixed-seed RANSAC), so the same pixels give the same bytes; motions far from a camera rotation are refused.
- Exposure fusion after Mertens, cropped to what every frame covers. It is not an HDR file and gives no extra editing room.
- Reducing moving things is an option, off by default: a frame gets no weight where a quarter-size block is more than 25 levels outside what the first frame has around it. It misses movement where the first frame is clipped and thin things only the first frame shows.
- A RAW whose full decode does not fit, or would make a much smaller result, is blended from its embedded preview, and the result says so.

## Panorama (2 to 12 photos)

- One row, cylindrical projection, gain matching, lowest-cost seams, multi-band blend, optional trim. One photo at full size in memory at a time.
- RAW photos are joined from their embedded previews, at their size.
- Left out: flat projection, several rows, 360 degrees, lens correction. Near or moving things can show double edges.

## Limits

Tried on synthetic pictures only.

Measured on one PC with 10 threads (`merge_perf` in `pr-platform-win`, release; pictures made in memory, without decoding and without writing the JPEG):

| Case | Time | Peak | Estimate of the planner |
|---|---|---|---|
| Blend, 3 photos of 12 MP | 3.5 s | 270 MiB | 271 MiB |
| Blend, 7 photos of 12 MP | 8.0 s | 453 MiB | 454 MiB |
| Blend, 3 photos of 24 MP | 6.8 s | 497 MiB | 499 MiB |
| Panorama, 3 photos of 12 MP | 1.7 s | 194 MiB | 278 MiB |
| Panorama, 8 photos of 12 MP | 5.6 s | 477 MiB | 628 MiB (the app makes this one smaller) |

The estimate of a blend has no margin of its own: the reserve of the budget is the margin.
