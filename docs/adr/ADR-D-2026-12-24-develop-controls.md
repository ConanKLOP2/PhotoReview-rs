# ADR-D-2026-12-24: more Develop controls and a History panel

Status: Proposed (2026-12-24; the goal was asked for by the owner, the choices below are not confirmed; implemented, D1 to D16).

## Context

P-506 limited quick edits to exposure, white balance, contrast and crop. On 2026-12-24 the owner lifted that limit. The facts, formulas, file format and steps are in [`DEVELOP-PLAN.md`](../DEVELOP-PLAN.md). Builds on [`ADR-D-2026-12-22-lightroom-features.md`](ADR-D-2026-12-22-lightroom-features.md).

## Decision

- New values: highlights, shadows, whites, blacks, vibrance, saturation, a tone curve with three points, quarter turns, straighten (±15°). They work on the whole photo; there are no brushes or masks.
- One `Look` and one render function serve preview, thumbnail and export. Old recipes keep their exact pixels (golden hashes).
- `edits.json` stays version 1. New values are one object `develop` per entry with a copy in `develop_backup`, because an older build deletes an entry that looks neutral to it. A value the app cannot read stops editing and exporting that photo; it is never ignored.
- An unreadable `edits.json` refuses exports instead of writing them without edits.
- Crop is stored on the unturned photo, so an older build still crops the same region.
- History is per window session, keyed by path and picture.

### Speed while dragging (measured 2026-12-24, 6 cores, release, Bgr32, median)

A 45 MP photo is rendered from a copy of 2064x1376 while a slider is held (`LIVE_PIXELS`, 4 MP at most) and in full afterwards. Tone alone: about 3 ms. All stages together, straighten included: 51 ms before the sampling was rewritten, 15 to 24 ms after; at a full 4 MP 26 to 30 ms. The goal of 16 ms is missed only with straighten on. Kept at 4 MP: 2 MP (12 to 15 ms) would be visibly softer during every drag. The faster sampling differs from the first one by at most 1 level per channel, before tone and colour.

### Built differently from the plan

- Straighten is the last parameter, so the codes of the older sliders did not move; crop, turn and straighten are in one Geometry panel below the tone curve.
- The curve ends use the slope of their interval; the graph has a dotted neutral diagonal.
- A preset or paste never changes crop, turn or straighten. A preset a newer build wrote is neither offered nor replaced.
- The full decode of an edited RAW is asked for only in Develop of the workspace. Classic quick edit still shows the embedded preview, while the export uses the full decode.
- While the crop frame is open or a key is held, one display render runs at a time and the latest value follows.
- After a click that shortens the History, the right column keeps its place until the next scroll, change of photo, module or window height.

### Not verified

Seen on screen by the lead at 100 %, in English, with generated JPEG files: the sliders, the tone curve, straighten with its grid, a quarter turn, the History panel; thumbnail, navigator and histogram followed. Not seen: a real RAW file, 150 % and 200 %, Vietnamese, the crop frame on a turned or straightened photo.

## Consequences

An older build shows and exports without the new values, without a warning, and does not lose them. One rare order of steps mixes values: an older build puts a moved copy of a picture on a path whose earlier entry was marked as gone by that older build, and the new build then gives that entry's new values to the copy. Comparing the stored stamp would close this but could lose values after an ordinary reset, so it is accepted and pinned by a test. Strong lifts of an 8-bit source show noise and steps. Undo: revert the plan PRs; `edits.json` stays readable.
