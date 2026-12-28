//! The export options dialog opened from `MainViewModel` (`docs/LIGHTROOM-PLAN.md`, E7): what it is asked, what is kept
//! of its answer and what is exported after it. A scripted dialog, a fake exporter and `export.json` under a `TempRoot`.
//! Rust-only, no C# counterpart.

use crate::support;

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use pr_app::coordinators::export::{
    EXPORT_SETTINGS_THREAD, EXPORT_THREAD, ExportFailure, ExportOptions, ExportRequest, ExportStage, Exported,
    JpegExporter, Upscale,
};
use pr_app::localization::export_texts;
use pr_app::localization::feature_texts::{self, ExportText, FeatureText};
use pr_app::menus::export::ExportMenuAction;
use pr_app::viewmodels::main::{SelectKind, WorkspaceStore};
use pr_app::workspace::layout::WorkspaceView;
use pr_core::edit::export_format::ExportFormat;
use pr_core::edit::export_settings::{
    ExportChanges, ExportDialogResult, ExportPreset, ExportPresetChange, ExportStore, Watermark, WatermarkAnchor,
    WatermarkSource,
};
use pr_core::io::physical::PhysicalFileSystem;
use pr_core::settings::workspace_settings::{LayoutChoice, WorkspaceSettings};
use pr_core::sync::CancelToken;
use support::main_env::MainEnv;
use support::preview_fakes::lock;

#[derive(Default)]
struct Exporter {
    requests: Mutex<Vec<ExportRequest>>,
}

impl JpegExporter for Exporter {
    fn export(
        &self,
        request: &ExportRequest,
        _cancel: &CancelToken,
        _stage: &dyn Fn(ExportStage),
    ) -> Result<Exported, ExportFailure> {
        lock(&self.requests).push(request.clone());
        Ok(Exported {
            path: PathBuf::from("Export").join("out.jpg"),
            width: 10,
            height: 10,
            bytes: 1,
            preview_only: false,
            levels16: None,
            notes: Vec::new(),
        })
    }
}

struct NoStore;

impl WorkspaceStore for NoStore {
    fn save(&self, _value: &WorkspaceSettings) -> std::io::Result<()> {
        Ok(())
    }
}

fn store_at(file: &Path) -> Arc<ExportStore> {
    Arc::new(ExportStore::new(Arc::new(PhysicalFileSystem), file.to_path_buf()))
}

fn quality(quality: i32) -> ExportOptions {
    ExportOptions {
        quality,
        ..ExportOptions::default()
    }
}

fn answer(options: ExportOptions, run: bool, preset_changes: Vec<ExportPresetChange>) -> ExportDialogResult {
    ExportDialogResult {
        options,
        run,
        preset_changes,
    }
}

fn save(name: &str, options: ExportOptions) -> ExportPresetChange {
    ExportPresetChange::Save {
        name: name.to_owned(),
        options,
        replacing: None,
    }
}

fn mark() -> Arc<Watermark> {
    Arc::new(Watermark {
        source: WatermarkSource::Text {
            text: "Me".to_owned(),
            white: true,
            shadow: true,
        },
        anchor: WatermarkAnchor::BottomRight,
        size: 4,
        opacity: 60,
        margin: 3,
    })
}

fn not_run() -> String {
    feature_texts::english(FeatureText::ActionNotRun)
}

struct Rig {
    env: MainEnv,
    exporter: Arc<Exporter>,
}

impl Rig {
    /// Three photos opened on the first, with `export.json` of the environment; `seed` fills it first. The read of the
    /// file is not run yet.
    fn unread(seed: impl FnOnce(&Path)) -> Self {
        let mut env = MainEnv::new();
        let file = env.paths.export_file();
        seed(&file);
        env.vm.set_export_store(store_at(&file));
        env.vm.set_workspace_store(
            Arc::new(NoStore),
            WorkspaceSettings {
                layout: LayoutChoice::Workspace,
                ..WorkspaceSettings::default()
            },
        );
        let exporter = Arc::new(Exporter::default());
        env.vm.set_exporter(exporter.clone());
        let (folder, _) = env.images("album", &["1.jpg", "2.jpg", "3.jpg"]);
        env.vm
            .open_folder(&folder, None)
            .unwrap_or_else(|error| panic!("open {folder}: {error}"));
        Self { env, exporter }
    }

    fn with(seed: impl FnOnce(&Path)) -> Self {
        let mut rig = Self::unread(seed);
        rig.env.settle();
        rig
    }

    fn new() -> Self {
        Self::with(|_| {})
    }

    fn file(&self) -> PathBuf {
        self.env.paths.export_file()
    }

