//! Selecting several photos in the workspace, and the refusal of every command for one photo while they are selected
//! (ADR-D-2026-12-24, multi-select). Rust-only, no C# counterpart. Temporary photos and fakes only.

use crate::support;

use std::io;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use pr_app::coordinators::develop::{EditAnswer, EditHandle, EditSource, render_platform_image};
use pr_app::coordinators::export::{ExportFailure, ExportRequest, ExportStage, Exported, JpegExporter};
use pr_app::coordinators::file_action_gate::GateTurn;
use pr_app::coordinators::metadata::{MetadataFailure, MetadataWriter};
use pr_app::input::review_command::{ReviewCommand, ReviewCommandType};
use pr_app::localization::feature_texts::{self, FeatureText};
use pr_app::localization::workspace_texts::{self, WorkspaceText};
use pr_app::menus::collections::CollectionAction;
use pr_app::menus::edit::EditAction;
use pr_app::menus::export::ExportMenuAction;
use pr_app::viewmodels::main::{
    ExternalEditorFailure, ExternalEditorLauncher, MainViewModel, SelectKind, WorkspaceStore,
};
use pr_app::workspace::interact::Outcome;
use pr_app::workspace::layout::WorkspaceView;
use pr_app::workspace::panels::grid;
use pr_app::workspace::panels::{self, PanelKind, PanelSnapshot, ShellSnapshot};
use pr_app::workspace::scene::WidgetId;
use pr_core::edit::preset::PresetValues;
use pr_core::edit::recipe::EditRecipe;
use pr_core::edit::store::Fingerprint;
use pr_core::io::physical::PhysicalFileSystem;
use pr_core::library::collections::{CollectionStore, QUICK_COLLECTION};
use pr_core::library::json_store::StoreError;
use pr_core::metadata::{Flag, Label, Rating, Replaced, XmpChange};
use pr_core::settings::external_editors::ExternalEditor;
use pr_core::settings::workspace_settings::{LayoutChoice, WorkspaceSettings};
use pr_core::sync::CancelToken;
use support::main_env::{EnvOptions, MainEnv};
use support::preview_fakes::lock;

const NAMES: [&str; 5] = ["0.jpg", "1.jpg", "2.jpg", "3.jpg", "4.jpg"];
const EDITOR_ID: &str = "one";

struct NoStore;

impl WorkspaceStore for NoStore {
    fn save(&self, _value: &WorkspaceSettings) -> io::Result<()> {
        Ok(())
    }
}

/// Counts what reaches a store or a program.
#[derive(Default)]
struct Calls(Mutex<Vec<&'static str>>);

impl Calls {
    fn note(&self, what: &'static str) {
        lock(&self.0).push(what);
    }

    fn taken(&self) -> Vec<&'static str> {
        lock(&self.0).clone()
    }
}

struct Writer(Arc<Calls>);

impl MetadataWriter for Writer {
    fn write(
        &self,
        _photo: &str,
        _change: &XmpChange,
        _expected: Option<&XmpChange>,
    ) -> Result<Replaced, MetadataFailure> {
        self.0.note("rating");
        Err(MetadataFailure::Folder(io::Error::other("fake")))
    }
}

struct Exporter(Arc<Calls>);

impl JpegExporter for Exporter {
    fn export(
        &self,
        _request: &ExportRequest,
        _cancel: &CancelToken,
        _stage: &dyn Fn(ExportStage),
    ) -> Result<Exported, ExportFailure> {
        self.0.note("export");
        Err(ExportFailure::Canceled)
    }
}

struct Edits(Arc<Calls>);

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
        self.0.note("edit");
        Ok(())
    }
}

struct Launcher(Arc<Calls>);

impl ExternalEditorLauncher for Launcher {
    fn launch(&mut self, _exe: &str, _file: &str, _command_line: &str) -> Result<(), ExternalEditorFailure> {
        self.0.note("editor");
        Ok(())
    }
}

struct Rig {
    env: MainEnv,
    calls: Arc<Calls>,
    collections: PathBuf,
    paths: Vec<String>,
    folder: String,
}

