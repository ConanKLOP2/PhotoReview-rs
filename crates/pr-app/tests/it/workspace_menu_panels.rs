//! The panels over the menu commands (`docs/WORKSPACE-PLAN.md`, W9): rating, collections, presets, export and the rating
//! segment of the toolbar. Rust-only, no C# counterpart. Real sidecar, collection and preset files under a `TempRoot`,
//! fake edit source and exporter. A click is a pointer outcome on an item of the snapshot.

use crate::support;

use std::collections::HashMap;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use pr_app::coordinators::develop::{EditAnswer, EditHandle, EditLook, EditSource, ToneRenderer};
use pr_app::coordinators::export::{EXPORT_THREAD, ExportFailure, ExportRequest, ExportStage, Exported, JpegExporter};
use pr_app::coordinators::metadata::SidecarMetadataWriter;
use pr_app::coordinators::metadata_index::{MetadataSource, PreloadGate};
use pr_app::input::primitives::{PointD, RectD, SizeD};
use pr_app::localization::feature_texts::{self, FeatureText};
use pr_app::viewmodels::main::{ChangeSet, WorkspaceStore};
use pr_app::workspace::builder::{Built, PanelBuilder, PanelUi};
use pr_app::workspace::interact::Outcome;
use pr_app::workspace::layout::{WorkspaceModule, WorkspaceView, compute};
use pr_app::workspace::panels::{self, PanelAction, PanelKind, PanelSnapshot, ShellSnapshot};
use pr_app::workspace::scene::{ItemKind, SceneItem, WidgetId};
use pr_app::workspace::snapshot::{PanelCache, compose};
use pr_app::workspace::toolbar;
use pr_core::abstractions::{FileReplacer, FileSystem, SystemClock};
use pr_core::edit::export_settings::{ExportDialogResult, ExportOptions};
use pr_core::edit::preset::{PresetStore, PresetValues};
use pr_core::edit::recipe::EditRecipe;
use pr_core::edit::store::Fingerprint;
use pr_core::io::physical::PhysicalFileSystem;
use pr_core::library::collections::CollectionStore;
use pr_core::library::json_store::StoreError;
use pr_core::library::meta::{ExifMeta, FlagValue, Stars, XmpMeta};
use pr_core::library::view::{Filter, SortKey, SortSpec};
use pr_core::metadata::{BackupStore, Flag, Label, LabelNames, Rating, SidecarWriter, XmpMetadata, read};
use pr_core::settings::workspace_settings::{LayoutChoice, WorkspaceSettings};
use pr_core::sync::CancelToken;
use pr_imaging::decode_types::PlatformImage;
use pr_imaging::develop::RenderScale;
use pr_imaging::develop::render::LookError;
use support::main_env::{EnvOptions, MainEnv};
use support::preview_fakes::lock;

// ---- fakes ------------------------------------------------------------------------------------------------------------------

struct NoStore;

impl WorkspaceStore for NoStore {
    fn save(&self, _value: &WorkspaceSettings) -> io::Result<()> {
        Ok(())
    }
}

/// `ReplaceFileW` in miniature (two renames), on files of the test root only.
struct RenameReplacer;

impl FileReplacer for RenameReplacer {
    fn is_read_only(&self, path: &Path) -> io::Result<bool> {
        Ok(std::fs::metadata(path)?.permissions().readonly())
    }

    fn replace(&self, target: &Path, replacement: &Path, displaced: &Path) -> io::Result<()> {
        std::fs::rename(target, displaced)?;
        std::fs::rename(replacement, target)
    }
}

/// An index that knows nothing: showing a collection needs one.
struct NoMetadata;

impl MetadataSource for NoMetadata {
    fn exif(&self, _photo: &str) -> Option<ExifMeta> {
        None
    }

    fn label_names(&self) -> LabelNames {
        LabelNames::default()
    }

