//! The workspace state of `MainViewModel` (`docs/WORKSPACE-PLAN.md`, W4). Rust-only, no C# counterpart. Fake edit source,
//! fake settings store, temporary photos.

use crate::support;

use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use pr_app::coordinators::develop::{
    EditAnswer, EditHandle, EditLook, EditSource, ToneRenderer, render_platform_image,
};
use pr_app::coordinators::export::{EXPORT_THREAD, ExportFailure, ExportRequest, ExportStage, Exported, JpegExporter};
use pr_app::input::review_command::{PanelToggle, ReviewCommand};
use pr_app::input::shortcut_router::WorkspaceKeys;
use pr_app::viewmodels::edit_history::{EDIT_HISTORY_LIMIT, EditHistory};
use pr_app::viewmodels::main::WorkspaceStore;
use pr_app::workspace::layout::{Side, WorkspaceModule, WorkspaceView};
use pr_core::edit::recipe::EditRecipe;
use pr_core::edit::store::Fingerprint;
use pr_core::file_actions::rename::PathKeyMap;
use pr_core::library::json_store::StoreError;
use pr_core::settings::workspace_settings::{
    ClosedSections, LayoutChoice, MAX_CELL_DIP, MIN_CELL_DIP, WorkspaceSettings,
};
use pr_core::sync::CancelToken;
use pr_imaging::decode_types::PlatformImage;
use pr_imaging::develop::RenderScale;
use pr_imaging::develop::render::LookError;
use pr_imaging::preload::policy::LOW_RESOURCE_CACHE_BYTES;
use support::main_env::MainEnv;
use support::preview_fakes::lock;

const NAMES: [&str; 3] = ["a.jpg", "b.jpg", "c.jpg"];
const SAVE: &str = "PhotoReviewRs.Workspace";

#[derive(Default)]
struct FakeWorkspaceStore {
    saved: Mutex<Vec<WorkspaceSettings>>,
    fail: AtomicBool,
}

impl WorkspaceStore for FakeWorkspaceStore {
    fn save(&self, value: &WorkspaceSettings) -> std::io::Result<()> {
        lock(&self.saved).push(*value);
        if self.fail.load(Ordering::SeqCst) {
            return Err(std::io::Error::other("disk full"));
        }
        Ok(())
    }
}

/// Edits kept in memory: one recipe for every photo is enough here.
#[derive(Default)]
struct FakeEdits {
    saved: Mutex<Vec<i32>>,
}

impl EditSource for FakeEdits {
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

    fn save(&self, _photo: &str, handle: &EditHandle) -> Result<(), StoreError> {
        lock(&self.saved).push(handle.recipe.exposure);
        Ok(())
    }
}

struct Rig {
    env: MainEnv,
    files: Vec<String>,
    store: Arc<FakeWorkspaceStore>,
    edits: Arc<FakeEdits>,
}

impl Rig {
    /// Three photos opened on the first, edits and the settings store connected, the given layout.
    fn new(layout: LayoutChoice) -> Self {
        let mut env = MainEnv::new();
        let store = Arc::new(FakeWorkspaceStore::default());
        let edits = Arc::new(FakeEdits::default());
        let renderer: ToneRenderer = Arc::new(|_: &PlatformImage, look: &EditLook, _: RenderScale, _: &CancelToken| {
            Ok::<_, LookError>(Some(PlatformImage::Opaque(Arc::new(look.tone))))
        });
        env.vm.set_develop(Arc::clone(&edits) as Arc<dyn EditSource>, renderer);
        env.vm
            .set_edit_delay(Arc::new(|_: Duration, cancel: &CancelToken| !cancel.is_canceled()));
        env.vm.set_workspace_store(
            Arc::clone(&store) as Arc<dyn WorkspaceStore>,
            WorkspaceSettings {
                layout,
                ..WorkspaceSettings::default()
            },
        );
        let (folder, files) = env.images("album", &NAMES);
        env.open(&folder);
        Self {
            env,
            files,
            store,
            edits,
        }
    }

    fn workspace() -> Self {
        Self::new(LayoutChoice::Workspace)
    }

    fn settle(&mut self) {
        self.env.settle();
        self.env.settle_until("the edit renders", |env| {
            !env.vm.presenter().is_developing() && env.vm.is_idle()
        });
    }

    fn view(&mut self, view: WorkspaceView) {
        self.env.vm.show_view(view);
        self.settle();
    }

    fn run(&mut self, command: ReviewCommand) {
        self.env.vm.apply_workspace_command(command);
        self.settle();
    }

    fn at(&self) -> (WorkspaceModule, WorkspaceView) {
        let chrome = self.env.vm.workspace_chrome();
        (chrome.module, chrome.view)
    }

