# Sync ledger (C# → Rust)

**Current spec baseline:** C# `master` at `506dbeb0` (full `506dbeb0e4cc3cec7181dfde791c0e5c326b058b`, after #541), version line 2.0.N.
Assets synced from that commit: see `assets/SYNC-MANIFEST.txt`. Goldens: see "Oracle diff, 5e5a9ce5 to 6b14662f"; a golden keeps its old `csharp_commit` when its cases are unchanged.

## How to advance the baseline

1. `git -C ../PhotoReview fetch` then `git -C ../PhotoReview log --oneline <baseline>..origin/master`.
2. Add one row per merged C# PR (or per group of PRs with one effect) below. "Behaviour" = does it change what the
   user sees or what is written to disk.
3. Port behaviour-changing rows (or mark them N/A if the feature is not ported yet; the PARITY row then
   points at the newer C# code). Re-run `tools/sync-from-csharp.ps1` if languages/fixtures changed.
4. Regenerate goldens (`tools/oracle.ps1 -Commit <new>`): a golden whose cases change is a behaviour change.
5. Move the baseline line above to the new commit.

| C# PR / commit | Summary | Behaviour? | Rust status | Rust PR |
|---|---|---|---|---|
| `e441d67a` (#327) | Baseline: whole-project review docs | No | Baseline | — |
| `7eaee2a2` (icon only) | `src/PhotoReview.App/Assets/PhotoReview.ico` synced to `assets/PhotoReviewRs.ico` for the exe icon (W8-20a); no other asset re-synced | No (asset) | Done | — |
| `e441d67a..d92d6aae` (193 commits, #328-#523) | NO-WPF: Win32 shell + Direct2D (ADR 0010, two exes, `PhotoReview.App.Shared`), Native AOT, pixel goldens, CI split | UI only (not ported yet) | N/A until Wave 8; informs R0001 (UI framework) | — |
| same range | `FitWidthAnchor.BottomThird`, new `MiddleClickAction`, shortcuts `FitWidth2` (D4) / `Refresh` (R), WebP/HEIC listing (`WicImageFormat`, `IsSupported(path, raw, webpHeic)`) | Yes | Ported (W1-01/02/04/07), goldens extended | sync PR |
| same range | `JournalLineParser` moved to source-generated JSON (AOT) | No (golden `journal-lines` identical) | Nothing to port | sync PR |
| same range | Abstractions: `IShellIntegration` (Explorer "Browse with"), `IUiDispatcher` priorities, `SettingsTarget`, `IFileSystem.TryDeleteEmptyDirectory` | Yes | Ported (Rust verb `PhotoReviewRs`, R0002) | sync PR |
| same range | Settings (`AppSettings` +72, `SettingsStore` +112, `SettingsNormalizer`, new `ContextMenuLayout`), `ComparePairService`, `SiblingFolderService`, `ReviewCatalog`, `SessionStore`, `PhysicalFileSystem`, `DragDropInputService` | Yes | Not ported yet: Wave 2 contracts written against `d92d6aae` | Wave 2 |
| same range | `FileActionService` +117, `UndoService`, `RecoveryRetryService`, `OperationJournal`, `JournalTransaction`, `PartialDestinationCleanup` | Yes | Not ported yet: Wave 3 contracts must use `d92d6aae` or later | Wave 3 |
| same range | Languages (en/vi +113 lines, notes) and test fixtures (pixel goldens, viewport layout, PreviewCache) | Yes (text) | Synced | sync PR |
| `d92d6aae` (no baseline change) | P-15: `tools/sync-from-csharp.ps1` also maps `tests/PhotoReview.Core.Tests/Fixtures/` files: `operations-legacy.jsonl`, `journal-older-build/*.jsonl` (5, Wave 3 W3-01/W3-03) and `config-v1.json`/`config-v2.json` (W2-03, copied by hand before, now hash-checked; bytes unchanged). Re-run at `d92d6aae`: 81 files, only additions to `assets/SYNC-MANIFEST.txt` | No (test inputs) | Synced | Wave 3 integration |
| `57b04243` (#524) | NOWPF WARP edge documentation | No | Reference only | — |
| `46d33fa1`, `55a37986`, `9800058e`, `170a2d19` (#525, #527, #529, #530) | FEAT-RENAME design, Core rename actions, catalog/session/presenter/cache state, Win32 UI and F2 shortcut | Yes | Deferred at the baseline move (the baseline lane only synced golden-driven settings and shortcut data); PORTED later by the W9-R lane (contracts #176, units #275..#305; rows `docs/PARITY.md` X-w9r1..X-w9r11) | W9-R1..R11 (contracts #176; units #275..#305) |
| `d9623945` (#526) | External editors list, settings migration/repair, default editor shortcut and submenu | Yes | Settings/shortcut data synced with the baseline move; editor rules and UI PORTED by W9-E1..E9 (contracts PR #165, units #233..#256) | W9-E1..E9 (contracts #165; units #233..#256) |
| `f6662778` (#528) | STA test host timing fix | No | Test infrastructure only | — |
| `a6e530f2` (#531) | Shell-only release workflow | Packaging | Deferred to release tooling owner | — |
| `02aaee0a` (#532) | Language convention documentation | No | Reference only | — |
| `7eaee2a2` (#533) | Unknown `Operation` in typed/imported action list is a JSON error; config loader remains lenient | Yes | Rust action-list parser checked against the regenerated golden; config loader parity tracked separately (`D-actions-unknown-operation`). String-encoded numbers (C# `TryReadStrict`) closed by #640 (`read_operation`, test `action_list_json.rs`) | baseline lane (#182) |
| `1cd6e375` (#536) | Rust-port decision fragments RP-GATE-END-01, RP-JOURNAL-NOTICE-01, RP-SETTINGS-BACKUP-01 and entries in `OPEN-DECISIONS.md` (docs only) | No | Docs only, N/A. The Rust side of the same questions is tracked in `docs/PROPOSED-DECISIONS.md` (P-71, P-72, P-84) | — |
| `b6847767` (#537) | `FileActionController` logs and shows the status text `status.actionJournalNotSaved` when a successful Move/Copy/Recycle was not journaled (`JournalPersisted` false); new key in `en.json`, `en.notes.json`, `vi.json`; new C# test file `FileActionControllerJournalNoticeTests.cs` | Yes (status bar text; nothing new on disk) | Catalog synced; Rust log + notice ported (P-72 C / P-84 A) | #591 (catalog); #592 (behaviour) |
| `770f355d` (#535, D2) | `DuplicateCleanupController` / `DuplicateFinder.FindAsync` re-verify the kept and removed copies right before each recycle; new key `core.duplicate.fileChanged` in the three catalogs | Yes (batch duplicate cleanup) | Catalog synced; behaviour PORTED in `pr_app::coordinators::duplicate_cleanup` + `pr_core::file_actions::duplicates::find_groups` (the `duplicates` golden is unchanged). P-191 resolved by "port both". | catalog: the baseline sync PR; behaviour: D2 port PR |
| `6bb0d706` (#534, D1) | `RecoveryRetryService` re-stats each group Recycle member right before the mutation on retry; a changed or missing file fails as `core.recovery.sourceChanged`. Oracle `recovery-retry` gains `stat` calls in its call log (several cases) | Yes (retry of a group Recycle) | Ported ("port both" resolves P-190): the re-stat existed since #448 and #463 (DV-1, DV-2); now ordered as in C# (re-stat first, then the permanent / `can_recycle` check), C# `Retry_MemberReplacedAfterPreparedWasJournaled_TouchesNothingAndFailsAsSourceChanged` ported (2 rows), golden regenerated (`csharp_commit` `e7c2fcd8`) | ported |
| `e7c2fcd8` (#538) | `FileActionController`: a late SINGLE result whose journal line was not saved calls `_undoService?.Register(singleResult)` before showing `status.actionJournalNotSaved` (it skipped Undo before). New C# test `SingleMove_JournalNotPersistedAfterFolderSwitch_IsStillRegisteredForUndoAndTheNoticeIsShown` | Yes (Ctrl+Z after a folder switch) | Ported in this PR (`file_action_journal_notice`, 10 fake tests); the Rust port of #537 had mirrored the old skip (PR #592), now removed | this PR |
| `f57061ef` (#540) | P-331: `OperationJournal` takes an optional `IRecycleBin`; startup reconcile of a single Recycle whose source is gone asks the bin (`IRecycleBin.ContainsRecycledItem`, default `NotSupportedException`; new `RecycleBinRestorer.Contains`, `WindowsRecycleBin.ContainsRecycledItem`, wired in `SharedServiceRegistration`). In bin = Committed, not in bin = Failed `PendingUnconfirmed`, bin cannot be asked = stays Prepared | Yes (reconcile after a crash) | Already ported in PR #630 (P-331); the `Different` wording becomes Equal. Remaining: Rust bounds the shell query at 20 s, log text after `skipped {id}:` differs | #630 and this PR |
| `5e5a9ce5` (#539) | P-330: when an executor throws and the source file (or any group image member) is gone, `FileActionController` shows `status.actionOutcomeUnknown` (new key, `actionName`, `fileName`, `message`) instead of `status.actionFailed`; two C# tests | Yes (status text) | Ported in this PR (`executor_threw`, 3 tests in `file_action_core.rs`); assets and 3 goldens re-synced | this PR |
| `5427d6e8` (#542) | Startup reconcile of a PERMANENT single Recycle whose source is gone is Committed without asking the Recycle Bin (follow-up of P-331) | Yes (reconcile after a crash) | Ported (`reconcile.rs`, tests `reconcile_recycle_permanent_*`) | #795 |
| `e2f17de5` | Licence changed to All Rights Reserved | No | N/A: the Rust repo changed its licence on its own | #765 |
| `80ff4375` (#543, RP-SETTINGS-BACKUP-01) | Settings Save is refused when the backup of a newer-build `config.json` fails | Yes (Save refused) | Rust already refused (P-66); the warning text is now the C# one | #799 |
| `44ed07b7` (#544, RP-GATE-END-01) | INV-4 gate hands out a disposable lease; public `End()` removed | No (internal) | Rust already had the RAII `GateToken` (P-71 option C); the `D-file-action-gate-token` difference is gone. Oracle drivers `W3-05`, `W3-06` adapted to the lease | #797 (drivers), this PR (docs) |
| `0917aae6` (#545, RP-MUTATE-RESTAT-01) | Single and group Move/Copy re-check the source size and write time right before the mutation | Yes (a changed or missing source is refused) | Ported (`verify_source_unchanged`, `file_actions_mutation_restat`; golden `file-action-scenarios` regenerated at `3bc96fae`). The Rust-only group Recycle re-stat of P-462 stays | #797 |
| `18b37e27` (#546, P-464..P-467) | Single-Recycle undo is journaled; startup reconcile of a Prepared group Recycle asks the bin per member; settings prune never deletes the backup just made and persist is serialized; RP-LOW-ITEMS-01 | Yes (journal lines, reconcile, config backups) | Ported: group reconcile #798, settings #799, undo journal #800 (golden `undo-scenarios` regenerated at `3bc96fae`). RP-LOW-ITEMS-01 option A changes nothing; its UNC link-target item concerns only Rust and stays open (P-467) | #798, #799, #800 |
| `21a5e041` (#547) | A retried single-Recycle undo reuses the journal Id and group Id, so the earlier Failed line is superseded | Yes (journal) | Ported with the #546 undo journal (`file_actions_undo_recycle_journal`) | #800 |
| `29a45857` (#548) | Build requires .NET SDK 10.0.404 (vulnerable ILCompiler) | No (C# toolchain) | N/A | — |
| `d6899e69` (#549) | Release ships the Native AOT exe with a framework-dependent fallback | Packaging (C#) | N/A | — |
| `3bc96fae` (#550) | CI and release builds no longer stamped `.dirty` | No (C# build) | N/A | — |
| `6b14662f` (#551) | Dead code and redundant comments removed (among others `ArrowPanRule`, `PixelAreaResampler`, `Shcore`, unused interop types, `SettingsDialog.IsControlVisible`); nine unused catalog keys `settings.show{Folder,Zoom,Recycle}MenuItem*` removed | No | Catalogs and manifest synced (no Rust reference to the keys); Rust code kept. Oracle drivers `W5-14a`, `W8-19k` adapted | this PR |
| `ff7e03aa` (#552) | Tests only: `FileActionDataSafetyMutationTests` (data-safety gaps found by mutation testing of FileActions) | No (C# tests) | Tests ported (`file_actions_data_safety_mutation`, 19 tests); all pass on unchanged Rust production code | this PR |
| `506dbeb0` (#541) | CI: `actions/setup-dotnet` bumped in the workflows | No (C# CI) | N/A. Sync changes only the commit line of `assets/SYNC-MANIFEST.txt`; no C# production or oracle code touched, oracle not run | this PR |

## G-INPUT input-scripts

`input-scripts` is the C# recording `tests/Fixtures/golden/input-scripts.v1.json`, synced by `tools/sync-from-csharp.ps1` to `tests/fixtures/golden/input-scripts.v1.json` and replayed by `crates/pr-platform-win/tests/shell_input_dispatch/g_input.rs`. Nothing to regenerate with `tools/oracle.ps1`; a re-recording arrives through a sync.

## Oracle diff, d92d6aae to 7eaee2a2

Goldens outside this table differ only in `csharp_commit`; their cases are unchanged.

| Golden | Semantic change and C# attribution | Rust status |
|---|---|---|
| `context-menu` | `RenameFile` ID 18 and shell-only item row in group 5 (#530 `170a2d19`, `ContextMenuLayout.cs`); WPF computed-menu cases exclude it. | Shell-only visibility ported; all 27 context-menu tests pass. |
| `l10n-generator` | 53 new constants and members for editor and rename text (#526 `d9623945`, #530 `170a2d19`). | Catalog assets synced; generator suite passed. |
| `l10n-localizer` | 53 new catalog keys for the same features (#526, #530). | Catalog assets synced; localizer suite passed. |
| `menu-model` | Rename command/menu rows and external editor submenu (#526, #530). | Golden cases and `shell_menus_controller` dispatch coverage pass with `RenameFile = 31`; the rename operation and fuller external submenu W9-E6 remain deferred. |
| `preview-service-sequence` | `evict-keeps-original-dims` now returns `known:false` after path eviction (#529 `9800058e`, rename cache work; exported `PreviewImageService.cs` removes that path's dimensions). | Pure eviction change ported; all 96 preview-service-decode tests pass. |
| `secondary-window-supports` | Enum adds `ExternalEditors` and `RenamePrompt` (#526, #530). | Deferred W9-E8 and rename dialog (rename lane W9-R). |
| `settings-dialog-frame` | Files, shortcuts, and mouse page item counts increase (#526, #530). | Deferred W9-E4 and rename UI (rename lane W9-R). |
| `settings-dialog-state` | Group/control IDs shift and shortcut boxes increase 27 to 29 (#526, #530). | Shortcut page now declares all 29 boxes; remaining dialog-state changes deferred W9-E4 and rename UI (rename lane W9-R). |
| `settings-field-map` | Three editor fields, two shortcut boxes, and `RenameFile` menu tick (#526, #530). | Presenter data and native shortcut boxes ported; other W9-E4 native pages deferred. |
| `settings-json` | Config v4, three editor fields, `OpenInDefaultEditor`, `RenameFile` (#526, #530). | JSON/default data ported; editor list rules W9-E1 deferred. |
| `settings-normalize` | v4 repairs, shortcut defaults, and hidden `RenameFile` parsing (#526, #530). | Exercised golden suite passed; editor reconciliation W9-E1 deferred. |
| `settings-page-files` | Manage editors control and RAW-original option (#526). | Deferred W9-E4. |
| `settings-page-mouse` | `RenameFile` context-menu tick (#530). | Data ported; native page deferred (rename lane W9-R). |
| `settings-page-shortcuts` | 29 cells; default editor and rename boxes (#526, #530). | Native page now has 29 boxes and 16 optional clear buttons; full `pr-platform-win` test suite passes. Presenter data and F2 rename routing ported. Default-editor routing W9-E7 and rename operation deferred. |
| `settings-parse-text` | v4 and new settings/shortcut serialization (#526, #530). | Golden suite passed; editor reconciliation W9-E1 deferred. |
| `settings-store` | v4 persisted payload and fields (#526, #530). | Golden suite passed; editor migration/repair W9-E1 deferred. |
| `settings-validate` | New `RenameFile` shortcut validation messages (#530). | Golden suite passed. |
| `shortcut-canonical` | 30 properties, 16 optional names, default editor and F2 rename (#526, #530). | Ported; `shortcut_defaults_match_golden` enabled and passed. |
| `translation-export` | Exported catalog content grows with editor/rename strings (#526, #530). | Catalog synced; export suite passed. |
| `win32-constants` | Dialog constant `EnChange = 768` (#526, dialog editor UI). | Constant ported; golden test passes. Native editor dialog remains W9-E2/E3. |

### Unexplained

None (`RenameFile` is `ShellOnly` in `ContextMenuLayout.cs`; the old computed-menu cases use the WPF context).

### Deferred

W9-E1 (editor list reconciliation), W9-E2/E3/E4 (dialogs, native settings pages), W9-E5 (launcher), W9-E6 (submenu/model), W9-E7 (input routing), W9-E8 (secondary windows), W9-E9 (shell menus) and the rename lane W9-R1..R11 (#275..#305) were outside the baseline lane and are ported since.

## Oracle diff, 5e5a9ce5 to 6b14662f

The sync changes only `assets/SYNC-MANIFEST.txt`, `en.json` and `vi.json`. Every oracle command was run once at `6b14662f`.

| Golden | Semantic change | Rust status |
|---|---|---|
| `file-action-scenarios`, `undo-scenarios` | #545, #546 and #547. | Already regenerated at `3bc96fae` in #797 and #800; at `6b14662f` only `csharp_commit` differs. |
| `l10n-generator`, `l10n-localizer`, `translation-export` | The nine removed catalog keys (#551). | Regenerated and committed; `localization_export` pins `6b14662f`. |
| `arrow-pan`, `pixel-area-resample`, `win32-constants` | The command cannot run: #551 deleted C# types it reads (`ArrowPanRule`, `PixelAreaResampler`, `Shcore` and other unused interop types). | Frozen at their old `csharp_commit`; the committed cases stay the specification of the Rust code, which is unchanged. |
| `percent-one-decimal`, `turbojpeg-decode`, `turbojpeg-read-info`, `wic-direct-decode`, `wic-direct-read-info` | Differences come from this machine (culture data, native codec versions); the range does not touch that code. | Not committed. |
| every other golden | Only `csharp_commit` differs. | Not committed (cases unchanged). `cli-tool-path-guard`, `embedded-thumbnail-*`, `recovery-dialog-details`, `session-key` showed no case difference in this run either. |

## Oracle diff, e7c2fcd8 to 5e5a9ce5

Range `e7c2fcd8..5e5a9ce5` is two commits: #540 (P-331, journal and Recycle Bin) and #539 (P-330, `FileActionController` plus one catalog key `status.actionOutcomeUnknown` in three files). The sync changes only `en.json`, `en.notes.json`, `vi.json` and `assets/SYNC-MANIFEST.txt` (pass an absolute `-CSharpRepo`). The oracle was run only for the seven l10n commands the range can touch.

| Golden | Semantic change | Rust status |
|---|---|---|
| `l10n-generator` | New constant `StatusActionOutcomeUnknown` with params `actionName`, `fileName`, `message`. | Regenerated and committed. |
| `l10n-localizer` | The new key appears in 4 key lists. | Regenerated and committed. |
| `translation-export` | The exported `vi` template and the `xx.todo.json` outputs carry the new key (9 lines). | Regenerated and committed; `localization_export` pins `5e5a9ce5`. |
| `l10n-catalog`, `l10n-flat-json`, `l10n-loader`, `translation-problems` | Only `csharp_commit` differs. | Not committed (cases unchanged). |
| every other golden | Not run: the range touches no oracle code (`recovery-retry` and `duplicates` unaffected by #539 and #540). | Unchanged. |

## Oracle diff, b6847767 to e7c2fcd8

Range `b6847767..e7c2fcd8` is three commits: #534 (D1, `RecoveryRetryService`), #535 (D2, `DuplicateFinder` + `DuplicateCleanupController` + one catalog key) and #538 (`FileActionController`, no catalog or oracle effect). The sync changes only the three catalogs (key `core.duplicate.fileChanged`) and `assets/SYNC-MANIFEST.txt`. The oracle was run only for the commands the range can touch (`duplicates`, `recovery-retry`, `l10n-*`, `translation-*`).

| Golden | Semantic change | Rust status |
|---|---|---|
| `l10n-generator` | New constant `CoreDuplicateFileChanged` for `core.duplicate.fileChanged`. | Regenerated and committed. |
| `l10n-localizer` | The new key appears in the key lists of the shipped-catalog cases. | Regenerated and committed. |
| `translation-export` | The exported `vi` template and the `xx.todo.json` outputs carry the new key. | Regenerated and committed; `golden_translation_export` now expects `e7c2fcd8`. |
| `recovery-retry` | D1: extra `stat` call per group Recycle member before `bin.recycle` / `bin.delete-permanently` in the call log. | Committed in the D1 port PR (`csharp_commit` `e7c2fcd8`, LF-normalised; P-190 resolved by "port both"). |
| `duplicates`, `l10n-catalog`, `l10n-flat-json`, `l10n-loader`, `translation-problems` | Only `csharp_commit` differs. | Not committed (cases unchanged). |

## Oracle diff, 7eaee2a2 to b6847767

Range `7eaee2a2..b6847767` is two commits: #536 (docs only) and #537 (code plus one catalog key in three files). The oracle was run for all commands at `7eaee2a2` and `b6847767`; the goldens that changed because of the range (ignoring `csharp_commit`) are:

| Golden | Semantic change | Rust status |
|---|---|---|
| `l10n-generator` | New constant `StatusActionJournalNotSaved` for `status.actionJournalNotSaved` (plan entry and simple member). | Regenerated; `generator_plan_matches_the_csharp_oracle` passes. |
| `l10n-localizer` | The new key appears in the key lists of the shipped-catalog cases (4 lines). | Regenerated; `localizer_matches_the_csharp_oracle` passes. |
| `translation-export` | The exported `vi` template and the `xx.todo.json` outputs carry the new key (8 output strings; 39 cases unchanged in count). | Regenerated; `golden_translation_export` now expects `b6847767`. |

These three are the only goldens committed with the new `csharp_commit`; every other golden keeps `7eaee2a2` (tests assert that value). Goldens that differ on this machine regardless of the range (Windows 10 drift: `cli-tool-path-guard`, `embedded-thumbnail-*`, `recovery-dialog-details`, `session-key`, `turbojpeg-*`, `wic-*`) were not committed. Unexplained: none.
