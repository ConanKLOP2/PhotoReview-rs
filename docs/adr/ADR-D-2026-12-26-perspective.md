# ADR-D-2026-12-26: perspective correction and guided upright

Status: Proposed, acted on (2026-12-26; the choices below are not confirmed).

## Decision

- Six values: vertical and horizontal angle (±25°), aspect, scale, two offsets, and the focal length used (stored, not a slider). Keys `persp_vertical`, `persp_horizontal`, `persp_focal`, `persp_aspect`, `persp_scale`, `persp_x`, `persp_y`.
- An entry with a perspective is `process` 6, so an older build does not draw a crop on the wrong frame. Number 5 is written by no build.
- The photo is still resampled once: the matrix of a turned pinhole camera (with the straighten angle in it), then the lens warp. The frame is the largest picture of the photo's own ratio without an empty corner. Formulas are in `pr_imaging::develop::perspective`.
- Without a perspective the pipeline and its bytes are as before.
- Presets, copy, paste and batches leave the values alone; they are not written to XMP (reported as left out); blend and panorama ignore them.
- Guided upright: 2 to 4 lines drawn on the photo give the two angles, the straighten angle and the focal length (Levenberg-Marquardt, `pr_imaging::develop::upright`). Lines that leave values open take the smallest tilt near the start; out of range or inconsistent lines are refused, never clamped. The lines last for the edit session only.

## Limits

- The enlarged side is softer; no supersampling.
- No automatic upright (it needs line detection; the usual reference code is AGPL and there is no test set), no empty corners (constrain crop cannot be turned off), no key or batch for the tool.
- With two lines the smallest tilt is not proven to be the smallest of all.
- Not tried on real photos and not timed on 2 or 45 MP (ignored test `render_time_of_a_2_and_a_45_megapixel_image_with_and_without_perspective`).