impl Rig {
    /// Five photos opened on the first, in the grid of the workspace, with every command connected.
    fn new() -> Self {
        let mut env = MainEnv::with_options(EnvOptions {
            settings: Box::new(|settings| {
                settings.external_editors = vec![ExternalEditor {
                    id: EDITOR_ID.to_owned(),
                    name: "Editor".to_owned(),
                    path: r"C:\Tools\editor.exe".to_owned(),
                    arguments: ExternalEditor::DEFAULT_ARGUMENTS.to_owned(),
                }];
                settings.default_external_editor_id = EDITOR_ID.to_owned();
            }),
            ..EnvOptions::default()
        });
        let calls = Arc::new(Calls::default());
        env.vm.set_workspace_store(
            Arc::new(NoStore),
            WorkspaceSettings {
                layout: LayoutChoice::Workspace,
                ..WorkspaceSettings::default()
            },
        );
        env.vm.set_metadata_writer(Arc::new(Writer(calls.clone())), true);
        let collections = env.root.join("data").join("collections.json");
        env.vm.set_collection_store(Arc::new(CollectionStore::new(
            Arc::new(PhysicalFileSystem),
            collections.clone(),
        )));
        env.vm.set_exporter(Arc::new(Exporter(calls.clone())));
        env.vm
            .set_develop(Arc::new(Edits(calls.clone())), Arc::new(render_platform_image));
        env.vm.set_external_editor_launcher(Box::new(Launcher(calls.clone())));
        let (folder, _) = env.images("album", &NAMES);
        env.open(&folder);
        env.vm.show_view(WorkspaceView::Grid);
        env.settle();
        let paths = env.vm.catalog().paths().to_vec();
        Self {
            env,
            calls,
            collections,
            paths,
            folder,
        }
    }

    fn select(&mut self, index: usize, kind: SelectKind) {
        let epoch = self.env.vm.folder_load_epoch();
        let path = self.paths[index].clone();
        self.env.vm.select_photo(&path, epoch, kind);
        self.env.settle();
    }

    /// The first three photos, the first one current.
    fn with_three() -> Self {
        let mut rig = Self::new();
        rig.select(2, SelectKind::Range);
        assert_eq!(rig.selected(), ["0.jpg", "1.jpg", "2.jpg"]);
        rig
    }

    fn selected(&self) -> Vec<String> {
        self.env
            .vm
            .selected_photos()
            .iter()
            .map(|path| MainEnv::leaf(path))
            .collect()
    }

    fn index(&self) -> i32 {
        self.env.vm.catalog().current_index()
    }

    fn view(&self) -> WorkspaceView {
        self.env.vm.workspace_chrome().view
    }

    fn escape(&mut self) {
        self.env.vm.apply_workspace_command(ReviewCommand::WORKSPACE_ESCAPE);
        self.env.settle();
    }

    /// `command` must be refused: one status, no job, nothing written or started.
    fn refused(&mut self, name: &str, command: impl FnOnce(&mut MainViewModel)) {
        self.env.vm.set_status_text("");
        command(&mut self.env.vm);
        self.check_refused(name);
    }

    fn check_refused(&mut self, name: &str) {
        assert_eq!(
            self.env.vm.status_text(),
            workspace_texts::text_for("en", WorkspaceText::NotWithSelection),
            "{name}"
        );
        assert_eq!(self.env.runner.pending(), 0, "{name}: a job was queued");
        assert!(self.env.inbox.is_empty(), "{name}: an event was sent");
        self.env.settle();
        self.untouched(name);
        assert_eq!(self.env.vm.selected_count(), 3, "{name}");
    }

    fn untouched(&self, name: &str) {
        assert_eq!(self.calls.taken(), Vec::<&str>::new(), "{name}");
        assert!(!self.env.paths.journal_file.exists(), "{name}: a journal line");
        assert!(!self.collections.exists(), "{name}: a collection was written");
        assert!(self.env.bin.recycled().is_empty(), "{name}");
        assert_eq!(self.env.names(), NAMES, "{name}");
        for path in &self.paths {
            assert!(std::path::Path::new(path).exists(), "{name}: {path}");
        }
        assert!(self.env.dialog.confirmations.lock().unwrap().is_empty(), "{name}");
        assert!(self.env.dialog.text_prompts.lock().unwrap().is_empty(), "{name}");
    }
}

