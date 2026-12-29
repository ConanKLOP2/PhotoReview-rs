# ADR-D-2026-12-26: perspective correction and guided upright

Status: Proposed, acted on (2026-12-26; the choices below are not confirmed).

## Decision

- Six values: vertical and horizontal angle (±25°), aspect, scale, two offsets, and the focal length used (stored, not a slider). Keys `persp_vertical`, `persp_horizontal`, `persp_focal`, `persp_aspect`, `persp_scale`, `persp_x`, `persp_y`.
- An entry with a perspective is `process` 6, so an older build does not draw a crop on the wrong frame. Number 5 is written by no build.
- The photo is still resampled once: the matrix of a turned pinhole camera (with the straighten angle in it), then the lens warp. The frame is the largest picture of the photo's own ratio without an empty corner. Formulas are in `pr_imaging::develop::perspective`.
- Without a perspective the pipeline and its bytes are as before.
- Presets, copy, paste and batches carry the values of a photo that has them (see the note of 2026-12-29); they are not written to XMP (reported as left out); blend and panorama ignore them.
- Guided upright: 2 to 4 lines drawn on the photo give the two angles, the straighten angle and the focal length (Levenberg-Marquardt, `pr_imaging::develop::upright`). Lines that leave values open take the smallest tilt near the start; out of range or inconsistent lines are refused, never clamped. The lines last for the edit session only.

## Limits

- The enlarged side is softer; no supersampling.
- No automatic upright at first (added later, see the note on X2), no empty corners (constrain crop cannot be turned off), no key or batch for the guide tool.
- With two lines the smallest tilt is not proven to be the smallest of all.
- Not tried on real photos and not timed on 2 or 45 MP (ignored test `render_time_of_a_2_and_a_45_megapixel_image_with_and_without_perspective`).

## Note of 2026-12-29 (plan steps W5 and W6)

- Presets, copy, paste and batches now carry the perspective, as seen on the screen (`PresetValues::perspective`), so that quarter turns of either photo do not swap the angles. The straighten angle, turns and crop still stay with each photo.
- Values of a photo without a perspective carry none: they never take one away. A preset stored before reads as none. A preset with one has stamp `"fields": 9` and `process` 6, by the existing rules.
- W6 (cut the empty corners away) needed no change: the frame has been the largest rectangle of the photo's ratio without an empty corner from the start, the user's crop is taken inside it, and there is no state with empty corners to switch from. A test now checks the whole chain with lens correction, turns, angle and crop (`no_border_pixel_of_a_cropped_turned_and_lens_corrected_perspective_comes_from_outside_the_photo`). Keeping the empty corners (constrain crop off) is still not offered.

## Note of 2026-12-29 (plan step X2: automatic upright)

- Three actions in the Perspective panel, each one undoable step: **level** (straighten angle only), **vertical** (the angle of the direction that is upright on screen, the straighten angle and the focal length; the other angle stays) and **full** (both directions). Code: `pr_imaging::develop::{lines, auto_upright}`. The detector is our own, written from textbook ideas (ridge of the gradient, grouping by direction, principal axis fit); no existing implementation was read or copied, and there is no new dependency.
- Vertical and full find the common point of the edges of one direction (all pairs of the 60 longest as hypotheses, the best refitted), then give two exact lines per direction to the guided solver.
- Nothing is changed, and the status line says why, when the evidence is weak (fewer than 3 different lines, or one long edge for level; a rival explanation; a point that one line decides), when a value would exceed 20 degrees (straighten 12), when the result does not bring the supporting edges to their axes, or when there is nothing to correct.
- The search runs on a worker on at most 1.2 MP. It is canceled when the photo is left, and the answer is dropped when the recipe changed meanwhile.
- Limits: every threshold was chosen on synthetic pictures only, **none was judged on real photos**, and the time on real photos was not measured. The whole upright photo is searched, not the user's crop. No key, menu entry or batch.
