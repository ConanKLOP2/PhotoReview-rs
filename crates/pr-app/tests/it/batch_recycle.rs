//! Delete of the selected photos as one batch, and its Undo (ADR-D-2026-12-24, multi-select). Rust-only, no C#
//! counterpart. Temporary photos and a fake Recycle Bin only. A held "batch-files" job is a file still being worked on.

use crate::support;

use std::io;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::Duration;

use pr_app::coordinators::export::{ExportFailure, ExportRequest, ExportStage, Exported, JpegExporter};
use pr_app::coordinators::metadata::{MetadataFailure, MetadataWriter};
use pr_app::coordinators::metadata_index::{MetadataSource, PreloadGate};
use pr_app::coordinators::traits::IFileActionExecutor;
use pr_app::input::review_command::ReviewCommand;
use pr_app::input::shortcut_router::WorkspaceKeys;
use pr_app::localization::batch_texts;
use pr_app::viewmodels::main::{MainViewModel, SelectKind, WorkspaceStore};
use pr_app::workspace::layout::WorkspaceView;
use pr_core::file_actions::batch::{BatchItem, BatchOutcome, BatchPlan, BatchStop, BatchTarget};
use pr_core::file_actions::types::{
    CaptureGroupActionRequest, CaptureGroupActionResult, FileActionRequest, FileActionResult,
};
use pr_core::library::meta::{ExifMeta, FlagValue, Stars, XmpMeta};
use pr_core::library::view::Filter;
use pr_core::metadata::{LabelNames, Rating, Replaced, XmpChange};
use pr_core::model::{FileOperationType, RawPairMode};
use pr_core::settings::workspace_settings::{LayoutChoice, WorkspaceSettings};
use pr_core::sync::CancelToken;
use pr_core::time::DateTimeUtc;
use support::main_env::{EnvOptions, MainEnv};
use support::preview_fakes::lock;

