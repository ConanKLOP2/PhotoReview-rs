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
