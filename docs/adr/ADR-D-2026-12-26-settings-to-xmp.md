# ADR-D-2026-12-26: saving the tone settings of a RAW to its XMP sidecar

Status: Accepted: decided by the owner on 2026-12-26 (answers P-543). The details below are choices of the implementation and are not confirmed.

## Context

P-506 says the app never writes `crs:`. The owner decided on 2026-12-26 to allow one command. This replaces that part of P-506 **for this command only**.

## Decision

- Off by default (`settingsXmp` in `metadata-settings.json`). Menu "Quick edit": "Save settings to XMP" (edit mode, one photo) and "Remove saved settings".
- Proprietary RAW only (not JPEG, not DNG), on command only; refused when two RAW files share the sidecar name.
- Written, each only when it is not zero:
  - `Exposure2012` (the exposure of the edit plus that of a sensor development), contrast, highlights, shadows, whites, blacks, vibrance, saturation, camera calibration, clarity, dehaze, texture, colour mix per band (`HueAdjustment*`, `SaturationAdjustment*`, `LuminanceAdjustment*`);
  - colour grading, only when it changes pixels: `SplitToning*` and `ColorGrade*`; hue, saturation and blending without sign (`ColorGradeBlending` = stored value + 50, always written then), luminance and balance with sign;
  - `Sharpness` with `SharpenRadius`, `LuminanceSmoothing`, `ColorNoiseReduction`;
  - `PostCropVignetteAmount`, with midpoint and feather as (stored + 100) / 2 rounded half up; `GrainAmount`, with `GrainSize` = stored + 25 and `GrainFrequency` = stored + 50. The shaping values are written only with their amount;
  - the tone curve of all colours and of red, green and blue (`ToneCurvePV2012`, `...Red`, `...Green`, `...Blue`); `ProcessVersion` 11.0.
- Not written, named in the question: white balance, other sensor development values (temperature, tint, recovery, lens profile, camera profile), sharpening threshold, AI noise reduction, crop, rotation, straighten, perspective, masks, spots and removals, lens corrections. The grain seed is not written and not named. With nothing to write the command is refused.
- The question also says that the look is only similar, that it was not tried in Lightroom, and that a slider that is not written takes the other program's own default.
- The block is an own `rdf:Description`, marked with a digest of all its settings in `urn:photoreview-rs:develop:1.0` (a channel curve goes into the digest under its name; without one the digest is as before, so blocks of earlier versions stay the app's own). A version before the channel curves takes a block that holds one for foreign and leaves it. A document with camera-raw content that does not match the mark is not changed by a single byte; there is no override.
- Written by the sidecar writer (backup, size limit, atomic replace, read-only and concurrent-save checks), in the same queue as ratings. One Ctrl+Z, outside Develop, undoes it while the block is as the app left it.
- The app never reads these values back as an edit.

## Consequences

Other software shows a similar, not an equal, look. A program with unsaved edits of its own may replace the values. Not tried in Lightroom Classic or any other program, so compatibility is not claimed: the `crs` names and scales come from knowledge of the schema, and the formulas behind the sliders are the app's own.