fn rating() -> XmpChange {
    XmpChange::Rating(Rating::new(3).expect("stars"))
}

fn metadata(vm: &mut MainViewModel, change: &XmpChange) {
    vm.apply_metadata_command(ReviewCommand::metadata(change, true).expect("a command"));
}

/// What the shell calls for `kind`, when it is a command for one photo; false (nothing called) for any other. No
/// wildcard: a new command has to be placed here.
fn photo_command(vm: &mut MainViewModel, kind: ReviewCommandType) -> bool {
    use ReviewCommandType as K;
    match kind {
        K::OpenInDefaultEditor => {
            vm.open_in_external_editor().expect("no bug");
        }
        K::RenameFile => {
            vm.prompt_rename_current();
        }
        K::SetRating => metadata(vm, &rating()),
        K::SetFlag => metadata(vm, &XmpChange::Flag(Flag::Picked)),
        K::SetLabel => metadata(vm, &XmpChange::Label(Some(Label::Red))),
        K::ToggleQuickCollection => {
            vm.toggle_quick_collection();
        }
        K::ExportJpeg => {
            vm.export_current();
        }
        K::PasteEdits => {
            vm.apply_workspace_command(ReviewCommand::PASTE_EDITS);
        }
        // Delete, Move, Copy and the configured actions take the whole selection (`batch_recycle.rs`,
        // `batch_move_copy.rs`). The survey mark and the RAW/JPEG toggle stay single; the
        // rest is not about one photo, or is only routed in Develop, Compare or the survey, where there is no selection.
        K::Recycle
        | K::RunAction
        | K::MoveToFolder
        | K::CopyToFolder
        | K::MarkForSurvey
        | K::ToggleCaptureMember
        | K::Fullscreen
        | K::ExitFullscreen
        | K::Close
        | K::NextFolder
        | K::PreviousFolder
        | K::FirstImage
        | K::LastImage
        | K::Undo
        | K::ToggleCompare
        | K::Skip
        | K::ToggleFit
        | K::ZoomIn
        | K::ZoomOut
        | K::ZoomActualSize
        | K::ToggleInfoOverlay
        | K::Next
        | K::Previous
        | K::ClickZoom
        | K::FitWidth
        | K::FitHeight
        | K::ToggleKeepZoom
        | K::OpenFolder
        | K::CustomZoom
        | K::FitWidth2
        | K::Refresh
        | K::ToggleSurvey
        | K::SurveyPrevious
        | K::SurveyNext
        | K::SurveyDrop
        | K::ToggleEdit
        | K::EditSelect
        | K::EditAdjust
        | K::EditReset
        | K::EditTurn
        | K::ShowGrid
        | K::ShowLoupe
        | K::ShowDevelop
        | K::TwoPhotoView
        | K::TogglePanels
        | K::GridMove
        | K::CellSize
        | K::WorkspaceEscape
        | K::ZoomToggleActual
        | K::ToggleFilterBar
        | K::ToggleBeforeAfter
        | K::ToggleCrop
        | K::CopyEdits
        | K::EditUndo
        | K::EditRedo
        | K::SelectAll => return false,
    }
    true
}

