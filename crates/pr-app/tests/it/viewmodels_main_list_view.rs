//! A collection shown across folders (Rust-only): no session and no file action. Temporary photos and fakes only.

use crate::support;

use std::io;
use std::path::Path;
use std::sync::{Arc, Mutex};

use pr_app::coordinators::folder_load::state::ListReport;
use pr_app::coordinators::metadata::{MetadataFailure, MetadataWriter};
use pr_app::input::review_command::ReviewCommandType;
use pr_app::localization::workspace_texts::{self, WorkspaceText};
use pr_app::menus::collections::{CollectionAction, display_name};
use pr_app::viewmodels::main::{MAX_LIST_PHOTOS, WorkspaceStore, list_view_allows};
use pr_app::workspace::builder::PanelBuilder;
use pr_app::workspace::interact::Outcome;
use pr_app::workspace::layout::WorkspaceView;
use pr_app::workspace::panels::{self, PanelKind, ShellSnapshot};
use pr_app::workspace::scene::{ItemKind, WidgetId};
use pr_core::instance::ownership::FolderOpenDecision;
use pr_core::io::physical::PhysicalFileSystem;
use pr_core::library::collections::{CollectionStore, QUICK_COLLECTION};
use pr_core::metadata::{Rating, Replaced, XmpChange};
use pr_core::model::ImageSortMode;
use pr_core::settings::workspace_settings::{LayoutChoice, WorkspaceSettings};
use support::main_env::{MainEnv, RecordingOwnership, update_settings};
use support::preview_fakes::lock;

struct NoStore;

impl WorkspaceStore for NoStore {
    fn save(&self, _value: &WorkspaceSettings) -> io::Result<()> {
        Ok(())
    }
}

/// Writes nothing and records the photos.
#[derive(Default)]
struct Writer(Mutex<Vec<String>>);

impl MetadataWriter for Writer {
    fn write(
        &self,
        photo: &str,
        change: &XmpChange,
        _expected: Option<&XmpChange>,
    ) -> Result<Replaced, MetadataFailure> {
        lock(&self.0).push(MainEnv::leaf(photo));
        Ok(Replaced::Value {
            previous: XmpChange::Rating(Rating::new(1).expect("stars")),
            written: change.clone(),
        })
    }
}

/// Folder `one` (a, b) and folder `two` (c); the collection `Trip` holds the ones named, `one` is open.
struct Rig {
    env: MainEnv,
    store: Arc<CollectionStore>,
    writer: Arc<Writer>,
    one: String,
    two: String,
    /// a, b, c.
    paths: Vec<String>,
}

impl Rig {
    fn with(members: &[usize]) -> Self {
        let mut env = MainEnv::new();
        env.vm.set_workspace_store(
            Arc::new(NoStore),
            WorkspaceSettings {
                layout: LayoutChoice::Workspace,
                ..WorkspaceSettings::default()
            },
        );
        let (one, mut paths) = env.images("one", &["a.jpg", "b.jpg"]);
        let (two, others) = env.images("two", &["c.jpg"]);
        paths.extend(others);
        let file = env.root.join("data").join("collections.json");
        let store = Arc::new(CollectionStore::new(Arc::new(PhysicalFileSystem), file));
        let listed: Vec<String> = members.iter().map(|&at| paths[at].clone()).collect();
        store.add("Trip", &listed).expect("collection");
        env.vm.set_collection_store(Arc::clone(&store));
        let writer = Arc::new(Writer::default());
        env.vm.set_metadata_writer(writer.clone(), true);
        env.open(&one);
        Self {
            env,
            store,
            writer,
            one,
            two,
            paths,
        }
    }

    fn show(&mut self) {
        self.env.vm.open_collection_everywhere("Trip");
        self.env.settle();
    }

    fn refusal() -> String {
        workspace_texts::text_for("en", WorkspaceText::NotInList)
    }

