# ADR-D-2026-12-26: export formats, watermark, options and presets

Status: Proposed, acted on (2026-12-26; the choices below are not confirmed). Extends the export of the [Lightroom ADR](ADR-D-2026-12-22-lightroom-features.md); the texts an export keeps are in the [photo text ADR](ADR-D-2026-12-26-photo-text-metadata.md).

## Formats

- JPEG (the default, bytes as before), PNG 8 and 16 bit, TIFF 8 and 16 bit. Quality applies to JPEG only. **16 bit is real only for a RAW developed from sensor data whose look has sensor values, a crop and quarter turns and nothing else** (no lens profile, no database correction). The samples then go through one table entry per sample value, an own area average for the longest side and the watermark formula with overlay values times 257; the 8-bit levels are within one of it. Every other look holds the 8-bit levels times 257. The menu and the dialog say so, and the status of the export says which it was. A cancel is seen between the steps, not inside them. Memory is computed, not measured: a 45 MP picture takes about 270 MB for the sensor samples and as much again for a quarter turn.
- PNG and TIFF are RGB without alpha, with an sRGB ICC v2.1 profile built in code and the same EXIF whitelist as JPEG (no GPS, maker note or serial number).
- TIFF is written by the app: uncompressed, strips of about 64 KiB, refused above 4 GiB.
- PNG is compressed by WIC and put together from chunks (`iCCP`, `eXIf`; not every program reads `eXIf`); the encoded file is held in memory while it is written.
- Every format is published from a content that writes itself in blocks and is checked against a second writing; nothing is overwritten.

## Options and presets

- `export.json` (version 1) keeps the last options and up to 50 named presets. It is read after the first photo is shown and written on a worker. Unknown keys stay. A format, kind, colour or anchor this build does not know reads as the defaults (`last`) or hides the preset, which is never replaced or deleted.
- A busy or unreadable file refuses the export. A damaged, newer or too large file is never written and exports use the defaults (without a watermark), said once: refusing would block every export until the user repairs the file.
- "Export with options…" and "Export options…" open a dialog (format, quality, longest side, watermark, presets; no editable combo boxes). Run and Ctrl+E export at once with the remembered options. A preset change shows only once it is stored. An export is run only if the photo, folder and selection are still those the dialog was opened for.

## Watermark

- Text (at most 200 characters) or a picture file (at most 20 MiB and 40 MP, only read), at one of nine anchors, sizes as shares of the shorter side, drawn after the resize.
- It is on exports only, never on screen, thumbnails or merged pictures. An export whose watermark is on and cannot be drawn writes nothing.

## File name and target folder (2026-12-29, W1, P-628)

- Both are part of the options, so presets and `last` keep them (`name_pattern`, `folder` in `export.json`; older builds keep the keys and ignore them). Without them folder and names are as before.
- Tokens: `{name}`, `{n}` (place in the run, at least three digits; 1 outside a batch, one number for all versions of a photo) and `{date}` (`YYYY-MM-DD` from DateTimeOriginal or DateTimeDigitized of the EXIF the export itself reads; else, for any file but a JPEG, the capture date the app's header reader gives sorting and the info panel, which covers CR3, RAF and HEIC; `no-date` without one).
- A pattern holds no other braces and no character Windows forbids, is at most 200 characters, loses trailing dots and spaces, and a device name gets a `_`. Numbering (`v2`, ` (2)`) and the cut to 255 units are those of the default names.
- A chosen folder is a full path to an existing folder and is never created; otherwise the export is refused, never sent elsewhere. It may be the folder of the photo: names that exist are skipped, so no file is replaced (a JPEG beside a RAW then forms a capture pair with it).

## Rating, label, keywords and output sharpening (2026-12-29, P-629 to P-631)

- Both are export options (`keywords_rating`, `sharpening` in `export.json`), off by default and then without a key; only the options dialog sets them.
- With `keywords_rating` the XMP also holds `xmp:Rating` (1 to 5 stars), `xmp:Label` (the text as it was) and the flat keywords (`dc:subject`). Not the pick flag, hierarchical keywords, city or country; GPS stays out as before. The values are those of the sidecar, and only for a photo without one those inside a JPEG. A sidecar that cannot be read, or keywords (of the sidecar or, without one, of the JPEG) that are not understood, refuse such an export.
- Every format an export writes holds XMP (JPEG, PNG, TIFF, DNG, HDR JPEG), so none leaves the values out. No EXIF rating tag is written.
- Sharpening is an unsharp mask of the luma, applied after the resize or enlargement and before the watermark, on 8 and 16 bit pictures. A DNG holds sensor samples: it is not sharpened and the status says so. The constants (`pr_imaging::output_sharpen`) are our own and were not judged on real photos, screens or prints.

## Limits

- Exceptions to "never without the watermark": the damaged or newer `export.json` above.
- A watermark that is switched off shows empty fields in the dialog; the menu switch brings the stored one back.
- No preview, rotation, tiling or font choice, several watermarks, other colour spaces, TIFF compression, ICC in JPEG, or new formats for blends and panoramas.
- Size and time of large 16-bit files were not measured. Nothing was opened in another program.