/// A name for the message, and what the shell calls.
type Command = (&'static str, fn(&mut MainViewModel));

const WORKER: &str = "batch-files";
const NAMES: [&str; 5] = ["0.jpg", "1.jpg", "2.jpg", "3.jpg", "4.jpg"];

struct NoStore;

impl WorkspaceStore for NoStore {
    fn save(&self, _value: &WorkspaceSettings) -> io::Result<()> {
        Ok(())
    }
}

struct Rig {
    env: MainEnv,
    folder: String,
    paths: Vec<String>,
}

impl Rig {
    fn new() -> Self {
        Self::with(EnvOptions::default(), &NAMES)
    }

    /// `files` opened on the first, in the grid of the workspace.
    fn with(options: EnvOptions, files: &[&str]) -> Self {
        let mut env = MainEnv::with_options(options);
        env.vm.set_workspace_store(
            Arc::new(NoStore),
            WorkspaceSettings {
                layout: LayoutChoice::Workspace,
                ..WorkspaceSettings::default()
            },
        );
        let (folder, _) = env.images("album", files);
        env.open(&folder);
        env.vm.show_view(WorkspaceView::Grid);
        env.settle();
        let paths = env.vm.catalog().paths().to_vec();
        Self { env, folder, paths }
    }

    /// The photos from the current one to the one at `last`.
    fn select_to(&mut self, last: usize) {
        let epoch = self.env.vm.folder_load_epoch();
        let path = self.env.vm.catalog().paths()[last].clone();
        self.env.vm.select_photo(&path, epoch, SelectKind::Range);
        self.env.settle();
    }

    /// 0.jpg to 2.jpg selected, 0.jpg current.
    fn with_three() -> Self {
        let mut rig = Self::new();
        rig.select_to(2);
        rig
    }

    fn delete(&mut self) {
        self.env.vm.recycle();
        self.env.settle();
    }

    fn undo(&mut self) {
        self.env.vm.undo();
        self.env.settle();
    }

    /// The Delete up to the question answered and the job of the first file queued.
    fn delete_to_first_file(&mut self) {
        self.env.vm.recycle();
        assert!(self.env.runner.run_tagged(WORKER), "the plan");
        self.env.pump();
        assert_eq!(self.env.runner.count_of(WORKER), 1, "the first file");
    }

    fn selected(&self) -> Vec<String> {
        self.env
            .vm
            .selected_photos()
            .iter()
            .map(|path| MainEnv::leaf(path))
            .collect()
    }

    fn current(&self) -> String {
        self.env
            .vm
            .catalog()
            .current()
            .map(|entry| MainEnv::leaf(entry.path()))
            .unwrap_or_default()
    }

    fn recycled(&self) -> Vec<String> {
        self.env.bin.recycled().iter().map(|path| MainEnv::leaf(path)).collect()
    }

    fn exists(&self, name: &str) -> bool {
        Path::new(&self.folder).join(name).exists()
    }

    fn confirmations(&self) -> Vec<(String, String)> {
        lock(&self.env.dialog.confirmations).clone()
    }

    fn errors(&self) -> Vec<(String, String)> {
        lock(&self.env.dialog.errors).clone()
    }

    fn pending_undo(&self) -> Option<usize> {
        self.env.undo.try_lock().expect("the undo lock is free").pending_batch()
    }
}

#[test]
fn a_no_changes_nothing() {
    let mut rig = Rig::with_three();
    rig.env.dialog.confirm_answer.store(false, Ordering::SeqCst);

    rig.delete();

    assert_eq!(rig.confirmations().len(), 1);
    assert_eq!(rig.env.names(), NAMES);
    assert_eq!(rig.recycled(), Vec::<String>::new());
    assert!(!rig.env.paths.journal_file.exists(), "no journal line");
    assert_eq!(rig.env.vm.selected_count(), 3);
    assert!(!rig.env.vm.is_file_action_in_progress());
}

#[test]
fn one_question_for_the_whole_set_also_with_confirm_before_delete() {
    let mut rig = Rig::with_three();
    rig.env
        .update_settings(|settings| settings.confirm_before_delete = true);
    rig.env.preload.clear_events();
    let presented = lock(&rig.env.sink_seen).presented.len();

    rig.delete();

    let asked = rig.confirmations();
    assert_eq!(asked.len(), 1);
    assert_eq!(
        asked[0].1,
        batch_texts::confirm_delete("en", 3, 3, 0, 0, false),
        "photos, files and Ctrl+Z are named"
    );
    assert_eq!(rig.recycled(), ["0.jpg", "1.jpg", "2.jpg"]);
    assert_eq!(rig.env.names(), ["3.jpg", "4.jpg"]);
    assert_eq!(rig.current(), "3.jpg");
    assert_eq!(rig.env.vm.selected_count(), 0);
    assert_eq!(rig.env.vm.status_text(), batch_texts::delete_summary("en", 3, 0, 0));
    assert_eq!(rig.pending_undo(), Some(3));
    assert_eq!(rig.errors(), Vec::new());
    assert!(!rig.env.vm.is_file_action_in_progress());
    assert_eq!(rig.env.preload.events().first().map(String::as_str), Some("cancel"));
    assert_eq!(rig.env.preload.count_of("cancel"), 1);
    assert_eq!(rig.env.preload.preload_centers(), [0], "once, around the photo shown");
    let after = lock(&rig.env.sink_seen).presented.clone();
    assert_eq!(after.len(), presented + 1);
    assert_eq!(after.last().map(|path| MainEnv::leaf(path)).as_deref(), Some("3.jpg"));
}

#[test]
fn a_drive_without_a_bin_is_left_out_and_nothing_is_deleted_for_good() {
    let mut rig = Rig::with_three();
    rig.env
        .update_settings(|settings| settings.allow_permanent_delete_without_recycle_bin = true);
    rig.env.bin.no_bin_for(&rig.paths[1]);

    rig.delete();

    assert_eq!(
        rig.confirmations()[0].1,
        batch_texts::confirm_delete("en", 2, 2, 0, 1, false)
    );
    assert_eq!(rig.recycled(), ["0.jpg", "2.jpg"]);
    assert!(rig.env.bin.permanently_deleted().is_empty());
    assert_eq!(rig.env.names(), ["1.jpg", "3.jpg", "4.jpg"]);
}

#[test]
fn what_failed_returns_in_place_and_is_selected_again() {
    let mut rig = Rig::with_three();
    rig.env.bin.fail_for(&rig.paths[0]);
    rig.env.bin.fail_for(&rig.paths[2]);

    rig.delete();

    assert_eq!(rig.recycled(), ["1.jpg"]);
    assert_eq!(rig.env.names(), ["0.jpg", "2.jpg", "3.jpg", "4.jpg"]);
    assert_eq!(rig.selected(), ["0.jpg", "2.jpg"]);
    assert_eq!(rig.current(), "0.jpg");
    let errors = rig.errors();
    assert_eq!(errors.len(), 1, "one dialog");
    assert!(
        errors[0].1.contains("0.jpg: ") && errors[0].1.contains("2.jpg: "),
        "{errors:?}"
    );

    rig.undo();
    assert_eq!(rig.env.names(), NAMES);
    assert_eq!(rig.env.bin.restore_calls(), 1);
}

#[test]
fn ctrl_z_asks_once_and_brings_every_photo_back_while_the_shown_one_stays() {
    let mut rig = Rig::with_three();
    rig.delete();
    let shown = rig.current();

    rig.undo();

    let asked = rig.confirmations();
    assert_eq!(asked.len(), 2);
    assert_eq!(asked[1].1, batch_texts::confirm_undo("en", 3));
    assert_eq!(rig.env.names(), NAMES);
    assert_eq!(rig.current(), shown);
    assert_eq!(rig.env.bin.restore_calls(), 3);
    assert_eq!(rig.env.vm.status_text(), batch_texts::undo_summary("en", 3, 3));
    assert_eq!(rig.pending_undo(), None);
    assert!(!rig.env.vm.is_file_action_in_progress());
}

#[test]
fn a_batch_that_ends_late_leaves_the_user_on_the_photo_they_moved_to() {
    let mut rig = Rig::with_three();
    rig.delete_to_first_file();
    rig.env.vm.next();
    rig.env.settle_holding("the next photo", &[WORKER], |_| false);
    assert_eq!(rig.current(), "4.jpg");

    assert!(rig.env.vm.cancel_batch());
    rig.env.settle();

    assert_eq!(rig.env.names(), ["1.jpg", "2.jpg", "3.jpg", "4.jpg"]);
    assert_eq!(rig.current(), "4.jpg");
    assert_eq!(rig.env.vm.selected_count(), 0);
}

#[test]
fn the_end_of_a_batch_undo_does_not_look_at_the_restored_files_again() {
    let mut rig = Rig::with_three();
    rig.delete();
    rig.env.vm.undo();
    for file in 0..3 {
        assert!(rig.env.runner.run_tagged(WORKER), "restore {file}");
        // The last report is not delivered yet.
        if file < 2 {
            rig.env.pump();
        }
    }
    // Gone after the last restore reported: only a second look on the UI thread would notice.
    std::fs::remove_file(Path::new(&rig.folder).join("0.jpg")).expect("remove");

    rig.env.settle();

    assert_eq!(rig.env.names(), NAMES);
}

#[test]
fn esc_stops_after_the_running_file_and_selects_what_did_not_run() {
    let mut rig = Rig::with_three();
    rig.delete_to_first_file();

    assert!(rig.env.vm.cancel_batch());
    rig.env.settle();

    assert_eq!(rig.recycled(), ["0.jpg"]);
    assert_eq!(rig.env.names(), ["1.jpg", "2.jpg", "3.jpg", "4.jpg"]);
    assert_eq!(rig.selected(), ["1.jpg", "2.jpg"]);
    assert_eq!(
        rig.env.vm.status_text(),
        format!(
            "{} {}",
            batch_texts::delete_summary("en", 1, 0, 2),
            batch_texts::stop_reason("en", BatchStop::Cancelled)
        )
    );
    assert_eq!(rig.errors(), Vec::new(), "nothing failed");
    assert!(!rig.env.vm.cancel_batch(), "nothing runs");
}

#[test]
fn a_close_waits_for_the_running_file_only() {
    let mut rig = Rig::with_three();
    rig.delete_to_first_file();

    assert!(rig.env.vm.defer_close_for_file_action());
    rig.env.vm.show_close_deferred_status();
    let closed = Arc::new(AtomicBool::new(false));
    let flag = Arc::clone(&closed);
    assert!(
        !rig.env
            .vm
            .when_file_action_idle(Box::new(move || flag.store(true, Ordering::SeqCst)))
    );
    rig.env.settle();

    assert!(closed.load(Ordering::SeqCst));
    assert_eq!(rig.recycled(), ["0.jpg"]);
}

#[test]
fn a_change_of_the_set_before_the_question_cancels_all() {
    let mut rig = Rig::with_three();
    rig.env.vm.recycle();
    let epoch = rig.env.vm.folder_load_epoch();
    let fourth = rig.paths[3].clone();
    rig.env.vm.select_photo(&fourth, epoch, SelectKind::Toggle);
    rig.env.settle();

    assert_eq!(rig.confirmations(), Vec::new());
    assert_eq!(rig.env.vm.status_text(), batch_texts::list_changed("en"));
    assert_eq!(rig.env.names(), NAMES);
    assert!(!rig.env.vm.is_file_action_in_progress());
}

#[test]
fn another_folder_while_the_question_is_open_cancels_all() {
    let mut rig = Rig::with_three();
    let clock = Arc::clone(&rig.env.clock);
    *lock(&rig.env.dialog.on_confirm) = Some(Box::new(move || {
        clock.next_folder();
    }));

    rig.delete();

    assert_eq!(rig.confirmations().len(), 1);
    assert_eq!(rig.recycled(), Vec::<String>::new());
    assert_eq!(rig.env.names(), NAMES);
    assert_eq!(rig.env.vm.status_text(), batch_texts::list_changed("en"));
}

#[test]
fn commands_on_a_photo_and_undo_are_refused_while_a_batch_runs() {
    let mut rig = Rig::with_three();
    rig.delete_to_first_file();
    let busy = rig.env.text("core.undo.busy");

    let commands: [Command; 5] = [
        ("delete", |vm| {
            vm.recycle();
        }),
        ("action", |vm| {
            vm.run_action(0);
        }),
        ("move to", |vm| {
            vm.move_to_folder(false);
        }),
        ("undo", |vm| {
            vm.undo();
        }),
        ("rename", |vm| {
            vm.rename_current("other");
        }),
    ];
    for (name, command) in commands {
        rig.env.vm.set_status_text("");
        command(&mut rig.env.vm);
        assert_eq!(rig.env.vm.status_text(), busy, "{name}");
        assert_eq!(rig.env.runner.count_of(WORKER), 1, "{name}");
        assert_eq!(rig.env.runner.count_of("FileAction"), 0, "{name}");
    }
    rig.env.settle();

    assert_eq!(rig.confirmations().len(), 1);
    assert_eq!(rig.recycled(), ["0.jpg", "1.jpg", "2.jpg"]);
    assert_eq!(rig.env.names(), ["3.jpg", "4.jpg"]);
}

#[test]
fn a_file_changed_after_the_question_is_skipped_and_named() {
    let mut rig = Rig::with_three();
    rig.delete_to_first_file();
    std::fs::write(&rig.paths[1], b"changed by another program").expect("write");

    rig.env.settle();

    assert_eq!(rig.recycled(), ["0.jpg", "2.jpg"]);
    assert_eq!(rig.env.names(), ["1.jpg", "3.jpg", "4.jpg"]);
    let errors = rig.errors();
    assert!(
        errors[0].1.contains(&batch_texts::changed_since("en", "1.jpg")),
        "{errors:?}"
    );
}

#[test]
fn another_folder_stops_the_batch_and_ctrl_z_opens_the_old_one_once() {
    let mut rig = Rig::with_three();
    let (other, _) = rig.env.images("other", &["x.jpg"]);
    rig.delete_to_first_file();
    rig.env.vm.open_folder(&other, None).expect("open");
    rig.env.settle_holding("the other folder", &[WORKER], |_| false);

    rig.env.settle();

    assert_eq!(rig.recycled(), ["0.jpg"]);
    assert_eq!(rig.env.names(), ["x.jpg"], "the new list is not touched");
    assert_eq!(rig.pending_undo(), Some(1));

    rig.undo();
    assert_eq!(rig.env.names(), NAMES);
    assert!(rig.exists("0.jpg"));
    assert!(!rig.env.vm.is_file_action_in_progress());
}

#[test]
fn a_folder_that_cannot_be_opened_during_a_batch_keeps_the_photos_that_did_not_run() {
    let mut rig = Rig::with_three();
    let missing = rig.env.root.join("nowhere").to_string_lossy().into_owned();
    rig.delete_to_first_file();
    rig.env.vm.open_folder(&missing, None).expect("open");
    rig.env.settle_holding("the failed open", &[WORKER], |_| false);

    rig.env.settle();

    assert_eq!(rig.recycled(), ["0.jpg"]);
    assert_eq!(rig.env.names(), ["1.jpg", "2.jpg", "3.jpg", "4.jpg"]);
    assert_eq!(rig.pending_undo(), Some(1));
}

#[test]
fn a_folder_that_cannot_be_opened_during_the_undo_keeps_the_restored_photos_listed() {
    let mut rig = Rig::with_three();
    let missing = rig.env.root.join("nowhere").to_string_lossy().into_owned();
    rig.delete();
    rig.env.vm.undo();
    assert_eq!(rig.env.runner.count_of(WORKER), 1, "the first restore");
    rig.env.vm.open_folder(&missing, None).expect("open");
    rig.env.settle_holding("the failed open", &[WORKER], |_| false);

    rig.env.settle();

    assert_eq!(rig.env.bin.restore_calls(), 1);
    assert_eq!(rig.env.names(), ["2.jpg", "3.jpg", "4.jpg"]);
    assert_eq!(rig.pending_undo(), Some(2));

    rig.undo();

    assert_eq!(rig.env.names(), NAMES);
}

#[test]
fn the_undo_lock_is_free_between_files_and_esc_keeps_the_rest_for_the_next_ctrl_z() {
    let mut rig = Rig::with_three();
    rig.delete();

    rig.env.vm.undo();
    assert_eq!(rig.env.runner.count_of(WORKER), 1, "one file at a time");
    assert!(rig.env.runner.run_tagged(WORKER));
    assert_eq!(rig.pending_undo(), Some(2));
    rig.env.pump();
    assert_eq!(rig.env.runner.count_of(WORKER), 1);
    assert_eq!(rig.pending_undo(), Some(2));
    assert!(rig.env.vm.cancel_batch());
    rig.env.settle();

    assert_eq!(rig.env.bin.restore_calls(), 2);
    assert_eq!(rig.pending_undo(), Some(1));
    assert_eq!(rig.env.names(), ["1.jpg", "2.jpg", "3.jpg", "4.jpg"]);

    rig.undo();
    assert_eq!(rig.env.names(), NAMES);
    assert_eq!(rig.pending_undo(), None);
}

#[test]
fn a_partly_deleted_pair_is_one_entry_again_after_ctrl_z() {
    let options = EnvOptions {
        settings: Box::new(|settings| {
            settings.raw_support_enabled = true;
            settings.raw_pair_mode = RawPairMode::PreferJpeg;
        }),
        ..EnvOptions::default()
    };
    let mut rig = Rig::with(options, &["1.cr3", "1.jpg", "2.jpg", "3.jpg"]);
    assert_eq!(rig.env.vm.catalog().count(), 3, "one capture and two photos");
    rig.select_to(2);
    let raw = Path::new(&rig.folder).join("1.cr3");
    rig.env.bin.fail_for(&raw.to_string_lossy());

    rig.delete();

    assert_eq!(rig.recycled(), ["1.jpg"], "a file that is gone stops the batch");
    assert_eq!(rig.env.names(), ["1.cr3", "2.jpg", "3.jpg"]);
    assert_eq!(rig.selected(), ["1.cr3", "2.jpg", "3.jpg"]);

    rig.undo();
    assert_eq!(rig.env.vm.catalog().count(), 3);
    assert!(
        rig.env
            .vm
            .catalog()
            .paths()
            .iter()
            .any(|path| MainEnv::leaf(path) == "1.jpg"),
        "{:?}",
        rig.env.names()
    );
    let grouped = rig
        .env
        .vm
        .catalog()
        .find(&rig.paths[0])
        .is_some_and(|entry| entry.capture_group.is_some());
    assert!(grouped, "one pair entry");
}

// ---- every reason to stop ----

type Script = fn(&BatchItem) -> BatchOutcome;

/// Plans every photo and answers each file with `script`, touching nothing.
struct Scripted {
    script: Script,
    ran: AtomicUsize,
    busy: AtomicBool,
}

fn failed(item: &BatchItem) -> FileActionResult {
    FileActionResult::new(
        false,
        FileOperationType::Recycle,
        item.target.source.clone(),
        None,
        0,
        DateTimeUtc::MIN,
        Some("scripted".to_owned()),
    )
}

impl IFileActionExecutor for Scripted {
    fn is_busy(&self) -> bool {
        self.busy.load(Ordering::SeqCst)
    }

    fn lacks_recycle_bin(&self, _path: &str) -> bool {
        false
    }

    fn execute(&self, request: &FileActionRequest, _cancel: &CancelToken) -> FileActionResult {
        FileActionResult::new(
            false,
            request.operation,
            request.source.clone(),
            None,
            0,
            DateTimeUtc::MIN,
            None,
        )
    }

    fn execute_group(&self, request: &CaptureGroupActionRequest, _cancel: &CancelToken) -> CaptureGroupActionResult {
        CaptureGroupActionResult::new(false, true, request.operation, "scripted", None, Vec::new(), None)
    }

    fn plan_batch(
        &self,
        targets: Vec<BatchTarget>,
        operation: FileOperationType,
        destination: Option<String>,
        _stop: &CancelToken,
    ) -> BatchPlan {
        BatchPlan {
            operation,
            destination,
            files: targets.len(),
            items: targets
                .into_iter()
                .map(|target| BatchItem {
                    target,
                    files: Vec::new(),
                })
                .collect(),
            excluded: Vec::new(),
            sidecars_travel: false,
            bin_overflow: None,
        }
    }

    fn execute_batch_item(
        &self,
        _operation: FileOperationType,
        _destination: Option<&str>,
        item: &BatchItem,
    ) -> BatchOutcome {
        self.ran.fetch_add(1, Ordering::SeqCst);
        (self.script)(item)
    }
}

#[test]
fn every_reason_to_stop_ends_the_batch_after_the_first_file() {
    let cases: [(BatchStop, Script); 6] = [
        (BatchStop::JournalRefused, |item| {
            let mut result = failed(item);
            result.journal_refused = true;
            BatchOutcome::Single(result)
        }),
        (BatchStop::JournalLineLost, |item| {
            let mut result = failed(item);
            result.journal_persisted = false;
            BatchOutcome::Single(result)
        }),
        (BatchStop::SourceGone, |item| {
            let mut result = failed(item);
            result.source_removed = true;
            BatchOutcome::Single(result)
        }),
        (BatchStop::RollbackIncomplete, |item| {
            let mut result = failed(item);
            result.rollback_incomplete = true;
            BatchOutcome::Single(result)
        }),
        (BatchStop::Busy, |item| {
            let mut result = failed(item);
            result.rejected = true;
            BatchOutcome::Single(result)
        }),
        (BatchStop::Panicked, |_| panic!("scripted panic")),
    ];
    for (stop, script) in cases {
        let executor = Arc::new(Scripted {
            script,
            ran: AtomicUsize::new(0),
            busy: AtomicBool::new(false),
        });
        let mut rig = Rig::with(
            EnvOptions {
                executor: Some(executor.clone()),
                ..EnvOptions::default()
            },
            &NAMES,
        );
        rig.select_to(2);

        rig.delete();

        assert_eq!(executor.ran.load(Ordering::SeqCst), 1, "{stop:?}");
        let status = rig.env.vm.status_text();
        assert!(
            status.contains(&batch_texts::stop_reason("en", stop)),
            "{stop:?}: {status}"
        );
        assert_eq!(rig.env.names(), NAMES, "{stop:?}: every file is still there");
        assert_eq!(rig.selected(), ["0.jpg", "1.jpg", "2.jpg"], "{stop:?}");
        assert!(!rig.env.vm.is_file_action_in_progress(), "{stop:?}");
    }
}

#[test]
fn a_refused_file_counts_as_not_run_and_not_as_failed() {
    let executor = Arc::new(Scripted {
        script: |item| {
            let mut result = failed(item);
            result.rejected = true;
            BatchOutcome::Single(result)
        },
        ran: AtomicUsize::new(0),
        busy: AtomicBool::new(false),
    });
    let mut rig = Rig::with(
        EnvOptions {
            executor: Some(executor),
            ..EnvOptions::default()
        },
        &NAMES,
    );
    rig.select_to(2);

    rig.delete();

    assert_eq!(
        rig.env.vm.status_text(),
        format!(
            "{} {}",
            batch_texts::delete_summary("en", 0, 0, 3),
            batch_texts::stop_reason("en", BatchStop::Busy)
        )
    );
    assert_eq!(rig.errors(), Vec::new(), "nothing is named as failed");
    assert_eq!(rig.selected(), ["0.jpg", "1.jpg", "2.jpg"]);
    assert_eq!(rig.pending_undo(), None);
}

// ---- the order of Ctrl+Z ----

#[derive(Default)]
struct Writer(AtomicUsize);

impl MetadataWriter for Writer {
    fn write(
        &self,
        _photo: &str,
        change: &XmpChange,
        _expected: Option<&XmpChange>,
    ) -> Result<Replaced, MetadataFailure> {
        self.0.fetch_add(1, Ordering::SeqCst);
        Ok(Replaced::Value {
            previous: XmpChange::Rating(Rating::new(1).expect("stars")),
            written: change.clone(),
        })
    }
}

fn rate(rig: &mut Rig) {
    let change = XmpChange::Rating(Rating::new(3).expect("stars"));
    rig.env
        .vm
        .apply_metadata_command(ReviewCommand::metadata(&change, false).expect("a command"));
    rig.env.settle();
}

#[test]
fn ctrl_z_takes_the_newer_of_a_rating_and_a_batch() {
    for batch_last in [true, false] {
        let mut rig = Rig::new();
        let writer = Arc::new(Writer::default());
        rig.env.vm.set_metadata_writer(writer.clone(), true);
        if batch_last {
            rate(&mut rig);
        }
        rig.select_to(2);
        rig.delete();
        if !batch_last {
            rate(&mut rig);
        }

        rig.undo();

        let (writes, restores) = if batch_last { (1, 3) } else { (2, 0) };
        assert_eq!(writer.0.load(Ordering::SeqCst), writes, "batch last: {batch_last}");
        assert_eq!(rig.env.bin.restore_calls(), restores, "batch last: {batch_last}");
    }
}

// ---- a filtered view ----

/// Five stars for the named photos, none for the others.
struct FiveStars(&'static [&'static str]);