const ALL_KINDS: [ReviewCommandType; 64] = {
    use ReviewCommandType as K;
    [
        K::Fullscreen,
        K::ExitFullscreen,
        K::Close,
        K::NextFolder,
        K::PreviousFolder,
        K::FirstImage,
        K::LastImage,
        K::Undo,
        K::ToggleCompare,
        K::RunAction,
        K::Recycle,
        K::Skip,
        K::ToggleFit,
        K::ZoomIn,
        K::ZoomOut,
        K::ZoomActualSize,
        K::ToggleInfoOverlay,
        K::Next,
        K::Previous,
        K::MoveToFolder,
        K::CopyToFolder,
        K::ClickZoom,
        K::FitWidth,
        K::FitHeight,
        K::ToggleKeepZoom,
        K::OpenFolder,
        K::CustomZoom,
        K::ToggleCaptureMember,
        K::FitWidth2,
        K::Refresh,
        K::OpenInDefaultEditor,
        K::RenameFile,
        K::SetRating,
        K::SetFlag,
        K::SetLabel,
        K::ToggleQuickCollection,
        K::MarkForSurvey,
        K::ToggleSurvey,
        K::SurveyPrevious,
        K::SurveyNext,
        K::SurveyDrop,
        K::ExportJpeg,
        K::ToggleEdit,
        K::EditSelect,
        K::EditAdjust,
        K::EditReset,
        K::ShowGrid,
        K::ShowLoupe,
        K::ShowDevelop,
        K::TwoPhotoView,
        K::TogglePanels,
        K::GridMove,
        K::CellSize,
        K::WorkspaceEscape,
        K::ZoomToggleActual,
        K::ToggleFilterBar,
        K::ToggleBeforeAfter,
        K::ToggleCrop,
        K::CopyEdits,
        K::PasteEdits,
        K::EditUndo,
        K::SelectAll,
        K::EditRedo,
        K::EditTurn,
    ]
};

#[test]
fn every_command_for_one_photo_is_refused_with_a_selection() {
    let mut rig = Rig::with_three();
    for (value, kind) in ALL_KINDS.into_iter().enumerate() {
        assert_eq!(usize::from(kind as u8), value, "{kind:?}: the list has every command");
        rig.env.vm.set_status_text("");
        let refused = photo_command(&mut rig.env.vm, kind);
        use ReviewCommandType as K;
        let batched = matches!(kind, K::Recycle | K::RunAction | K::MoveToFolder | K::CopyToFolder);
        if kind.acts_on_selection() && !batched {
            assert_eq!(refused, kind.takes_selection(), "{kind:?}");
        }
        if refused {
            rig.check_refused(&format!("{kind:?}"));
        }
    }
}

#[test]
fn every_menu_panel_and_toolbar_action_on_a_photo_is_refused_with_a_selection() {
    let mut rig = Rig::with_three();
    let current = rig.paths[0].clone();
    let epoch = rig.env.vm.folder_load_epoch();

    rig.refused("rating menu and toolbar", |vm| {
        vm.apply_metadata_from_menu(&current, rating());
    });
    rig.refused("collections menu and panel", |vm| {
        vm.apply_collection_action(&current, epoch, &CollectionAction::Toggle(QUICK_COLLECTION.to_owned()));
    });
    rig.refused("paste", |vm| {
        vm.apply_edit_action(&current, epoch, &EditAction::Paste);
    });
    rig.refused("rotate", |vm| {
        vm.apply_edit_action(&current, epoch, &EditAction::Turn(1));
    });
    rig.refused("preset", |vm| {
        vm.apply_edit_action(&current, epoch, &EditAction::ApplyPreset(PresetValues::default()));
    });
    rig.refused("export panel", |vm| {
        vm.export_photo(&current, epoch);
    });
    rig.refused("export menu", |vm| {
        vm.apply_export_action(ExportMenuAction::Run);
    });
    rig.refused("editor menu", |vm| {
        vm.open_in_external_editor_by_id(EDITOR_ID).expect("no bug");
    });
    rig.refused("rename without a prompt", |vm| {
        vm.rename_current("other");
    });
    rig.refused("rename prompt answered", |vm| {
        vm.finish_rename_prompt(&current, Some("other"));
    });
}

#[test]
fn a_command_that_waited_for_its_turn_does_not_run_on_a_selection() {
    let mut rig = Rig::new();
    let held: Arc<Mutex<Option<GateTurn>>> = Arc::default();
    let slot = Arc::clone(&held);
    rig.env.gate.run_queued(move |turn| *lock(&slot) = Some(turn));
    rig.env.vm.recycle();
    // No settle: the view model is not idle while the command waits.
    let epoch = rig.env.vm.folder_load_epoch();
    let third = rig.paths[2].clone();
    rig.env.vm.select_photo(&third, epoch, SelectKind::Range);

    lock(&held).take().expect("the held turn").finish();
    rig.env.settle();

    assert_eq!(
        rig.env.vm.status_text(),
        feature_texts::english(FeatureText::ActionNotRun)
    );
    rig.untouched("queued recycle");
    assert_eq!(rig.env.vm.selected_count(), 3);
}

