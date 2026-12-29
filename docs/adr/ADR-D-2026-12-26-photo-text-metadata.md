# ADR-D-2026-12-26: title, caption, creator, copyright, usage terms, city and country

Status: Proposed, acted on (2026-12-26; the choices below are not confirmed). Rust-only.

## Fields

| Field | Property | Form | Typed limit (characters) |
|---|---|---|---|
| Title | `dc:title` | `rdf:Alt` | 256 |
| Caption | `dc:description` | `rdf:Alt` | 2000 |
| Creator | `dc:creator` | `rdf:Seq` (`rdf:Bag` read) | 16 names of 128, split at `;` |
| Copyright | `dc:rights` | `rdf:Alt` | 512 |
| Usage terms | `xmpRights:UsageTerms` | `rdf:Alt` | 1000 |
| City | `photoshop:City` | text | 64 |
| Country | `photoshop:Country` | text | 64 |

## Reading and writing

- Typed text is trimmed; empty removes the property; control characters are refused. Longer values already in a file are kept and shown.
- In an `rdf:Alt` the value is the `x-default` item, else the only one. A shape that is not understood (attribute form, repeated, other container, several items without one `x-default`, contradicting places) is shown empty and never changed.
- Writing changes only the fields that differ and keeps other languages; removing an `rdf:Alt` that has other languages is refused. The result is read again before it is used.
- Text goes through the same safe writer as ratings: backup, verification, one queued change at a time, one Ctrl+Z for a batch that restores only the changed fields. A new sidecar takes over the texts of its JPEG. The library index keeps the title, caption and creator only, for saved filters (see the [library ADR](ADR-D-2026-12-26-library.md)).
- The Info panel (workspace) locks the rows of a format that is never written, and of a JPEG without a sidecar while writing into JPEG files is off. A value only inside a JPEG is shown read-only then. For a selection the typed value is set on all, after one question, and nothing is removed.

## Template

Creator, copyright and usage terms, kept in `metadata-settings.json` (`metadataTemplate`, version 1) and applied through the same write with its non-empty fields only. A save writes only the changed fields. The right-click entry is there only while the template holds something; no key.

## Exports

An export keeps title, caption, creator, copyright and usage terms: per field from the sidecar the photo shows, else from the XMP in the head of a JPEG, and for creator and copyright else from EXIF Artist and Copyright. City, country and GPS are left out. A sidecar that cannot be read, or whose creator, copyright or usage terms are not understood, refuses the export. An export waits for the metadata writes of its photo. A photo without texts exports the same bytes as before. Merged pictures are unchanged.

Privacy: camera owner names written into EXIF Artist and Copyright are now in exports.

## Limits

- A text removed from the sidecar only comes from the JPEG again, shown "in the file" and exported.
- Search and filter cover title, caption and creator only (saved filters), no IPTC-IIM, no XMP inside DNG, RAW or TIFF, one template only, no import template.
- A narrow race remains if a file command moves the `.xmp` before the photo while an export reads it.
- Not checked in Lightroom Classic or any other program.