    fn keys(&self) -> WorkspaceKeys {
        self.env.vm.workspace_keys()
    }

    fn current(&self) -> String {
        MainEnv::leaf(&self.files[usize::try_from(self.env.vm.current_index()).unwrap()])
    }
}

const LIBRARY_LOUPE: (WorkspaceModule, WorkspaceView) = (WorkspaceModule::Library, WorkspaceView::Loupe);
const LIBRARY_GRID: (WorkspaceModule, WorkspaceView) = (WorkspaceModule::Library, WorkspaceView::Grid);

#[test]
fn classic_ignores_every_view_and_command() {
    let mut rig = Rig::new(LayoutChoice::Classic);

    assert!(rig.env.vm.show_view(WorkspaceView::Grid).is_empty());
    assert!(rig.env.vm.show_module(WorkspaceModule::Develop).is_empty());
    assert!(
        rig.env
            .vm
            .apply_workspace_command(ReviewCommand::WORKSPACE_ESCAPE)
            .is_empty()
    );
    assert_eq!(rig.keys(), WorkspaceKeys::Off);
    assert_eq!(rig.env.vm.route_state().workspace, WorkspaceKeys::Off);
    assert_eq!(rig.at(), LIBRARY_LOUPE);
    assert!(!rig.env.vm.is_edit_mode());
}

#[test]
fn views_are_entered_and_closed_back_to_the_previous_one() {
    let mut rig = Rig::workspace();
    assert_eq!(rig.at(), LIBRARY_LOUPE);

    rig.run(ReviewCommand::SHOW_GRID);
    assert_eq!(rig.at(), LIBRARY_GRID);
    assert_eq!(rig.keys(), WorkspaceKeys::Grid);
    assert_eq!(rig.env.vm.route_state().workspace, WorkspaceKeys::Grid);

    rig.view(WorkspaceView::Survey);
    assert_eq!(rig.at().1, WorkspaceView::Survey);
    assert_eq!(rig.keys(), WorkspaceKeys::Survey);
    rig.run(ReviewCommand::WORKSPACE_ESCAPE);
    assert_eq!(rig.at(), LIBRARY_GRID);

    // No pair: Compare is a survey of two cells.
    rig.run(ReviewCommand::TWO_PHOTO_VIEW);
    assert_eq!(rig.at().1, WorkspaceView::Compare);
    assert_eq!(rig.keys(), WorkspaceKeys::Compare);
    assert_eq!(rig.env.vm.survey().cells().len(), 2);
    rig.run(ReviewCommand::WORKSPACE_ESCAPE);
    assert_eq!(rig.at(), LIBRARY_GRID);

    // Esc in the grid does nothing; Esc in Loupe goes to the grid.
    rig.run(ReviewCommand::WORKSPACE_ESCAPE);
    assert_eq!(rig.at(), LIBRARY_GRID);
    rig.run(ReviewCommand::SHOW_LOUPE);
    assert_eq!(rig.at(), LIBRARY_LOUPE);
    rig.run(ReviewCommand::WORKSPACE_ESCAPE);
    assert_eq!(rig.at(), LIBRARY_GRID);
}

#[test]
fn the_two_photo_view_takes_the_marked_photos_and_needs_two() {
    let mut rig = Rig::workspace();
    let epoch = rig.env.vm.folder_load_epoch();
    let (second, third) = (rig.files[1].clone(), rig.files[2].clone());
    rig.env.vm.toggle_survey_mark_of(&second, epoch);
    rig.env.vm.toggle_survey_mark_of(&third, epoch);

    rig.view(WorkspaceView::Compare);
    let cells: Vec<String> = rig
        .env
        .vm
        .survey()
        .cells()
        .iter()
        .map(|cell| MainEnv::leaf(cell.path()))
        .collect();
    assert_eq!(cells, ["b.jpg", "c.jpg"]);

    let mut rig = Rig::workspace();
    rig.env.vm.last();
    rig.settle();
    rig.view(WorkspaceView::Compare);
    assert!(!rig.env.vm.survey().is_open());
    assert!(!rig.env.vm.status_text().is_empty());
}

#[test]
fn a_survey_mark_by_path_toggles_and_ignores_a_stale_folder() {
    let mut rig = Rig::workspace();
    let epoch = rig.env.vm.folder_load_epoch();
    let second = rig.files[1].clone();

    rig.env.vm.toggle_survey_mark_of(&second, epoch - 1);
    assert!(rig.env.vm.survey_marks().paths().is_empty());
    rig.env.vm.toggle_survey_mark_of(&second, epoch);
    assert_eq!(rig.env.vm.survey_marks().paths().len(), 1);
    rig.env.vm.toggle_survey_mark_of(&second, epoch);
    assert!(rig.env.vm.survey_marks().paths().is_empty());
}

