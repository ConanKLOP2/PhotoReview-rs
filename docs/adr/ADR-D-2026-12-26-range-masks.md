# ADR-D-2026-12-26: masks limited by brightness or colour

Status: Proposed, acted on (2026-12-26; the choices below are not confirmed). Extends [local adjustments](ADR-D-2026-12-26-local-adjustments.md).

## Decision

- A mask may carry one range, by brightness (luma) or by up to 5 colours picked on the photo. Its weight is the shape (with the inversion of the mask) times the range (with the inversion of the range). A colour range without a colour weighs 0.
- The shape `all` is a mask of the whole photo, limited only by its range.
- Stored as locals version 5. An older build takes such an edit as unreadable and never trims it.
- The selection is read from the upright source with spots applied, before noise reduction and painting, so no later stage, crop or turn moves it. The map is at most 2048 px on the long side, slightly blurred; formulas are in `pr_imaging::develop::range`.
- For a RAW developed from sensor data, its exposure and white balance are taken out of the map again.
- Two maps are kept under the lease of the photo, keyed by buffer and RAW values, with the weight planes of the last render. Without a range nothing is made.
- Workspace Develop only. Picking a colour takes the mean of 3 x 3 pixels of the map.

## Limits

- Highlight recovery is not undone (its curve needs the scale of the sensor data), so moving Recovery still shifts a selection in the highlights.
- A reduced copy used while dragging can differ slightly at edges from the full photo.
- No depth, sky or subject selection, sampling rectangle, edge refinement, several shapes in one mask, or ranges in presets and XMP.
- Render time was not measured (ignored test `render_time_of_1_and_8_range_masks`). The strengths were never tried on real photos.
