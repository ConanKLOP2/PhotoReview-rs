# ADR-D-2026-12-24-duplicate-prefix-split: the duplicate check rules files out by their first 64 KiB before hashing

- **Status:** Proposed (optimisation package G6; not accepted by the lead)
- **PARITY row:** none added by this change; the finder is `DuplicateFinder`, listed under C-06

## Context
C# `DuplicateFinder` hashes every file of every same-size group. Uncompressed RAW files of one camera all have the same size, so one duplicate check reads the whole folder.

## Decision
In a same-size group of files larger than 64 KiB, read the first 64 KiB of each file and hash only files that share that prefix with another file, where one of them matches the naming rule. The prefix only rules files out: every reported file (removed and kept) still has its full SHA-256 compared, and the size and write time checks before each recycle are unchanged. A file whose prefix cannot be read is skipped like one that cannot be hashed.

## Consequences
- The files removed, and their order, are those of C#; fewer files are hashed.
- A real copy costs one extra read of 64 KiB.
- The app keeps a SHA-256 of each prefix for the session, valid while size and write time are unchanged, so a repeated check reads no unchanged file again.
- A file already hashed elsewhere (Compare) still has its prefix read by the first duplicate check that sees it: a cached full hash cannot be compared with the prefix of a file that has none.
- A file that cannot be told apart by its first 64 KiB (same size, same header) is read as before.
- If no file needs a hash, a missing hash service is no longer reported (the result is "no duplicates").