    fn files_are_untouched(&self) {
        for path in &self.paths {
            assert!(Path::new(path).is_file(), "{path}");
        }
        assert!(!Path::new(&self.one).join("Sorted").exists());
        assert!(!Path::new(&self.one).join("Backup").exists());
        assert!(self.env.bin.recycled().is_empty());
        assert!(self.env.bin.permanently_deleted().is_empty());
    }
}

/// A name and a way to start a file action.
type Attempt = (&'static str, fn(&mut MainEnv));

#[test]
fn a_list_refuses_exactly_the_commands_for_files_and_folders() {
    use ReviewCommandType as C;
    let all = [
        C::Fullscreen,
        C::ExitFullscreen,
        C::Close,
        C::NextFolder,
        C::PreviousFolder,
        C::FirstImage,
        C::LastImage,
        C::Undo,
        C::ToggleCompare,
        C::RunAction,
        C::Recycle,
        C::Skip,
        C::ToggleFit,
        C::ZoomIn,
        C::ZoomOut,
        C::ZoomActualSize,
        C::ToggleInfoOverlay,
        C::Next,
        C::Previous,
        C::MoveToFolder,
        C::CopyToFolder,
        C::ClickZoom,
        C::FitWidth,
        C::FitHeight,
        C::ToggleKeepZoom,
        C::OpenFolder,
        C::CustomZoom,
        C::ToggleCaptureMember,
        C::FitWidth2,
        C::Refresh,
        C::OpenInDefaultEditor,
        C::RenameFile,
        C::SetRating,
        C::SetFlag,
        C::SetLabel,
        C::ToggleQuickCollection,
        C::MarkForSurvey,
        C::ToggleSurvey,
        C::SurveyPrevious,
        C::SurveyNext,
        C::SurveyDrop,
        C::ExportJpeg,
        C::ToggleEdit,
        C::EditSelect,
        C::EditAdjust,
        C::EditReset,
        C::ShowGrid,
        C::ShowLoupe,
        C::ShowDevelop,
        C::TwoPhotoView,
        C::TogglePanels,
        C::GridMove,
        C::CellSize,
        C::WorkspaceEscape,
        C::ZoomToggleActual,
        C::ToggleFilterBar,
        C::ToggleBeforeAfter,
        C::ToggleCrop,
        C::CopyEdits,
        C::PasteEdits,
        C::EditUndo,
        C::SelectAll,
        C::EditRedo,
        C::EditTurn,
        C::AddKeywords,
    ];
    for (value, kind) in all.into_iter().enumerate() {
        // The table is complete: the values are contiguous and in order.
        assert_eq!(kind as usize, value, "{kind:?}");
        let refused = matches!(
            kind,
            C::NextFolder
                | C::PreviousFolder
                | C::RunAction
                | C::Recycle
                | C::MoveToFolder
                | C::CopyToFolder
                | C::RenameFile
        );
        assert_eq!(list_view_allows(kind), !refused, "{kind:?}");
    }
}

#[test]
fn a_collection_of_two_folders_is_shown_under_its_name() {
    let mut rig = Rig::with(&[0, 2]);
    rig.env.preload.clear_events();

    rig.show();

    assert!(rig.env.vm.is_list_view());
    assert_eq!(rig.env.vm.list_title().as_deref(), Some("Trip"));
    assert_eq!(rig.env.names(), ["a.jpg", "c.jpg"]);
    assert!(rig.env.vm.folder_text().contains("Trip"));
    assert_eq!(rig.env.vm.shown_folder(), None);
    assert!(rig.env.vm.session().is_none());
    assert_eq!(
        rig.env.vm.status_text(),
        workspace_texts::list_loaded("en", 2, &ListReport::default())
    );
    // The window mode is on before the first preload of the list.
    let events = rig.env.preload.events();
    let window = events.iter().position(|event| event == "window:true");
    let preload = events.iter().position(|event| event.starts_with("preload:"));
    assert!(window.is_some() && window < preload, "{events:?}");
}

#[test]
fn every_file_command_is_refused_in_a_list_and_no_file_changes() {
    let mut rig = Rig::with(&[0, 2]);
    rig.show();
    let refused: [Attempt; 11] = [
        ("action move", |env| {
            env.vm.run_action(0);
        }),
        ("action copy", |env| {
            env.vm.run_action(1);
        }),
        ("action recycle", |env| {
            env.vm.run_action(2);
        }),
        ("delete", |env| {
            env.vm.recycle();
        }),
        ("move to", |env| {
            env.vm.move_to_folder(true);
        }),
        ("copy to", |env| {
            env.vm.copy_to_folder(false);
        }),
        ("rename", |env| {
            env.vm.rename_current("z");
        }),
        ("rename box", |env| {
            env.vm.prompt_rename_current();
        }),
        ("duplicates", |env| {
            env.vm.remove_duplicates(true);
        }),
        ("next folder", |env| {
            env.vm.navigate_sibling_folder(1).expect("refused, not an error");
        }),
        ("undo", |env| {
            env.vm.undo();
        }),
    ];

    for (name, command) in refused {
        rig.env.vm.set_status_text("");
        command(&mut rig.env);
        assert_eq!(rig.env.vm.status_text(), Rig::refusal(), "{name}");
        rig.env.settle();
    }
    // With photos selected the batch refuses.
    rig.env.vm.show_view(WorkspaceView::Grid);
    rig.env.vm.select_all_shown();
    assert_eq!(rig.env.vm.selected_count(), 2);
    for (name, command) in &refused[..6] {
        rig.env.vm.set_status_text("");
        command(&mut rig.env);
        assert_eq!(rig.env.vm.status_text(), Rig::refusal(), "{name} of a selection");
        rig.env.settle();
    }

    assert!(rig.env.vm.take_rename_prompt().is_none());
    assert_eq!(rig.env.names(), ["a.jpg", "c.jpg"]);
    assert!(lock(&rig.env.dialog.confirmations).is_empty());
    rig.files_are_untouched();
}

#[test]
fn a_list_writes_no_session() {
    let mut rig = Rig::with(&[0, 2]);
    rig.show();

    rig.env.vm.next();
    rig.env.settle();
    rig.env.vm.skip();
    rig.env.vm.first();
    rig.env.settle();
    rig.env.session_writer.flush();

    let one = rig.env.sessions.load(&rig.one).expect("session");
    assert_eq!(one.current_path.as_deref().map(MainEnv::leaf).as_deref(), Some("a.jpg"));
    assert!(one.skipped.is_empty());
    assert!(!rig.env.sessions.get_path(&rig.two).expect("path").exists());
}

#[test]
fn a_file_undo_waits_for_the_folder_and_leaving_returns_to_it() {
    let mut rig = Rig::with(&[1, 2]);
    rig.env.vm.run_action(0);
    rig.env.settle();
    let moved = Path::new(&rig.one).join("Sorted").join("a.jpg");
    assert!(moved.is_file());
    rig.show();

    rig.env.vm.undo();
    rig.env.settle();
    assert_eq!(rig.env.vm.status_text(), Rig::refusal());
    assert!(moved.is_file());

    rig.env.preload.clear_events();
    rig.env.vm.leave_list_view();
    rig.env.settle();
    assert!(!rig.env.vm.is_list_view());
    assert_eq!(rig.env.names(), ["b.jpg"]);
    assert_eq!(rig.env.preload.count_of("window:false"), 1);
    rig.env.vm.undo();
    rig.env.settle();
    assert!(Path::new(&rig.paths[0]).is_file());
    assert_eq!(rig.env.names(), ["a.jpg", "b.jpg"]);
}

#[test]
fn a_rating_and_its_undo_work_in_a_list() {
    let mut rig = Rig::with(&[0, 2]);
    rig.show();
    rig.env.vm.next();
    rig.env.settle();

    let stars = XmpChange::Rating(Rating::new(3).expect("stars"));
    rig.env.vm.apply_metadata(stars, false);
    rig.env.settle();
    rig.env.vm.undo();
    rig.env.settle();

    assert_eq!(*lock(&rig.writer.0), ["c.jpg", "c.jpg"]);
}

#[test]
fn a_photo_taken_out_of_the_collection_leaves_the_list_in_place() {
    let mut rig = Rig::with(&[0, 1, 2]);
    rig.show();
    rig.env.vm.next();
    rig.env.settle();
    let photo = rig.env.vm.catalog().current().expect("photo").path().to_owned();
    assert_eq!(MainEnv::leaf(&photo), "b.jpg");
    let epoch = rig.env.vm.folder_load_epoch();

    rig.env
        .vm
        .apply_collection_action(&photo, epoch, &CollectionAction::Toggle("Trip".to_owned()));
    rig.env.settle();

    assert_eq!(rig.env.names(), ["a.jpg", "c.jpg"]);
    assert_eq!(rig.env.vm.current_index(), 1);
    rig.files_are_untouched();
}

#[test]
fn run_again_reads_the_members_of_now() {
    let mut rig = Rig::with(&[0, 2]);
    rig.show();
    rig.store.add("Trip", &rig.paths[1..2]).expect("add");
    // Another window's change is read with the next list job.
    rig.env.vm.run_list_again();
    rig.env.settle();
    rig.env.vm.run_list_again();
    rig.env.settle();

    assert_eq!(rig.env.names(), ["a.jpg", "b.jpg", "c.jpg"]);
}

#[test]
fn a_sort_change_reads_the_list_again_and_keeps_it() {
    let mut rig = Rig::with(&[0, 2]);
    rig.show();
    let store = Arc::clone(&rig.env.store);
    rig.env.dialog.on_settings(move |_| {
        update_settings(&store, |settings| {
            settings.image_sort_mode = Some(ImageSortMode::NameDescending);
        });
        true
    });

    rig.env.vm.show_settings();
    rig.env.settle();

    assert!(rig.env.vm.is_list_view());
    assert_eq!(rig.env.names(), ["c.jpg", "a.jpg"]);
    // The photo on screen stays.
    assert_eq!(rig.env.vm.current_index(), 1);
}

#[test]
fn opening_a_folder_leaves_the_list() {
    let mut rig = Rig::with(&[0, 2]);
    rig.show();
    let two = rig.two.clone();

    rig.env.open(&two);

    assert!(!rig.env.vm.is_list_view());
    assert_eq!(rig.env.names(), ["c.jpg"]);
    assert!(rig.env.vm.session().is_some());
}

#[test]
fn switching_to_classic_opens_the_folder_of_the_current_photo() {
    let mut rig = Rig::with(&[0, 2]);
    rig.show();
    rig.env.vm.next();
    rig.env.settle();

    rig.env.vm.switch_layout();
    rig.env.settle();

    assert!(!rig.env.vm.is_list_view());
    assert_eq!(rig.env.names(), ["c.jpg"]);
    assert_eq!(rig.env.vm.shown_folder().map(MainEnv::leaf).as_deref(), Some("two"));
}

#[test]
fn a_collection_with_nothing_to_show_keeps_the_folder() {
    let mut rig = Rig::with(&[0]);
    let gone = Path::new(&rig.one).join("gone.jpg").to_string_lossy().into_owned();
    rig.store.add("Old", &[gone]).expect("collection");
    // Read the collections again.
    let one = rig.one.clone();
    rig.env.open(&one);

    rig.env.vm.open_collection_everywhere("Old");
    rig.env.settle();

    let report = ListReport {
        missing_files: 1,
        ..ListReport::default()
    };
    assert!(!rig.env.vm.is_list_view());
    assert_eq!(rig.env.names(), ["a.jpg", "b.jpg"]);
    assert_eq!(
        rig.env.vm.status_text(),
        workspace_texts::list_empty("en", "Old", &report)
    );
    assert_eq!(rig.env.preload.count_of("window:true"), 0);
}

#[test]
fn a_collection_above_the_limit_is_refused() {
    let mut rig = Rig::with(&[0]);
    let many: Vec<String> = (0..=MAX_LIST_PHOTOS)
        .map(|at| {
            Path::new(&rig.one)
                .join(format!("{at}.jpg"))
                .to_string_lossy()
                .into_owned()
        })
        .collect();
    rig.store.add("Huge", &many).expect("collection");
    let one = rig.one.clone();
    rig.env.open(&one);

    rig.env.vm.open_collection_everywhere("Huge");

    assert_eq!(
        rig.env.vm.status_text(),
        workspace_texts::list_too_long("en", "Huge", MAX_LIST_PHOTOS + 1, MAX_LIST_PHOTOS)
    );
    rig.env.settle();
    assert!(!rig.env.vm.is_list_view());
}

#[test]
fn the_panel_opens_a_collection_everywhere_and_leads_back() {
    let mut rig = Rig::with(&[0, 2]);
    let click = |rig: &mut Rig, wanted: &str, nth: usize| {
        let snapshot = panels::read(PanelKind::Collections, &rig.env.vm, &ShellSnapshot::default());
        let area = pr_app::input::primitives::RectD {
            x: 0.0,
            y: 0.0,
            width: 250.0,
            height: 600.0,
        };
        let mut builder = PanelBuilder::new(PanelKind::Collections.owner(), area, "en");
        panels::build(&snapshot, &mut builder);
        let index = builder
            .finish(false)
            .items
            .into_iter()
            .filter(|item| matches!(&item.kind, ItemKind::Button { text, .. } if text == wanted))
            .nth(nth)
            .unwrap_or_else(|| panic!("no button {wanted}"))
            .id
            .index;
        let outcome = Outcome::Click {
            id: WidgetId {
                owner: PanelKind::Collections.owner(),
                index,
            },
            at: pr_app::input::primitives::PointD::default(),
            ctrl: false,
            shift: false,
        };
        let action = panels::action(&outcome, None, &snapshot).expect("action");
        panels::apply(&mut rig.env.vm, &action);
        rig.env.settle();
    };

    // The first "open all" is the Quick Collection's.
    click(&mut rig, "\u{2197}", 1);
    assert_eq!(rig.env.names(), ["a.jpg", "c.jpg"]);

    click(
        &mut rig,
        &workspace_texts::text_for("en", WorkspaceText::BackToFolder),
        0,
    );
    assert!(!rig.env.vm.is_list_view());
    assert_eq!(rig.env.names(), ["a.jpg", "b.jpg"]);
}

#[test]
fn the_list_status_counts_what_is_left_out_in_both_languages() {
    let report = ListReport {
        missing_files: 1,
        unreachable_folders: 1,
        unreachable_files: 2,
        unsupported_files: 0,
    };

    assert_eq!(
        workspace_texts::list_loaded("en", 3, &report),
        "Photos shown: 3. No longer present: 1. On a drive that is not connected or a folder that cannot be read: 2"
    );
    assert_eq!(
        workspace_texts::list_loaded("vi", 3, &report),
        "Đang hiện 3 ảnh. Không còn tồn tại: 1. Trên ổ đĩa hoặc thư mục không đọc được: 2"
    );
}

#[test]
fn file_actions_are_refused_while_the_list_is_still_being_read() {
    let mut rig = Rig::with(&[1, 2]);
    rig.env.vm.run_action(0);
    rig.env.settle();
    let moved = Path::new(&rig.one).join("Sorted").join("a.jpg");
    assert!(moved.is_file());

    // The scan is queued and has not run: the folder's photos are still on screen.
    rig.env.vm.open_collection_everywhere("Trip");
    assert!(!rig.env.vm.is_list_view());
    let pressed: [Attempt; 6] = [
        ("delete", |env| {
            env.vm.recycle();
        }),
        ("move", |env| {
            env.vm.run_action(0);
        }),
        ("rename", |env| {
            env.vm.rename_current("z");
        }),
        ("rename box", |env| {
            env.vm.prompt_rename_current();
        }),
        ("duplicates", |env| {
            env.vm.remove_duplicates(true);
        }),
        ("undo", |env| {
            env.vm.undo();
        }),
    ];
    for (name, command) in pressed {
        rig.env.vm.set_status_text("");
        command(&mut rig.env);
        assert_eq!(rig.env.vm.status_text(), Rig::refusal(), "{name}");
    }
    rig.env.settle();

    assert!(rig.env.vm.is_list_view());
    assert_eq!(rig.env.names(), ["b.jpg", "c.jpg"]);
    assert!(rig.env.vm.take_rename_prompt().is_none());
    assert!(lock(&rig.env.dialog.confirmations).is_empty());
    assert!(moved.is_file());
    assert!(Path::new(&rig.paths[1]).is_file());
    assert!(rig.env.bin.recycled().is_empty());
    assert!(rig.env.bin.permanently_deleted().is_empty());
}

#[test]
fn classic_returns_to_the_previous_folder_when_the_photo_folder_is_refused() {
    let mut rig = Rig::with(&[0, 2]);
    rig.show();
    rig.env.vm.next();
    rig.env.settle();
    let ownership = RecordingOwnership::new();
    ownership.decide(&rig.two, FolderOpenDecision::OwnedByOtherInstance);
    rig.env.vm.set_folder_ownership(Some(ownership.clone()));

    rig.env.vm.switch_layout();
    rig.env.settle();

    let asked: Vec<String> = ownership
        .before_opens()
        .iter()
        .map(|folder| MainEnv::leaf(folder))
        .collect();
    assert_eq!(asked, ["two", "one"]);
    assert!(!rig.env.vm.is_list_view());
    assert_eq!(rig.env.names(), ["a.jpg", "b.jpg"]);
    // Why it is not the photo's folder is still said.
    assert!(rig.env.vm.status_text().contains("two"), "{}", rig.env.vm.status_text());
}

#[test]
fn classic_leaves_a_list_read_again_when_the_refusal_comes_first() {
    let mut rig = Rig::with(&[0, 2]);
    rig.show();
    rig.env.vm.next();
    rig.env.settle();
    rig.env.vm.run_list_again();
    let ownership = RecordingOwnership::new();
    ownership.decide(&rig.two, FolderOpenDecision::OwnedByOtherInstance);
    rig.env.vm.set_folder_ownership(Some(ownership.clone()));

    rig.env.vm.switch_layout();
    rig.env.settle_holding("the refusal", &["Scan"], |_| false);
    assert_eq!(ownership.before_opens().len(), 1);
    assert!(rig.env.vm.is_list_view());
    rig.env.settle();

    assert!(!rig.env.vm.is_list_view());
    assert_eq!(rig.env.names(), ["a.jpg", "b.jpg"]);
    assert!(rig.env.vm.status_text().contains("two"), "{}", rig.env.vm.status_text());
}

#[test]
fn a_quick_collection_never_stored_is_said_to_be_empty() {
    let mut rig = Rig::with(&[0]);

    rig.env.vm.open_collection_everywhere(QUICK_COLLECTION);
    rig.env.settle();

    let title = display_name(QUICK_COLLECTION, "en");
    assert_eq!(
        rig.env.vm.status_text(),
        workspace_texts::list_empty("en", &title, &ListReport::default())
    );
    assert!(!rig.env.vm.is_list_view());
}
