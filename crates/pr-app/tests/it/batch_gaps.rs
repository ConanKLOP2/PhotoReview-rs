//! The batches over selected photos where a mutation run found no test: every busy condition alone, a window close,
//! an Undo step that is refused or fails, the progress lines and what is left afterwards (ADR-D-2026-12-24,
//! multi-select). Rust-only, no C# counterpart. Temporary photos and fakes only; a held job is work still under way.

use crate::support;

use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use pr_app::coordinators::batch_files::BatchFilesEvent;
use pr_app::coordinators::develop::{EditAnswer, EditHandle, EditSource, render_platform_image};
use pr_app::coordinators::export::{
    EXPORT_THREAD, ExportEvent, ExportFailure, ExportOptions, ExportRequest, ExportStage, Exported, JpegExporter,
};
use pr_app::coordinators::metadata::{MetadataFailure, MetadataWriter};
use pr_app::coordinators::metadata_index::{MetadataSource, PreloadGate};
use pr_app::input::review_command::ReviewCommand;
use pr_app::localization::feature_texts::{self, ExportText, FeatureText};
use pr_app::localization::{batch_edit_texts, batch_export_texts, batch_rating_texts, batch_texts, export_texts};
use pr_app::menus::edit::EditAction;
use pr_app::viewmodels::main::{MainEvent, SelectKind, WorkspaceStore};
use pr_app::workspace::layout::WorkspaceView;
use pr_core::edit::export_settings::ExportStore;
use pr_core::edit::preset::PresetValues;
use pr_core::edit::recipe::EditRecipe;
use pr_core::edit::store::Fingerprint;
use pr_core::file_actions::batch::BatchStop;
use pr_core::file_actions::undo::GateToken;
use pr_core::io::physical::PhysicalFileSystem;
use pr_core::library::collections::CollectionStore;
use pr_core::library::json_store::StoreError;
use pr_core::library::meta::{ExifMeta, Stars, XmpMeta};
use pr_core::library::view::Filter;
use pr_core::metadata::{LabelNames, Rating, Replaced, XmpChange};
use pr_core::model::{FileOperationType, RawPairMode};
use pr_core::settings::workspace_settings::{LayoutChoice, WorkspaceSettings};
use pr_core::sync::CancelToken;
use pr_test_support::LogLevel;
use support::main_env::{EnvOptions, MainEnv};
use support::preview_fakes::lock;

const WORKER: &str = "batch-files";
const EDIT_WORKER: &str = "PhotoReviewRs.BatchEdit";
const NAMES: [&str; 5] = ["0.jpg", "1.jpg", "2.jpg", "3.jpg", "4.jpg"];

struct NoStore;

impl WorkspaceStore for NoStore {
    fn save(&self, _value: &WorkspaceSettings) -> io::Result<()> {
        Ok(())
    }
}

/// Writes nothing and records the file names; `unchanged`: every file holds the asked value already.
#[derive(Default)]
struct Writer {
    calls: Mutex<Vec<String>>,
    unchanged: AtomicBool,
}

impl MetadataWriter for Writer {
    fn write(
        &self,
        photo: &str,
        change: &XmpChange,
        _expected: Option<&XmpChange>,
    ) -> Result<Replaced, MetadataFailure> {
        lock(&self.calls).push(MainEnv::leaf(photo));
        if self.unchanged.load(Ordering::SeqCst) {
            return Ok(Replaced::Nothing);
        }
        Ok(Replaced::Value {
            previous: stars(1),
            written: change.clone(),
        })
    }
}

/// Reports no stage, so the progress line stays at "Reading".
#[derive(Default)]
struct Exporter {
    calls: Mutex<Vec<String>>,
    failing: Mutex<Vec<&'static str>>,
    /// The next export says it was canceled, although nobody asked.
    cancel_once: AtomicBool,
}

impl JpegExporter for Exporter {
    fn export(
        &self,
        request: &ExportRequest,
        _cancel: &CancelToken,
        _stage: &dyn Fn(ExportStage),
    ) -> Result<Exported, ExportFailure> {
        let name = MainEnv::leaf(&request.source);
        lock(&self.calls).push(name.clone());
        if self.cancel_once.swap(false, Ordering::SeqCst) {
            return Err(ExportFailure::Canceled);
        }
        if lock(&self.failing).contains(&name.as_str()) {
            return Err(ExportFailure::Write("disk full".to_owned()));
        }
        Ok(Exported {
            path: PathBuf::from("Export").join(name),
            width: 60,
            height: 40,
            bytes: 12,
            preview_only: false,
            levels16: None,
            notes: Vec::new(),
        })
    }
}

struct Edits;

impl EditSource for Edits {
    fn lookup(&self, _photo: &str) -> EditAnswer {
        EditAnswer::Unchanged
    }

    fn reset(&self) {}

    fn open(&self, _photo: &str) -> Result<EditHandle, String> {
        Ok(EditHandle {
            recipe: EditRecipe::default(),
            fingerprint: Fingerprint {
                hash: [0; 32],
                length: 1,
            },
        })
    }