impl MetadataSource for FiveStars {
    fn exif(&self, _photo: &str) -> Option<ExifMeta> {
        None
    }

    fn label_names(&self) -> LabelNames {
        LabelNames::default()
    }

    fn xmp(&self, photo: &str, _names: &LabelNames) -> XmpMeta {
        let name = MainEnv::leaf(photo);
        let stars = if self.0.contains(&name.as_str()) { 5 } else { 0 };
        XmpMeta {
            rating: Stars::from_value(stars),
            flag: FlagValue::Unflagged,
            label: None,
            ..Default::default()
        }
    }
}

struct IdleGate;

impl PreloadGate for IdleGate {
    fn wait_idle(&self, _timeout: Duration) -> bool {
        true
    }
}

fn five_star_filter() -> Filter {
    Filter {
        ratings: vec![Stars::from_value(5)],
        ..Filter::default()
    }
}

/// The view shows the five-star photos, `names` of them.
fn filtered(names: &'static [&'static str]) -> Rig {
    let mut rig = Rig::new();
    rig.env
        .vm
        .set_metadata_index(Arc::new(FiveStars(names)), Arc::new(IdleGate));
    rig.env.vm.set_metadata_writer(Arc::new(Writer::default()), true);
    rig.env.vm.apply_library_view(five_star_filter(), None);
    rig.env.settle();
    assert_eq!(rig.env.names(), names);
    rig
}

