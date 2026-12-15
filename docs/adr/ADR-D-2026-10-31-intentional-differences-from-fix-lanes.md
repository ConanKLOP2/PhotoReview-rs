# ADR: intentional differences introduced by the 2026-10-31 fix lanes (DV-1..DV-22; DV-23 and DV-24 have their own files)

Date: 2026-10-31

Status: accepted under the standing "run end to end" instruction (proposal rows `P-58` (DV-1..DV-12) and `P-59` (DV-13..DV-21) in `docs/PROPOSED-DECISIONS.md`); every item is merged on master. The owner may reverse any item with a follow-up PR. DV-11 was decided by the user in chat (Q2, `P-57`).

Why one file: all items come from the same review wave (`ST-INVMAP`, `ST-WIN32`, `ST-APP-RACES`, `ST-IMAGING-INV`, `ST-PATHLOSSY`; DV-13..DV-21 added by lane `st-parity-sync4`, PRs #477..#487), are small, and share one reason. AGENTS.md rule: an intentional behaviour difference needs an ADR in `docs/adr/` and a `Different`/DIVERGENCE note on its PARITY row; each PARITY row links here by item number. C# baseline `7eaee2a2`, read only.

Common reason: the C# code has the same hole (the oracle is wrong or unsafe for user photos); the Rust fix is strictly safer and changes no file, config or journal format. Where a golden oracle trace exists, the comparison is adjusted by a named, narrow filter (`divergence_adjusted`), never by editing the golden.

## DV-1 Group retry re-stats before `delete_permanently` (PR #448, FIX-H1)

C# #534 (D1, `6bb0d706`) now re-stats group Recycle members too, so this is no longer a divergence from baseline `e7c2fcd8` (see `docs/SYNC-LEDGER.md`).

- Context: `RecoveryRetryService.ExecuteGroupRetry` (`:197`, `:225`) pre-checks members, writes Prepared, then deletes with no stat; a file replaced in between is deleted for good (INV-4, INV-6).
- Rust: `crates/pr-core/src/file_actions/recovery_retry.rs` `run_group_members`: `stat` plus `same_fingerprint` right before `delete_permanently`; a missing or changed file fails the transaction with `core_recovery_source_changed`.
- Risk: the fingerprint is size plus last write time; the stat-to-delete window is not zero.
- Tests: `st_invmap_repro` (red before), `recovery_retry`; golden `recovery_retry_golden::divergence_adjusted` drops only the extra `stat P` before `bin.delete-permanently P`. Report: `FIX-H1-2026-10-31`.

## DV-2 Single Recycle and group-retry Recycle re-stat before the mutation (PR #463, ST-INVMAP L3 and H1-follow-up)

C# #534 (D1, `6bb0d706`) now re-stats group Recycle members too; no longer a divergence from `e7c2fcd8`.

- Context: same race as DV-1 for the plain Recycle path and the non-permanent group member; with `permanent` the Recycle becomes a permanent delete when the volume has no bin (C# `FileActionService.cs:163-170`, `RecoveryRetryService.cs:197-225`).
- Rust: `service.rs` Recycle branch stats again after `tx.begin()` and `hand_off`; vanished file gives `source_missing`, other size or mtime gives `VERIFY_SIZE_CHANGED`, disk untouched, journal Failed. `recovery_retry.rs` `send_to_recycle_bin` branch: same check. `divergence_adjusted` also drops a `stat P` directly before `bin.recycle P`.
- Risk: as DV-1. L1 (`end()` releases unconditionally) was kept as C# (since replaced by the gate token, `ADR-D-2026-11-03-file-action-gate-token.md`); L4 (settings and action-list export use non-atomic `std::fs::write`) is kept as C# `File.WriteAllText`; making it atomic needs its own `Different` ADR.
- Tests: `file_actions_service::recycle_permanent_source_replaced_after_prepared_is_refused`, `recycle_source_replaced_after_prepared_is_not_recycled`, `st_invmap_repro::retry_group_recycle_member_replaced_between_precheck_and_mutation_is_not_recycled`. Report: `FIX-INVMAP-LOW-2026-10-31`.

## DV-3 Restore from the Recycle Bin waits at most 120 s (PR #454, ST-WIN32 M3)

- Context: the Shell `undelete` verb may show a hidden modal and stall. C# `ShellStaRunner.Run` (`ShellCom.cs:131-146`) ends with `thread.Join()`, no timeout. In Rust the stuck call holds `Mutex<UndoService>`, which the UI thread also locks, so a hidden dialog would freeze the UI.
- Rust: `crates/pr-platform-win/src/recycle_restore.rs` `restore_on_worker` returns the result over a channel; the caller uses `recv_timeout(SHELL_RESTORE_TIMEOUT = 120 s)`; timeout is `Err(TimedOut)`, never `Ok(true)`; the stuck worker is detached.
- Risk: if the user answers the hidden dialog later the Shell may restore after the app reported failure; a retry sees "target exists", nothing is overwritten. `NO_UI` was not set on purpose.
- Test: `recycle_restore_timeout`. Report: `FIX-UNDELETE-HANG-2026-10-31`.

## DV-4 A nested `WM_CLOSE` during a `Closing` handler is ignored (PR #456, ST-WIN32 M2)

- Context: a `Closing` handler that sends `WM_CLOSE` re-enters the handler chain in C# (`ShellWindow.cs:300`, `:403-406`).
- Rust: `host/shell_window/create.rs` field `closing_in_progress: Cell<bool>`; `messages.rs` `raise_closing` returns 0 without destroying for a nested `WM_CLOSE`; a `ResetFlag` guard clears it even on panic. No handler relied on the nested close.
- Test: `host_shell_window_fixes::nested_wm_close_during_a_closing_handler_does_not_destroy_the_window` (native `#[ignore]`). Related fix M1 (cookie freed at `WM_NCDESTROY`) has no C# counterpart. Report: `FIX-SHELLWINDOW-2026-10-31`.

## DV-5 A file name that cannot be represented is refused at folder load (PR #455, FIX-PATHLOSSY, F-13)

- Context: NTFS allows unpaired UTF-16 surrogates; `to_string_lossy()` turned them into U+FFFD, so a later Move/Recycle/Undo could hit a sibling really named with U+FFFD. C# refuses at journaling time (`OperationJournal.cs:227` `ThrowIfUnrepresentable`).
- Rust: `pr_core::file_actions::errors::path_to_journal_string` gives the same code and text; also `folder_load/load.rs` does not load such an entry and lists it in the `skipped` list (`SkippedKind::FileUnreadable`); `list_visible_directories` leaves such directories out; `pick_and_open_folder` refuses such a folder. The catalog keeps `String` paths, so the refusal must come before an entry exists.
- Risk: the photo is not shown at all (C# shows it and fails on first action); rare.
- Tests: `lossy_source_with_a_decoy_acts_on_the_wrong_file`, the FIX-PATHLOSSY load tests. Reports: `FIX-PATHLOSSY-2026-10-31.md`, `ST-PATHLOSSY-2026-10-31.md`.

## DV-6 After an executor panic the catalog restores only entries still on disk (PR #462, ST-INVMAP M3)

- Context: a panic after the file reached the Recycle Bin showed a vanished photo. C# (`FileActionController.cs:475`) restores unconditionally and registers no Undo.
- Rust: `crates/pr-app/src/coordinators/file_actions/actions.rs` `executor_threw` asks `deps.file_system.file_exists` per path; a missing file is not restored, a group restores only existing members. No Undo after a panic.
- Risk: a transient `file_exists == false` leaves the entry out until the next load.
- Tests: `file_action_core::executor_throws_after_the_file_is_gone_entry_does_not_come_back`, `group_executor_throws_after_some_members_are_gone_only_the_existing_ones_come_back`. Report: `FIX-RESTORE-M3-2026-10-31.md`.

## DV-7 Duplicate cleanup re-checks the whole content group after the review dialog (PR #464, D-07f-5)

Superseded 2026-11-03: C# #535 (D2) added its own per-file re-check and the owner decided to port it (P-191); the Rust-only pre-check was replaced (check each file and one kept copy right before its recycle, `core.duplicate.fileChanged`, the rest of the batch goes on); see PARITY row `X-duplicate-cleanup` and OD-6 of `ADR-D-2026-11-11-owner-deviations-of-2026-11-03.md`.

- Original behaviour: `duplicate_cleanup.rs` recorded `(size, last write, "size|hash")` per hashed file and `verify_content_groups` re-stat every file of each group; any difference left the group alone. C# only checked `_catalog.IndexOf(path) >= 0`.
- Tests: `duplicate_cleanup::batch_recycle_skips_group_whose_keeper_vanished_during_review` and two siblings. Report: `FIX-DUPCLEAN-M1-2026-10-31.md`.

## DV-8 A panic in a background job becomes a failure result (PR #473, D-07f-6, ST-APP-RACES H1 M1 M2)

- Context: a Rust worker panic sends no event, so the file-action gate or the load phase is never released. C# has `try`/`catch`/`finally` (`DuplicateCleanupController.cs:92`, `FolderLoadCoordinator.cs:59`).
- Rust: `catch_unwind` in the hash job (`HashOutcome::Failed`), the scan job (`ScanFailure::Failed(Io)`) and the `FileHashService` worker (`FileHashError::Io`, not cached); no enum gains a variant.
- Risk: other jobs closed by DV-17; `MainWorkerPort` ignores `WorkerLane` (M5, lanes are labels only); the `Mutex<UndoService>` held during `undo_last` is safe only because every UI-thread lock sits inside the gate turn (M4, an invariant in a comment, no test).
- Tests: `a_panicking_hasher_ends_the_run_with_a_failure_and_recycles_nothing`, `a_panic_in_the_scan_job_fails_the_load_instead_of_leaving_it_scanning`, `file_hash_worker_panic::*`. Reports: `FIX-WORKER-PANICS-2026-10-31.md`, `ST-APP-RACES-2026-10-31.md`.

## DV-9 Imaging cache: persist commit gate, bounded preview-file read, saturating folder estimate (PR #474, ST-IMAGING-INV M1 M2 M3)

- M1 (INV-2). C# `PreviewImageService.cs:304-316` writes with `CancellationToken.None` and checks the epoch after the write, so a stale writer finishing after an epoch bump can replace a newer payload. Rust: `atomic_file::write_atomic_gated` and `preview_file::write_atomically_gated` take a `CommitGate` called right before `rename_over`; `persist_one` passes a gate that locks `owner_epochs`, checks `owner_epoch` and `epoch`, and keeps the lock across the rename (I/O under a lock is the R0003 exception, as `delete_stale_persist_file`); the old post-write delete stays as safety net. Test `stale_persist_writer_finishing_after_new_epoch_does_not_replace_newer_payload`.
- M2 (preview file). Rust allocated by file length first; it now checks the length (`check_entry_file_len`, "implausibly large" is `InvalidData`) and allocates with `try_reserve_exact` (`OutOfMemory` keeps the entry). Moves Rust toward C#. Tests in `cache/preview_file.rs`.
- M3 (RAM budget). C# `RamBudgetPolicy.cs:153` `EstimateFolderPreviewBytes` throws on `checked(width * 2)`. Rust keeps that function (panic) and adds `estimate_folder_preview_bytes_saturating` (overflow gives `i64::MAX`, "do not preload"); `FolderEstimateCache::get_or_compute` uses it. Test `folder_estimate_cache_raw_entry_with_absurd_dimension_means_do_not_preload_instead_of_panicking`.
- Risk: the gate adds a short lock hold during one rename. M4 (RAW rename blocked during a full decode, INV-8, inherited from C#) was done afterwards as DV-24 in `docs/adr/ADR-D-2026-10-31-raw-share-delete.md`.
- Reports: `FIX-IMAGING-CACHE-2026-10-31`, `ST-IMAGING-INV-2026-10-31`.

## DV-10 Settings "open update page" accepts only http and https (PR #471, ST-WIN32 L11)

- C# `GeneralSettingsPage.cs:247-249` `DefaultOpenUrl` runs `Process.Start` with `UseShellExecute` for any string.
- Rust: `default_open_url` rejects everything but `http://` or `https://` (`is_web_url`) with `Err("unsupported url scheme")` before `ShellExecuteExW`. Reason: `ShellExecute` on `file:`, `ms-*:` or a path would start programs. Stricter than C#.
- Test: `settings_dialog_state::open_url_accepts_only_http_and_https_without_entering_the_shell`. Report: `FIX-WIN32-LOW-2026-10-31`.

## DV-11 Permanent delete refuses a read-only file (PR #460, Q2 and P-57)

- Context: `WindowsRecycleBin::new` wired permanent delete to `std::fs::remove_file`, which deletes read-only files on Windows; C# (`WindowsRecycleBin.cs:104-111`) refuses (`File.Delete` raises `UnauthorizedAccessException`).
- Rust: `recycle_bin::native_file_delete` calls `PhysicalFileSystem::delete` (`DeleteFileW`; not found is success; access denied is `PermissionDenied`). Restores parity; recorded because the user chose it explicitly (Q2).
- Risk: the user must clear the read-only flag first (as C#). Failure leaves the Prepared line for reconcile.
- Test: `recycle_bin_readonly_delete` (red before). Q1 (journal default `Fast`) is unchanged on purpose. Report: `FIX-READONLY-DELETE-2026-10-31`.

## DV-12 The instance-forward server waits for the client to read the reply (PR #471, ST-WIN32 L2)

- Context: `DisconnectNamedPipe` discards bytes the client has not read, so an `ERR` could be lost and the second instance would exit silently. C# `InstanceForwardServer.cs:134-135` does `WriteAsync` then `FlushAsync`, which waits; the first Rust port omitted that.
- Rust: `ForwardPipe::wait_reply_delivered(deadline)` after `write_all`, at most `REPLY_DELIVERY_TIMEOUT = 1 s`, reads to EOF and is cancellable by `stop_event`, unlike `FlushFileBuffers`. `ERROR_BROKEN_PIPE` on a pending read is `Ok(0)` (L5). A bad client delays the next accept by at most 1 s.
- Tests: `forward_server_native::server_waits_for_reply_delivery_after_writing_ok_and_err_but_not_after_a_timeout`; native `forward_client_native::rejected_request_reaches_the_client_as_rejected_not_unknown` (`#[ignore]`). Also L13 `requeue_front` keeps the actions after a panicking one (parity). Report: `FIX-WIN32-LOW-2026-10-31`.

## DV-13 A failed stat of `config.json` no longer means "missing, write defaults" (PR #477, ST-IMAGING-INV L2)

- Context: `File.Exists` is false for any failure (access denied, sharing violation), so C# `SettingsStore.Load` (`SettingsStore.cs:94`, `:266`, `:377`) treated a real config as absent and `Persist(defaults)` replaced it without a backup (INV-11).
- Rust: `crates/pr-core/src/settings/store.rs` `load`: when `file_exists` is false for the default path it probes with `read_all_text`; `Ok` loads the file, `NotFound` is a first run, any other error is the startup error "Config.json inaccessible" with in-memory defaults and the file untouched (`keep_corrupt_file`). `load_first_run_with_import` uses `own_config_may_exist()` so a real own config is never replaced by the C# import. An explicit path writes nothing, unchanged.
- Risk: `backup_newer_config` and `unique_backup_path` still use `file_exists` (very rare, kept as C#).
- Tests: `settings_store::load_when_stat_fails_but_config_is_readable_loads_it_and_does_not_overwrite_it`, `load_when_stat_fails_and_read_is_denied_keeps_the_file_and_uses_in_memory_defaults`, `first_run_import_when_own_config_stat_fails_does_not_overwrite_it_with_the_csharp_import`. Report: `FIX-SETTINGS-STORE-2026-10-31`.

## DV-14 HTTP: WinHTTP automatic logon off, control characters in `Location`, stricter `default_open_url` (PRs #478, #484, ST-HTTP-SECURITY M1 L1 L8; extends DV-10)

- Context: the WinHTTP default autologon policy (`MEDIUM`) may send Windows credentials (NTLM/Negotiate) to an Intranet-zone proxy or host; a hostile PAC or WPAD could harvest an NTLMv2 hash on "Check for updates". C# sets no credentials (`UpdateChecker.cs:33` `new HttpClient()`).
- Rust: `crates/pr-platform-win/src/http/transport.rs` `REQUEST_OPTIONS` sets `WINHTTP_OPTION_AUTOLOGON_POLICY = WINHTTP_AUTOLOGON_SECURITY_LEVEL_HIGH` on every request handle (no new `unsafe`); `redirect_target` trims `Location` and rejects control characters and inner spaces; `default_open_url` passes the trimmed string and `is_web_url` rejects control characters, spaces and double quotes. Rust-only hardening.
- Risk: not proved by a rig that "no NTLM is sent"; minimum TLS and revocation are OS defaults (as C#, L2); a proxy with credentials in `HTTPS_PROXY=http://user:pass@...` is refused (.NET accepts). M2 (update-URL constants pointing at the C# repository) is covered by DV-22.
- Tests: `request_options_disable_automatic_windows_logon`, `redirect_target_rejects_control_characters_and_inner_spaces`, `get_rejects_non_loopback_http_before_opening_any_socket`, `settings_dialog_state::open_url_accepts_only_http_and_https_without_entering_the_shell`. Reports: `FIX-HTTP-AUTOLOGON-2026-10-31`, `ST-HTTP-SECURITY-2026-10-31`.

## DV-15 LibRaw loads with safe-directory flags (PR #486, ST-FFI-LIBS M1; related L1, L2)

- Context: `pr-libraw` loaded `libraw.dll` with `LOAD_WITH_ALTERED_SEARCH_PATH` (0x8), which also searches the DLL's directory and the process search path for dependencies. C# (`LibRawAvailability.cs:74`, `LibRawNativeMethods.cs:6`) restricts the library's own search to the application folder.
- Rust: `crates/pr-libraw/src/native.rs` `APP_FOLDER_LOAD_FLAGS = LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR | LOAD_LIBRARY_SEARCH_DEFAULT_DIRS` (0x1100); `0x8` removed. `has_interior_nul` makes `LibraryHandle::load_from` refuse a NUL path (`LoadFailed`, error 87) and `open_wfile` return `-1` (L1); `TurboJpegLibrary::has_decode_exports` makes `availability::probe` treat a library missing any of the 8 decode exports as unloadable (L2).
- Risk: a deployment relying on dependency DLLs beside `libraw.dll` outside the app folder or system directories no longer loads (the packaged layout keeps them in the app folder). M2 (watchdog; later SH-6), M3 (child process, fuzzing) and M4 (`pub` raw-pointer helpers used by tests) are deferred.
- Tests: the flag test replaces the one that pinned 0x8; `decode_exports_are_all_required`; pure tests for `load_from` and `has_interior_nul`; 9 native tests passed with the pinned `libraw.dll`. Report: `FIX-FFI-HARDENING-2026-10-31`.

## DV-16 `WindowsRecycleBin` is built with the real log (PR #480, ST-COM-RECYCLE T5; T4 partly)

- Context: `WindowsRecycleBin::new` used `NullLog` in production, so every refusal was lost. C# (`WindowsRecycleBin.cs:24`, `:44`) takes the app log from the composition root.
- Rust: `WindowsRecycleBin::with_log(backend, log)` (new constructor; `new` kept as `NullLog`); `crates/pr-shell/src/composition/platform.rs` passes the real log. T4: `restore_verb` is `pub mod` and the production verb bytes come from `restore_verb::CANONICAL_VERB_Z`; the localized-label helpers are still not wired.
- Reason: the difference is the extra Rust-only constructor; recorded so the rows `recycle_bin_shell`/`restore_verb` are not read as Done.
- Risk: T1 (restore matches a bin entry by folder, name, size and DateModified; ambiguity returns `Ok(false)`) equals C# `RecycleCandidateSelector.IsMatch`; T2 equals C# apart from the 120 s bound (DV-3); C2 is DV-23.
- Tests: `recycle_bin_facade::with_log_routes_production_refusals_to_the_supplied_log`, `production_verb_bytes_are_the_nul_terminated_canonical_verb`. Report: `FIX-RECYCLE-TRUNG-2026-10-31`.

## DV-17 More background jobs turn a panic into their failure result (PR #482, ST-APP-RACES M3; extends DV-8)

- Context: presenter, zoom-detail and sibling-search jobs dropped their result on a panic (stuck phase, held slot, pending counter never released). C# `catch`/`finally` per job (`ZoomDetailLoader.cs:224-235`, `ImagePresenter.cs:489`, `:611`, `:751`).
- Rust: helper `coordinators::zoom_detail::catch_job(work, on_panic)` (`catch_unwind`); each job maps the panic to the failure its consumer already handles (`PreviewError::Panicked`, `ThumbnailError::Panicked`, `FileHashError::Io(...)`, `None, None` for cosmetic compare sizes, `SearchOutcome::Failed`, `SiblingNavError::Panicked`, a new variant that makes the enum non-`Copy`). No event enum gained a variant.
- Risk: preview wait, thumbnail wait, compare preview, compare size and zoom decode have no test panicking inside the job (only the `catch_job` unit test). The generic `ThreadRunner` is unchanged.
- Tests (red with `catch_job` a pass-through): `presenter_present_b::present_dimension_job_panic_is_a_failure_not_a_stuck_present`, `present_compare_hash_job_panic_is_a_failure_not_a_stuck_present`, `viewmodels_main_state::overlay_sibling_search_job_panic_still_releases_the_pending_count`, `sibling_folder_search_job_panic_still_releases_the_pending_count`, `zoom_detail::catch_job_turns_a_panic_into_the_failure_result_and_keeps_the_normal_result`. Report: `FIX-PANIC-REST-2026-10-31`.

## DV-18 The pipe stops listening before the startup-failure box (PR #487, ST-SHELL-REVIEW M3)

- Context: while the failure message box is open the instance mutex and pipe are held, so a second launch forwards its file to a dying process and exits silently. C# `FailStartup` (`ShellStartup.cs:218-250`) shows the box first; `StopListening` runs only in `Cleanup` (`:673`).
- Rust: `FailureSteps::stop_listening` runs between `log_failure` and `show_failure_box` (idempotent, runs again in `run_shutdown`). The instance lock is still held during the box, so the next launch may see "already running" meanwhile.
- Tests: `pr-app` `startup_shutdown`, `pr-shell` `startup_run_native`. Report: `FIX-SHELL-LIFECYCLE-2026-10-31`.

## DV-19 Settings `version` is the bare crate version (PR #487, ST-SHELL-REVIEW M4)

- Context: the Settings dialog version was always `None`, so the update check always reported "invalid version". C# `BuildInfo.cs:13-28` builds the line from the informational version and build time.
- Rust: `composition_root::settings_version(Option<String>)`: empty or `None` becomes `env!("CARGO_PKG_VERSION")` via `BuildStamp::version()`, used in `make_host_parts`. The label shows a bare "0.1.0" (no build-time stamp yet; the label and update-check value share one field).
- Risk: the full `Describe` text (build time, commit, dirty flag) is missing.
- Test: `pr-shell/tests/startup_settings_version.rs`.

## DV-20 A forwarded open during a modal command is queued (PR #487, ST-SHELL-REVIEW M1)

- Context: the Rust view model is a `RefCell`; a forwarded open arriving while a modal command held it panicked with `BorrowMutError` and the request was lost. C# has no RefCell.
- Rust: `MainWindowInner::open_path` uses `try_borrow_mut`; when busy it pushes to `pending_opens: RefCell<VecDeque<String>>` (`host/main_window/core.rs`); `update_view_model` drains it FIFO after the borrow is released.
- Risk: a request queued behind a modal that never returns stays queued; the queue is unbounded (one entry per forwarded launch).
- Test: native `host_main_window_lifecycle::open_path_during_a_modal_command_is_queued_and_opened_after_it_returns` (`#[ignore]`).

## DV-21 Shutdown disposes the `SessionWriter` explicitly (PR #487, ST-SHELL-REVIEW M5)

- Context: the last session write relied on the `Drop` of the last `Arc` before `process::exit`; another live `Arc` skipped it. C# `SessionWriter.Dispose()` (`SessionWriter.cs:101`) waits at most the Q-R5 bound.
- Rust: `StartupGraph.session_writer` is kept and `shutdown::dispose_graph` calls `dispose()` before dropping the graph.
- Risk: none beyond the Q-R5 bound. M6 (a corrupt `config.json` is reset without telling the user) equals C#; a user notice would be a product decision. L1..L8 of `ST-SHELL-REVIEW` remain open.
- Test: native `composition_graph::dispose_graph_flushes_the_session_writer_while_another_arc_of_it_is_alive`.

## DV-22 The update check follows the Rust repository `ConanKLOP2/PhotoReview-rs` (ST-HTTP-SECURITY M2; P-61)

- Context: the update checker, releases page and URL allow-list named the C# project's repository (`UpdateChecker.cs:11`, `UpdateUrlPolicy.cs`), so the Rust build would announce updates for C# releases. The user confirmed in chat on 2026-10-31 that the update source is their own (Rust) repository.
- Rust: one constant (`update_repo!()` in `crates/pr-core/src/updates/mod.rs`, exposed as `UPDATE_REPO`) names `ConanKLOP2/PhotoReview-rs`; `LATEST_RELEASE_URL`, `RELEASES_PAGE_URL` and the `validate_update_url` allow-list derive from it. `validate_update_url` keeps every other rule (HTTPS, host `github.com`, no userinfo or port, dot segments, case-insensitive path prefix) and now rejects the C# repository.
- Risk: until the Rust repository publishes a release, `releases/latest` answers 404, reported as `Failed(BadResponse)` (as C# for any non-2xx). Draft and pre-release tags are ignored as in C#.
- Tests: `updates_version::validate_rejects_the_csharp_repo_and_accepts_the_rust_repo`, `updates_checker::endpoints_follow_the_rust_repository_not_the_csharp_one`, `::no_release_published_404_is_a_failure_not_an_update`, `::release_url_of_the_csharp_repository_falls_back_to_the_rust_releases_page`. Goldens `update-url-policy` and `update-checker` stay untouched; replay rewrites the repository path through `divergence_adjusted_repo`.
