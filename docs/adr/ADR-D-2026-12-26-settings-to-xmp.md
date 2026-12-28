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
- Crop, straighten and masks are written when the frame of the RAW is known (orientation from its container, size from LibRaw, read on a worker), the orientation is 1, 3, 6 or 8 and agrees with the shape, and the picture the edit was made on has that shape within 0.5 %. All places are fractions of the stored picture, before the orientation:
  - `HasCrop`, `CropLeft`/`CropTop` and `CropRight`/`CropBottom` (the upper left and lower right corner of the tilted frame), `CropAngle` = minus the straighten, `CropConstrainToWarp` 0. Not with perspective, a lens correction that moves pixels, a lens database or in-file profile: then crop and straighten are named. For the Leica M11-P values quoted from a Lightroom sidecar the conversion agrees to 0.00003 (the picture size is assumed).
  - Linear masks in `GradientBasedCorrections` and radial masks whose angle is a multiple of 90 degrees in `CircularGradientBasedCorrections` (the containers of Lightroom up to process version 11), with `Local*` values: exposure = EV / 4, the sliders / 100. A document that says another `tiff:Orientation` than the file gets no masks (the write is refused). Not written and named: brush, whole photo, picture and range masks, other angles, an inverted gradient without length. Masks that are off or change nothing are ignored.
- Not written, named in the question: white balance, other sensor development values (temperature, tint, recovery, lens profile, camera profile), sharpening threshold, AI noise reduction, rotation, perspective, spots and removals, lens corrections. The grain seed is not written and not named. With nothing to write the command is refused.
- Why not: **white balance** (the app holds a relative offset from the camera balance, Lightroom wants Kelvin and tint under its own profile), **rotation** (`tiff:Orientation` is outside the app's block, and no rotated sidecar written by Lightroom was found to confirm that it applies it), **brush** (what `Radius` and the hardness model mean is not fixed by public evidence), **tilted ellipses** (the meaning of their box is disputed).
- A block with masks is taken for foreign, and left alone, by a version from before the masks.
- With a crop or masks the question also says that they are placed by the app's own calculation.
- The question also says that the look is only similar, that it was not tried in Lightroom, and that a slider that is not written takes the other program's own default.
- The block is an own `rdf:Description`, marked with a digest of all its settings in `urn:photoreview-rs:develop:1.0` (a channel curve goes into the digest under its name; without one the digest is as before, so blocks of earlier versions stay the app's own). A version before the channel curves takes a block that holds one for foreign and leaves it. A document with camera-raw content that does not match the mark is not changed by a single byte; there is no override.
- Written by the sidecar writer (backup, size limit, atomic replace, read-only and concurrent-save checks), in the same queue as ratings. One Ctrl+Z, outside Develop, undoes it while the block is as the app left it.
- The app never reads these values back as an edit.

## Consequences

Other software shows a similar, not an equal, look. A program with unsaved edits of its own may replace the values. Not tried in Lightroom Classic or any other program, so compatibility is not claimed: the `crs` names and scales come from knowledge of the schema and, for crop and masks, from public sidecars and other projects' measurements (not from an Adobe specification), and the formulas behind the sliders and the falloff of masks are the app's own.