#[test]
fn a_filter_that_lost_every_shown_photo_returns_with_the_undo() {
    let mut rig = filtered(&["1.jpg", "3.jpg"]);
    rig.env.vm.select_all_shown();
    rig.env.settle();

    rig.delete();
    assert_eq!(rig.env.names(), ["0.jpg", "2.jpg", "4.jpg"]);
    assert_eq!(rig.env.vm.library_view(), None);

    rig.undo();
    assert_eq!(rig.env.names(), ["1.jpg", "3.jpg"]);
    assert!(rig.env.vm.library_view().is_some());
}

#[test]
fn a_filter_survives_a_partial_failure_and_the_undo() {
    let mut rig = filtered(&["1.jpg", "3.jpg", "4.jpg"]);
    rig.env.vm.select_all_shown();
    rig.env.settle();
    rig.env.bin.fail_for(&rig.paths[3]);
    rig.env.bin.fail_for(&rig.paths[4]);

    rig.delete();

    assert_eq!(rig.recycled(), ["1.jpg"]);
    assert!(rig.env.vm.library_view().is_some());
    assert_eq!(rig.env.names(), ["3.jpg", "4.jpg"]);
    assert_eq!(rig.selected(), ["3.jpg", "4.jpg"]);
    assert_eq!(rig.current(), "3.jpg");
    assert_eq!(rig.env.vm.status_text(), batch_texts::delete_summary("en", 1, 2, 0));

    rig.undo();
    assert!(rig.env.vm.library_view().is_some());
    assert_eq!(rig.env.names(), ["1.jpg", "3.jpg", "4.jpg"]);
}