#[test]
fn develop_is_entered_from_every_view_and_left_with_escape() {
    let mut rig = Rig::workspace();
    for view in [
        WorkspaceView::Loupe,
        WorkspaceView::Grid,
        WorkspaceView::Compare,
        WorkspaceView::Survey,
    ] {
        rig.view(view);

        rig.run(ReviewCommand::SHOW_DEVELOP);

        assert!(rig.env.vm.is_edit_mode(), "{view:?}");
        assert_eq!(rig.at(), (WorkspaceModule::Develop, WorkspaceView::Loupe), "{view:?}");
        assert_eq!(rig.keys(), WorkspaceKeys::Develop);
        rig.run(ReviewCommand::WORKSPACE_ESCAPE);
        assert!(!rig.env.vm.is_edit_mode(), "{view:?}");
        assert_eq!(rig.at(), LIBRARY_LOUPE, "{view:?}");
    }
}

#[test]
fn develop_from_the_grid_keeps_the_selected_photo_and_clears_the_grid() {
    let mut rig = Rig::workspace();
    rig.view(WorkspaceView::Grid);
    rig.env.vm.step_by(1);
    rig.settle();

    rig.env.vm.show_module(WorkspaceModule::Develop);
    rig.settle();
    assert_eq!(rig.current(), "b.jpg");
    assert!(rig.env.vm.is_edit_mode());

    rig.env.vm.show_module(WorkspaceModule::Library);
    rig.settle();
    assert_eq!(rig.at(), LIBRARY_LOUPE);
}

#[test]
fn ctrl_z_in_develop_leaves_the_file_undo_alone() {
    let mut rig = Rig::workspace();
    let moved = rig.files[0].clone();
    rig.env.vm.run_action(0);
    rig.settle();
    assert!(!Path::new(&moved).exists());

    rig.run(ReviewCommand::SHOW_DEVELOP);
    rig.run(ReviewCommand::EDIT_UNDO);

    assert!(!Path::new(&moved).exists(), "the move was not undone");
    assert_eq!(rig.env.vm.status_text(), "Nothing left to undo");

    rig.run(ReviewCommand::SHOW_LOUPE);
    rig.env.vm.undo();
    rig.settle();
    assert!(Path::new(&moved).exists(), "the file undo is still there");
}

#[test]
fn edit_undo_takes_back_one_step_at_a_time_and_saves_the_result() {
    let mut rig = Rig::workspace();
    rig.run(ReviewCommand::SHOW_DEVELOP);
    for _ in 0..3 {
        rig.env.vm.edit_adjust(1, false);
    }
    rig.settle();

    let mut exposures = Vec::new();
    for _ in 0..3 {
        rig.run(ReviewCommand::EDIT_UNDO);
        exposures.push(rig.env.vm.edit_recipe().map(|recipe| recipe.exposure));
    }

    assert_eq!(exposures, [Some(20), Some(10), Some(0)]);
    assert_eq!(lock(&rig.edits.saved).last(), Some(&0));
}

const PICTURE: Fingerprint = Fingerprint {
    hash: [0; 32],
    length: 1,
};

fn recipe(exposure: i32) -> EditRecipe {
    EditRecipe {
        exposure,
        ..EditRecipe::default()
    }
}

#[test]
fn edit_history_is_capped_follows_renames_and_ends_at_a_foreign_recipe() {
    let mut history = EditHistory::default();
    let steps = i32::try_from(EDIT_HISTORY_LIMIT).unwrap() + 1;
    for step in 0..steps {
        history.push("C:\\p\\a.jpg", PICTURE, recipe(step), recipe(step + 1));
    }
    let mut current = recipe(steps);
    let mut undone = 0;
    while let Some(before) = history.undo("c:\\P\\A.JPG", PICTURE, &current) {
        current = before;
        undone += 1;
    }
    assert_eq!(undone, EDIT_HISTORY_LIMIT);
    assert_eq!(current, recipe(1), "the oldest step was dropped");

    history.push("C:\\p\\a.jpg", PICTURE, recipe(0), recipe(1));
    let mut renames = PathKeyMap::new();
    renames.insert("C:\\p\\a.jpg".to_owned(), "C:\\p\\z.jpg".to_owned());
    history.rename(&renames);
    assert_eq!(history.undo("C:\\p\\a.jpg", PICTURE, &recipe(1)), None);
    assert_eq!(history.undo("C:\\p\\z.jpg", PICTURE, &recipe(1)), Some(recipe(0)));

    history.push("C:\\p\\a.jpg", PICTURE, recipe(0), recipe(1));
    assert_eq!(history.undo("C:\\p\\a.jpg", PICTURE, &recipe(7)), None);
    assert_eq!(
        history.undo("C:\\p\\a.jpg", PICTURE, &recipe(1)),
        None,
        "the history ended"
    );
}