    fn answer(&self, result: ExportDialogResult) {
        *lock(&self.env.dialog.export_answer) = Some(result);
    }

    fn open_dialog(&mut self) {
        self.env.vm.export_with_options();
        self.env.settle();
    }

    fn scopes(&self) -> Vec<String> {
        lock(&self.env.dialog.export_requests)
            .iter()
            .map(|request| request.scope.clone())
            .collect()
    }

    fn exported(&self) -> Vec<String> {
        lock(&self.exporter.requests)
            .iter()
            .map(|request| MainEnv::leaf(&request.source))
            .collect()
    }

    fn options(&self) -> ExportOptions {
        self.env.vm.export_menu_state().expect("an export menu").options
    }

    fn select_to(&mut self, last: usize) {
        self.env.vm.show_view(WorkspaceView::Grid);
        self.env.settle();
        let epoch = self.env.vm.folder_load_epoch();
        let path = self.env.vm.catalog().paths()[last].clone();
        self.env.vm.select_photo(&path, epoch, SelectKind::Range);
        self.env.settle();
    }
}

#[test]
fn export_in_the_dialog_keeps_the_options_and_exports_the_photo() {
    let mut rig = Rig::new();
    rig.answer(answer(quality(75), true, Vec::new()));

    rig.open_dialog();

    assert_eq!(rig.scopes(), ["1 photo: 1.jpg"]);
    assert_eq!(rig.exported(), ["1.jpg"]);
    assert_eq!(lock(&rig.exporter.requests)[0].options, quality(75));
    assert_eq!(store_at(&rig.file()).load().expect("load").last, quality(75));
}

#[test]
fn save_settings_keeps_the_options_over_a_restart_and_exports_nothing() {
    let mut rig = Rig::new();
    rig.answer(answer(quality(75), false, Vec::new()));

    rig.open_dialog();

    assert!(rig.exported().is_empty());
    let file = rig.file();
    let mut next = MainEnv::new();
    next.vm.set_export_store(store_at(&file));
    next.vm.set_exporter(rig.exporter.clone());
    let (folder, _) = next.images("album", &["1.jpg"]);
    next.open(&folder);
    assert_eq!(next.vm.export_menu_state().expect("menu").options, quality(75));
}

#[test]
fn cancel_changes_nothing() {
    let mut rig = Rig::new();

    rig.open_dialog();

    assert_eq!(rig.scopes().len(), 1);
    assert!(rig.exported().is_empty());
    assert!(!rig.file().exists());
}

#[test]
fn the_menu_entry_opens_the_dialog() {
    let mut rig = Rig::new();

    rig.env.vm.apply_export_action(ExportMenuAction::Options);

    assert_eq!(rig.scopes(), ["1 photo: 1.jpg"]);
}

#[test]
fn a_selection_is_exported_after_its_question_which_names_the_format() {
    let mut rig = Rig::new();
    rig.select_to(2);
    let tiff = ExportOptions {
        format: ExportFormat::Tiff8,
        ..ExportOptions::default()
    };
    rig.answer(answer(tiff, true, Vec::new()));

    rig.open_dialog();

    assert_eq!(rig.scopes(), ["3 photos"]);
    let questions = lock(&rig.env.dialog.confirmations).clone();
    assert_eq!(questions.len(), 1);
    assert!(questions[0].1.contains("TIFF"), "{}", questions[0].1);
    assert_eq!(rig.exported(), ["1.jpg", "2.jpg", "3.jpg"]);
}

#[test]
fn save_settings_and_cancel_of_a_selection_export_nothing() {
    for result in [Some(answer(quality(75), false, Vec::new())), None] {
        let mut rig = Rig::new();
        rig.select_to(2);
        *lock(&rig.env.dialog.export_answer) = result;

        rig.open_dialog();

        assert_eq!(rig.scopes(), ["3 photos"]);
        assert!(lock(&rig.env.dialog.confirmations).is_empty());
        assert!(rig.exported().is_empty());
    }
}

#[test]
fn another_photo_folder_or_selection_after_the_dialog_keeps_the_options_only() {
    type Change = fn(&mut Rig);
    let photo: (bool, Change) = (false, |rig| {
        rig.env.vm.next();
        rig.env.settle();
    });
    let folder: (bool, Change) = (false, |rig| {
        let (other, _) = rig.env.images("other", &["1.jpg"]);
        rig.env.open(&other);
    });
    let selection: (bool, Change) = (true, |rig| rig.select_to(1));
    for (selected, change) in [photo, folder, selection] {
        let mut rig = Rig::new();
        if selected {
            rig.select_to(2);
        }
        let (_, asked) = rig.env.vm.begin_export_options();
        let asked = asked.expect("a dialog");

        change(&mut rig);
        rig.env
            .vm
            .finish_export_options(asked, Some(answer(quality(75), true, Vec::new())));

        assert_eq!(rig.env.vm.status_text(), not_run(), "selection: {selected}");
        rig.env.settle();
        assert!(rig.exported().is_empty());
        assert_eq!(rig.options(), quality(75));
    }
}