// ---- a folder still loading ----

#[test]
fn nothing_is_selected_while_another_folder_is_still_scanning() {
    let mut rig = Rig::new();
    let (other, _) = rig.env.images("other", &["x.jpg"]);
    rig.env.vm.open_folder(&other, None).expect("open");
    assert_eq!(rig.env.runner.count_of("Scan"), 1, "the scan is held");
    assert_eq!(rig.env.names(), NAMES, "the old list is still shown");
    assert_eq!(rig.env.vm.workspace_keys(), WorkspaceKeys::Grid);
    let epoch = rig.env.vm.folder_load_epoch();
    let third = rig.paths[2].clone();

    rig.env.vm.select_all_shown();
    rig.env.vm.select_photo(&third, epoch, SelectKind::Range);
    rig.env.vm.select_photo(&third, epoch, SelectKind::Toggle);

    assert_eq!(rig.env.vm.selected_count(), 0);
    assert_eq!(rig.env.runner.count_of(WORKER), 0);
    rig.env.settle();
    assert_eq!(rig.env.names(), ["x.jpg"]);
}

#[test]
fn an_undo_stopped_by_another_folder_still_says_how_far_it_came() {
    let mut rig = Rig::with_three();
    rig.delete();
    let (other, _) = rig.env.images("other", &["x.jpg"]);
    rig.env.vm.undo();
    assert_eq!(rig.env.runner.count_of(WORKER), 1);
    rig.env.vm.open_folder(&other, None).expect("open");
    rig.env.settle_holding("the other folder", &[WORKER], |_| false);

    rig.env.settle();

    assert_eq!(rig.env.bin.restore_calls(), 1);
    assert_eq!(rig.pending_undo(), Some(2));
    assert_eq!(rig.env.names(), ["x.jpg"]);
    assert_eq!(
        rig.env.vm.status_text(),
        format!(
            "{} {}",
            batch_texts::undo_summary("en", 1, 3),
            batch_texts::stop_reason("en", BatchStop::FolderChanged)
        )
    );
    assert!(!rig.env.vm.is_file_action_in_progress());
}

