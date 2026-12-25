# ADR-D-2026-12-25: sharpening, noise reduction, colour mix and vignette

Status: Proposed, acted on (2026-12-25; the owner approved the five features, the choices below are not confirmed).

Rust-only: C# has no quick edit. This record covers the shared values. The renderer applies them all and each has its panel. The speed of the filters and of the colour mix is not measured.

## Values

| Key of `develop` | Range | Meaning |
|---|---|---|
| `sharpen` | 0..150 | amount, percent |
| `sharpen_radius` | -5..20 | radius `(10 + value) / 10` px; 0 is 1.0 px (0.5..3.0 px) |
| `sharpen_threshold` | 0..100 | |
| `noise_luminance`, `noise_color` | 0..100 | |
| `hsl_hue`, `hsl_saturation`, `hsl_luminance` | 8 integers, each -100..100 | red, orange, yellow, green, aqua, blue, purple, magenta |
| `vignette`, `vignette_midpoint`, `vignette_feather` | -100..100 | amount below 0 darkens; no roundness |

An absent key is 0 and a 0 writes no key (an array of zeros included). A number outside its range is clamped; an array of another length or type makes the `develop` object unreadable, as for `curve`. `edits.json` keeps version 1 and `process` 1. There is no masking slider, because masks were not approved.

A radius or threshold without a sharpening amount, and a midpoint or softness without a vignette amount, are stored but change nothing, so they cost no render.

## Colour mix panel

One panel of eight rows with three tabs (hue, saturation, luminance) instead of 24 rows. The keys walk all 24 values and turn the tab by themselves; a click on a tab chooses the same colour there without changing the recipe. A tab with a value other than 0 is marked with a dot. The Classic layout keeps its look; its edit window scrolls through more values.

Limits of the mix:

- Eight ranges with centres at 0, 30, 60, 120, 180, 240, 270 and 300 degrees; between two centres their values are blended, so no range is selective on its own.
- A hue value of 100 turns a hue by 18.75 degrees at most, so a colour cannot be turned into a distant one (red reaches orange-red, not yellow).
- Luminance goes at most half way to white or black, and acts less on nearly grey pixels. Grey pixels never change.
- Brightness may change when a hue is turned, and two neighbouring ranges pulled hard against each other can fold hues into each other.

## Order and sizes

Straighten, crop, quarter turn, tone tables, colour mix, vibrance and saturation, noise reduction, sharpening, vignette.

- All pixel sizes are defined for the full photo and scaled down for a smaller buffer. Fit view is an approximation: equal input pixels, equal look and equal scale give equal bytes on screen and in the export.
- Small thumbnails skip sharpening and noise reduction (invisible at that size). This is the one exception to "screen, thumbnail and export agree"; colour mix and vignette are in the thumbnails.
- At a crop edge the filters repeat the edge pixel instead of looking outside the crop.
- The tuning constants of the filters are open until the first release; after a release a formula change needs `process` 2.

## Presets, copy and paste

Presets, copy/paste and batch paste carry these values; a preset without them sets them to 0. The stamp of a preset that holds any of them also holds `"fields": 2`. The released build replaces a preset by writing a new stamp of the four first values and keeps the `develop` keys it does not know; without the marker those left-over values count as 0, and the next save removes them. Raise the number by one with every release that adds `develop` values; a build drops the values newer than the marker.

## Older builds

The current release and older builds keep these values but do not show or export them. Their Reset does not remove them. A paste or preset applied there changes the tone values and leaves these, so the photo keeps a mix of both.