    fn xmp(&self, _photo: &str, _names: &LabelNames) -> XmpMeta {
        XmpMeta {
            rating: Stars::from_value(0),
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

/// Recipes by file name.
#[derive(Default)]
struct Edits {
    recipes: Mutex<HashMap<String, EditRecipe>>,
    /// Every recipe fails to open.
    damaged: AtomicBool,
}

impl EditSource for Edits {
    fn lookup(&self, _photo: &str) -> EditAnswer {
        EditAnswer::Unchanged
    }

    fn reset(&self) {}

    fn open(&self, photo: &str) -> Result<EditHandle, String> {
        if self.damaged.load(Ordering::SeqCst) {
            return Err("damaged".to_owned());
        }
        Ok(EditHandle {
            recipe: lock(&self.recipes)
                .get(&MainEnv::leaf(photo))
                .cloned()
                .unwrap_or_default(),
            fingerprint: Fingerprint {
                hash: [0; 32],
                length: 1,
            },
        })
    }

    fn save(&self, photo: &str, handle: &EditHandle) -> Result<(), StoreError> {
        lock(&self.recipes).insert(MainEnv::leaf(photo), handle.recipe.clone());
        Ok(())
    }
}

#[derive(Default)]
struct Exporter {
    sources: Mutex<Vec<String>>,
}

impl JpegExporter for Exporter {
    fn export(
        &self,
        request: &ExportRequest,
        _cancel: &CancelToken,
        _stage: &dyn Fn(ExportStage),
    ) -> Result<Exported, ExportFailure> {
        lock(&self.sources).push(MainEnv::leaf(&request.source));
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

// ---- fixture ----------------------------------------------------------------------------------------------------------------

struct Setup {
    rating: bool,
    language: &'static str,
    /// Names of collections that hold `1.jpg`.
    collections: Vec<String>,
    /// Names of presets that set the temperature to 20.
    presets: Vec<String>,
}

impl Default for Setup {
    fn default() -> Self {
        Self {
            rating: true,
            language: "en",
            collections: Vec::new(),
            presets: Vec::new(),
        }
    }
}

struct Rig {
    env: MainEnv,
    folder: String,
    store: Arc<CollectionStore>,
    exporter: Arc<Exporter>,
    edits: Arc<Edits>,
    language: &'static str,
}

impl Rig {
    fn new() -> Self {
        Self::with(Setup::default())
    }

    /// Two JPEGs that each have a same-name RAW on disk (so each can be rated; only the JPEGs are listed), opened in the
    /// workspace with everything the panels act on.
    fn with(setup: Setup) -> Self {
        let mut env = MainEnv::with_options(EnvOptions {
            settings: Box::new(|settings| settings.raw_support_enabled = false),
            ..EnvOptions::default()
        });
        let fs: Arc<dyn FileSystem> = Arc::new(PhysicalFileSystem);
        let backups = BackupStore::new(Arc::clone(&fs), env.root.join("xmp-backup"), 16 * 1024 * 1024);
        let writer = SidecarWriter::new(
            Arc::clone(&fs),
            Arc::new(RenameReplacer),
            Arc::new(SystemClock),
            backups,
        );
        let writer = SidecarMetadataWriter::new(Arc::clone(&fs), writer, Box::new(LabelNames::default));
        env.vm.set_metadata_writer(Arc::new(writer), setup.rating);
        env.vm.set_metadata_index(Arc::new(NoMetadata), Arc::new(IdleGate));

        let (folder, paths) = env.images("album", &["1.jpg", "1.cr3", "2.jpg", "2.cr3"]);
        let file = env.root.join("data").join("collections.json");
        let store = Arc::new(CollectionStore::new(Arc::clone(&fs), file));
        for name in &setup.collections {
            store.create(name).expect("create");
            store.toggle(name, &paths[..1]).expect("toggle");
        }
        env.vm.set_collection_store(Arc::clone(&store));

        let presets = Arc::new(PresetStore::new(fs, env.root.join("data").join("presets.json")));
        for name in &setup.presets {
            let values = PresetValues {
                temperature: 20,
                ..PresetValues::default()
            };
            presets.save(name, values, None).expect("preset");
        }
        env.vm.set_preset_store(presets);

        let renderer: ToneRenderer = Arc::new(|_: &PlatformImage, look: &EditLook, _: RenderScale, _: &CancelToken| {
            Ok::<_, LookError>(Some(PlatformImage::Opaque(Arc::new(look.tone))))
        });
        let edits = Arc::new(Edits::default());
        env.vm.set_develop(edits.clone(), renderer);
        env.vm
            .set_edit_delay(Arc::new(|_: Duration, cancel: &CancelToken| !cancel.is_canceled()));
        let exporter = Arc::new(Exporter::default());
        env.vm.set_exporter(exporter.clone());
        env.vm.set_workspace_store(
            Arc::new(NoStore),
            WorkspaceSettings {
                layout: LayoutChoice::Workspace,
                ..WorkspaceSettings::default()
            },
        );
        env.open(&folder);
        let mut rig = Self {
            env,
            folder,
            store,
            exporter,
            edits,
            language: setup.language,
        };
        rig.settle();
        rig
    }

    fn settle(&mut self) -> ChangeSet {
        let mut changes = self.env.settle();
        changes.merge(self.env.settle_until("the edit renders", |env| {
            !env.vm.presenter().is_developing() && env.vm.is_idle()
        }));
        changes
    }

    fn develop(&mut self) {
        self.env.vm.show_module(WorkspaceModule::Develop);
        self.settle();
        assert!(self.env.vm.edit_recipe().is_some());
    }

    fn next(&mut self) {
        self.env.vm.next();
        self.settle();
    }

    fn open_other_folder(&mut self) {
        let (other, _) = self.env.images("other", &["9.jpg"]);
        self.env.open(&other);
        self.settle();
    }

    fn snapshot(&self, kind: PanelKind) -> PanelSnapshot {
        panels::read(kind, &self.env.vm, &ShellSnapshot::default())
    }

    fn built(&self, kind: PanelKind) -> Built {
        let area = RectD {
            x: 0.0,
            y: 0.0,
            width: 250.0,
            height: 600.0,
        };
        let mut builder = PanelBuilder::new(kind.owner(), area, self.language);
        panels::build(&self.snapshot(kind), &mut builder);
        builder.finish(false)
    }

    /// What a click on the item `index` of the panel means now.
    fn click(&self, kind: PanelKind, index: u32) -> Option<PanelAction> {
        let outcome = Outcome::Click {
            id: WidgetId {
                owner: kind.owner(),
                index,
            },
            at: PointD::default(),
            ctrl: false,
            shift: false,
        };
        panels::action(&outcome, None, &self.snapshot(kind))
    }

    fn apply(&mut self, action: &PanelAction) -> ChangeSet {
        let mut changes = panels::apply(&mut self.env.vm, action);
        changes.merge(self.settle());
        changes
    }

    fn press(&mut self, kind: PanelKind, index: u32) -> ChangeSet {
        let action = self.click(kind, index).expect("the item does something");
        self.apply(&action)
    }

    /// The button or check with this text.
    fn item(&self, kind: PanelKind, text: &str) -> SceneItem {
        self.built(kind)
            .items
            .into_iter()
            .find(|item| match &item.kind {
                ItemKind::Button { text: found, .. } | ItemKind::Check { text: found, .. } => found == text,
                _ => false,
            })
            .unwrap_or_else(|| panic!("no item {text} in {kind:?}"))
    }

    fn press_text(&mut self, kind: PanelKind, text: &str) -> ChangeSet {
        let index = self.item(kind, text).id.index;
        self.press(kind, index)
    }

    /// File names of the photos in the view.
    fn listed(&self) -> Vec<String> {
        let catalog = self.env.vm.catalog();
        (0..catalog.count())
            .map(|at| MainEnv::leaf(catalog.path_at(at)))
            .collect()
    }

    /// `(text, checked)` of the checks of the collections panel.
    fn rows(&self) -> Vec<(String, bool)> {
        self.built(PanelKind::Collections)
            .items
            .into_iter()
            .filter_map(|item| match item.kind {
                ItemKind::Check { text, checked } => Some((text, checked)),
                _ => None,
            })
            .collect()
    }

    fn row_names(&self) -> Vec<String> {
        self.rows().into_iter().map(|(text, _)| text).collect()
    }

    fn sidecar(&self, name: &str) -> Option<XmpMetadata> {
        let bytes = std::fs::read(Path::new(&self.folder).join(name)).ok()?;
        Some(read(&bytes, &LabelNames::default()).expect("sidecar"))
    }

    fn stars(&self, name: &str) -> u8 {
        self.sidecar(name)
            .and_then(|values| values.rating)
            .map_or(0, Rating::stars)
    }

    fn collection_names(&self) -> Vec<String> {
        self.store
            .load()
            .expect("load")
            .into_iter()
            .map(|collection| collection.name)
            .collect()
    }

    fn answer(&self, name: &str) {
        *lock(&self.env.dialog.text_answer) = Some(name.to_owned());
    }

    fn confirm(&self, answer: bool) {
        self.env.dialog.confirm_answer.store(answer, Ordering::SeqCst);
    }

    fn exported(&self) -> Vec<String> {
        lock(&self.exporter.sources).clone()
    }
}

fn not_run() -> String {
    feature_texts::english(FeatureText::ActionNotRun)
}

/// The item indexes of the rating panel and toolbar segment.
const TURN_ON: u32 = 0;
const FOUR_STARS: u32 = 14;
const PICKED: u32 = 20;
const RED: u32 = 30;
const QUICK: u32 = 40;

// ---- rating -----------------------------------------------------------------------------------------------------------------

#[test]
fn rating_off_shows_the_turn_on_button_and_nothing_turns_it_on_by_itself() {
    let mut rig = Rig::with(Setup {
        rating: false,
        ..Setup::default()
    });
    rig.next();

    assert!(!rig.env.vm.rating_enabled());
    let items = rig.built(PanelKind::Rating).items;
    assert!(!items.iter().any(|item| matches!(item.kind, ItemKind::Star { .. })));
    assert_eq!(rig.item(PanelKind::Rating, "Turn on ratings").id.index, TURN_ON);
    assert!(rig.click(PanelKind::Rating, FOUR_STARS).is_none());
    assert!(rig.built(PanelKind::ToolRating).items.is_empty());
}

#[test]
fn the_turn_on_button_turns_ratings_on_and_never_off_again() {
    let mut rig = Rig::with(Setup {
        rating: false,
        ..Setup::default()
    });
    let action = rig.click(PanelKind::Rating, TURN_ON).expect("button");

    rig.apply(&action);
    assert!(rig.env.vm.rating_enabled());
    rig.apply(&action);
    assert!(rig.env.vm.rating_enabled());
}

#[test]
fn a_click_on_stars_flag_or_label_writes_it_and_a_second_one_takes_it_off() {
    let mut rig = Rig::new();

    rig.press(PanelKind::Rating, FOUR_STARS);
    rig.press(PanelKind::Rating, PICKED);
    rig.press(PanelKind::Rating, RED);
    let written = rig.sidecar("1.xmp").expect("sidecar");
    assert_eq!(written.rating.map(Rating::stars), Some(4));
    assert_eq!(written.flag, Some(Flag::Picked));
    assert_eq!(written.label, Some(Label::Red));

    rig.press(PanelKind::Rating, FOUR_STARS);
    rig.press(PanelKind::Rating, PICKED);
    rig.press(PanelKind::Rating, RED);
    let cleared = rig.sidecar("1.xmp").expect("sidecar");
    assert_eq!(cleared.rating.map_or(0, Rating::stars), 0);
    assert_ne!(cleared.flag, Some(Flag::Picked));
    assert_eq!(cleared.label, None);
}

#[test]
fn a_click_drawn_for_a_photo_that_was_left_writes_nothing() {
    let mut rig = Rig::new();
    let action = rig.click(PanelKind::Rating, FOUR_STARS).expect("star");
    rig.next();

    rig.apply(&action);

    assert_eq!(rig.env.vm.status_text(), not_run());
    assert!(rig.sidecar("1.xmp").is_none() && rig.sidecar("2.xmp").is_none());
}

#[test]
fn a_click_then_a_move_of_the_file_does_not_rate_the_next_photo() {
    let mut rig = Rig::new();
    let action = rig.click(PanelKind::ToolRating, FOUR_STARS).expect("star");
    rig.env.vm.run_action(0); // move 1.jpg to Sorted
    rig.settle();

    rig.apply(&action);

    assert_eq!(rig.env.vm.status_text(), not_run());
    assert!(rig.sidecar("2.xmp").is_none());
}

#[test]
fn a_click_of_an_earlier_folder_load_does_nothing() {
    let mut rig = Rig::new();
    let actions = [
        rig.click(PanelKind::Rating, FOUR_STARS).expect("star"),
        rig.click(PanelKind::Rating, QUICK).expect("quick"),
        rig.click(PanelKind::Collections, 0).expect("show"),
        rig.click(PanelKind::Export, 0).expect("export"),
    ];
    rig.open_other_folder();

    for action in &actions {
        assert!(panels::apply(&mut rig.env.vm, action).is_empty(), "{action:?}");
    }
    rig.settle();
    assert!(rig.sidecar("1.xmp").is_none());
    assert!(rig.exported().is_empty());
}

#[test]
fn ratings_are_given_in_develop_too() {
    let mut rig = Rig::new();
    rig.develop();

    rig.press(PanelKind::Rating, FOUR_STARS);

    assert_eq!(rig.stars("1.xmp"), 4);
    assert!(rig.env.vm.is_edit_mode());
}

#[test]
fn the_selected_survey_cell_is_rated() {
    let mut rig = Rig::new();
    rig.env.vm.show_view(WorkspaceView::Compare);
    rig.settle();
    rig.env.vm.survey_select(1);
    rig.settle();

    rig.press(PanelKind::Rating, FOUR_STARS);

    assert_eq!(rig.stars("2.xmp"), 4);
    assert!(rig.sidecar("1.xmp").is_none());
}

#[test]
fn the_quick_collection_check_toggles_the_photo_and_shows_the_mark() {
    let mut rig = Rig::new();
    let checked = |rig: &Rig| match rig.item(PanelKind::Rating, "Quick Collection").kind {
        ItemKind::Check { checked, .. } => checked,
        other => panic!("{other:?}"),
    };
    assert!(!checked(&rig));

    let changes = rig.press(PanelKind::Rating, QUICK);
    assert!(changes.workspace);
    assert!(checked(&rig));

    rig.press(PanelKind::Rating, QUICK);
    assert!(!checked(&rig));
}

#[test]
fn the_toolbar_segment_takes_room_with_rating_on_and_means_what_the_panel_means() {
    let width = |rig: &Rig| match rig.snapshot(PanelKind::ToolRating) {
        PanelSnapshot::ToolRating(snapshot) => toolbar::rating::width(&snapshot),
        other => panic!("{other:?}"),
    };
    let off = Rig::with(Setup {
        rating: false,
        ..Setup::default()
    });
    assert_eq!(width(&off), 0.0);

    let mut rig = Rig::new();
    assert!(width(&rig) > 0.0);
    let right = rig
        .built(PanelKind::ToolRating)
        .items
        .iter()
        .map(|item| item.rect.right())
        .fold(0.0, f64::max);
    assert!(right <= width(&rig));
    rig.press(PanelKind::ToolRating, FOUR_STARS);
    assert_eq!(rig.stars("1.xmp"), 4);
}

// ---- collections ------------------------------------------------------------------------------------------------------------

fn trip() -> Rig {
    Rig::with(Setup {
        collections: vec!["Trip".to_owned()],
        ..Setup::default()
    })
}

/// Item indexes of the second row (`Trip`).
const TRIP_SHOW: u32 = 3;
const TRIP_RENAME: u32 = 4;
const TRIP_DELETE: u32 = 5;

#[test]
fn the_rows_count_the_photos_of_the_folder_with_the_quick_collection_first() {
    let rig = trip();

    assert_eq!(rig.row_names(), ["Quick Collection (0)", "Trip (1)"]);
    // Neither rename nor delete for the Quick Collection.
    let items = rig.built(PanelKind::Collections).items;
    assert!(items.iter().all(|item| item.id.index != 1 && item.id.index != 2));
    assert!(items.iter().any(|item| item.id.index == TRIP_RENAME));
}

#[test]
fn the_collections_are_read_once_per_revision() {
    let mut rig = trip();
    let mut cache = PanelCache::default();
    let shell = ShellSnapshot::default();
    let kinds = [PanelKind::Collections];
    cache.refresh(&rig.env.vm, &shell, &kinds);

    rig.next();
    cache.refresh(&rig.env.vm, &shell, &kinds);
    assert_eq!(cache.reads(PanelKind::Collections), 1);

    rig.press(PanelKind::Rating, QUICK);
    cache.refresh(&rig.env.vm, &shell, &kinds);
    assert_eq!(cache.reads(PanelKind::Collections), 2);
}

#[test]
fn a_collection_is_made_renamed_and_deleted_with_the_prompts_of_the_menu() {
    let mut rig = trip();
    let new = feature_texts::english(FeatureText::NewCollection);

    rig.answer("Work");
    let changes = rig.press_text(PanelKind::Collections, &new);
    assert!(changes.workspace, "the panel is read again");
    assert_eq!(rig.row_names(), ["Quick Collection (0)", "Trip (1)", "Work (0)"]);

    rig.answer("Travel");
    rig.press(PanelKind::Collections, TRIP_RENAME);
    assert_eq!(rig.collection_names(), ["Travel", "Work"]);

    rig.confirm(false);
    rig.press(PanelKind::Collections, TRIP_DELETE);
    assert_eq!(rig.collection_names(), ["Travel", "Work"]);
    rig.confirm(true);
    rig.press(PanelKind::Collections, TRIP_DELETE);
    assert_eq!(rig.collection_names(), ["Work"]);
}

#[test]
fn a_click_on_a_row_shows_only_that_collection_and_a_second_one_every_photo() {
    let mut rig = trip();

    rig.press(PanelKind::Collections, TRIP_SHOW);
    assert_eq!(rig.listed(), ["1.jpg"]);
    assert_eq!(rig.rows()[1], ("Trip (1)".to_owned(), true));

    rig.press(PanelKind::Collections, TRIP_SHOW);
    assert_eq!(rig.listed(), ["1.jpg", "2.jpg"]);
    assert_eq!(rig.rows()[1], ("Trip (1)".to_owned(), false));
}

#[test]
fn the_tooltip_of_a_row_holds_the_whole_name_and_the_count() {
    let long = "long name ".repeat(4).trim().to_owned();
    let rig = Rig::with(Setup {
        collections: vec![long.clone()],
        ..Setup::default()
    });
    let tips: Vec<String> = rig
        .built(PanelKind::Collections)
        .tips
        .into_iter()
        .map(|(_, text)| text)
        .collect();

    assert!(tips.contains(&format!("{long} (1)")), "{tips:?}");
    assert!(tips.contains(&"Quick Collection (0)".to_owned()), "{tips:?}");
}

/// The Quick Collection, which holds no photo, is asked for while the view cannot be applied: the sort by rating waits
/// for the metadata index. The panel read in that time marks its row.
fn pending_show_of_an_empty_collection(cache: &mut PanelCache) -> Rig {
    let mut rig = trip();
    let sort = SortSpec {
        key: SortKey::Rating,
        descending: false,
    };
    rig.env.vm.apply_library_view(Filter::default(), Some(sort));
    let show = rig.click(PanelKind::Collections, 0).expect("show");
    panels::apply(&mut rig.env.vm, &show);
    assert!(rig.env.vm.is_library_view_pending());
    assert_eq!(rig.rows()[0], ("Quick Collection (0)".to_owned(), true));
    cache.refresh(&rig.env.vm, &ShellSnapshot::default(), &[PanelKind::Collections]);
    rig
}

#[test]
fn a_waiting_show_that_is_dropped_later_reads_the_rows_again() {
    let mut cache = PanelCache::default();
    let mut rig = pending_show_of_an_empty_collection(&mut cache);

    rig.settle();

    assert_eq!(rig.env.vm.library_collection(), None);
    assert_eq!(rig.listed(), ["1.jpg", "2.jpg"]);
    assert!(cache.refresh(&rig.env.vm, &ShellSnapshot::default(), &[PanelKind::Collections]));
    assert_eq!(rig.rows()[0], ("Quick Collection (0)".to_owned(), false));
}

#[test]
fn clearing_a_waiting_show_reads_the_rows_again() {
    let mut cache = PanelCache::default();
    let mut rig = pending_show_of_an_empty_collection(&mut cache);

    let changes = rig.env.vm.clear_library_view();

    assert!(changes.workspace);
    assert!(cache.refresh(&rig.env.vm, &ShellSnapshot::default(), &[PanelKind::Collections]));
    assert_eq!(rig.rows()[0], ("Quick Collection (0)".to_owned(), false));
}

// ---- presets ----------------------------------------------------------------------------------------------------------------

#[test]
fn presets_are_empty_outside_develop() {
    let rig = Rig::with(Setup {
        presets: vec!["Warm".to_owned()],
        ..Setup::default()
    });

    assert!(rig.built(PanelKind::Presets).items.is_empty());
}

#[test]
fn presets_are_emptied_when_the_recipe_fails_to_open() {
    let mut rig = Rig::new();
    rig.edits.damaged.store(true, Ordering::SeqCst);
    let mut cache = PanelCache::default();
    let shell = ShellSnapshot::default();
    rig.env.vm.show_module(WorkspaceModule::Develop);
    cache.refresh(&rig.env.vm, &shell, &[PanelKind::Presets]);
    assert!(!rig.item(PanelKind::Presets, "Copy edits").enabled);

    rig.settle();

    assert!(!rig.env.vm.is_edit_mode());
    assert!(cache.refresh(&rig.env.vm, &shell, &[PanelKind::Presets]));
    assert!(rig.built(PanelKind::Presets).items.is_empty());
}

#[test]
fn copy_offers_paste_and_paste_changes_the_next_photo() {
    let mut rig = Rig::new();
    rig.develop();
    rig.env.vm.edit_adjust(1, false);
    rig.settle();
    let exposure = rig.env.vm.edit_recipe().map(|recipe| recipe.exposure);
    assert!(!rig.item(PanelKind::Presets, "Paste edits").enabled);

    let changes = rig.press_text(PanelKind::Presets, "Copy edits");
    assert!(changes.workspace);
    assert!(rig.item(PanelKind::Presets, "Paste edits").enabled);

    rig.next();
    assert_ne!(rig.env.vm.edit_recipe().map(|recipe| recipe.exposure), exposure);
    rig.press_text(PanelKind::Presets, "Paste edits");
    assert_eq!(rig.env.vm.edit_recipe().map(|recipe| recipe.exposure), exposure);
}

#[test]
fn a_preset_changes_the_photo_it_was_drawn_for_only() {
    let mut rig = Rig::with(Setup {
        presets: vec!["Warm".to_owned()],
        ..Setup::default()
    });
    rig.develop();
    let index = rig.item(PanelKind::Presets, "Warm").id.index;
    let stale = rig.click(PanelKind::Presets, index).expect("preset");
    rig.next();

    rig.apply(&stale);
    assert_eq!(rig.env.vm.status_text(), not_run());
    assert_eq!(rig.env.vm.edit_recipe().map(|recipe| recipe.temperature), Some(0));

    rig.press(PanelKind::Presets, index);
    assert_eq!(rig.env.vm.edit_recipe().map(|recipe| recipe.temperature), Some(20));
}

#[test]
fn a_saved_preset_appears_in_the_panel() {
    let mut rig = Rig::new();
    rig.develop();
    let mut cache = PanelCache::default();
    let shell = ShellSnapshot::default();
    cache.refresh(&rig.env.vm, &shell, &[PanelKind::Presets]);

    rig.answer("Cool");
    let changes = rig.press_text(PanelKind::Presets, "Save preset");

    assert!(changes.workspace);
    assert!(cache.refresh(&rig.env.vm, &shell, &[PanelKind::Presets]));
    rig.item(PanelKind::Presets, "Cool");
}

// ---- export -----------------------------------------------------------------------------------------------------------------

#[test]
fn the_export_button_exports_the_photo_it_was_drawn_for() {
    let mut rig = Rig::new();
    let stale = rig.click(PanelKind::Export, 0).expect("button");
    rig.next();

    rig.apply(&stale);
    assert_eq!(rig.env.vm.status_text(), not_run());
    assert!(rig.exported().is_empty());

    rig.press_text(PanelKind::Export, "Export");
    assert_eq!(rig.exported(), ["2.jpg"]);
}

#[test]
fn the_export_button_is_disabled_while_an_export_runs() {
    let mut rig = Rig::new();
    let action = rig.click(PanelKind::Export, 0).expect("button");
    assert!(rig.item(PanelKind::Export, "Export").enabled);

    panels::apply(&mut rig.env.vm, &action);
    rig.env
        .settle_holding("the export to stay queued", &[EXPORT_THREAD], |_| false);
    assert!(!rig.item(PanelKind::Export, "Export").enabled);

    rig.settle();
    assert!(rig.item(PanelKind::Export, "Export").enabled);
}

#[test]
fn without_a_photo_there_is_no_export_button() {
    let mut env = MainEnv::new();
    env.vm.set_exporter(Arc::new(Exporter::default()));

    for &kind in &[
        PanelKind::Export,
        PanelKind::Collections,
        PanelKind::Rating,
        PanelKind::Presets,
    ] {
        let mut builder = PanelBuilder::new(
            kind.owner(),
            RectD {
                x: 0.0,
                y: 0.0,
                width: 250.0,
                height: 600.0,
            },
            "en",
        );
        panels::build(&panels::read(kind, &env.vm, &ShellSnapshot::default()), &mut builder);
        assert!(builder.finish(false).items.is_empty(), "{kind:?}");
    }
}

fn keep_the_options(rig: &Rig, run: bool) {
    let result = ExportDialogResult {
        options: ExportOptions::default(),
        run,
        preset_changes: Vec::new(),
    };
    *lock(&rig.env.dialog.export_answer) = Some(result);
}

#[test]
fn the_export_options_button_opens_the_dialog_for_the_photo_it_was_drawn_for() {
    let mut rig = Rig::new();
    keep_the_options(&rig, true);
    let stale = rig.click(PanelKind::Export, 1).expect("button");
    rig.next();

    rig.apply(&stale);
    assert_eq!(rig.env.vm.status_text(), not_run());
    assert!(lock(&rig.env.dialog.export_requests).is_empty());

    rig.press_text(PanelKind::Export, "Export options…");
    assert_eq!(lock(&rig.env.dialog.export_requests).len(), 1);
    assert_eq!(rig.exported(), ["2.jpg"]);
}

#[test]
fn the_export_buttons_are_named_in_vietnamese() {
    let rig = Rig::with(Setup {
        language: "vi",
        ..Setup::default()
    });

    assert!(rig.item(PanelKind::Export, "Xuất ảnh").enabled);
    assert!(rig.item(PanelKind::Export, "Tùy chọn xuất…").enabled);
}

// ---- geometry ---------------------------------------------------------------------------------------------------------------

fn overlap(a: RectD, b: RectD) -> bool {
    a.x < b.right() - 1e-9 && b.x < a.right() - 1e-9 && a.y < b.bottom() - 1e-9 && b.y < a.bottom() - 1e-9
}

#[test]
fn the_filled_panels_stay_inside_their_places_without_overlap() {
    let long = "very-long-name-".repeat(6);
    let mut rig = Rig::with(Setup {
        collections: vec![long.clone(), "Trip".to_owned()],
        presets: vec![long],
        ..Setup::default()
    });
    for module in [WorkspaceModule::Library, WorkspaceModule::Develop] {
        rig.env.vm.show_module(module);
        rig.settle();
        for (width, height) in [(320.0, 240.0), (960.0, 500.0), (1024.0, 720.0), (2560.0, 1400.0)] {
            for language in ["en", "vi"] {
                let client = SizeD { width, height };
                let mut info = rig.env.vm.workspace_frame_info();
                info.language = language.to_owned();
                let layout = compute(client, 1.0, &info.chrome);
                let mut cache = PanelCache::default();
                cache.refresh(
                    &rig.env.vm,
                    &ShellSnapshot::default(),
                    &panels::visible(&info.chrome, &layout),
                );
                let composed = compose(&info, &cache, &mut PanelUi::default(), client, 1.0, None);
                // The part of each panel item that is on screen.
                let shown: Vec<(WidgetId, RectD)> = composed
                    .scene
                    .items()
                    .filter(|(item, _)| PanelKind::from_owner(item.id.owner).is_some())
                    .filter_map(|(item, clip)| {
                        let mut rect = item.rect;
                        if let Some(clip) = clip {
                            let top = rect.y.max(clip.y);
                            rect.height = rect.bottom().min(clip.bottom()) - top;
                            rect.y = top;
                        }
                        (rect.height > 0.0).then_some((item.id, rect))
                    })
                    .collect();
                for (at, (id, rect)) in shown.iter().enumerate() {
                    let inside = [layout.left, layout.right, layout.tool_bar]
                        .into_iter()
                        .flatten()
                        .any(|place| {
                            rect.x >= place.x - 1e-9
                                && rect.right() <= place.right() + 1e-9
                                && rect.y >= place.y - 1e-9
                                && rect.bottom() <= place.bottom() + 1e-9
                        });
                    assert!(inside, "{width}x{height} {module:?} {language}: {id:?} {rect:?}");
                    for (other, second) in &shown[at + 1..] {
                        assert!(
                            !overlap(*rect, *second),
                            "{width}x{height} {module:?} {language}: {id:?} and {other:?}"
                        );
                    }
                }
            }
        }
    }
}
