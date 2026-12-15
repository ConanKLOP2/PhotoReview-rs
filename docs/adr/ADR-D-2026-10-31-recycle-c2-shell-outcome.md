# ADR: Recycle send reports what the Shell did (DV-23, ST-COM-RECYCLE C2)

Date: 2026-10-31

Status: accepted under the standing "run end to end" instruction (proposal row `P-62` in `docs/PROPOSED-DECISIONS.md`); merged code, native confirmation pending. The owner may reverse it with a follow-up PR.

## Context

`WindowsRecycleBin::send_to_recycle_bin` (`crates/pr-platform-win/src/recycle_bin.rs`) called `IFileOperation::DeleteItem(&item, None)` and only checked that the source file was gone, which is the same evidence for a recycle and a permanent delete. Cases the guard cannot predict (path over `MAX_PATH`, wrong size, a full or disabled bin) make the Shell delete for good while the call returns `Ok` and the journal says Recycle. C# `ShellFileRecycler` has the same hole.

## Decision (DV-23)

- `IFileOperationProgressSink` (`delete_sink::DeleteSink`, only `PostDeleteItem` records) is passed to `DeleteItem` and registered with `Advise`; the two reports are merged keeping the worst.
- `classify_post_delete(hr, new_item_present)`: failed HRESULT is `Failed(hr)`; success with a new item is `MovedToRecycleBin`; success without one is `DeletedPermanently`; a sink never called leaves `Unknown`.
- The seam `shell_recycle` returns `io::Result<ShellRecycleOutcome>` (breaking for `WindowsRecycleBin::with_adapters`; callers were tests).
- `send_to_recycle_bin` succeeds only for `MovedToRecycleBin` with the source gone; `DeletedPermanently`, `Failed` and `Unknown` are errors.
- Paths longer than 259 UTF-16 units are refused with `InvalidInput` before the Shell call.

## Consequences

- The journal and UI never claim Recycle for a file the Shell deleted for good (the data is gone; the error says so).
- Fail closed on `Unknown`: if the real Shell never calls the sink for a normal recycle, every recycle would fail. NOT verified against the real Shell (the Recycle Bin rule forbids it in agent lanes). The owner must run once, attended, `recycle_bin_facade::native_attended_recycle_of_own_temp_file_reports_moved_to_recycle_bin` (`#[ignore]`); it sends only its own temp file, which the human removes from the bin by hand. Whether `psiNewlyCreated` is non-null for a real recycle stays an assumption until then.
- Tests: `recycle_bin_facade`, `recycle_delete_sink`. PARITY row P-03 stays Partial.
