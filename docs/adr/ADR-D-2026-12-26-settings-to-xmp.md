# ADR-D-2026-12-26: saving the tone settings of a RAW to its XMP sidecar

Status: Accepted: decided by the owner on 2026-12-26 (answers P-543). The details below are choices of the implementation and are not confirmed.

## Context

P-506 says the app never writes `crs:`. The owner decided on 2026-12-26 to allow one command. This replaces that part of P-506 **for this command only**.

## Decision

- Off by default (`settingsXmp` in `metadata-settings.json`). Menu "Quick edit": "Save settings to XMP" (edit mode, one photo) and "Remove saved settings".
- Proprietary RAW only (not JPEG, not DNG), on command only; refused when two RAW files share the sidecar name.
- Written: exposure, contrast, highlights, shadows, whites, blacks, vibrance, saturation and the tone curve of all colours; `ProcessVersion` 11.0. Everything else of the edit is named in the question as left out; with nothing to write the command is refused.
- The block is an own `rdf:Description`, marked with a digest of all its settings in `urn:photoreview-rs:develop:1.0`. A document with camera-raw content that does not match the mark is not changed by a single byte; there is no override.
- Written by the sidecar writer (backup, size limit, atomic replace, read-only and concurrent-save checks), in the same queue as ratings. One Ctrl+Z, outside Develop, undoes it while the block is as the app left it.
- The app never reads these values back as an edit.

## Consequences

Other software shows a similar, not an equal, look. A program with unsaved edits of its own may replace the values. Not tried in Lightroom Classic or any other program, so compatibility is not claimed.
