# Codex review of the important parts, 2026-12-01

Two read-only Codex lanes (gpt-6.1-sol, medium) reviewed the head of PR #766 statically, skipping everything already in P-nn rows, PARITY `Different` rows and `docs/reviews/`. Each finding was then re-checked by hand against the Rust code and the C# baseline `5e5a9ce5`. Neither lane built or ran anything.

## Lane A: data safety (`pr-core` file actions, journal, recovery, undo, persistence, `pr-app` coordinators)

One finding, re-rated from high to low (P-473):

- A group Copy records the fingerprint of each created destination by a path stat after `CopyFileExW` returns (`file_actions/service.rs` about 938-941), with no handle or file id tying it to the copy. If another program replaces the destination with a same-size file inside that window and a later member of the group then fails, rollback sees a matching fingerprint (`remove_created_copies` about 1180-1222) and deletes the replacement with `DeleteFileW`. Needs a concurrent writer inside a microsecond window plus a later failure. C# has the same stat-then-delete (`FileActionService.cs` `RemoveCreatedCopies`). Related to P-463 (source replaced) and P-467 (1) (copy left behind).
- Journal, recovery, undo, persistence, catalog and coordinators: no further finding with evidence. The checkout has no `pr-file-hash` crate (the file-hash code lives elsewhere).

## Lane B: imaging and Win32 (`pr-imaging`, `pr-turbojpeg`, `pr-libraw`, `pr-platform-win`)

No new finding with evidence. The lane traced size checks before allocation, the TurboJPEG size/pitch/capacity checks, LibRaw buffer and handle lifetimes, and the WIC, drag-drop, clipboard, GDI and window-callback paths, and compared the decoders with C#.

## Limits

Static review only: no build, no test, no native DLL, no Win32/COM run. "No finding" is not a safety certificate. Behaviour that depends on codec output, shell extensions and Windows re-entrancy still needs execution tests.