// ---- refused before it starts ----

/// The Delete was refused as busy: no job, no question, nothing gone.
fn assert_refused(rig: &mut Rig, what: &str) {
    assert_eq!(rig.env.vm.selected_count(), 3, "{what}");
    rig.env.vm.recycle();
    assert_eq!(rig.env.vm.status_text(), rig.env.text("core.undo.busy"), "{what}");
    assert_eq!(rig.env.runner.count_of(WORKER), 0, "{what}");
    assert_eq!(rig.confirmations(), Vec::new(), "{what}");
    assert_eq!(rig.recycled(), Vec::<String>::new(), "{what}");
}

/// 0.jpg to 2.jpg, without running the jobs that wait.
fn select_three_unsettled(rig: &mut Rig) {
    let epoch = rig.env.vm.folder_load_epoch();
    let third = rig.paths[2].clone();
    rig.env.vm.select_photo(&third, epoch, SelectKind::Range);
}

#[test]
fn a_delete_is_refused_while_a_rating_is_not_written() {
    let mut rig = Rig::new();
    let writer = Arc::new(Writer::default());
    rig.env.vm.set_metadata_writer(writer.clone(), true);
    let change = XmpChange::Rating(Rating::new(3).expect("stars"));
    rig.env
        .vm
        .apply_metadata_command(ReviewCommand::metadata(&change, false).expect("a command"));
    select_three_unsettled(&mut rig);
    assert_eq!(writer.0.load(Ordering::SeqCst), 0);

    assert_refused(&mut rig, "rating");
}

