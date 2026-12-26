# ADR-D-2026-12-26: lens profiles from the Lensfun database and from DNG files

Status: Accepted: the owner decided on 2026-12-26 to ship the Lensfun database with the app (P-544) and to build the DNG profile with self-made test files only (P-545). The rules below are choices of the implementation and are not confirmed.

## Lensfun database

- Shipped unchanged in `Lensfun\db` beside the exe, licence CC BY-SA 3.0 with [its source note](../../assets/lensfun/SOURCE.md). Files are not edited or converted: a changed copy may be an adaptation to be published under the same licence.
- Read by the app's own code (`pr_core::lens`); no code of the Lensfun library or programs. Read on the first question, on a worker; size and count limits; no external fetch, entity declarations refused. Rectilinear lenses only.
- Formulas are those of the Lensfun manual, checked on 2026-12-26. The manual does not say how to find values between two calibrations, so **the interpolation is a choice of this app** and may differ a little from other programs. The optical centre and `real-focal` are not read; a picture the camera cut to another ratio than its sensor's is treated as a full frame.
- Matching (details in `pr_core::lens::matching`): the lens must fit the camera's mount; an equal name wins, else the entries that share the most words; several equally good ones are reported, never picked from; numbers alone name no lens; model codes must agree. A calibration crop at most 3 % above the camera's, a focal length at most 2 % outside the calibrated range; without an aperture no corner correction.
- Recipe value `lens_database` 0/1 (`process` 1): automatic distortion, colour edges and corner light, before the manual sliders, in one resample. Off by default. "Paste lens correction" copies the switch; each photo looks up its own lens. An export with the switch on and no answer is refused.

## Lens profile inside a DNG

- `lens_profile` (`process` 4), off by default, only with sensor data. `WarpRectilinear` and `FixVignetteRadial` of `OpcodeList3`, written from the published tag layout. Gain maps, tangential terms, off-centre profiles (more than 1 %), an unknown mandatory opcode or unreasonable numbers refuse the whole profile with the reason: half a correction is not applied.
- The DNG profile goes first: its switch and the database switch turn each other off.
- This product includes DNG technology under license by Adobe (Digital Negative Specification patent license); see `THIRD-PARTY-NOTICES.md`.
- **Tested on self-made files only.** No camera DNG was tried, and it is not confirmed that LibRaw returns exactly the active area.

## Limits

- Cameras that already correct their JPEG, HEIF or preview may be corrected twice; leave the switch off then.
- Blend and panorama apply no lens correction.
- The EXIF test strings of the matching table were written from knowledge of camera behaviour, not from real photos; some lenses are known not to match.

After the audit (2026-12-26): a refused export names the reason and the switch in plain words; answers of the database are kept for the session without a limit; the mask overlay sets the correction up once per set of positions. "Paste lens correction" does not look the photos up; its result says that photos without a profile stay uncorrected and cannot be exported until the switch is off.
