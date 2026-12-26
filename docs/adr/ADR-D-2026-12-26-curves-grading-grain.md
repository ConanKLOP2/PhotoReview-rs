# ADR-D-2026-12-26: tone curves of free points, colour grading and film grain

Status: Proposed, acted on (2026-12-26; the choices below are not confirmed).

Rust-only. All three stay at `process` 1: an older build shows and exports without them and says nothing, and losing them gives a less finished version of the same picture. Neutral values write no key and add no stage. Presets and copy/paste carry them, each behind its own `fields` marker (5 curve points, 6 grading, 7 grain); a key left under a lower marker is dropped.

## Tone curve

- One curve for all colours and one for red, green and blue, up to 16 points each, in ten-thousandths, inputs at least 40 apart. Monotone cubic Hermite (Fritsch-Butland), flat outside the end points; a curve may fall. Order: the curve of all colours, then the channel curve.
- Stored as `curve_points`, `curve_red`, `curve_green`, `curve_blue`. A curve of all colours replaces the older three values; those become points only at the first edit of the graph.
- XMP takes the curve of all colours only; channel curves are reported as left out.
- The workspace draws it (click adds, drag moves, right click or a button deletes). Classic keeps its three rows, which do nothing once points exist.

## Colour grading

`grade_hue`, `grade_saturation`, `grade_luminance` for shadows, midtones, highlights and the whole picture, plus `grade_blending` and `grade_balance`. The weights and the formula are in `pr_imaging::develop::grade`: the offsets depend on the grey of a pixel alone, black and white never change, and a tint moves no brightness unless a channel clips. It runs after saturation and vibrance, before the vignette.

## Film grain

Amount, size, roughness and a seed. The seed comes from the content hash of the photo, set at the first edit that gives it grain, so a rename or a copy keeps the pattern; presets and copies hold no seed. Positions are pixels of the full upright photo, so crop and turns do not move the grain and lens geometry bends it with the photo. It is the last stage, after the vignette.

## Limits

- The strengths of grading and grain were never tried on real photos. They are part of what a stored recipe looks like: a change after the first release needs a new `process` number.
- No colour wheels, no parametric curve regions, no ready-made curves, no moving a point by key. Grading and grain are not edit parameters: the arrow keys and Classic do not list them.
- XMP holds no grading and no grain.
- Grain was not timed on 2 or 45 MP (ignored test `render_time_of_film_grain_at_2_and_45_megapixels`).

While a point of the curve is chosen, the key of the Recycle Bin command deletes that point and never the photo; an end point is refused with a message. The choice ends with any other edit step, another tab, or a hidden or folded panel.
