# ADR-D-2026-12-26: local contrast, haze removal, surface detail and lens corrections

Status: Proposed, acted on (2026-12-26; the choices below are not confirmed).

Rust-only. Keys `clarity`, `dehaze`, `texture` (-100..100) and `lens_*` of `develop`. They stay at `process` 1: losing one gives a less finished version of the same picture and brings nothing removed back. Presets mark what they carry (`fields` 3 local contrast, 4 haze and surface detail); presets and paste never carry lens values, which belong to a lens and not to a photo ("Paste lens correction" is its own command).

## Order

Spots come first, then noise reduction when one of the effects below needs it first. One painting pass then shapes the picture (lens distortion, straighten, crop, quarter turn) and runs each pixel, by its place in the source, through haze removal, local contrast with surface detail, corner light, masks, global tone and colour. The finished buffer gets the purple fringe greying, the detail stage (sharpening, and noise reduction when it did not run first) and the crop vignette.

- When haze removal, local contrast, surface detail, corner light or a mask is present, noise reduction runs first, so none of them brings removed noise back or lifts it. Without them it stays where it was, and neutral values keep the earlier bytes.
- Local contrast and surface detail take their difference from the pixel before haze removal and add it after.
- Distortion, colour edges and straightening are one resample.
- Analyses are made from the whole upright source, so crop and turn do not change an effect. Screen, thumbnail and export use the same code. A plane or mask that cannot be allocated is an error, never a picture without the effect.

## Speed

Measured in the speed work (#1074), before and after; not measured again for this record.

| While dragging on a 2 MP picture | before | after |
|---|---|---|
| Haze removal | 43 ms | 13 ms |
| Surface detail | 44 ms | 10 ms |
| Local contrast | 45 ms | 12 ms |
| All three | 81 ms | 18 ms |

| 45 MP | before | after |
|---|---|---|
| Haze removal | 1412 ms | 300 ms |
| Surface detail | 1774 ms | 216 ms |
| Local contrast | 1168 ms | 324 ms |

To get there, the band of surface detail is kept for the photo on screen (up to 67 megapixels): about 91 MB on a 45 MP photo.

## Haze removal and patents

Haze removal is written from the published dark channel prior method (He, Sun, Tang), with no code copied. US patent 8,340,461 (dark channel prior): Google Patents lists it as "Expired - Fee Related", effective 2020-12-25. That was not checked at the USPTO. The owner checks the status before a commercial release. This record states no legal conclusion.

## Limits

- Local contrast raises noise and JPEG blocks in flat areas and leaves a slight halo at hard edges.
- Haze removal darkens snow, white walls, pale sky and greyscale photos; a lamp at night may be taken as the air light.
- Surface detail is left out below a long side of 312 px and is approximate at Fit; small thumbnails only approximate local contrast.
- The sliders are manual. Automatic correction from the Lensfun database or the profile inside a DNG came later, each a per-photo switch: [lens profiles](ADR-D-2026-12-26-lens-profiles.md).
- The slider strengths were never tried on real photos.