#[test]
fn ctrl_click_adds_and_takes_out_and_one_photo_is_no_selection() {
    let mut rig = Rig::new();

    rig.select(2, SelectKind::Toggle);
    assert_eq!(rig.selected(), ["0.jpg", "2.jpg"]);
    assert_eq!(rig.index(), 0, "selecting does not move");
    assert_eq!(rig.env.vm.status_text(), workspace_texts::selected_count("en", 2));
    rig.select(4, SelectKind::Toggle);
    assert_eq!(rig.selected(), ["0.jpg", "2.jpg", "4.jpg"]);

    // The current one out: the nearest selected photo becomes current.
    rig.select(0, SelectKind::Toggle);
    assert_eq!(rig.selected(), ["2.jpg", "4.jpg"]);
    assert_eq!(rig.index(), 2);
    assert_eq!(rig.env.vm.status_text(), workspace_texts::selected_count("en", 2));

    rig.select(4, SelectKind::Toggle);
    assert_eq!(rig.env.vm.selected_count(), 0);
    assert!(rig.env.vm.selected_photos().is_empty());
    assert!(rig.env.vm.survey_marks().paths().is_empty(), "no survey mark is set");
}

#[test]
fn a_move_inside_keeps_the_set_and_another_photo_ends_it_for_good() {
    let mut rig = Rig::with_three();

    rig.env.vm.next();
    rig.env.settle();
    rig.env.vm.next();
    rig.env.settle();
    assert_eq!((rig.index(), rig.env.vm.selected_count()), (2, 3));

    rig.env.vm.next();
    rig.env.settle();
    assert_eq!((rig.index(), rig.env.vm.selected_count()), (3, 0));
    rig.env.vm.previous();
    rig.env.settle();
    assert_eq!((rig.index(), rig.env.vm.selected_count()), (2, 0));
}

#[test]
fn the_status_line_counts_the_set_as_long_as_it_lives() {
    let mut rig = Rig::with_three();
    let count = workspace_texts::selected_count("en", 3);

    rig.env.vm.next();
    rig.env.settle();
    assert_eq!(rig.env.vm.status_text(), count);
    assert!(rig.env.vm.status_needs_attention());

    // A refusal takes the line until the next move.
    rig.env.vm.rename_current("other");
    assert_ne!(rig.env.vm.status_text(), count);
    rig.env.vm.previous();
    rig.env.settle();
    assert_eq!(rig.env.vm.status_text(), count);

    // Where the set is not used, it is not counted.
    rig.env.vm.show_view(WorkspaceView::Compare);
    rig.env.settle();
    assert_ne!(rig.env.vm.status_text(), count);
    rig.escape();
    assert_eq!(rig.env.vm.status_text(), count);

    rig.escape();
    assert_eq!(rig.env.vm.selected_count(), 0);
    assert_ne!(rig.env.vm.status_text(), count);
}

#[test]
fn a_double_click_keeps_the_set_and_a_click_outside_it_ends_it() {
    let mut rig = Rig::with_three();
    let shell = ShellSnapshot {
        grid_area: pr_app::input::primitives::RectD {
            x: 0.0,
            y: 0.0,
            width: 1000.0,
            height: 700.0,
        },
        ..ShellSnapshot::default()
    };
    let PanelSnapshot::Grid(snapshot) = panels::read(PanelKind::Grid, &rig.env.vm, &shell) else {
        panic!("a grid");
    };
    let drawn: Vec<bool> = snapshot.cells.iter().map(|cell| cell.selected).collect();
    assert_eq!(drawn, [true, true, true, false, false]);
    let id = |index| WidgetId {
        owner: PanelKind::Grid.owner(),
        index,
    };

    let open = grid::action(&Outcome::DoubleClick(id(1)), None, &snapshot).expect("a cell");
    grid::apply(&mut rig.env.vm, &open);
    rig.env.settle();
    assert_eq!((rig.index(), rig.view()), (1, WorkspaceView::Loupe));
    assert_eq!(rig.env.vm.selected_count(), 3);
    assert_eq!(
        rig.env.vm.selected_count_label(),
        Some(workspace_texts::selected_count("en", 3))
    );

    let right = Outcome::Context {
        id: id(3),
        at: pr_app::input::primitives::PointD::default(),
    };
    let menu = grid::action(&right, None, &snapshot).expect("a cell");
    grid::apply(&mut rig.env.vm, &menu);
    rig.env.settle();
    assert_eq!((rig.index(), rig.env.vm.selected_count()), (3, 0));
}

