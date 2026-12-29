# ADR-D-2026-12-26: developing a RAW from its sensor data

Status: Proposed, acted on (2026-12-26; the choices below are not confirmed).

Rust-only, off by default, per photo.

## Decisions

- The sensor data is decoded to 16-bit linear (highlight blend) and turned into an 8-bit base with exposure (±3 EV), temperature, tint and highlight recovery. The rest of the Develop pipeline is unchanged; there is no second 16-bit renderer.
- Stored as `raw_*` keys with `process` 3, so older builds neither show nor change the entry.
- Never a silent fallback: without LibRaw, or when the decode or memory fails, the preview is shown with the reason and the export is refused. An export always decodes at full size.
- The data of one photo is held: full size when it fits and low-resource mode is off, else at most 8 megapixels. Neighbours are not decoded ahead.
- Presets and paste keep each photo's sensor values. Blend and panorama ignore them.
- LibRaw's gamma, highlight and multiplier exports are optional: a DLL without them still decodes 8 bit.
- The memory admission estimate is 19 B/px (25 for linear DNG), above the 18.1 B/px measured.

## Measured

Hand-run `measure_linear` test of `pr-libraw`, release build, synthetic uncompressed Bayer DNG, one run each, warm disk cache.

| MP | decode | decode s | make_base s | peak MB | estimate MB |
|---:|---|---:|---:|---:|---:|
| 12 | 8-bit | 1.25 | - | 180 | 195 |
| 12 | linear (clip, blend) | 1.14, 1.24 | 0.02 | 214 | 183 |
| 24 | 8-bit | 2.65 | - | 352 | 389 |
| 24 | linear (clip, blend) | 2.83, 2.76 | 0.04 | 420, 421 | 366 |
| 45 | 8-bit | 4.68 | - | 649 | 726 |
| 45 | linear (clip, blend) | 4.76, 4.79 | 0.07 | 777 | 683 |

The estimate column is the admission estimate at the time of the run (16 B/px for linear); it was raised to 19 afterwards because the measured peak was above it. Compressed camera files unpack differently: these times do not stand for them.

## Limits

- Later sliders work on 8 bit; there is no Kelvin scale; an area clipped in all three colours stays grey until temperature or tint moves it.
- Colours differ from the camera preview, and a distortion the camera corrected there comes back.
- Tried with synthetic data only, never with a camera file.

## Addendum 2026-12-29: brightness (rendering 1)

The neutral base is a median 1.66 EV darker than the camera's embedded JPEG (9 real files, range +0.59 to +2.43), because white is the sensor saturation point and nothing is brightened.

- `raw_rendering` 0 (and every stored recipe without it) renders as before, byte for byte. Switching sensor development on stores rendering 1, at `process` 10.
- `raw_base` is the camera match of one photo: the median over grid cells of log2 (luminance of the largest embedded JPEG / neutral base), 0..=3 EV; no JPEG or any failure gives 0. That ratio is of the encoded pictures, so the developed picture is then measured again and the value corrected (three rounds, at most one megapixel). On nine CC0 RAW files of seven makes the median difference to the camera JPEG went from 1.66 EV and dE 15.0 to 0.00 EV and dE 3.6. The render worker measures it on the sensor data it decoded anyway, and edit mode writes it into the recipe without a history step. A recipe still without it (photo left before the render) is measured again by whoever develops it, an export included.
- Rendering 1 multiplies by `2^raw_base` and applies a shoulder above the encoded value 0.5 that keeps the old display white at white.
- No preset, paste or batch carries it; the XMP sidecar does not add it to `Exposure2012`.
- With a camera profile chosen before the match was measured, the data decoded in the colours of the camera is measured as if it were sRGB (white balanced greys stay grey), so that no second decode is made; the value is approximate for strongly coloured scenes.
- A removal made at rendering 1 is stored in locals version 10. Range maps take the exposure and white balance out from under the shoulder.
