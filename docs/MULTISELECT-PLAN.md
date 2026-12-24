# Plan: select several photos and act on them (workspace layout)

**Status 2026-12-24: S1 to S13 are done** (#955 to #959, #966 to #968, #971, #974, #975, #981, #983, fixes #985); the defaults in section 5 are proposals, acted on until the owner changes them. What was built differently is in the [ADR](adr/ADR-D-2026-12-24-multi-select.md) and the PARITY rows `D-ms-*`. The final check of this plan found faults; section 6 corrects them and **wins over the steps above it**.

Read from `origin/master` `656bfbe7`; nothing was built, run or seen. Paths omit `crates/`. `vm/` = `pr-app/src/viewmodels/main/`, `coord/` = `pr-app/src/coordinators/`, `panels/` = `pr-app/src/workspace/panels/`, `fa/` = `pr-core/src/file_actions/`, `win/` = `pr-platform-win/src/`.

## 0. Facts on current master

**Selection and input**
- Ctrl+click is `Action::ToggleMark` in both panels (`panels/grid.rs:204`, `filmstrip.rs:~273`) and calls `toggle_survey_mark_of` (`vm/navigation.rs:255`). The mark is drawn as `selected` (`grid.rs:191`, `filmstrip.rs:262`).
- Pointer events carry `ctrl`, not Shift (`workspace/interact.rs:20,58`, `win/shell_workspace/input.rs:240`). `win/shell_workspace/feature.rs:496`: grid actions that keep the scroll.
- In Grid a file key only reveals an off-screen current cell (`win/shell_input/dispatch.rs:1262`).
- `workspace_escape`: `vm/workspace.rs:493`; `Revisions` (`:67`) has no selection counter. Frames are painted under the picture (`paint.rs:331`).
- `structural_version` changes with membership or order, not with `update_metadata` (`pr-core/src/catalog/review_catalog.rs:95,230`), so a rating written into a JPEG does not change it.

**File actions**
- A failed Prepared append returns `(None, None)` (`fa/transaction.rs:259`), so `journal_persisted` stays true, single and group (`fa/service.rs:~782,~1738`). "The journal refused" has no signal.
- `first_overflow` (`fa/errors.rs:358`) sums per volume; a single `execute` checks one file. A group result has no `source_removed`; the app derives it from `members.completed`.
- `UndoService` has one slot; `register` (`fa/undo.rs:504`) ignores Copy; a partly failed group Recycle is registered on purpose (`:580`); `undo_move` pops the top of `move_history` (`:634`); a failed recycle undo stores a retry record with its journal ids (`:1050`). The UI thread locks the service (`vm/rating.rs:525`, `vm/commands.rs:477`).
- Each `try_restore` lists the whole bin (`win/recycle_restore.rs:134`).
- `remove_paths` is one pass but degrades a pair given by one member and returns no index. `restore` loses the group; removed stats are forgotten at 256 (`catalog/view_state.rs:16`).
- Reopening a folder drops filter, sort and marks (`vm/navigation.rs:~663`). `show_confirmation` defaults to No (`win/dialogs/task_dialog.rs:56`).

**Other actions**
- `submit_to(photo, change, stamp, jpeg)` (`coord/metadata.rs:967`); one `UndoRecord` with up to two places. With the JPEG switch on it rewrites the original JPEG, then `after_rewrite` (`vm/rating.rs:457`) restarts preload per file. A RAW and a JPEG shown separately share a sidecar and a `metadata_key`.
- `CollectionStore::add` creates a missing collection; `toggle` removes all when one is a member; no undo.
- Looks held by the window (`overrides`, `coord/develop.rs:838`) win over `edits.json` on screen and in export. Thumbnails draw only edits the presenter knows (`vm/thumbnails.rs:183`).
- Export: one job, no file gate. P-505 (CONFIRMED), P-516 and `WORKSPACE-PLAN.md` 1.6, 5.2 exclude batches; P-516 is the highest number.

## 1. Decisions

| # | Decision | Alternative not taken |
|---|---|---|
| D1 | Selection is its own set (Ctrl+click, Shift+click, Ctrl+A). The survey mark keeps key `S`, limit 4 and its badge. | Reuse marks: two meanings. |
| D2 | Empty, or 2+ photos **including the current one**. | Allow a set of one. |
| D3 | Click, arrows, Next: a selected photo becomes current and the set stays; another photo clears it for good. Double click on a selected cell opens Loupe with the set. | Always clear. |
| D4 | Shift+click = current photo to clicked photo in shown order, replacing the set. Shift wins over Ctrl. | Anchor and Ctrl+Shift add. |
| D5 | The set carries folder epoch and `structural_version`; another stamp means empty. After a batch, failed and unrun photos are selected again (if 2+). | Retarget through changes. |
| D6 | One function, `selected_photos()`, feeds drawing, counter and commands. It is non-empty only in Library Grid and Loupe. Develop, Compare and Survey neither draw nor use the set; it is back on return if the stamp fits. | Loupe acts on one photo: Delete takes 1 while 12 are drawn. |
| D7 | Refuse by default: with a selection, a photo command has a batch path or is refused with a status. Always refused: rename, external editor. Always single, harmless: `S`, toggle RAW/JPEG member. | Silent single action. |
| D8 | A batch never queues. Refused while the gate is held, commands or keys wait, Explorer order or a library view is pending, or metadata, collection, edit or export work runs. A pending view also refuses Ctrl+A and Shift+click. | A waiting state. |
| D9 | **One** `show_confirmation` per batch: photos, files, target, exclusions by reason, whether Ctrl+Z works. It replaces inner prompts and ignores `confirm_before_delete`. | A new dialog with a file list. |
| D10 | Paths, capture group, size and time are fixed before the dialog. After it, folder, list version, gate and set are compared; a difference cancels all. Size and time are read again before each file; a changed file is skipped and named. | Live selection. |
| D11 | A file batch holds one `GateTurn` until catalog and undo are updated, plus metadata `hold_all`. Rating, collection, edit, export and undo are refused meanwhile; browsing works. | Accept keys: writes to moved paths. |
| D12 | One `execute` or `execute_group` and one worker job per photo; C# journal format, no batch id. | One manifest for all. |
| D13 | Never a permanent delete: the batch API has no such flag. No-bin drives are excluded by name; a sum that does not fit the bin refuses all. | Follow the setting. |
| D14 | Stop after the running file when the journal refused or lost a line, a failed action left its source gone, rollback is incomplete, a panic, the service gate was taken, the folder changed, Esc, or window close. Other failures continue. | Three errors in a row. |
| D15 | Ctrl+Z takes back the whole batch after one question, file by file, newest first, with the undo lock free between files. Failed and unrun items stay for the next Ctrl+Z. | One call: blocks the UI. |
| D16 | Failed and undone photos return to the list in place. One reopen only when the folder load has changed. | Reload: loses filter, marks, preload. |
| D17 | Ctrl+Z takes the newest of file, metadata, collection and paste batch. A later single collection toggle or edit drops the collection/paste undo, as these have no Library undo. | File undo only. |
| D18 | `N` uses a selection of 2 to 4 first, `C` one of exactly 2; else marks and the old rules. | Marks first. |
| D19 | No limit on the number of photos; S7 fixes the slow part. | 500 or 1000: blocks "filter rejected, Ctrl+A, Delete". |

- **Right click** on a selected cell keeps the set, makes the photo current and opens the existing menu, whose commands take the same routes. Elsewhere it clears first.
- **Ctrl+click on the current photo** takes it out; the nearest selected one becomes current. Down to one: empty set.
- **Esc:** drag, running batch, export, full screen, crop, Develop, Compare/Survey, **clear selection**, Loupe to Grid.
- **Classic** never has a selection; keys, texts and drawing stay.

## 2. Shared types

```rust
// pr-app/src/viewmodels/selection.rs (S1)
pub struct ListStamp { pub folder: i64, pub list: i32 }
pub enum SelectOp { Toggle(usize), Range(usize), All }
pub struct PhotoSelection { /* stamp, HashSet of ignore_case_key, pub revision: u64 */ }
impl PhotoSelection {
    /// The index that must become current, if it changes.
    pub fn apply(&mut self, op: SelectOp, visible: &[String], current: usize, stamp: ListStamp) -> Option<usize>;
    /// `current` is shown now: clears unless it is selected and the stamp fits. True when cleared.
    pub fn follow(&mut self, current: &str, stamp: ListStamp) -> bool;
    pub fn replace(&mut self, paths: &[String], current: &str, stamp: ListStamp);
    pub fn clear(&mut self) -> bool;
    pub fn contains(&self, path: &str, stamp: ListStamp) -> bool;
    pub fn len(&self, stamp: ListStamp) -> usize;
    pub fn ordered(&self, visible: &[String], stamp: ListStamp) -> Vec<String>;
}

// fa/undo.rs (S2)
pub enum BatchUndoItem<'a> { Single(&'a FileActionResult), Group(&'a CaptureGroupActionResult) }
impl UndoService {
    /// Takes what `register`/`register_group` would take; 0 leaves the old slot alone.
    pub fn register_batch(&mut self, items: &[BatchUndoItem<'_>]) -> usize;
    pub fn pending_batch(&self) -> Option<usize>;
    /// One item, newest first; a retryable failure goes to the far end. At most `pending_batch()` calls per Ctrl+Z.
    pub fn undo_batch_next(&mut self) -> Option<UndoResult>;
    pub fn end_batch_undo(&mut self);
}
// pr-core/src/abstractions/recycle_bin.rs (S2)
pub trait RestoreSession: Send {
    fn try_restore(&mut self, path: &Path, size: u64, last_write_utc: DateTimeUtc) -> io::Result<bool>;
}
// in RecycleBin; None = use its own try_restore
fn restore_session(&self) -> Option<Box<dyn RestoreSession>> { None }

// fa/batch.rs (S3)
pub struct BatchTarget { pub source: String, pub group: Option<CaptureGroup> }
pub struct BatchItem { pub target: BatchTarget, pub files: Vec<(String, FileStat)> }
pub enum BatchExclusion { Missing, NoRecycleBin, NameTaken, SameNameInBatch }
pub struct BatchPlan {
    pub operation: FileOperationType, pub destination: Option<String>,
    pub items: Vec<BatchItem>, pub excluded: Vec<(String, BatchExclusion)>,
    pub files: usize, pub sidecars_travel: bool,
    pub bin_overflow: Option<String>, // a photo of the full volume: nothing may run
}
pub enum BatchOutcome { Single(FileActionResult), Group(CaptureGroupActionResult), Changed }
pub enum BatchStop { JournalRefused, JournalLineLost, SourceGone, RollbackIncomplete, Busy, Panicked, FolderChanged, Cancelled }
pub fn stop_after(outcome: &BatchOutcome) -> Option<BatchStop>; // pure; the first five
impl FileActionService {
    pub fn plan_batch(&self, targets: Vec<BatchTarget>, operation: FileOperationType, destination: Option<String>, stop: &CancelToken) -> BatchPlan;
    /// Compares the stats, then `execute`/`execute_group` with `allow_permanent_delete: false`.
    pub fn execute_batch_item(&self, operation: FileOperationType, destination: Option<&str>, item: &BatchItem) -> BatchOutcome;
}
// new field of both result types, default false: Prepared was not written, no file touched
pub journal_refused: bool

// pr-core/src/catalog/batch_view.rs (S6)
pub struct TakenOut { pub entry: CatalogEntry, pub index: i32 }
impl ReviewCatalog {
    pub fn take_out(&mut self, paths: &[String]) -> Vec<TakenOut>;
    pub fn put_back(&mut self, entries: Vec<TakenOut>) -> usize; // one index rebuild, current photo stays
}

// vm/selection.rs (S5)
pub enum SelectKind { Toggle, Range }
pub(super) enum PhotoCommand { File(QueuedKind), Metadata(XmpChange), Collection { name: String }, Edit(EditAction), Export, ExternalEditor }
impl MainViewModel {
    pub fn select_photo(&mut self, path: &str, folder_epoch: i64, kind: SelectKind) -> ChangeSet;
    pub fn select_all_shown(&mut self) -> ChangeSet;
    pub fn selected_photos(&self) -> Vec<String>; // shown order; empty = one photo
    pub fn selected_count(&self) -> usize;
    /// `None`: one photo, as before. `Some`: a batch took it or it was refused.
    pub(super) fn route_photo_command(&mut self, command: PhotoCommand) -> Option<ChangeSet>;
}
// Revisions: `pub selection: u64`. ItemKind::Thumbnail { path, selected, current, marked }

// coord/batch_files.rs (S8)
pub enum BatchFilesEvent {
    Planned { ticket: u64, plan: BatchPlan },
    Item { ticket: u64, index: usize, outcome: Result<BatchOutcome, String> }, // Err: panic text
    Undone { ticket: u64, result: Result<Option<UndoResult>, String> },
}
```
S8 adds `plan_batch` and `execute_batch_item` to `IFileActionExecutor` with refusing defaults, so test fakes still compile.

## 3. Pull requests

Each PR branches from `master`, runs on CI and updates its PARITY row. **[2R]** = two-lens review and time-boxed mutation run.

### S0. Decisions
- **Files:** new `docs/adr/ADR-D-2026-12-24-multi-select.md`; `docs/{PROPOSED-DECISIONS,WORKSPACE-PLAN,LIGHTROOM-PLAN,PARITY}.md`.
- **Accept:** section 1 recorded as P-517 on (fetch first); the batch part of P-505 and P-516 replaced. The lead confirms the owner's request before citing it.

### S1. Selection model (lane A)
- **Files:** `viewmodels/{selection,mod}.rs`, `tests/it/{photo_selection,main}.rs`.
- **Tests:** never exactly one; current always in; backward range; letter case; a stale stamp or Next then Previous does not revive; 5000 photos in linear time.

### S2. Batch undo in core (lane B) [2R]
- **Files:** `fa/undo.rs`, `abstractions/recycle_bin.rs`, `pr-test-support/src/fake_recycle_bin.rs`, new `pr-core/tests/batch_undo.rs`.
- **How:** a batch is a list of ordinary records. `undo_batch_next` puts one record, its `partial_group_undo` and, for a plain Move, its `move_history` pair into the existing slots, runs the existing undo, reads the slots back and restores the rest, also after a panic. Fingerprints, `RewriteLog`, retry ids and sidecar rules stay in use.
- **Tests:** old undo tests unchanged; a later single action replaces the batch; all return; one failure does not stop others and is retried; partly deleted pair; an existing file is never overwritten; an older Move stays in the history; a photo rated into its JPEG after the move; two partly failing pairs; panic; busy gate.

### S3. Batch execution in core (lane C) [2R]
- **Files:** `fa/{batch,mod,service,types}.rs`, new `pr-core/tests/batch_actions.rs`.
- **Accept:** `journal_refused` on single, sidecar and pair paths; `first_overflow` over all members plus an allowance per photo for sidecars; taken names excluded and still never overwritten; `rejected` means `Busy`, not run.
- **Tests** (`FakeRecycleBin`, `TempRoot`): each stop reason; failed Prepared touches no file; sum over the bin; pair on a no-bin drive; file changed after planning; same journal lines as N single actions; `delete_permanently` never called.

### S4. Shift in the pointer chain (lane D)
- **Files:** `workspace/interact.rs`, `win/shell_input/native.rs`, `win/shell_workspace/input.rs`, existing tests.
- **Accept:** `Down` and `Click` carry `shift`; Shift+click is never part of a double click.

### S6. Catalog take out and put back (lane E)
- **Files:** `catalog/{batch_view,mod,view_state}.rs`, new `pr-core/tests/catalog_batch.rs`.
- **Accept:** `take_out` covers all members, keeps full entries, starts the base order, and notes all taken photos as dropped when the filter ran empty, so it returns with any of them.
- **Tests:** any subset returns to its place, with and without filter and sort; pairs stay pairs; over 256 photos keep stats.

### S7. One bin listing for many restores (lane B, after S2) [2R]
- **Files:** `win/{recycle_restore,recycle_bin}.rs` with fake-session tests.
- **Accept:** one Shell thread lists once; "exactly one match" and the restore proof stay; timeout or error fails that item and closes the session; no thread stays after `end_batch_undo`.

### S5. Selection in the app, refuse by default (after S1, S4)
- **Files:** `vm/{selection,mod,state,workspace,navigation,commands,rating,collections,edit,export,rename_prompt}.rs`; `workspace/scene.rs`; `panels/{grid,filmstrip}.rs`; `localization/workspace_texts.rs`; `input/{review_command,shortcut_router}.rs`; `win/shell_input/main_window.rs`; `win/shell_workspace/{feature,paint,thumbs}.rs`; tests `workspace_{grid,filmstrip,keys,state}.rs`, new `photo_commands_with_selection.rs`.
- **How:**
  - `Action::Select { path, folder, kind }` replaces `ToggleMark` in both panels; `feature.rs:496` lists it.
  - `present_request` (`vm/state.rs:1785`) calls `follow`, once for every way to change the photo.
  - `route_photo_command` comes first in `submit_queued`, `apply_metadata`, `toggle_in_collection`, `apply_edit_action` (Paste, preset), `export_current`, rename prompt and external editor; menus, panels and toolbar end there. Here it only refuses.
  - A queued single command whose turn meets a live selection goes to `refuse_queued_command`.
  - `grid_selection_visible` is true with a live selection: the question names the count.
  - Ctrl+A only in Library and when `is_free(KeyId::A)`.
  - Selected cells get an accent wash and 2 px frame over the picture; the mark stays a badge. "N selected" in filmstrip header and status. A person must look, else the PR says so.
- **Tests:** Classic goldens and router answers with `Off` unchanged; a table over **every** `ReviewCommandType` and every panel, menu and toolbar action with 3 selected photos: no job, no journal line, no store write, one status. Double click keeps the set; a pending view refuses. `workspace_grid.rs:225` changes; `workspace_state.rs:209-241` (direct mark calls) stay.

### S8. Batch delete and its undo (after S2, S3, S5, S6, S7) [2R]
- **Files:** `coord/{batch_files,mod,traits}.rs`; `vm/{batch,mod,commands,selection,state,rating}.rs`; texts; `win/shell_input/{dispatch,main_window}.rs` (Esc) and fixture; new `tests/it/batch_recycle.rs`.
- **Flow:**
  1. D8 checks, `run_exclusive`, new ticket in `active_command` (keeps `file_undo_ticket` right), `hold_all`.
  2. `plan_batch` on the worker, one dialog, D10 comparison.
  3. `stop_for_action`, one preload cancel, `take_out`, evict all members, **one** present before file work (INV-3).
  4. One job per photo with `catch_unwind`; status `i/N`; per result: collection follower, metadata values, latched journal notice.
  5. `register_batch`; `put_back` failed and unrun photos (partly deleted pair: `restore_members`); one preload start; status "done X, failed Y, not run Z"; one error dialog with up to 20 names.
- **Folder changed:** stop, register undo, late status, do not touch the new catalog. **Close:** `show_close_deferred_status` cancels the rest; the window closes after the running file.
- **Undo:** `undo_after_writes` asks once, then one `undo_batch_next` per job; it stops when a journal line was lost. Each result gives its own path pairs to the follower. Same folder load: `put_back`, the shown photo stays. Else one reopen through the existing path.
- **Tests:** No changes nothing; exactly one dialog; folder or list changes during it; every stop reason; present and preload once; D11 refusals; close waits; filter survives partial failure and undo, and returns after "all shown deleted, undone"; with the permanent-delete setting on, still none; undo lock free between files.

### S9. Move, copy, configured actions (after S8) [2R]
- **Files:** `vm/{batch,selection,notify_move}.rs`, `coord/batch_files.rs`, `coord/file_actions/move_copy.rs`, texts, new `tests/it/batch_move_copy.rs`.
- **How:** share the folder choice of `move_or_copy_to_folder`: one picker, same validation, then the plan. `M`, `Y`, Enter, F3 to F5 use it; a configured Recycle takes S8's path.
- **Tests:** never overwrites; name clashes are named before the run; Copy leaves list and undo slot alone and the dialog says so; Esc between files; pairs and sidecars.

### S10. Rating, flag, label
- **S10a (lane A, after S1) [2R]:** `coord/metadata.rs`, new `tests/it/metadata_batch.rs`.
```rust
pub struct BatchChange { pub photo: String, pub jpeg: Option<String> }
pub fn submit_batch(&mut self, photos: &[BatchChange], change: &XmpChange, stamp: u64);
pub fn take_undo_batch(&mut self) -> Option<Vec<UndoRecord>>; // `take_undo` stays for one change
pub fn submit_undo_batch(&mut self, records: &[UndoRecord]);
pub fn cancel_waiting(&mut self, stamp: u64) -> Vec<String>;
```
  One queue pass, one start. `complete` collects the batch's records by sequence range, with both places, `restorable()` and one retry each. Keys of waiting changes are stored, not rebuilt per cell.
- **S10b (after S9):** `vm/{batch,selection,rating,library}.rs`. All of `submit_metadata` per photo (`jpeg_target`, `note_rewriting`, `note_change`). One change per `metadata_key`, submitted for the entry with a JPEG target, so sidecar **and** JPEG are written. `after_rewrite` re-keys per file; preload and Compare refresh once at the end. No auto-advance; Esc drops waiting changes.
- **Dialog:** "rewrites N original JPEG files" (switch on), or "JPEG files without a RAW cannot be rated" (off). One report at the end.
- **Tests:** separate RAW and JPEG entries: one sidecar, one JPEG; one Ctrl+Z returns all; outside changes and unknown old values are counted; a file batch is refused until writes end, then plans with new stats; 500 photos restart preload once.

### S11. Add to a collection
- **S11a (lane C, after S3):** `pr-core/src/library/collections.rs`: `pub fn add_new(&self, name: &str, paths: &[String]) -> Result<Option<Vec<String>>, StoreError>;` returns the new members; `None`: collection gone, nothing written.
- **S11b (after S10b):** `vm/{collections,batch,selection,commands}.rs`: `CollectionOp::Add { name, paths, photos }` and `Remove` for undo, both in `toggle_running`, `retarget` and close waiting. `B` and a panel click only **add**. Makes D17.
- **Tests:** both files of a pair; old members survive undo; `Busy` changes nothing; D17 order.

### S12. Paste edits
- **S12a (lane E, after S6):** `pr-core/src/edit/store.rs`; same rules as `save` for moved and copied photos, an ambiguous match is reported.
```rust
pub struct EditTarget { pub path: String, pub identity: PhotoIdentity }
pub struct EditUpdate { pub target: EditTarget, pub before: EditRecipe, pub after: EditRecipe }
/// One locked write; `None` leaves a photo alone.
pub fn update_many(&self, targets: &[EditTarget], change: &dyn Fn(&EditTarget, &EditRecipe) -> Option<EditRecipe>) -> Result<Vec<EditUpdate>, StoreError>;
```
- **S12b (after S11b):** `vm/{batch,selection,edit,commands}.rs`, `coord/develop.rs`, presenter, router. Ctrl+Shift+V and presets work in Grid and Loupe with a selection; copy stays in Develop. `flush_edit`, then refuse until `edit_outstanding` is false. The worker reads identities and writes once; crops stay (P-510). `stored_many(&mut self, looks: &[(String, EditLook)], clock: &GenerationClock) -> Option<Developed>` updates held looks, screen and thumbnails. Undo writes `before` only where the recipe is still `after`, and informs the window too.
- **Tests:** one write; a photo seen earlier shows **and exports** the pasted look, and the old one after undo.

### S13. Export (after S12b)
- **Files:** `vm/{export,batch,selection}.rs`, texts, new `tests/it/batch_export.rs`.
- **How:** a queue over the present job. Per photo: compare the stat; use unsaved, else window, else saved edit; take the shown entry (current photo: its shown member). The file gate is **not** held for minutes; a photo moved meanwhile is reported. Esc and close stop it. No overwrite (P-507). RAWs exported from a preview are named (P-509).
- **Tests:** one failure does not stop the rest; cancel keeps finished files; a second export is refused.

### Order and lanes
```
S0 first; lanes may start beside it
A: S1 -> S10a        D: S4
B: S2 -> S7          C: S3 -> S11a        E: S6 -> S12a
S1+S4 -> S5;  S2+S3+S5+S6+S7 -> S8 -> S9 -> S10b -> S11b -> S12b -> S13
```
- Lanes A to E touch separate files. The chain from S5 is serial (shared `vm/{batch,commands,selection}.rs`, texts, `tests/it/main.rs`). S11a and S12a may run beside it; S10a must merge before S5 opens, as both edit `tests/it/main.rs`. The lead merges PARITY rows.
- After S5 alone, commands on a selection are only refused: no release before S8.

## 4. Risks

| Risk | Answer |
|---|---|
| Wrong photos | D5, D6, D7, D10; S5's table test grows with each action. |
| Shell deletes for good although asked to recycle | D14 stops at the first one; that file is lost, as today. |
| Windows drops **older** bin items for a large batch | Inferred, not checked; the sum check protects only the batch itself. |
| Thousands of photos | Costs are inferred. Measure plan, delete, undo, rating and follower with 2000 synthetic files. |

## 5. Defaults the owner should know

1. This replaces "no batch" in P-505. Undo stays one level, but that level is a whole batch; it is lost when the app closes.
2. **Every** batch asks once, ratings too. Alternative: no question for sidecar-only ratings: faster, but one key then changes them all.
3. In Loupe a key acts on the whole selection, even with the filmstrip hidden; the question names the count.
4. Ctrl+click no longer sets the survey mark; use `S`.
5. With "write into JPEG" on, a batch rating rewrites original files; the question says how many.
6. Copy and export have no undo. A batch never deletes permanently.
7. `B` on a selection only adds.
8. Sort, filter or an outside folder change clears the selection.
9. Not included: Shift+arrows, Ctrl+Shift+click, batch rename, Move and Copy in the right-click menu.

## 6. Corrections after the check (these win)

1. **S2, a batch is visible to the undo order.** While a batch is pending, `has_last_undo_action()` is true and `last_undo_action_identity()` gives an identity of its own, new for each `register_batch`, stable while its items are undone. A later single `register` replaces the batch. S8 tests: rating, then batch delete, then Ctrl+Z takes the batch; and the reverse order.
2. **S1 and S8, selection after a partial failure.** `replace(paths, current, stamp)` never adds a path that is not in `paths`: when `current` is not in it, the set is empty. S8 presents the first failed or unrun photo, in shown order, **before** it calls `replace`. Test: after a partial failure the selection equals the failed and unrun photos.
3. **S6 and S8, a partly deleted pair.** `put_back` replaces a listed standalone member of the same pair with the full entry; it never lists one path twice. Test: partly deleted pair, then Ctrl+Z, gives one pair entry.
4. **S11a, Quick Collection.** `add_new` creates the Quick Collection when it is missing, as `toggle` does. Test: `B` on a selection with no collections file.
5. **S5, more files.** `pr-app/tests/it/workspace_interact.rs` and `pr-platform-win/tests/shell_workspace_input.rs` build `ItemKind::Thumbnail` literally.
6. **S8, more files.** `coordinators/file_actions/{recycle,undo}.rs`: `collection_follower` and `restored_from` become `pub(crate)`.
7. **S12a** waits for D4 of [`DEVELOP-PLAN.md`](DEVELOP-PLAN.md): both change `pr-core/src/edit/store.rs`. `update_many` treats an `Unreadable` photo as a reported failure.
8. **The two plans share `vm/main/*`, `panels/mod.rs` and the texts.** Order there: D9, D10, S5, S8, S9, S10b, D12, D13, S11b, D14, D15, S12b, S13, D16. The pure lanes (S1 to S4, S6, S7, S10a, S11a, D1 to D8) run beside that chain. S5 to S8 follow each other without a long gap, because S5 alone only refuses.