#[test]
fn a_photo_that_takes_the_name_of_a_gone_one_does_not_get_its_edit_history() {
    let mut history = EditHistory::default();
    history.push("C:\\p\\gone.jpg", PICTURE, recipe(0), recipe(5));
    let mut renames = PathKeyMap::new();
    renames.insert("C:\\p\\b.jpg".to_owned(), "C:\\p\\Gone.jpg".to_owned());
    history.rename(&renames);
    assert_eq!(history.undo("C:\\p\\gone.jpg", PICTURE, &recipe(5)), None);

    // Two photos that swap their names keep their own steps.
    history.push("C:\\p\\a.jpg", PICTURE, recipe(0), recipe(1));
    history.push("C:\\p\\b.jpg", PICTURE, recipe(0), recipe(2));
    let mut renames = PathKeyMap::new();
    renames.insert("C:\\p\\a.jpg".to_owned(), "C:\\p\\b.jpg".to_owned());
    renames.insert("C:\\p\\b.jpg".to_owned(), "C:\\p\\a.jpg".to_owned());
    history.rename(&renames);
    assert_eq!(history.undo("C:\\p\\b.jpg", PICTURE, &recipe(1)), Some(recipe(0)));
    assert_eq!(history.undo("C:\\p\\a.jpg", PICTURE, &recipe(2)), Some(recipe(0)));
}

#[test]
fn a_side_panel_left_out_of_a_narrow_window_takes_the_place_of_the_other() {
    let mut rig = Rig::workspace();
    let state = |rig: &Rig| {
        let chrome = rig.env.vm.workspace_chrome();
        let panels = chrome.settings.panels;
        (panels.left, panels.right, chrome.wanted_side)
    };

    // Both are open and only the left one fits.
    rig.env.vm.note_sides_shown(true, false);
    rig.env.vm.toggle_panels(PanelToggle::Right);
    assert_eq!(state(&rig), (true, true, Some(Side::Right)), "asked for, not closed");
    rig.env.vm.note_sides_shown(false, true);
    rig.env.vm.toggle_panels(PanelToggle::Left);
    assert_eq!(state(&rig), (true, true, Some(Side::Left)));

    // The one on screen closes as before.
    rig.env.vm.note_sides_shown(true, false);
    rig.env.vm.toggle_panels(PanelToggle::Left);
    assert_eq!(state(&rig), (false, true, None));

    // Both on screen: nothing special.
    rig.env.vm.toggle_panels(PanelToggle::Left);
    rig.env.vm.note_sides_shown(true, true);
    rig.env.vm.toggle_panels(PanelToggle::Right);
    assert_eq!(state(&rig), (true, false, None));
}

#[test]
fn the_side_chosen_in_the_library_does_not_count_in_develop() {
    let mut rig = Rig::workspace();
    rig.env.vm.note_sides_shown(false, true);
    rig.env.vm.toggle_panels(PanelToggle::Left);
    assert_eq!(rig.env.vm.workspace_chrome().wanted_side, Some(Side::Left));

    rig.run(ReviewCommand::SHOW_DEVELOP);
    assert_eq!(rig.env.vm.workspace_chrome().wanted_side, None);
}

#[test]
fn only_the_workspace_offers_the_way_back_to_classic_in_the_menu() {
    let mut rig = Rig::workspace();
    assert!(rig.env.vm.workspace_menu_language().is_some());
    rig.env.vm.switch_layout();
    assert_eq!(rig.env.vm.workspace_menu_language(), None);
}

#[test]
fn the_survey_after_compare_shows_every_marked_photo() {
    let mut rig = Rig::workspace();
    let epoch = rig.env.vm.folder_load_epoch();
    for file in rig.files.clone() {
        rig.env.vm.toggle_survey_mark_of(&file, epoch);
    }
    rig.view(WorkspaceView::Compare);
    assert_eq!(rig.at().1, WorkspaceView::Compare);
    assert_eq!(rig.env.vm.survey().cells().len(), 2);

    rig.view(WorkspaceView::Survey);

    assert_eq!(rig.at().1, WorkspaceView::Survey);
    assert_eq!(rig.env.vm.survey().cells().len(), 3);
}