struct Exporter;

impl JpegExporter for Exporter {
    fn export(
        &self,
        _request: &ExportRequest,
        _cancel: &CancelToken,
        _stage: &dyn Fn(ExportStage),
    ) -> Result<Exported, ExportFailure> {
        Err(ExportFailure::Canceled)
    }
}

#[test]
fn a_delete_is_refused_while_an_export_runs() {
    let mut rig = Rig::new();
    rig.env.vm.set_exporter(Arc::new(Exporter));
    rig.env.vm.export_current();
    select_three_unsettled(&mut rig);
    assert!(rig.env.vm.is_exporting());

    assert_refused(&mut rig, "export");
}

#[test]
fn a_delete_is_refused_while_a_view_waits() {
    let mut rig = Rig::with_three();
    rig.env
        .vm
        .set_metadata_index(Arc::new(FiveStars(&["1.jpg"])), Arc::new(IdleGate));
    rig.env.vm.apply_library_view(five_star_filter(), None);
    assert!(rig.env.vm.is_library_view_pending());

    assert_refused(&mut rig, "view");
}

#[test]
fn a_delete_is_refused_while_the_file_service_is_busy() {
    let executor = Arc::new(Scripted {
        script: |_| BatchOutcome::Changed,
        ran: AtomicUsize::new(0),
        busy: AtomicBool::new(false),
    });
    let mut rig = Rig::with(
        EnvOptions {
            executor: Some(executor.clone()),
            ..EnvOptions::default()
        },
        &NAMES,
    );
    rig.select_to(2);
    executor.busy.store(true, Ordering::SeqCst);

    assert_refused(&mut rig, "executor");
}

