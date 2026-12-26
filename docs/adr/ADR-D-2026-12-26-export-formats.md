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

## Limits

- Exceptions to "never without the watermark": the damaged or newer `export.json` above.
- A watermark that is switched off shows empty fields in the dialog; the menu switch brings the stored one back.
- No file name patterns, other target folder, output sharpening, keywords or rating in exports, preview, rotation, tiling or font choice, several watermarks, other colour spaces, TIFF compression, ICC in JPEG, or new formats for blends and panoramas.
- Size and time of large 16-bit files were not measured. Nothing was opened in another program.