#[test]
fn a_running_export_refuses_the_dialog() {
    let mut rig = Rig::new();
    rig.env.vm.export_current();

    rig.env.vm.export_with_options();

    assert!(rig.scopes().is_empty());
    assert_eq!(
        rig.env.vm.status_text(),
        feature_texts::english(FeatureText::Export(ExportText::Busy))
    );
}

#[test]
fn the_dialog_does_not_open_before_the_stored_options_are_read() {
    let changes = ExportChanges {
        format: Some(ExportFormat::Tiff16),
        ..ExportChanges::default()
    };
    let mut rig = Rig::unread(|file| store_at(file).remember(changes).expect("seed"));
    rig.env
        .settle_holding("the settings to stay unread", &[EXPORT_SETTINGS_THREAD], |_| false);

    rig.env.vm.export_with_options();
    assert!(rig.scopes().is_empty());

    rig.env.settle();
    rig.open_dialog();
    let shown = lock(&rig.env.dialog.export_requests).clone();
    assert_eq!(shown.len(), 1);
    assert_eq!(shown[0].options.format, ExportFormat::Tiff16);
}

#[cfg(windows)]
#[test]
fn settings_that_could_not_be_read_are_read_again_before_the_dialog_opens() {
    use std::os::windows::fs::OpenOptionsExt;

    let mut rig = Rig::unread(|file| {
        store_at(file)
            .save_preset("Web", quality(75), None)
            .map(drop)
            .expect("seed")
    });
    let held = std::fs::OpenOptions::new()
        .read(true)
        .share_mode(0)
        .open(rig.file())
        .expect("hold the file");
    rig.env.settle();

    rig.env.vm.export_with_options();
    assert!(rig.scopes().is_empty());
    assert_eq!(rig.env.vm.status_text(), export_texts::settings_unreadable("en"));

    drop(held);
    rig.env.settle();
    rig.open_dialog();
    let shown = lock(&rig.env.dialog.export_requests).clone();
    assert_eq!(shown.len(), 1);
    assert_eq!(shown[0].presets.len(), 1);
}

#[test]
fn no_dialog_opens_over_a_window_that_waits_to_close() {
    let mut rig = Rig::new();
    rig.env.vm.apply_export_action(ExportMenuAction::Quality(75));
    assert!(rig.env.vm.defer_close_for_file_action());

    rig.env.vm.export_with_options();

    assert!(rig.scopes().is_empty());
}

#[test]
fn preset_changes_are_stored_in_their_order_and_a_close_waits_for_them() {
    let mut rig = Rig::new();
    let changes = vec![
        save("A", quality(60)),
        ExportPresetChange::Delete { name: "A".to_owned() },
        save("B", quality(70)),
    ];
    rig.answer(answer(ExportOptions::default(), false, changes));

    rig.env.vm.export_with_options();
    assert_eq!(rig.env.runner.count_of(EXPORT_SETTINGS_THREAD), 1);
    assert!(rig.env.vm.defer_close_for_file_action());
    let ran = Arc::new(AtomicBool::new(false));
    let flag = Arc::clone(&ran);
    assert!(
        !rig.env
            .vm
            .when_file_action_idle(Box::new(move || flag.store(true, Ordering::SeqCst)))
    );
    rig.env.settle();

    assert!(ran.load(Ordering::SeqCst));
    let expected = [ExportPreset {
        name: "B".to_owned(),
        options: quality(70),
    }];
    assert_eq!(store_at(&rig.file()).load().expect("load").presets, expected);
    assert_eq!(rig.env.vm.export_menu_state().expect("menu").presets, expected);
    assert_eq!(rig.env.runner.count_of(EXPORT_THREAD), 0);
}

#[test]
fn a_preset_another_window_stored_meanwhile_is_not_replaced_and_it_is_told() {
    let mut rig = Rig::new();
    store_at(&rig.file())
        .save_preset("Web", quality(80), None)
        .expect("another window");
    rig.answer(answer(ExportOptions::default(), false, vec![save("Web", quality(60))]));

    rig.open_dialog();

    assert_eq!(rig.env.vm.status_text(), export_texts::preset_name_taken("en", "Web"));
    let presets = rig.env.vm.export_menu_state().expect("menu").presets;
    assert_eq!(presets.len(), 1);
    assert_eq!(presets[0].options, quality(80));
}