#[test]
fn show_photo_and_step_by_select_by_path_and_stop_at_the_ends() {
    let mut rig = Rig::workspace();
    let epoch = rig.env.vm.folder_load_epoch();
    let third = rig.files[2].clone();

    rig.env.vm.show_photo(&third, epoch - 1);
    assert_eq!(rig.current(), "a.jpg");
    rig.env.vm.show_photo("C:\\nowhere\\x.jpg", epoch);
    assert_eq!(rig.current(), "a.jpg");
    rig.env.vm.show_photo(&third, epoch);
    rig.settle();
    assert_eq!(rig.current(), "c.jpg");

    rig.env.vm.step_by(10);
    rig.settle();
    assert_eq!(rig.current(), "c.jpg");
    rig.env.vm.step_by(-10);
    rig.settle();
    assert_eq!(rig.current(), "a.jpg");
}

#[test]
fn a_file_command_after_show_photo_acts_on_that_photo() {
    let mut rig = Rig::workspace();
    let epoch = rig.env.vm.folder_load_epoch();
    let second = rig.files[1].clone();

    rig.env.vm.show_photo(&second, epoch);
    rig.env.vm.run_action(0);
    rig.settle();

    assert!(!Path::new(&second).exists());
    assert!(Path::new(&rig.files[0]).exists());
}

#[test]
fn show_photo_waits_for_a_pending_explorer_order() {
    let mut env = MainEnv::new();
    let (folder, files) = env.images("pending_order", &["1.png", "2.png", "3.png"]);
    env.explorer.set_order(files.clone());
    env.vm
        .open_folder(&folder, Some(&files[0]))
        .unwrap_or_else(|error| panic!("open: {error}"));
    env.settle_holding("the opened file to be presented", &["Explorer"], |_| false);
    let epoch = env.vm.folder_load_epoch();

    assert!(env.vm.show_photo(&files[2], epoch).is_empty());
    assert_eq!(env.vm.current_index(), 0, "parked");
    env.settle();

    assert_eq!(env.vm.current_index(), 2);
}

#[test]
fn show_photo_in_the_survey_selects_its_cell_or_closes_it() {
    let mut rig = Rig::workspace();
    let epoch = rig.env.vm.folder_load_epoch();
    let (second, third) = (rig.files[1].clone(), rig.files[2].clone());
    rig.view(WorkspaceView::Compare);
    assert_eq!(rig.env.vm.survey().cells().len(), 2);

    rig.env.vm.show_photo(&second, epoch);
    rig.settle();
    assert!(rig.env.vm.survey().is_open());
    assert_eq!(rig.current(), "b.jpg");

    rig.env.vm.show_photo(&third, epoch);
    rig.settle();
    assert!(!rig.env.vm.survey().is_open());
    assert_eq!(rig.current(), "c.jpg");
}

#[test]
fn panels_and_cell_size_change_only_their_own_values() {
    let mut rig = Rig::workspace();
    let panels = |rig: &Rig| {
        let panels = rig.env.vm.workspace_chrome().settings.panels;
        [panels.top, panels.left, panels.right, panels.film]
    };

    rig.run(ReviewCommand::toggle_panels(PanelToggle::Sides));
    assert_eq!(panels(&rig), [true, false, false, true]);
    rig.run(ReviewCommand::toggle_panels(PanelToggle::All));
    assert_eq!(panels(&rig), [false; 4]);
    rig.run(ReviewCommand::toggle_panels(PanelToggle::All));
    assert_eq!(panels(&rig), [true; 4]);
    rig.run(ReviewCommand::toggle_panels(PanelToggle::Film));
    assert_eq!(panels(&rig), [true, true, true, false]);

    rig.run(ReviewCommand::cell_size(1));
    assert_eq!(rig.env.vm.workspace_chrome().settings.cell_dip, 200);
    rig.env.vm.set_cell_size(u16::MAX);
    assert_eq!(rig.env.vm.workspace_chrome().settings.cell_dip, MAX_CELL_DIP);
    rig.env.vm.set_cell_size(0);
    assert_eq!(rig.env.vm.workspace_chrome().settings.cell_dip, MIN_CELL_DIP);
}

#[test]
fn switching_to_classic_keeps_the_survey_and_forgets_the_grid() {
    let mut rig = Rig::workspace();
    rig.view(WorkspaceView::Grid);
    rig.view(WorkspaceView::Survey);

    rig.env.vm.switch_layout();
    rig.settle();

    assert_eq!(rig.keys(), WorkspaceKeys::Off);
    assert!(rig.env.vm.survey().is_open());
    rig.env.vm.switch_layout();
    rig.settle();
    rig.run(ReviewCommand::WORKSPACE_ESCAPE);
    assert_eq!(rig.at(), LIBRARY_LOUPE);
}