    fn save(&self, _photo: &str, _handle: &EditHandle) -> Result<(), StoreError> {
        Ok(())
    }
}

struct Unrated;

impl MetadataSource for Unrated {
    fn exif(&self, _photo: &str) -> Option<ExifMeta> {
        None
    }

    fn label_names(&self) -> LabelNames {
        LabelNames::default()
    }

    fn xmp(&self, _photo: &str, _names: &LabelNames) -> XmpMeta {
        XmpMeta::default()
    }
}

struct IdleGate;

impl PreloadGate for IdleGate {
    fn wait_idle(&self, _timeout: Duration) -> bool {
        true
    }
}

fn stars(value: u8) -> XmpChange {
    XmpChange::Rating(Rating::new(value).expect("stars"))
}

fn export_sentence(text: ExportText<'_>) -> String {
    feature_texts::english(FeatureText::Export(text))
}

fn set_readonly(path: &Path, readonly: bool) {
    let mut permissions = std::fs::metadata(path).expect("metadata").permissions();
    permissions.set_readonly(readonly);
    std::fs::set_permissions(path, permissions).expect("permissions");
}

struct Rig {
    env: MainEnv,
    writer: Arc<Writer>,
    exporter: Arc<Exporter>,
    folder: String,
    paths: Vec<String>,
}

impl Rig {
    fn new() -> Self {
        Self::with(EnvOptions::default(), &NAMES)
    }

    /// `files` opened on the first, in the grid of the workspace, with every batch command connected.
    fn with(options: EnvOptions, files: &[&str]) -> Self {
        let mut env = MainEnv::with_options(options);
        env.vm.set_workspace_store(
            Arc::new(NoStore),
            WorkspaceSettings {
                layout: LayoutChoice::Workspace,
                ..WorkspaceSettings::default()
            },
        );
        let writer = Arc::new(Writer::default());
        env.vm.set_metadata_writer(writer.clone(), true);
        let collections = env.root.join("data").join("collections.json");
        env.vm.set_collection_store(Arc::new(CollectionStore::new(
            Arc::new(PhysicalFileSystem),
            collections,
        )));
        let exporter = Arc::new(Exporter::default());
        env.vm.set_exporter(exporter.clone());
        env.vm.set_develop(Arc::new(Edits), Arc::new(render_platform_image));
        let (folder, _) = env.images("album", files);
        env.open(&folder);
        env.vm.show_view(WorkspaceView::Grid);
        env.settle();
        let paths = env.vm.catalog().paths().to_vec();
        Self {
            env,
            writer,
            exporter,
            folder,
            paths,
        }
    }

    /// From the current photo to the one at `last` of the first list, without running a job.
    fn select_unsettled(&mut self, last: usize) {
        let epoch = self.env.vm.folder_load_epoch();
        let path = self.paths[last].clone();
        self.env.vm.select_photo(&path, epoch, SelectKind::Range);
    }

    fn select_to(&mut self, last: usize) {
        self.select_unsettled(last);
        self.env.settle();
    }