#[test]
fn a_store_that_cannot_take_a_preset_is_told_and_left_as_it_is() {
    let mut rig = Rig::with(|file| {
        std::fs::create_dir_all(file.parent().expect("folder")).expect("folder");
        std::fs::write(file, "not json").expect("a damaged export.json");
    });
    rig.answer(answer(ExportOptions::default(), false, vec![save("Web", quality(60))]));

    rig.open_dialog();

    assert_eq!(rig.env.vm.status_text(), export_texts::presets_not_saved("en"));
    assert_eq!(std::fs::read_to_string(rig.file()).expect("file"), "not json");
    assert!(rig.env.vm.export_menu_state().expect("menu").presets.is_empty());
}

#[test]
fn a_preset_that_could_not_be_deleted_stays_in_the_menu() {
    let mut rig = Rig::with(|file| {
        store_at(file)
            .save_preset("Web", quality(75), None)
            .map(drop)
            .expect("seed")
    });
    std::fs::write(rig.file(), "not json").expect("damage export.json");
    let delete = ExportPresetChange::Delete { name: "Web".to_owned() };
    rig.answer(answer(ExportOptions::default(), false, vec![delete]));

    rig.open_dialog();

    assert_eq!(rig.env.vm.status_text(), export_texts::presets_not_saved("en"));
    let presets = rig.env.vm.export_menu_state().expect("menu").presets;
    assert_eq!(presets.len(), 1);
    assert_eq!(presets[0].name, "Web");
}

#[test]
fn the_watermark_entry_switches_the_stored_watermark_off_and_on_again() {
    let changes = ExportChanges {
        watermark: Some(Some(mark())),
        ..ExportChanges::default()
    };
    let mut rig = Rig::with(|file| store_at(file).remember(changes).expect("seed"));
    assert_eq!(rig.options().watermark, Some(mark()));

    rig.env.vm.apply_export_action(ExportMenuAction::Watermark);
    rig.env.settle();

    assert_eq!(rig.options().watermark, None);
    assert!(rig.env.vm.export_menu_state().expect("menu").watermark_set_up);
    assert_eq!(store_at(&rig.file()).load().expect("load").last.watermark, None);

    // A new window still has it.
    let file = rig.file();
    let mut next = MainEnv::new();
    next.vm.set_export_store(store_at(&file));
    next.vm.set_exporter(rig.exporter.clone());
    let (folder, _) = next.images("album", &["1.jpg"]);
    next.open(&folder);
    next.vm.apply_export_action(ExportMenuAction::Watermark);
    next.settle();

    assert_eq!(store_at(&file).load().expect("load").last.watermark, Some(mark()));
}

#[test]
fn without_a_watermark_set_up_the_entry_does_nothing() {
    let mut rig = Rig::new();

    rig.env.vm.apply_export_action(ExportMenuAction::Watermark);
    rig.env.settle();

    assert!(!rig.env.vm.export_menu_state().expect("menu").watermark_set_up);
    assert!(!rig.file().exists());
}

struct Installed;

impl JpegExporter for Installed {
    fn export(
        &self,
        _request: &ExportRequest,
        _cancel: &CancelToken,
        _stage: &dyn Fn(ExportStage),
    ) -> Result<Exported, ExportFailure> {
        Err(ExportFailure::Canceled)
    }

    fn can_enlarge(&self) -> bool {
        true
    }
}

fn enlarged() -> ExportOptions {
    ExportOptions {
        upscale: Some(Upscale::X2),
        ..ExportOptions::default()
    }
}

#[test]
fn the_dialog_offers_to_enlarge_with_the_model_or_with_a_stored_choice() {
    let offered = |rig: &Rig| {
        lock(&rig.env.dialog.export_requests)
            .iter()
            .map(|request| request.upscale_offered)
            .collect::<Vec<_>>()
    };

    let mut with_model = Rig::unread(|_| {});
    with_model.env.vm.set_exporter(Arc::new(Installed));
    with_model.env.settle();
    with_model.open_dialog();
    assert_eq!(offered(&with_model), [true]);

    let mut without = Rig::new();
    without.answer(answer(enlarged(), true, Vec::new()));
    without.open_dialog();
    assert_eq!(lock(&without.exporter.requests)[0].options, enlarged());
    // The stored choice can still be switched off.
    without.open_dialog();
    assert_eq!(offered(&without), [false, true]);
}