#[test]
fn settings_are_written_one_at_a_time_and_a_close_waits_for_the_last() {
    let mut rig = Rig::workspace();

    rig.env.vm.toggle_panels(PanelToggle::Film);
    rig.env.vm.toggle_panels(PanelToggle::Top);
    assert_eq!(rig.env.runner.count_of(SAVE), 1);
    assert!(rig.env.vm.defer_close_for_file_action());
    let released = Arc::new(AtomicBool::new(false));
    let flag = Arc::clone(&released);
    assert!(
        !rig.env
            .vm
            .when_file_action_idle(Box::new(move || flag.store(true, Ordering::SeqCst)))
    );

    assert!(rig.env.runner.run_tagged(SAVE));
    rig.env.pump();
    assert!(!released.load(Ordering::SeqCst), "the second write is outstanding");
    assert!(rig.env.runner.run_tagged(SAVE));
    rig.env.pump();

    assert!(released.load(Ordering::SeqCst));
    let saved = lock(&rig.store.saved).clone();
    assert_eq!(saved.len(), 2);
    assert!(!saved[1].panels.top && !saved[1].panels.film);
}

#[test]
fn a_failed_write_does_not_hold_the_close() {
    let mut rig = Rig::workspace();
    rig.store.fail.store(true, Ordering::SeqCst);

    rig.env.vm.toggle_panels(PanelToggle::Film);
    rig.settle();

    assert!(!rig.env.vm.defer_close_for_file_action());
    assert!(!rig.env.vm.workspace_chrome().settings.panels.film);
}

#[test]
fn the_closed_sections_are_written_only_when_they_change() {
    let mut rig = Rig::workspace();
    assert_eq!(rig.env.vm.closed_sections(), ClosedSections::initial());
    assert!(rig.env.vm.set_closed_sections(ClosedSections::initial()).is_empty());
    assert_eq!(rig.env.runner.count_of(SAVE), 0);

    let closed = ClosedSections::from_names(["details"]);
    assert!(rig.env.vm.set_closed_sections(closed).workspace);
    rig.settle();
    assert!(rig.env.vm.set_closed_sections(closed).is_empty());
    rig.settle();

    let saved: Vec<Option<ClosedSections>> = lock(&rig.store.saved).iter().map(|saved| saved.closed).collect();
    assert_eq!(saved, [Some(closed)]);
}

#[test]
fn a_failed_write_keeps_the_closed_sections_of_this_window() {
    let mut rig = Rig::workspace();
    rig.store.fail.store(true, Ordering::SeqCst);
    let closed = ClosedSections::from_names(["rating"]);

    rig.env.vm.set_closed_sections(closed);
    rig.settle();

    assert_eq!(rig.env.vm.closed_sections(), closed);
    assert!(!rig.env.vm.defer_close_for_file_action());
}

/// A folder of three photos opened with the first one on screen while its Explorer order is still pending.
fn pending_order() -> (MainEnv, Vec<String>) {
    let mut env = MainEnv::new();
    env.vm
        .set_develop(Arc::new(FakeEdits::default()), Arc::new(render_platform_image));
    env.vm
        .set_edit_delay(Arc::new(|_: Duration, cancel: &CancelToken| !cancel.is_canceled()));
    env.vm.set_workspace_store(
        Arc::new(FakeWorkspaceStore::default()),
        WorkspaceSettings {
            layout: LayoutChoice::Workspace,
            ..WorkspaceSettings::default()
        },
    );
    let (folder, files) = env.images("pending_develop", &["1.png", "2.png", "3.png"]);
    env.explorer.set_order(files.clone());
    env.vm
        .open_folder(&folder, Some(&files[0]))
        .unwrap_or_else(|error| panic!("open: {error}"));
    env.settle_holding("the opened file to be presented", &["Explorer"], |_| false);
    (env, files)
}

fn settle_edit(env: &mut MainEnv) {
    env.settle();
    env.settle_until("the edit renders", |env| {
        !env.vm.presenter().is_developing() && env.vm.is_idle()
    });
}

#[test]
fn develop_waits_behind_parked_keys_and_opens_on_the_photo_they_lead_to() {
    let (mut env, files) = pending_order();
    let epoch = env.vm.folder_load_epoch();

    env.vm.show_photo(&files[1], epoch);
    env.vm.show_module(WorkspaceModule::Develop);
    assert_eq!(
        env.vm.workspace_keys(),
        WorkspaceKeys::Develop,
        "Ctrl+Z stays with the edit"
    );
    assert!(!env.vm.is_edit_mode());
    settle_edit(&mut env);

    assert_eq!(env.vm.current_index(), 1);
    assert!(env.vm.is_edit_mode());

    let (mut env, files) = pending_order();
    let epoch = env.vm.folder_load_epoch();
    env.vm.show_photo(&files[1], epoch);
    env.vm.show_module(WorkspaceModule::Develop);
    env.vm.next();
    settle_edit(&mut env);

    assert_eq!(env.vm.current_index(), 2);
    assert!(env.vm.is_edit_mode());
}