#[test]
fn escape_clears_the_selection_before_it_leaves_the_loupe() {
    let mut rig = Rig::with_three();
    rig.env.vm.show_view(WorkspaceView::Loupe);
    rig.env.settle();

    rig.escape();
    assert_eq!((rig.env.vm.selected_count(), rig.view()), (0, WorkspaceView::Loupe));
    rig.escape();
    assert_eq!(rig.view(), WorkspaceView::Grid);
}

#[test]
fn select_all_takes_the_shown_list() {
    let mut rig = Rig::new();

    rig.env.vm.apply_workspace_command(ReviewCommand::SELECT_ALL);
    rig.env.settle();

    assert_eq!(rig.selected(), NAMES);
}

#[test]
fn the_survey_takes_the_selected_photos_and_the_set_comes_back() {
    let mut rig = Rig::with_three();

    rig.env.vm.toggle_survey();
    rig.env.settle();
    let cells: Vec<String> = rig
        .env
        .vm
        .survey()
        .cells()
        .iter()
        .map(|cell| MainEnv::leaf(cell.path()))
        .collect();
    assert_eq!(cells, ["0.jpg", "1.jpg", "2.jpg"]);
    assert_eq!(rig.env.vm.selected_count(), 0, "not used in the survey");

    rig.escape();
    assert_eq!(rig.view(), WorkspaceView::Grid);
    assert_eq!(rig.env.vm.selected_count(), 3);
}

#[test]
fn compare_takes_exactly_two_selected_photos() {
    let mut rig = Rig::new();
    rig.select(3, SelectKind::Toggle);

    rig.env.vm.toggle_compare();
    rig.env.settle();

    assert_eq!(rig.view(), WorkspaceView::Compare);
    let cells: Vec<String> = rig
        .env
        .vm
        .survey()
        .cells()
        .iter()
        .map(|cell| MainEnv::leaf(cell.path()))
        .collect();
    assert_eq!(cells, ["0.jpg", "3.jpg"]);
}

#[test]
fn classic_never_has_a_selection_and_a_reload_drops_it() {
    let mut rig = Rig::with_three();
    let folder = rig.folder.clone();
    rig.env.open(&folder);
    assert_eq!(rig.env.vm.selected_count(), 0);

    let mut rig = Rig::with_three();
    rig.env.vm.switch_layout();
    rig.env.settle();
    assert_eq!(rig.env.vm.selected_count(), 0);
    rig.select(2, SelectKind::Range);
    rig.env.vm.select_all_shown();
    assert_eq!(rig.env.vm.selected_count(), 0);
    rig.env.vm.switch_layout();
    rig.env.settle();
    assert_eq!(rig.env.vm.selected_count(), 0, "it does not come back");
}

#[test]
fn a_pending_explorer_order_refuses_every_selecting_gesture() {
    let mut rig = Rig::new();
    rig.env.explorer.set_order(rig.paths.clone());
    let folder = rig.folder.clone();
    let first = rig.paths[0].clone();
    rig.env.vm.open_folder(&folder, Some(&first)).expect("open");
    rig.env
        .settle_holding("the opened file to be presented", &["Explorer"], |_| false);
    assert_eq!(rig.env.runner.count_of("Explorer"), 1);
    let epoch = rig.env.vm.folder_load_epoch();
    let third = rig.paths[2].clone();

    rig.env.vm.select_all_shown();
    rig.env.vm.select_photo(&third, epoch, SelectKind::Range);
    rig.env.vm.select_photo(&third, epoch, SelectKind::Toggle);

    assert_eq!(rig.env.vm.selected_count(), 0);
}
