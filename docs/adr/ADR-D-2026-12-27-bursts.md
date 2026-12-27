# ADR-D-2026-12-27: Photos taken in a row

Status: Proposed, acted on (2026-12-27). Rust-only, no C# counterpart.

## Decision

- A shot is all listed files of one folder with one base name (or one paired entry); its time is that of its first file with a capture time.
- Shots are sorted by camera (make and model), time and natural name. Shots of one camera at most 2 s apart form a run of at least two.
- Shots without a capture time are never grouped; file times are not used.
- A worker reads the EXIF data behind the preload. Nothing is stored, sent or written, and a click only selects.

## Limits

The 2 s were not tried on real folders. The capture time may fall back to other EXIF dates. Two bodies of one model are mixed. Copies and exports of one shot can look like a burst. Files that are only in the cloud are not detected.

## Left out

Comparing pictures for likeness, "compare all bursts", and full-size details.