#[test]
fn escape_takes_back_a_parked_develop() {
    let (mut env, files) = pending_order();
    let epoch = env.vm.folder_load_epoch();

    env.vm.show_photo(&files[1], epoch);
    env.vm.show_module(WorkspaceModule::Develop);
    env.vm.apply_workspace_command(ReviewCommand::WORKSPACE_ESCAPE);
    assert_eq!(env.vm.workspace_keys(), WorkspaceKeys::Loupe);
    settle_edit(&mut env);

    assert_eq!(env.vm.current_index(), 1);
    assert!(!env.vm.is_edit_mode());
}

#[test]
fn a_survey_that_cannot_open_leaves_compare_open() {
    // A numbered pair, compared from the last photo: no photo follows it, so there is nothing to survey.
    let mut rig = Rig::workspace();
    let (folder, _) = rig.env.images("pair", &["a.jpg", "a (1).jpg"]);
    rig.env.open(&folder);
    rig.env.vm.last();
    rig.settle();
    assert_eq!(rig.at().1, WorkspaceView::Compare);

    rig.view(WorkspaceView::Survey);

    assert_eq!(rig.at().1, WorkspaceView::Compare);
    assert!(!rig.env.vm.survey().is_open());
}

struct FakeExporter;

impl JpegExporter for FakeExporter {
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
fn a_close_held_by_an_export_still_waits_for_the_settings_write() {
    let mut rig = Rig::workspace();
    rig.env.vm.set_exporter(Arc::new(FakeExporter));
    rig.env.vm.export_current();
    rig.env.vm.toggle_panels(PanelToggle::Film);
    assert!(rig.env.vm.defer_close_for_file_action());
    let released = Arc::new(AtomicBool::new(false));
    let flag = Arc::clone(&released);
    assert!(
        !rig.env
            .vm
            .when_file_action_idle(Box::new(move || flag.store(true, Ordering::SeqCst)))
    );

    assert!(rig.env.runner.run_tagged(EXPORT_THREAD));
    rig.env.pump();
    assert!(!rig.env.vm.is_exporting());
    assert!(!released.load(Ordering::SeqCst), "the settings are not written yet");

    assert!(rig.env.runner.run_tagged(SAVE));
    rig.env.pump();
    assert!(released.load(Ordering::SeqCst));
}

#[test]
fn the_layout_switch_needs_a_settings_store() {
    let env = MainEnv::new();
    assert_eq!(env.vm.layout_switch_state(), None);
    assert!(!env.vm.workspace_frame_info().switch_available);

    let mut rig = Rig::new(LayoutChoice::Classic);
    assert_eq!(rig.env.vm.layout_switch_state().map(|(on, _)| on), Some(false));
    rig.env.vm.switch_layout();
    assert_eq!(rig.env.vm.layout_switch_state().map(|(on, _)| on), Some(true));
}

#[test]
fn the_frame_info_follows_the_module_and_the_view() {
    let mut rig = Rig::new(LayoutChoice::Workspace);
    let info = rig.env.vm.workspace_frame_info();
    assert!(info.switch_available && info.has_images && info.develop_available);
    assert_eq!(
        (info.chrome.module, info.chrome.view, info.chrome.fullscreen),
        (WorkspaceModule::Library, WorkspaceView::Loupe, false)
    );

    rig.run(ReviewCommand::SHOW_DEVELOP);

    assert_eq!(
        rig.env.vm.workspace_frame_info().chrome.module,
        WorkspaceModule::Develop
    );
}

#[test]
fn switching_the_layout_keeps_the_photo_and_the_zoom_and_is_stored() {
    let mut rig = Rig::new(LayoutChoice::Classic);
    rig.env.vm.next();
    rig.settle();
    let _ = rig.env.vm.viewer().borrow_mut().set_zoom(2.0);
    let zoom = rig.env.vm.viewer().borrow().effective_zoom();

    for layout in [LayoutChoice::Workspace, LayoutChoice::Classic] {
        rig.env.vm.switch_layout();
        rig.settle();

        assert_eq!(rig.current(), "b.jpg");
        assert_eq!(rig.env.vm.viewer().borrow().effective_zoom(), zoom);
        assert_eq!(lock(&rig.store.saved).last().map(|saved| saved.layout), Some(layout));
    }
}

// ---- "save CPU and RAM" ----------------------------------------------------------------------------------------------

#[test]
fn the_low_resource_switch_narrows_the_preload_before_it_kicks_and_is_stored() {
    for layout in [LayoutChoice::Classic, LayoutChoice::Workspace] {
        let mut rig = Rig::new(layout);
        assert_eq!(rig.env.vm.low_resource_state().map(|(on, _)| on), Some(false));
        rig.env.preload.clear_events();

        let changes = rig.env.vm.toggle_low_resource();

        assert_eq!(changes.workspace, layout == LayoutChoice::Workspace);
        assert_eq!(rig.env.preload.events(), ["low:true", "preload:0"]);
        assert_eq!(rig.env.preview_service.ram_limit(), LOW_RESOURCE_CACHE_BYTES);
        rig.settle();
        assert_eq!(rig.env.vm.low_resource_state().map(|(on, _)| on), Some(true));
        assert_eq!(
            lock(&rig.store.saved).last().map(|saved| saved.save_cpu_and_ram),
            Some(true)
        );
    }
}

#[test]
fn the_low_resource_switch_starts_no_preload_beside_a_survey() {
    let mut rig = Rig::workspace();
    rig.view(WorkspaceView::Survey);
    rig.env.preload.clear_events();

    rig.env.vm.toggle_low_resource();

    assert_eq!(rig.env.preload.events(), ["low:true"]);
}

#[test]
fn the_low_resource_switch_leaves_a_held_kick_held() {
    let mut rig = Rig::workspace();
    rig.env.vm.set_thumbnail_delay(Arc::new(|_: Duration| {}));
    rig.view(WorkspaceView::Grid);
    rig.env.vm.step_by(2);
    rig.env
        .settle_holding("the photo", &["PhotoReview.ThumbnailWait"], |_| false);
    rig.env.preload.clear_events();

    rig.env.vm.toggle_low_resource();

    assert_eq!(rig.env.preload.events(), ["low:true"]);
}

#[test]
fn a_quick_on_and_off_ends_off_and_saves_the_last_value() {
    let mut rig = Rig::workspace();
    rig.env.preload.clear_events();

    rig.env.vm.toggle_low_resource();
    rig.env.vm.toggle_low_resource();

    assert_eq!(
        rig.env.preload.events(),
        ["low:true", "preload:0", "low:false", "preload:0"]
    );
    let service = &rig.env.preview_service;
    assert!(service.capacity_bytes() > LOW_RESOURCE_CACHE_BYTES);
    assert_eq!(service.ram_limit(), service.capacity_bytes());
    rig.settle();
    assert_eq!(rig.env.vm.low_resource_state().map(|(on, _)| on), Some(false));
    assert_eq!(
        lock(&rig.store.saved).last().map(|saved| saved.save_cpu_and_ram),
        Some(false)
    );
}

#[test]
fn a_stored_low_resource_switch_applies_before_the_first_open() {
    let mut env = MainEnv::new();
    let store = Arc::new(FakeWorkspaceStore::default());
    env.vm.set_workspace_store(
        Arc::clone(&store) as Arc<dyn WorkspaceStore>,
        WorkspaceSettings {
            save_cpu_and_ram: true,
            ..WorkspaceSettings::default()
        },
    );
    assert_eq!(env.preload.events(), ["low:true"]);
    assert_eq!(env.preview_service.ram_limit(), LOW_RESOURCE_CACHE_BYTES);

    let (folder, _) = env.images("low_resource", &NAMES);
    env.open(&folder);

    assert_eq!(env.preload.count_of("low:true"), 1);
    assert!(lock(&store.saved).is_empty());
}

#[test]
fn without_a_settings_store_there_is_no_low_resource_switch() {
    let mut env = MainEnv::new();
    assert_eq!(env.vm.low_resource_state(), None);
    assert!(env.vm.toggle_low_resource().is_empty());
    assert!(env.preload.events().is_empty());
}

#[test]
fn ctrl_z_in_the_classic_quick_edit_leaves_the_file_undo_alone() {
    let mut rig = Rig::new(LayoutChoice::Classic);
    let moved = rig.files[0].clone();
    rig.env.vm.run_action(0);
    rig.settle();
    assert!(!Path::new(&moved).exists());

    rig.env.vm.toggle_edit_mode();
    rig.settle();
    rig.run(ReviewCommand::EDIT_UNDO);

    assert!(!Path::new(&moved).exists(), "the move was not undone");
    assert!(rig.env.vm.status_text().contains("press E, then Ctrl+Z"));
}
