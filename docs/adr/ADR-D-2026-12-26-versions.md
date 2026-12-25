# ADR-D-2026-12-26: versions of the edits and their masks

Status: Proposed, acted on (2026-12-26; the choices below are not confirmed).

Rust-only.

- A version is stored settings in a root array `versions` of `edits.json` (file version stays 1; older builds keep it). The current edit stays the single entry of the photo. At most 16 per photo; removing only marks a record; ids are not reused; nothing is added past 12 MiB.
- Applying a version is one history step. A current edit that is neither neutral nor already stored is first kept as a version, or the user is asked. Replacing a version asks, because it has no Undo.
- Versions follow Move, Copy, Rename and Undo of the app; a failed follow warns and never fails the file action. Duplicate clean-up asks before it removes a photo that has versions.
- A version keeps the masks and spots of its edit and is then stored with `process` 3, because a build that reads 2 would apply it with whatever masks the photo has now. "No masks" is marked by `no_masks`, a copy of the values, so an overwrite by an older build reads as "unknown". Older records say nothing: applying one keeps the photo's masks and its export has none.
- An export of a version is `<stem> v<id>.jpg` (then ` (n)`), from the stored recipe only, after the fingerprint was checked against the bytes on disk; a version of another picture writes nothing. The export of a selection takes the current edit only.
- A file that is not a JPEG and was rewritten by another program keeps its versions: before an edit is written under the new fingerprint, the live versions are copied to it, and the old records stay for the original file. A move, a rename and the undo of a file action wait for a version that is being written.

Limits: removed records are never purged; no version count badge on the grid.