// ---- the safety of the batch Undo ----

#[test]
fn a_no_to_the_undo_question_restores_nothing_and_frees_the_gate() {
    let mut rig = Rig::with_three();
    rig.delete();
    rig.env.dialog.confirm_answer.store(false, Ordering::SeqCst);

    rig.undo();

    assert_eq!(rig.confirmations().len(), 2);
    assert_eq!(rig.env.bin.restore_calls(), 0);
    assert_eq!(rig.pending_undo(), Some(3));
    assert!(!rig.env.vm.is_file_action_in_progress());
}

fn set_readonly(path: &Path, readonly: bool) {
    let mut permissions = std::fs::metadata(path).expect("metadata").permissions();
    permissions.set_readonly(readonly);
    std::fs::set_permissions(path, permissions).expect("permissions");
}

#[test]
fn a_lost_journal_line_stops_the_undo_after_that_file() {
    let mut rig = Rig::with_three();
    rig.delete();
    let journal = rig.env.paths.journal_file.clone();
    let locked = journal.clone();
    *lock(&rig.env.bin.on_restore) = Some(Box::new(move || set_readonly(&locked, true)));

    rig.env.vm.undo();
    assert!(rig.env.runner.run_tagged(WORKER), "the first file");
    rig.env.pump();
    // A further job would fail on the unwritable journal and leave the counts below unchanged.
    let queued = rig.env.runner.count_of(WORKER);
    set_readonly(&journal, false);
    rig.env.settle();

    assert_eq!(queued, 0, "no job after the lost line");
    assert_eq!(rig.errors(), Vec::new(), "no file was tried and failed");
    assert_eq!(rig.env.bin.restore_calls(), 1);
    assert_eq!(rig.pending_undo(), Some(2));
    assert!(!rig.env.vm.is_file_action_in_progress());
}

#[test]
fn commands_are_refused_while_the_batch_undo_runs() {
    let mut rig = Rig::with_three();
    rig.delete();
    let writer = Arc::new(Writer::default());
    rig.env.vm.set_metadata_writer(writer.clone(), true);
    rig.env.vm.undo();
    assert_eq!(rig.env.runner.count_of(WORKER), 1);
    let busy = rig.env.text("core.undo.busy");

    let commands: [Command; 3] = [
        ("delete", |vm| {
            vm.recycle();
        }),
        ("rating", |vm| {
            let change = XmpChange::Rating(Rating::new(3).expect("stars"));
            vm.apply_metadata_command(ReviewCommand::metadata(&change, false).expect("a command"));
        }),
        ("undo", |vm| {
            vm.undo();
        }),
    ];
    for (name, command) in commands {
        rig.env.vm.set_status_text("");
        command(&mut rig.env.vm);
        assert_eq!(rig.env.vm.status_text(), busy, "{name}");
        assert_eq!(rig.env.runner.count_of(WORKER), 1, "{name}");
        assert_eq!(rig.env.runner.count_of("FileAction"), 0, "{name}");
    }
    rig.env.settle();

    assert_eq!(writer.0.load(Ordering::SeqCst), 0);
    assert_eq!(rig.env.bin.restore_calls(), 3);
    assert_eq!(rig.env.names(), NAMES);
}
