# ADR-D-2026-12-27: Auto and portrait tools

Status: Proposed, acted on (2026-12-27; the choices below are not confirmed, rows P-564..P-568 and P-571).

Rust-only: C# has no Develop. No model is involved: everything here is formulas.

## Auto

- "Auto" sets exposure, contrast, highlights, shadows, whites, blacks, vibrance and saturation; "Auto white balance" sets
  temperature and tint only. Each is one history step. Only "Auto" works on a selection (one question, one write and one
  Ctrl+Z); "Auto white balance" changes the open photo only. Ctrl+U is "Auto" in the workspace; Classic has the Quick
  edit menu entry only.
- Values come from a copy of the unedited photo (at most 512 px, after crop and geometry), so asking twice gives the same
  answer. The base is 8 bit: highlight room of a RAW is not seen.
- Good photos are kept: a bright photo is darkened only when detail is lost at the top (at most about 0.35 EV; faded photos
  are the exception), contrast is added only as far as the range is unused, vibrance at most 12 (muted scenes 8),
  saturation 0, at most 0.3 % newly clipped pixels, and night, high-key, haze and white-ground pictures are changed less.
- White balance is separate: it works from colour edges ("grey edge"), takes part of the cast, moves a mild cast (which
  may be the mood) only partly, ignores edges next to clipped areas, and sets nothing without trustworthy edges or for a
  strong colour of the scene.
- Skin is protected: where skin-like colours make up part of the picture, the white balance turns their hue at most about
  6 degrees and takes at most about 15 % of their colour, and the tone values are held so that skin gains lightness only a
  little, hardly ever loses it, and gains at most about 10 % colour (dark skin may gain more, so that it gets the same
  brightening).

Measured on real CC0 photos (on the final code):

- 64 ordinary photos: none made darker; 1 gained more than 25 % chroma.
- 39 portraits: skin lightness stays within about 8 L and its hue nearly the same; a strongly cast photo changes skin more,
  on purpose.

Known limits: skin is recognised by colour, so warm wood, sand and brick are held like skin, and a small face beside a
large warm area is hardly protected; very saturated reds can still clip (one photo of the 64); a sun or lamp just below
clipping can still decide the white balance; a lifted black point comes down only to about 30..65.

## Spot tool (Retouch panel)

- The size, feather and strength of the next spot are set before the click (slider, mouse wheel, `[` `]`), with a ring of
  that size under the pointer. They last while the window is open and are in no recipe.
- Up to 256 spots per photo (form version 7 only above 64; an older build reports such a photo as made by a newer version).
- A new spot's source avoids other spots and marked places.
- Q opens and closes the tool in Develop unless the user bound Q.

## Four portrait brushes and texture

Masks gained "surface detail" (texture, -100..100; form version 8 only when a mask uses it; left out below 312 px). The
Retouch panel has four buttons that add a brush mask with preset values, editable afterwards in the Masks panel:

| Brush | Values |
|---|---|
| Soften skin | texture -70, local contrast -15, 3 % of the long side |
| Whiten teeth | saturation -40, exposure +0.20, 0.6 % |
| Brighten eyes | exposure +0.30, local contrast +20, sharpness +20, 0.6 % |
| Remove red eye | saturation -100, exposure -1.00, 0.6 % |

Softening works on light and dark detail only; it does not even out red patches. Hard edges move by about 11 levels at -100.
On one real portrait softened skin kept its pores, teeth lost their yellow cast and eyes gained a little light; the red eye
brush was not tried on a real red eye.

## Finding blemishes: proposes only

`pr_imaging::develop::blemish` looks for small dark or red blobs on even skin, skips lines, hair, nostrils and regular
freckle fields, marks dark spots that are not red as possible moles, and changes no pixel. Measured on 17 real CC0
portraits with 340 soft bumps painted onto them: 127, 149 and 160 found at sensitivity 30, 50 and 70, in 0.5 to 1.5 s a
photo. On untouched photos the finds are mostly real marks (freckles, age spots, stubble), so it may only propose and the
user decides. "Find blemishes" in the spot tool looks at the
part of the photo on screen, waits for the full picture by itself, and draws a ring round each find; a possible mole is
marked but not chosen. A click takes a ring out or in, "Heal N" adds the chosen ones as one step of the history.
Proposals are never stored. Seen on one real close-up: 26 finds, all on skin, none on beard, lips or nostrils.

The wheel over a handle of the selected spot resizes that spot; anywhere else it sets the size of the next one and lets
the selected spot go, so that a placed spot is never changed by accident. The red of a portrait brush shows only during
its stroke, so its effect is seen at once.

## What is not done

- Nothing reshapes a face or a body.
- No brush that takes lips or hair out of "Select subject", no automatic skin selection, no copying of spots to other
  photos.
- The test photos of adults (CC0) stay out of the repository.