    fn toggle(&mut self, index: usize) {
        let epoch = self.env.vm.folder_load_epoch();
        let path = self.paths[index].clone();
        self.env.vm.select_photo(&path, epoch, SelectKind::Toggle);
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

    fn press(&mut self, value: u8) {
        self.env
            .vm
            .apply_metadata_command(ReviewCommand::metadata(&stars(value), false).expect("a command"));
    }

    fn paste(&mut self) {
        let epoch = self.env.vm.folder_load_epoch();
        let current = self.paths[0].clone();
        let preset = EditAction::ApplyPreset(PresetValues::default());
        self.env.vm.apply_edit_action(&current, epoch, &preset);
    }

    /// The oldest job of `tag`, and its report.
    fn step(&mut self, tag: &str) {
        assert!(self.env.runner.run_tagged(tag), "a {tag} job");
        self.env.pump();
    }

    fn delete_to_first_file(&mut self) {
        self.env.vm.recycle();
        self.step(WORKER);
        assert_eq!(self.env.runner.count_of(WORKER), 1, "the first file");
    }

    fn export_to_first_photo(&mut self) {
        self.env.vm.export_current();
        self.step(EXPORT_THREAD);
        assert_eq!(self.env.runner.count_of(EXPORT_THREAD), 1, "the first photo");
    }

    fn open_other(&mut self, hold: &str) {
        let (other, _) = self.env.images("other", &["x.jpg"]);
        self.env.vm.open_folder(&other, None).expect("open");
        self.env.settle_holding("the other folder", &[hold], |_| false);
    }

    fn status(&self) -> String {
        self.env.vm.status_text()
    }

    fn error_look(&self) -> bool {
        self.env.vm.overlay_model().status_is_error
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

    fn presented(&self) -> Option<String> {
        self.env.vm.presenter().current_presented_path().map(MainEnv::leaf)
    }

    fn recycled(&self) -> Vec<String> {
        self.env.bin.recycled().iter().map(|path| MainEnv::leaf(path)).collect()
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

// ---- busy before the question ----

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Batch {
    Delete,
    Rating,
    Export,
    Paste,
}

const BATCHES: [Batch; 4] = [Batch::Delete, Batch::Rating, Batch::Export, Batch::Paste];

/// Not here: a batch that runs and a queued command always hold the gate as well, so neither can hold alone;
/// parked keys, a scanning folder and a pending Explorer order leave no selection to act on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Condition {
    Gate,
    ViewPending,
    RatingNotWritten,
    CollectionNotWritten,
    EditNotSaved,
    Exporting,
    FileService,
}

const CONDITIONS: [Condition; 7] = [
    Condition::Gate,
    Condition::ViewPending,
    Condition::RatingNotWritten,
    Condition::CollectionNotWritten,
    Condition::EditNotSaved,
    Condition::Exporting,
    Condition::FileService,
];

/// 0.jpg to 2.jpg selected while `condition` holds. The token keeps the file service busy while it lives.
fn busy_rig(condition: Condition) -> (Rig, Option<GateToken>) {
    let mut rig = Rig::new();
    let mut service_token = None;
    match condition {
        Condition::Gate => {
            rig.select_to(2);
            assert!(rig.env.gate.try_enter());
        }
        Condition::ViewPending => {
            rig.select_to(2);
            rig.env.vm.set_metadata_index(Arc::new(Unrated), Arc::new(IdleGate));
            let five_stars = Filter {
                ratings: vec![Stars::from_value(5)],
                ..Filter::default()
            };
            rig.env.vm.apply_library_view(five_stars, None);
            assert!(rig.env.vm.is_library_view_pending());
        }
        Condition::RatingNotWritten => {
            rig.press(3);
            rig.select_unsettled(2);
        }
        Condition::CollectionNotWritten => {
            rig.env.vm.toggle_quick_collection();
            rig.select_unsettled(2);
        }
        Condition::EditNotSaved => {
            rig.env.vm.toggle_edit_mode();
            rig.env.settle();
            rig.env.vm.edit_adjust(1, false);
            rig.env.vm.show_view(WorkspaceView::Grid);
            rig.select_unsettled(2);
        }
        Condition::Exporting => {
            rig.env.vm.export_current();
            rig.select_unsettled(2);
            assert!(rig.env.vm.is_exporting());
        }
        Condition::FileService => {
            rig.select_to(2);
            service_token = Some(rig.env.service.try_begin().expect("the service is free"));
        }
    }
    assert_eq!(rig.env.vm.selected_count(), 3, "{condition:?}");
    (rig, service_token)
}

#[test]
fn every_busy_condition_alone_refuses_every_batch_before_its_question() {
    for condition in CONDITIONS {
        for batch in BATCHES {
            // Only a file batch asks the file service.
            if condition == Condition::FileService && batch != Batch::Delete {
                continue;
            }
            let what = format!("{batch:?} while {condition:?}");
            let (mut rig, _service_token) = busy_rig(condition);
            let exports = rig.env.runner.count_of(EXPORT_THREAD);
            rig.env.vm.set_status_text("");

            match batch {
                Batch::Delete => {
                    rig.env.vm.recycle();
                }
                Batch::Rating => rig.press(3),
                Batch::Export => {
                    rig.env.vm.export_current();
                }
                Batch::Paste => rig.paste(),
            }

            let expected = if batch == Batch::Export && condition == Condition::Exporting {
                export_sentence(ExportText::Busy)
            } else {
                rig.env.text("core.undo.busy")
            };
            assert_eq!(rig.status(), expected, "{what}");
            assert_eq!(rig.confirmations(), Vec::new(), "{what}");
            assert_eq!(rig.env.runner.count_of(WORKER), 0, "{what}");
            assert_eq!(rig.env.runner.count_of(EDIT_WORKER), 0, "{what}");
            assert_eq!(rig.env.runner.count_of(EXPORT_THREAD), exports, "{what}");
            assert!(lock(&rig.writer.calls).is_empty(), "{what}");
            assert!(rig.recycled().is_empty(), "{what}");
        }
    }
}

#[test]
fn a_dropped_rating_batch_refuses_until_its_end_is_reported() {
    let mut rig = Rig::with_three();
    rig.press(3);
    assert!(rig.env.vm.cancel_batch());
    let busy = rig.env.text("core.undo.busy");

    rig.env.vm.set_status_text("");
    rig.press(4);
    assert_eq!(rig.status(), busy, "rating");
    rig.env.vm.set_status_text("");
    rig.paste();
    assert_eq!(rig.status(), busy, "paste");

    assert_eq!(rig.confirmations().len(), 1);
    rig.env.settle();
    assert!(lock(&rig.writer.calls).is_empty());
}

// ---- busy after the question ----

#[test]
fn what_became_busy_while_the_question_was_open_cancels_every_batch() {
    for batch in BATCHES {
        let mut rig = Rig::with_three();
        let token: Arc<Mutex<Option<GateToken>>> = Arc::default();
        let slot = Arc::clone(&token);
        let service = Arc::clone(&rig.env.service);
        let gate = rig.env.gate.clone();
        // A file batch holds the gate itself: for it the file service is what can become busy.
        *lock(&rig.env.dialog.on_confirm) = Some(Box::new(move || {
            if batch == Batch::Delete {
                *lock(&slot) = service.try_begin();
            } else {
                gate.try_enter();
            }
        }));

        let expected = match batch {
            Batch::Delete => {
                rig.env.vm.recycle();
                rig.step(WORKER);
                batch_texts::list_changed("en")
            }
            Batch::Rating => {
                rig.press(3);
                batch_rating_texts::list_changed("en")
            }
            Batch::Export => {
                rig.env.vm.export_current();
                rig.step(EXPORT_THREAD);
                batch_export_texts::list_changed("en")
            }
            Batch::Paste => {
                rig.paste();
                batch_edit_texts::list_changed("en")
            }
        };

        assert_eq!(rig.confirmations().len(), 1, "{batch:?}");
        assert_eq!(rig.status(), expected, "{batch:?}");
        for tag in [WORKER, EDIT_WORKER, EXPORT_THREAD] {
            assert_eq!(rig.env.runner.count_of(tag), 0, "{batch:?}: {tag}");
        }
        assert!(lock(&rig.writer.calls).is_empty(), "{batch:?}");
        assert_eq!(rig.env.names(), NAMES, "{batch:?}");
    }
}

// ---- reports that do not belong to the batch, Esc before the plan ----

#[test]
fn a_report_of_another_file_batch_is_ignored() {
    let mut rig = Rig::with_three();
    rig.env.vm.recycle();
    rig.env.inbox.send(MainEvent::BatchFiles(BatchFilesEvent::Planned {
        ticket: u64::MAX,
        plan: Err("stale".to_owned()),
    }));
    rig.env.pump();
    assert_ne!(rig.status(), "stale");
    assert!(rig.env.vm.is_file_action_in_progress());

    rig.step(WORKER);
    rig.env.inbox.send(MainEvent::BatchFiles(BatchFilesEvent::Item {
        ticket: u64::MAX,
        index: 0,
        outcome: Err("stale".to_owned()),
    }));
    rig.env.pump();

    assert_eq!(rig.status(), batch_texts::deleting("en", 1, 3));
    rig.env.settle();
    assert_eq!(rig.recycled(), ["0.jpg", "1.jpg", "2.jpg"]);
}

#[test]
fn a_report_of_another_export_is_ignored() {
    let mut rig = Rig::with_three();
    rig.env.vm.export_current();

    rig.env.inbox.send(MainEvent::Export(ExportEvent::Planned {
        id: u64::MAX,
        stats: Ok(Vec::new()),
        options: Some(ExportOptions::default()),
        folder_missing: false,
    }));
    rig.env.pump();

    assert_eq!(rig.errors(), Vec::new());
    assert!(rig.env.vm.is_exporting());
    rig.env.settle();
    assert_eq!(lock(&rig.exporter.calls).len(), 3);
}

#[cfg(windows)]
#[test]
fn a_batch_with_unreadable_export_settings_asks_and_exports_nothing() {
    use std::os::windows::fs::OpenOptionsExt;

    let mut rig = Rig::with_three();
    let file = rig.env.paths.export_file();
    std::fs::create_dir_all(file.parent().expect("folder")).expect("folder");
    std::fs::write(&file, r#"{"version":1}"#).expect("export.json");
    rig.env
        .vm
        .set_export_store(Arc::new(ExportStore::new(Arc::new(PhysicalFileSystem), file.clone())));
    let held = std::fs::OpenOptions::new()
        .read(true)
        .share_mode(0)
        .open(&file)
        .expect("hold the file");

    rig.env.vm.export_current();
    rig.env.settle();
    drop(held);

    assert_eq!(rig.confirmations(), Vec::new());
    assert!(lock(&rig.exporter.calls).is_empty());
    assert!(!rig.env.vm.is_exporting());
    assert_eq!(rig.status(), export_texts::settings_unreadable("en"));
}

#[test]
fn esc_before_the_plan_asks_nothing() {
    let mut rig = Rig::with_three();
    rig.env.vm.recycle();
    assert!(rig.env.vm.cancel_batch());
    rig.env.settle();
    assert_eq!(rig.confirmations(), Vec::new(), "delete");
    assert!(!rig.env.vm.is_file_action_in_progress());

    rig.env.vm.export_current();
    assert!(rig.env.vm.cancel_export());
    rig.env.settle();
    assert_eq!(rig.confirmations(), Vec::new(), "export");
    assert_eq!(rig.status(), export_sentence(ExportText::Canceled));
}

// ---- window close ----

#[test]
fn a_closed_window_starts_no_further_file() {
    let mut rig = Rig::with_three();
    rig.delete_to_first_file();

    rig.env.vm.close_session();
    rig.env.runner.run_all();
    rig.env.pump();

    assert_eq!(rig.recycled(), ["0.jpg"]);
    assert_eq!(rig.pending_undo(), Some(1));
    assert!(!rig.env.vm.is_file_action_in_progress());
}

#[test]
fn a_closed_window_leaves_no_restore_session_open() {
    for first_restore_ran in [true, false] {
        let mut rig = Rig::with_three();
        rig.delete();
        rig.env.bin.restore_sessions.store(true, Ordering::SeqCst);
        rig.env.vm.undo();
        if first_restore_ran {
            assert!(rig.env.runner.run_tagged(WORKER), "the first restore");
            assert_eq!(rig.env.bin.sessions_open(), 1);
        }

        rig.env.vm.close_session();
        if !first_restore_ran {
            // Closed while the job still waits: the worker ends the session it opens.
            assert!(rig.env.runner.run_tagged(WORKER), "the first restore");
        }

        assert_eq!(rig.env.bin.sessions_open(), 0, "{first_restore_ran}");
        rig.env.runner.run_all();
        rig.env.pump();
        assert_eq!(rig.env.bin.restore_calls(), 1, "{first_restore_ran}");
        assert_eq!(rig.pending_undo(), Some(2), "{first_restore_ran}");
        assert_eq!(rig.env.bin.sessions_open(), 0, "{first_restore_ran}");
    }
}

#[test]
fn a_deferred_close_waits_for_the_restore_under_way_only() {
    let mut rig = Rig::with_three();
    rig.delete();
    rig.env.bin.restore_sessions.store(true, Ordering::SeqCst);
    rig.env.vm.undo();
    let closed = Arc::new(AtomicBool::new(false));
    let flag = Arc::clone(&closed);

    assert!(rig.env.vm.defer_close_for_file_action());
    rig.env.vm.show_close_deferred_status();
    assert!(
        !rig.env
            .vm
            .when_file_action_idle(Box::new(move || flag.store(true, Ordering::SeqCst)))
    );
    rig.env.settle();

    assert!(closed.load(Ordering::SeqCst));
    assert_eq!(rig.env.bin.restore_calls(), 1);
    assert_eq!(rig.env.bin.sessions_open(), 0);
    assert_eq!(rig.pending_undo(), Some(2));
}

#[test]
fn a_close_during_an_export_shows_no_dialog_for_what_failed() {
    let mut rig = Rig::with_three();
    lock(&rig.exporter.failing).push("0.jpg");
    rig.export_to_first_photo();
    assert!(rig.env.runner.run_tagged(EXPORT_THREAD), "the first photo");

    assert!(rig.env.vm.defer_close_for_file_action());
    rig.env.settle();

    assert_eq!(rig.errors(), Vec::new());
}

// ---- progress lines and titles ----

#[test]
fn a_delete_and_its_undo_say_which_file_they_are_on() {
    let mut rig = Rig::with_three();

    rig.delete_to_first_file();
    assert_eq!(rig.status(), batch_texts::deleting("en", 1, 3));
    rig.step(WORKER);
    assert_eq!(rig.status(), batch_texts::deleting("en", 2, 3));
    rig.env.settle();

    rig.env.vm.undo();
    assert_eq!(rig.status(), batch_texts::restoring("en", 1, 3));
    rig.step(WORKER);
    assert_eq!(rig.status(), batch_texts::restoring("en", 2, 3));
    rig.env.settle();

    let titles: Vec<String> = rig.confirmations().into_iter().map(|(title, _)| title).collect();
    assert_eq!(titles, [batch_texts::delete_title("en"), batch_texts::undo_title("en")]);
}

#[test]
fn a_move_says_which_file_it_is_on_and_its_undo_has_its_own_title() {
    let mut rig = Rig::with_three();
    let target = rig.env.folder("target");
    *lock(&rig.env.picker.answer) = Some(target);

    rig.env.vm.move_to_folder(false);
    rig.step(WORKER);
    assert_eq!(
        rig.status(),
        batch_texts::transferring("en", FileOperationType::Move, 1, 3)
    );
    rig.env.settle();
    rig.undo();

    assert_eq!(rig.confirmations()[1].0, batch_texts::undo_move_title("en"));
    assert_eq!(rig.env.names(), NAMES);
}

#[test]
fn an_export_says_which_photo_it_is_on() {
    let mut rig = Rig::with_three();
    let line = |at, file| batch_export_texts::progress("en", at, 3, &export_sentence(ExportText::Reading { file }));

    rig.env.vm.export_current();
    assert_eq!(rig.status(), batch_export_texts::preparing("en"));
    rig.step(EXPORT_THREAD);
    assert_eq!(rig.status(), line(1, "0.jpg"));
    rig.step(EXPORT_THREAD);
    assert_eq!(rig.status(), line(2, "1.jpg"));
}

#[test]
fn a_rating_and_its_undo_count_the_photos_they_write() {
    let mut rig = Rig::with_three();

    rig.press(3);
    assert_eq!(rig.status(), batch_rating_texts::writing("en", 3));
    rig.env.settle();

    rig.env.vm.undo();
    assert_eq!(rig.status(), batch_rating_texts::writing("en", 3));
}

// ---- how a delete ends ----

#[test]
fn esc_after_the_last_file_leaves_nothing_out_and_says_no_stop() {
    let mut rig = Rig::with_three();
    rig.delete_to_first_file();
    rig.step(WORKER);
    rig.step(WORKER);
    assert!(rig.env.runner.run_tagged(WORKER), "the last file");

    assert!(rig.env.vm.cancel_batch());
    rig.env.settle();

    assert_eq!(rig.status(), batch_texts::delete_summary("en", 3, 0, 0));
    assert!(!rig.error_look());
}

#[test]
fn a_delete_stopped_by_esc_is_not_a_failure_but_a_busy_service_is() {
    for (stop, not_done) in [(BatchStop::Cancelled, 2), (BatchStop::Busy, 3)] {
        let mut rig = Rig::with_three();
        rig.delete_to_first_file();
        let mut token = None;
        if stop == BatchStop::Busy {
            token = rig.env.service.try_begin();
        } else {
            assert!(rig.env.vm.cancel_batch());
        }

        rig.env.settle();

        assert_eq!(
            rig.status(),
            format!(
                "{} {}",
                batch_texts::delete_summary("en", 3 - not_done, 0, not_done),
                batch_texts::stop_reason("en", stop)
            ),
            "{stop:?}"
        );
        assert_eq!(rig.error_look(), stop == BatchStop::Busy, "{stop:?}");
        drop(token);
    }
}

#[test]
fn only_the_file_that_failed_is_logged() {
    let mut rig = Rig::with_three();
    rig.env.bin.fail_for(&rig.paths[1]);

    rig.delete();

    let failed: Vec<String> = rig
        .env
        .log
        .entries()
        .into_iter()
        .filter(|(level, line)| *level == LogLevel::Error && line.starts_with("Batch action on "))
        .map(|(_, line)| line)
        .collect();
    assert_eq!(failed.len(), 1, "{failed:?}");
    assert!(failed[0].contains(&rig.paths[1]), "{failed:?}");
    assert!(rig.error_look());
}

#[test]
fn a_journal_line_lost_by_a_batch_raises_the_warning() {
    let mut rig = Rig::with_three();
    let journal = rig.env.paths.journal_file.clone();
    let locked = journal.clone();
    *lock(&rig.env.bin.on_send) = Some(Box::new(move || set_readonly(&locked, true)));

    rig.delete();
    set_readonly(&journal, false);

    let warning = rig.env.text(pr_l10n::keys::STATUS_ACTION_JOURNAL_NOT_SAVED);
    assert!(rig.status().contains(&warning), "{}", rig.status());
    assert!(
        rig.env
            .log
            .contains(LogLevel::Error, "its journal entry could not be saved")
    );
    assert_eq!(rig.recycled(), ["0.jpg"]);
}

#[test]
fn a_batch_of_files_that_all_vanished_lists_nothing_again() {
    let mut rig = Rig::with_three();
    rig.delete_to_first_file();
    for path in &rig.paths[..3] {
        std::fs::remove_file(path).expect("remove");
    }
    rig.step(WORKER);
    rig.step(WORKER);
    rig.env.settle_holding("the next photo", &[WORKER], |_| false);
    assert!(rig.env.runner.run_tagged(WORKER), "the last file");

    let changes = rig.env.pump();

    assert!(!changes.catalog_changed, "the list did not change again");
    assert_eq!(rig.env.names(), ["3.jpg", "4.jpg"]);
    assert_eq!(rig.status(), batch_texts::delete_summary("en", 0, 3, 0));
}

#[test]
fn a_batch_that_deleted_nothing_keeps_the_undo_of_the_one_before() {
    let mut rig = Rig::new();
    rig.select_to(1);
    rig.delete();
    rig.select_to(3);
    assert_eq!(rig.selected(), ["2.jpg", "3.jpg"]);
    rig.env.bin.fail_for(&rig.paths[2]);
    rig.env.bin.fail_for(&rig.paths[3]);
    rig.delete();
    assert_eq!(rig.env.names(), ["2.jpg", "3.jpg", "4.jpg"]);

    rig.undo();
    assert_eq!(rig.status(), batch_texts::nothing_to_undo("en"));
    rig.undo();

    assert_eq!(rig.env.names(), NAMES);
}

#[test]
fn deleting_every_photo_empties_the_screen_and_the_undo_fills_it_again() {
    let mut rig = Rig::new();
    rig.env.vm.select_all_shown();
    rig.env.settle();

    rig.delete();
    assert_eq!(rig.presented(), None);

    rig.undo();
    assert_eq!(rig.env.names(), NAMES);
    assert_eq!(rig.presented(), Some(rig.current()));
}

#[test]
fn an_undo_in_place_neither_presents_the_shown_photo_again_nor_reads_the_folder() {
    let mut rig = Rig::with_three();
    rig.delete();
    let presented = lock(&rig.env.sink_seen).presented.len();

    rig.env.vm.undo();
    rig.env.settle_holding("no folder is read", &["Scan"], |_| false);

    assert_eq!(rig.env.runner.count_of("Scan"), 0);
    assert_eq!(lock(&rig.env.sink_seen).presented.len(), presented);
    assert_eq!(rig.env.names(), NAMES);
    assert!(!rig.error_look(), "a whole Undo is not a failure");
}

#[test]
fn a_folder_is_remembered_only_when_a_photo_went_to_a_picked_one() {
    let mut rig = Rig::with_three();
    let target = rig.env.folder("target");
    *lock(&rig.env.picker.answer) = Some(target.clone());
    rig.env.vm.move_to_folder(false);
    rig.step(WORKER);
    for name in &NAMES[..3] {
        std::fs::write(Path::new(&target).join(name), b"taken").expect("write");
    }
    rig.env.settle();
    assert_eq!(rig.env.names(), NAMES, "nothing went");
    assert_eq!(rig.env.store.current().last_move_to_folder, None);

    let mut rig = Rig::with_three();
    // The configured Move to "Sorted".
    rig.env.vm.run_action(0);
    rig.env.settle();
    assert_eq!(rig.env.names(), ["3.jpg", "4.jpg"]);
    assert!(Path::new(&rig.folder).join("Sorted").join("0.jpg").exists());
    assert_eq!(rig.env.store.current().last_move_to_folder, None);
}

// ---- an Undo step that does not go ----

#[test]
fn a_refused_restore_ends_that_ctrl_z_and_keeps_all_of_it_on_offer() {
    let mut rig = Rig::with_three();
    rig.delete();
    let token = rig.env.service.try_begin().expect("the service is free");

    rig.env.vm.undo();
    rig.step(WORKER);

    assert_eq!(rig.env.runner.count_of(WORKER), 0, "no further file");
    assert_eq!(rig.pending_undo(), Some(3));
    assert_eq!(rig.status(), batch_texts::undo_summary("en", 0, 3));
    assert!(rig.error_look());
    assert_eq!(rig.errors().len(), 1);
    drop(token);
    rig.undo();
    assert_eq!(rig.env.names(), NAMES);
}

/// The file of 1.jpg is gone from the fake bin, so its restore fails.
fn lose_from_the_bin(rig: &Rig) {
    std::fs::remove_file(rig.env.root.join("bin").join("1_1.jpg")).expect("the binned file");
}

#[test]
fn a_failed_restore_is_named_counted_and_not_listed() {
    let mut rig = Rig::with_three();
    rig.delete();
    lose_from_the_bin(&rig);

    rig.env.vm.undo();
    for _ in 0..3 {
        rig.step(WORKER);
    }

    assert_eq!(rig.env.runner.count_of(WORKER), 0, "each file is tried once");
    rig.env.settle();
    assert_eq!(rig.env.bin.restore_calls(), 3);
    assert_eq!(rig.env.names(), ["0.jpg", "2.jpg", "3.jpg", "4.jpg"]);
    assert_eq!(rig.status(), batch_texts::undo_summary("en", 2, 3));
    assert!(rig.error_look());
    let errors = rig.errors();
    assert_eq!(errors.len(), 1, "one dialog");
    assert_eq!(errors[0].0, batch_texts::undo_title("en"));
    assert!(errors[0].1.contains("1.jpg"), "{errors:?}");
}

#[test]
fn an_undo_stopped_by_esc_is_shown_as_incomplete() {
    let mut rig = Rig::with_three();
    rig.delete();
    rig.env.vm.undo();

    assert!(rig.env.vm.cancel_batch());
    rig.env.settle();

    assert_eq!(rig.status(), batch_texts::undo_summary("en", 1, 3));
    assert!(rig.error_look());
}

#[test]
fn a_rating_after_a_stopped_undo_is_newer_than_the_batch() {
    let mut rig = Rig::with_three();
    rig.delete();
    rig.env.vm.undo();
    assert!(rig.env.vm.cancel_batch());
    rig.env.settle();
    rig.press(3);
    rig.env.settle();
    assert_eq!(rig.env.vm.selected_count(), 0);

    rig.undo();

    assert_eq!(lock(&rig.writer.calls).len(), 2, "the rating and its Undo");
    assert_eq!(rig.env.bin.restore_calls(), 1);
}

#[test]
fn an_undo_that_reads_the_folder_again_reports_only_what_is_missing() {
    for lost in [false, true] {
        let mut rig = Rig::with_three();
        rig.delete();
        let (other, _) = rig.env.images("other", &["x.jpg"]);
        rig.env.open(&other);
        if lost {
            lose_from_the_bin(&rig);
        }

        rig.undo();

        let summary = batch_texts::undo_summary("en", if lost { 2 } else { 3 }, 3);
        assert_eq!(rig.status() == summary, lost, "{}", rig.status());
        assert_eq!(rig.error_look(), lost);
        assert!(!rig.env.vm.is_file_action_in_progress());
    }
}

#[test]
fn another_folder_at_the_last_restore_is_not_given_as_a_reason() {
    let mut rig = Rig::with_three();
    rig.delete();
    rig.env.vm.undo();
    rig.step(WORKER);
    rig.step(WORKER);
    rig.open_other(WORKER);

    rig.env.settle();

    assert_eq!(rig.env.bin.restore_calls(), 3);
    assert_eq!(rig.status(), batch_texts::undo_summary("en", 3, 3));
}

// ---- rating: what is written and counted ----

fn separate_pair() -> Rig {
    let options = EnvOptions {
        settings: Box::new(|settings| {
            settings.raw_support_enabled = true;
            settings.raw_pair_mode = RawPairMode::Separate;
        }),
        ..EnvOptions::default()
    };
    Rig::with(options, &["a.cr3", "a.jpg", "b.jpg"])
}

#[test]
fn a_raw_and_a_jpeg_with_one_sidecar_are_written_once() {
    let mut rig = separate_pair();
    rig.env.vm.select_all_shown();
    rig.env.settle();

    rig.press(3);
    rig.env.settle();

    assert_eq!(*lock(&rig.writer.calls), ["a.cr3", "b.jpg"]);
}

#[test]
fn the_undo_of_an_older_batch_does_not_count_by_a_newer_one() {
    let mut rig = separate_pair();
    rig.toggle(2);
    rig.env.settle();
    rig.press(3);
    rig.env.settle();
    rig.env.vm.apply_workspace_command(ReviewCommand::WORKSPACE_ESCAPE);
    // A newer batch over the RAW and its JPEG that changes nothing.
    rig.toggle(1);
    rig.env.settle();
    rig.writer.unchanged.store(true, Ordering::SeqCst);
    rig.press(5);
    rig.env.settle();

    rig.undo();
    assert_eq!(rig.status(), batch_texts::nothing_to_undo("en"));
    rig.undo();

    assert_eq!(
        rig.confirmations().last().map(|(_, question)| question.clone()),
        Some(batch_rating_texts::confirm_undo("en", 2, 0))
    );
}

// ---- export: how it ends ----

#[test]
fn a_canceled_photo_ends_the_export_without_esc() {
    let mut rig = Rig::with_three();
    rig.exporter.cancel_once.store(true, Ordering::SeqCst);

    rig.env.vm.export_current();
    rig.env.settle();

    assert_eq!(*lock(&rig.exporter.calls), ["0.jpg"]);
    assert_eq!(
        rig.status(),
        format!(
            "{} {}",
            batch_export_texts::summary("en", 0, 0, 3),
            batch_texts::stop_reason("en", BatchStop::Cancelled)
        )
    );
}

#[test]
fn esc_after_a_photo_was_written_starts_no_further_one() {
    let mut rig = Rig::with_three();
    rig.export_to_first_photo();
    assert!(rig.env.runner.run_tagged(EXPORT_THREAD), "the first photo");

    assert!(rig.env.vm.cancel_export());
    rig.env.pump();

    assert_eq!(rig.env.runner.count_of(EXPORT_THREAD), 0);
    assert!(!rig.env.vm.is_exporting());
    assert_eq!(
        rig.status(),
        format!(
            "{} {}",
            batch_export_texts::summary("en", 1, 0, 2),
            batch_texts::stop_reason("en", BatchStop::Cancelled)
        )
    );
    assert!(!rig.error_look());
}

#[test]
fn esc_after_the_last_photo_leaves_nothing_out_of_the_export() {
    let mut rig = Rig::with_three();
    rig.export_to_first_photo();
    rig.step(EXPORT_THREAD);
    rig.step(EXPORT_THREAD);
    assert!(rig.env.runner.run_tagged(EXPORT_THREAD), "the last photo");

    assert!(rig.env.vm.cancel_export());
    rig.env.settle();

    assert_eq!(rig.status(), batch_export_texts::summary("en", 3, 0, 0));
    assert!(!rig.error_look());
}

#[test]
fn the_report_of_an_export_does_not_replace_the_status_of_a_folder_opened_since() {
    let mut rig = Rig::with_three();
    rig.export_to_first_photo();
    rig.open_other(EXPORT_THREAD);
    rig.env.vm.set_status_text("kept");

    rig.env.settle();

    assert!(!rig.env.vm.is_exporting());
    assert_eq!(rig.status(), "kept");
}

#[test]
fn one_failed_photo_is_reported_as_a_failure_and_the_set_stays_whole() {
    let mut rig = Rig::with_three();
    lock(&rig.exporter.failing).push("1.jpg");

    rig.env.vm.export_current();
    rig.env.settle();

    assert_eq!(rig.status(), batch_export_texts::summary("en", 2, 1, 0));
    assert!(rig.error_look());
    assert_eq!(rig.selected(), ["0.jpg", "1.jpg", "2.jpg"]);
    assert_eq!(rig.current(), "0.jpg");
}

#[test]
fn a_set_changed_during_an_export_is_not_replaced_by_the_failed_photos() {
    let mut rig = Rig::with_three();
    lock(&rig.exporter.failing).extend(["0.jpg", "1.jpg"]);
    rig.export_to_first_photo();
    rig.toggle(3);

    rig.env.settle();

    assert_eq!(rig.selected(), ["0.jpg", "1.jpg", "2.jpg", "3.jpg"]);
}
