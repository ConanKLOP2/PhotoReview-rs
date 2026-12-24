//! Filter and sort in the workspace (`docs/WORKSPACE-PLAN.md`, W11): the filter panel, the sort segment of the toolbar
//! and the filter bar of the grid. Rust-only, no C# counterpart. Photos under a `TempRoot`, a fake metadata source and
//! sidecar writer. A click is a pointer outcome on an item of the snapshot.

use crate::support;

use std::collections::{HashMap, HashSet};
use std::io;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use pr_app::coordinators::metadata::{MetadataFailure, MetadataWriter};
use pr_app::coordinators::metadata_index::{MetadataSource, PreloadGate};
use pr_app::coordinators::thumbnail_loader::ThumbRequest;
use pr_app::input::primitives::{PointD, RectD, SizeD};
use pr_app::input::review_command::ReviewCommand;
use pr_app::localization::workspace_texts::{self, WorkspaceText};
use pr_app::menus::library::{FacetValue, LibraryAction};
use pr_app::viewmodels::main::{ChangeSet, WorkspaceStore};
use pr_app::workspace::builder::{Built, HEADER_INDEX, PanelBuilder, PanelUi};
use pr_app::workspace::interact::Outcome;
use pr_app::workspace::layout::{WorkspaceView, compute};
use pr_app::workspace::panels::{self, PanelAction, PanelKind, PanelSnapshot, ShellSnapshot, filter_bar, filters};
use pr_app::workspace::scene::{ItemKind, SceneItem, WidgetId};
use pr_app::workspace::snapshot::{PanelCache, compose};
use pr_app::workspace::toolbar::sort;
use pr_core::library::meta::{ExifMeta, FlagValue, Stars, XmpMeta};
use pr_core::library::view::{Filter, SortKey};
use pr_core::metadata::{LabelNames, Rating, Replaced, XmpChange};
use pr_core::settings::workspace_settings::{LayoutChoice, WorkspaceSettings};
use pr_core::time::DateTimeUtc;
use support::main_env::{EnvOptions, MainEnv};
use support::preview_fakes::lock;

// ---- fakes ------------------------------------------------------------------------------------------------------------------

struct NoStore;

impl WorkspaceStore for NoStore {
    fn save(&self, _value: &WorkspaceSettings) -> io::Result<()> {
        Ok(())
    }
}

struct IdleGate;

impl PreloadGate for IdleGate {
    fn wait_idle(&self, _timeout: Duration) -> bool {
        true
    }
}

struct Writer;

impl MetadataWriter for Writer {
    fn write(
        &self,
        _photo: &str,
        _change: &XmpChange,
        _expected: Option<&XmpChange>,
    ) -> Result<Replaced, MetadataFailure> {
        Ok(Replaced::Nothing)
    }
}

#[derive(Debug, Clone, Default)]
struct Photo {
    lens: String,
    iso: i32,
    stars: u8,
    picked: bool,
}

/// The values by file name, and how many files were read.
#[derive(Default)]
struct Source {
    photos: Mutex<HashMap<String, Photo>>,
    exif_reads: AtomicUsize,
    xmp_reads: AtomicUsize,
}

impl Source {
    fn reads(&self) -> usize {
        self.exif_reads.load(Ordering::SeqCst) + self.xmp_reads.load(Ordering::SeqCst)
    }

    fn photo(&self, path: &str) -> Photo {
        lock(&self.photos)
            .get(&MainEnv::leaf(path))
            .cloned()
            .unwrap_or_default()
    }
}

impl MetadataSource for Source {
    fn exif(&self, photo: &str) -> Option<ExifMeta> {
        self.exif_reads.fetch_add(1, Ordering::SeqCst);
        let values = self.photo(photo);
        Some(ExifMeta {
            camera: Some("Camera".to_owned()),
            lens: Some(values.lens),
            iso: Some(values.iso),
            captured: DateTimeUtc::from_ticks(638_000_000_000_000_000),
        })
    }

    fn label_names(&self) -> LabelNames {
        LabelNames::default()
    }

    fn xmp(&self, photo: &str, _names: &LabelNames) -> XmpMeta {
        self.xmp_reads.fetch_add(1, Ordering::SeqCst);
        let values = self.photo(photo);
        XmpMeta {
            rating: Stars::from_value(i64::from(values.stars)),
            flag: if values.picked {
                FlagValue::Pick
            } else {
                FlagValue::Unflagged
            },
            label: None,
        }
    }
}

// ---- fixture ----------------------------------------------------------------------------------------------------------------

struct Setup {
    rating: bool,
    vietnamese: bool,
    photos: Vec<(String, Photo)>,
}

fn photo(lens: &str, iso: i32, stars: u8, picked: bool) -> Photo {
    Photo {
        lens: lens.to_owned(),
        iso,
        stars,
        picked,
    }
}

/// `1.jpg` and `3.jpg` have five stars, `2.jpg` is picked.
impl Default for Setup {
    fn default() -> Self {
        Self {
            rating: true,
            vietnamese: false,
            photos: vec![
                ("1.jpg".to_owned(), photo("wide", 100, 5, false)),
                ("2.jpg".to_owned(), photo("tele", 200, 1, true)),
                ("3.jpg".to_owned(), photo("wide", 100, 5, false)),
                ("4.jpg".to_owned(), photo("zoom", 400, 0, false)),
            ],
        }
    }
}

struct Rig {
    env: MainEnv,
    source: Arc<Source>,
    language: &'static str,
}

impl Rig {
    fn new() -> Self {
        Self::with(Setup::default())
    }

    /// The photos of `setup`, opened in the workspace with an index and a writer.
    fn with(setup: Setup) -> Self {
        let mut env = MainEnv::with_options(EnvOptions {
            vietnamese: setup.vietnamese,
            ..EnvOptions::default()
        });
        let source = Arc::new(Source::default());
        lock(&source.photos).extend(setup.photos.iter().cloned());
        env.vm.set_metadata_index(source.clone(), Arc::new(IdleGate));
        env.vm.set_metadata_writer(Arc::new(Writer), setup.rating);
        env.vm.set_workspace_store(
            Arc::new(NoStore),
            WorkspaceSettings {
                layout: LayoutChoice::Workspace,
                ..WorkspaceSettings::default()
            },
        );
        let names: Vec<&str> = setup.photos.iter().map(|(name, _)| name.as_str()).collect();
        let (folder, _) = env.images("album", &names);
        env.open(&folder);
        env.settle();
        Self {
            env,
            source,
            language: if setup.vietnamese { "vi" } else { "en" },
        }
    }

    fn settle(&mut self) -> ChangeSet {
        self.env.settle()
    }

    fn open_other_folder(&mut self) {
        let (other, _) = self.env.images("other", &["9.jpg"]);
        self.env.open(&other);
        self.settle();
    }

    fn snapshot(&self, kind: PanelKind) -> PanelSnapshot {
        panels::read(kind, &self.env.vm, &ShellSnapshot::default())
    }

    fn panel(&self) -> filters::Snapshot {
        match self.snapshot(PanelKind::Filters) {
            PanelSnapshot::Filters(snapshot) => snapshot,
            other => panic!("{other:?}"),
        }
    }

    fn built_in(&self, kind: PanelKind, width: f64) -> Built {
        let area = RectD {
            x: 0.0,
            y: 0.0,
            width,
            height: 36.0,
        };
        let mut builder = PanelBuilder::new(kind.owner(), area, self.language);
        panels::build(&self.snapshot(kind), &mut builder);
        builder.finish(false)
    }

    fn built(&self, kind: PanelKind) -> Built {
        self.built_in(kind, 250.0)
    }

    fn click(&self, kind: PanelKind, index: u32) -> Option<PanelAction> {
        let outcome = Outcome::Click {
            id: WidgetId {
                owner: kind.owner(),
                index,
            },
            at: PointD::default(),
            ctrl: false,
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

    /// Presses the row of the filter panel that does `action`.
    fn choose(&mut self, action: &LibraryAction) -> ChangeSet {
        self.press(PanelKind::Filters, filters::value_index(action))
    }

    fn row(&self, action: &LibraryAction) -> Option<filters::Row> {
        self.panel()
            .rows
            .into_iter()
            .find(|row| row.action.as_ref() == Some(action))
    }

    fn has_text(&self, kind: PanelKind, text: &str) -> bool {
        self.built(kind).items.iter().any(|item| match &item.kind {
            ItemKind::Label { text: found }
            | ItemKind::Button { text: found, .. }
            | ItemKind::Check { text: found, .. } => found == text,
            _ => false,
        })
    }

    fn listed(&self) -> Vec<String> {
        let catalog = self.env.vm.catalog();
        (0..catalog.count())
            .map(|at| MainEnv::leaf(catalog.path_at(at)))
            .collect()
    }

    fn open_grid_bar(&mut self) {
        self.env.vm.enable_grid_for_tests();
        self.env.vm.show_view(WorkspaceView::Grid);
        self.env.vm.apply_workspace_command(ReviewCommand::TOGGLE_FILTER_BAR);
        self.settle();
    }

    /// The items the composed scene has for `kind` in a client of this size.
    fn composed(&self, kind: PanelKind, client: SizeD) -> Vec<SceneItem> {
        let info = self.env.vm.workspace_frame_info();
        let layout = compute(client, 1.0, &info.chrome);
        let mut cache = PanelCache::default();
        cache.refresh(
            &self.env.vm,
            &ShellSnapshot::default(),
            &panels::visible(&info.chrome, &layout),
        );
        compose(&info, &cache, &mut PanelUi::default(), client, 1.0, None)
            .scene
            .items()
            .filter(|(item, _)| item.id.owner == kind.owner())
            .map(|(item, _)| item.clone())
            .collect()
    }
}

fn lens(name: &str) -> LibraryAction {
    LibraryAction::Toggle(FacetValue::Lens(name.to_owned()))
}

fn stars(number: i64) -> LibraryAction {
    LibraryAction::Toggle(FacetValue::Rating(Stars::from_value(number)))
}

fn size(width: f64, height: f64) -> SizeD {
    SizeD { width, height }
}

fn overlap(a: RectD, b: RectD) -> bool {
    a.x < b.right() - 1e-9 && b.x < a.right() - 1e-9 && a.y < b.bottom() - 1e-9 && b.y < a.bottom() - 1e-9
}

fn assert_apart(items: &[SceneItem]) {
    for (at, item) in items.iter().enumerate() {
        for other in &items[at + 1..] {
            assert!(!overlap(item.rect, other.rect), "{item:?} over {other:?}");
        }
    }
}

// ---- the panel --------------------------------------------------------------------------------------------------------------

#[test]
fn opening_a_folder_and_showing_the_panels_reads_nothing() {
    let rig = Rig::new();
    let mut cache = PanelCache::default();
    cache.refresh(&rig.env.vm, &ShellSnapshot::default(), panels::ALL);

    assert_eq!(rig.source.reads(), 0);
    assert!(rig.has_text(PanelKind::Filters, "Read photo details"));
    assert!(rig.row(&lens("wide")).is_none());
}

#[test]
fn read_photo_details_lists_the_values_with_their_counts_and_changes_no_list() {
    let mut rig = Rig::new();
    let before = rig.listed();

    let changes = rig.choose(&LibraryAction::Read);

    assert!(changes.workspace);
    assert_eq!(rig.source.reads(), 8);
    assert_eq!(rig.row(&lens("wide")).expect("lens").text, "wide (2)");
    let iso = LibraryAction::Toggle(FacetValue::Iso(400));
    assert_eq!(rig.row(&iso).expect("iso").text, "400 (1)");
    assert_eq!(rig.listed(), before);
    assert!(rig.row(&LibraryAction::Read).is_none());
}

#[test]
fn ticking_a_value_filters_and_ticking_it_again_shows_every_photo() {
    let mut rig = Rig::new();
    rig.choose(&LibraryAction::Read);

    rig.choose(&lens("wide"));
    assert_eq!(rig.listed(), ["1.jpg", "3.jpg"]);
    assert!(rig.row(&lens("wide")).expect("lens").checked);

    rig.choose(&lens("wide"));
    assert_eq!(rig.listed().len(), 4);
    assert!(!rig.row(&lens("wide")).expect("lens").checked);
}

#[test]
fn a_tick_shows_while_the_values_are_still_being_read() {
    let mut rig = Rig::new();
    let epoch = rig.env.vm.folder_load_epoch();

    let changes = rig.env.vm.apply_library_action(epoch, &stars(5));

    assert!(changes.workspace);
    assert!(rig.env.vm.is_library_view_pending());
    assert!(rig.row(&stars(5)).expect("ticked").checked);
    rig.settle();
    assert_eq!(rig.listed(), ["1.jpg", "3.jpg"]);
}

#[test]
fn many_lenses_are_capped_a_ticked_one_stays_and_every_id_is_its_own() {
    let photos = (0..300)
        .map(|n| (format!("{n:03}.jpg"), photo(&format!("lens-{n:03}"), 100, 0, false)))
        .collect();
    let mut rig = Rig::with(Setup {
        photos,
        ..Setup::default()
    });
    rig.choose(&LibraryAction::Read);
    let epoch = rig.env.vm.folder_load_epoch();
    rig.env.vm.apply_library_action(epoch, &lens("lens-250"));
    rig.settle();

    let lenses = rig
        .panel()
        .rows
        .iter()
        .filter(|row| matches!(row.action, Some(LibraryAction::Toggle(FacetValue::Lens(_)))))
        .count();
    assert_eq!(lenses, 101);
    assert!(rig.row(&lens("lens-250")).expect("ticked").checked);
    let notes = rig
        .panel()
        .rows
        .iter()
        .filter(|row| row.kind == filters::RowKind::Note)
        .count();
    assert_eq!(notes, 2, "the shown count and the values left out");

    let mut seen = HashSet::new();
    for item in rig.built(PanelKind::Filters).items {
        assert!(seen.insert(item.id.index), "{item:?}");
        if item.id.index == HEADER_INDEX {
            assert!(matches!(item.kind, ItemKind::Header { .. }), "{item:?}");
        }
    }
}

#[test]
fn a_value_keeps_its_id_when_others_arrive_before_it() {
    let mut rig = Rig::new();
    let epoch = rig.env.vm.folder_load_epoch();
    rig.env.vm.apply_library_action(epoch, &lens("zoom"));
    let id_of = |rig: &Rig| {
        rig.built(PanelKind::Filters)
            .items
            .into_iter()
            .find(|item| matches!(&item.kind, ItemKind::Check { text, .. } if text.starts_with("zoom")))
            .expect("zoom")
            .id
            .index
    };
    let before = id_of(&rig);

    rig.settle();

    assert!(rig.row(&lens("tele")).is_some(), "values arrived before it");
    assert_eq!(id_of(&rig), before);
    rig.press(PanelKind::Filters, before);
    assert_eq!(rig.listed().len(), 4);
}

#[test]
fn a_click_of_an_earlier_folder_load_does_nothing() {
    let mut rig = Rig::new();
    rig.choose(&LibraryAction::Read);
    rig.open_grid_bar();
    let actions = [
        rig.click(PanelKind::Filters, filters::value_index(&lens("wide")))
            .expect("panel"),
        rig.click(PanelKind::ToolSort, sort::KEY).expect("sort"),
        rig.click(PanelKind::FilterBar, filter_bar::STARS + 5).expect("bar"),
    ];
    rig.open_other_folder();

    for action in &actions {
        assert!(panels::apply(&mut rig.env.vm, action).is_empty(), "{action:?}");
    }
    assert!(rig.env.vm.library_view().is_none());
    assert_eq!(rig.listed(), ["9.jpg"]);
}

#[test]
fn a_filter_without_a_match_is_dropped_and_the_panel_says_so_until_cleared() {
    let mut rig = Rig::new();
    let epoch = rig.env.vm.folder_load_epoch();
    let no_match = workspace_texts::text_for("en", WorkspaceText::NoMatch);

    rig.env.vm.apply_library_action(epoch, &stars(3));
    rig.settle();

    assert!(rig.env.vm.library_view().is_none());
    assert_eq!(rig.listed().len(), 4);
    assert!(rig.has_text(PanelKind::Filters, &no_match));

    rig.env.vm.clear_library_view();
    assert!(!rig.has_text(PanelKind::Filters, &no_match));

    rig.env.vm.apply_library_action(epoch, &stars(3));
    rig.settle();
    assert!(rig.has_text(PanelKind::Filters, &no_match));
    rig.open_other_folder();
    assert!(!rig.has_text(PanelKind::Filters, &no_match));
}

#[test]
fn the_values_are_counted_again_after_a_change_only() {
    let mut rig = Rig::new();
    rig.choose(&LibraryAction::Read);
    let shell = ShellSnapshot::default();
    let mut cache = PanelCache::default();
    let visible = [PanelKind::Filters];
    cache.refresh(&rig.env.vm, &shell, &visible);

    rig.env.vm.next();
    rig.settle();
    cache.refresh(&rig.env.vm, &shell, &visible);
    assert_eq!(cache.reads(PanelKind::Filters), 1, "another photo");

    let four = Rating::new(4).expect("rating");
    rig.env.vm.apply_metadata(XmpChange::Rating(four), false);
    rig.settle();
    cache.refresh(&rig.env.vm, &shell, &visible);
    assert_eq!(cache.reads(PanelKind::Filters), 2, "a rating");
    assert_eq!(rig.row(&stars(4)).expect("four stars").text.matches("(1)").count(), 1);

    rig.choose(&lens("wide"));
    cache.refresh(&rig.env.vm, &shell, &visible);
    assert_eq!(cache.reads(PanelKind::Filters), 3, "a tick");
}

#[test]
fn reading_does_not_count_the_folder_after_every_photo() {
    let photos = (0..200)
        .map(|n| (format!("{n:03}.jpg"), photo("lens", 100, 0, false)))
        .collect();
    let mut rig = Rig::with(Setup {
        photos,
        ..Setup::default()
    });
    let before = rig.env.vm.workspace_revisions().library;

    rig.choose(&LibraryAction::Read);

    let counted = rig.env.vm.workspace_revisions().library - before;
    assert!((2..=6).contains(&counted), "{counted}");
    assert_eq!(rig.row(&lens("lens")).expect("lens").text, "lens (200)");
}

#[test]
fn the_badges_of_the_cells_do_not_count_the_folder_one_by_one() {
    let mut rig = Rig::new();
    rig.env.vm.set_thumbnails(Box::new(|_| None));
    rig.env.vm.set_thumbnail_delay(Arc::new(|_: Duration| {}));
    let before = rig.env.vm.workspace_revisions().library;
    let read = rig.source.xmp_reads.load(Ordering::SeqCst);
    let cells = (0..rig.env.vm.catalog().count())
        .map(|at| ThumbRequest {
            path: rig.env.vm.catalog().path_at(at).to_owned(),
            stat: None,
        })
        .collect();

    rig.env.vm.want_thumbnails(cells, Vec::new());
    rig.settle();

    assert_eq!(
        rig.source.xmp_reads.load(Ordering::SeqCst),
        read + 4,
        "one badge per cell"
    );
    assert_eq!(rig.env.vm.workspace_revisions().library, before);
}

#[test]
fn rating_rows_are_there_with_rating_on_only() {
    let mut rig = Rig::with(Setup {
        rating: false,
        ..Setup::default()
    });
    rig.choose(&LibraryAction::Read);
    assert!(rig.row(&stars(5)).is_none());

    rig.env.vm.toggle_rating();
    rig.settle();
    rig.choose(&LibraryAction::Read);

    assert_eq!(rig.row(&stars(5)).expect("five stars").kind, filters::RowKind::Toggle);
}

// ---- the sort segment -------------------------------------------------------------------------------------------------------

#[test]
fn the_sort_button_goes_through_the_keys_and_skips_rating_when_off() {
    let cycle = |rating: bool| {
        let mut keys = vec![None];
        for _ in 0..8 {
            let last = keys.last().copied().flatten();
            keys.push(sort::next_key(last, rating));
        }
        keys
    };
    use SortKey::{Camera, CaptureDate, Iso, Lens, Name};
    let rating = Some(SortKey::Rating);
    let (name, date, iso) = (Some(Name), Some(CaptureDate), Some(Iso));
    let (camera, lens) = (Some(Camera), Some(Lens));
    assert_eq!(cycle(true), [None, name, date, rating, iso, camera, lens, None, name]);
    assert_eq!(cycle(false), [None, name, date, iso, camera, lens, None, name, date]);
    assert_eq!(sort::next_key(rating, false), iso);
}

#[test]
fn the_sort_segment_reads_no_file_until_a_key_needs_values_and_the_arrow_turns_the_list() {
    let mut rig = Rig::new();
    assert!(
        rig.click(PanelKind::ToolSort, sort::DIRECTION).is_none(),
        "folder order"
    );

    rig.press(PanelKind::ToolSort, sort::KEY);
    assert_eq!(rig.source.reads(), 0, "by name");
    rig.press(PanelKind::ToolSort, sort::DIRECTION);
    assert_eq!(rig.listed(), ["4.jpg", "3.jpg", "2.jpg", "1.jpg"]);

    rig.press(PanelKind::ToolSort, sort::KEY);
    assert!(rig.source.exif_reads.load(Ordering::SeqCst) > 0, "by capture date");
}

#[test]
fn the_sort_segment_takes_room_only_with_an_index_and_a_photo() {
    let width = |snapshot: PanelSnapshot| match snapshot {
        PanelSnapshot::ToolSort(snapshot) => sort::width(&snapshot),
        other => panic!("{other:?}"),
    };
    let bare = MainEnv::new();
    let snapshot = panels::read(PanelKind::ToolSort, &bare.vm, &ShellSnapshot::default());
    assert_eq!(width(snapshot), 0.0);

    let rig = Rig::new();
    let room = width(rig.snapshot(PanelKind::ToolSort));
    assert!(room > 0.0);
    for item in rig.built(PanelKind::ToolSort).items {
        assert!(item.rect.x >= 0.0 && item.rect.right() <= room, "{item:?}");
        assert!(item.rect.y >= 0.0 && item.rect.bottom() <= 36.0, "{item:?}");
    }
}

// ---- the filter bar ---------------------------------------------------------------------------------------------------------

#[test]
fn backslash_opens_the_filter_bar_in_the_grid_only() {
    let mut rig = Rig::new();
    rig.env.vm.enable_grid_for_tests();
    let toggle = |rig: &mut Rig| rig.env.vm.apply_workspace_command(ReviewCommand::TOGGLE_FILTER_BAR);

    assert!(toggle(&mut rig).is_empty(), "loupe");
    assert!(!rig.env.vm.library_filter_bar_open());

    rig.env.vm.show_view(WorkspaceView::Grid);
    assert!(toggle(&mut rig).workspace);
    assert!(rig.env.vm.library_filter_bar_open());
    assert!(!rig.built(PanelKind::FilterBar).items.is_empty());
    toggle(&mut rig);
    assert!(!rig.env.vm.library_filter_bar_open());
    assert!(rig.built(PanelKind::FilterBar).items.is_empty());

    rig.env.vm.switch_layout();
    assert!(toggle(&mut rig).is_empty(), "classic");
}

#[test]
fn the_filter_bar_lies_on_top_of_the_grid_and_filters_stars_and_flags() {
    let mut rig = Rig::new();
    rig.open_grid_bar();
    let client = size(1024.0, 720.0);
    let area = compute(client, 1.0, &rig.env.vm.workspace_frame_info().chrome).image_area;

    let items = rig.composed(PanelKind::FilterBar, client);
    assert_eq!(items.len(), 8);
    for item in &items {
        assert!(item.rect.x >= area.x && item.rect.right() <= area.right(), "{item:?}");
        assert!(item.rect.y >= area.y && item.rect.bottom() <= area.y + 32.0, "{item:?}");
    }
    assert_apart(&items);
    assert!(
        rig.click(PanelKind::FilterBar, filter_bar::CLEAR).is_none(),
        "nothing to clear"
    );

    rig.press(PanelKind::FilterBar, filter_bar::STARS + 5);
    assert_eq!(rig.listed(), ["1.jpg", "3.jpg"]);
    rig.press(PanelKind::FilterBar, filter_bar::STARS + 5);
    assert_eq!(rig.listed().len(), 4);

    rig.press(PanelKind::FilterBar, filter_bar::PICKED);
    assert_eq!(rig.listed(), ["2.jpg"]);
    rig.press(PanelKind::FilterBar, filter_bar::CLEAR);
    assert_eq!(rig.listed().len(), 4);
    assert_eq!(
        rig.env
            .vm
            .library_view()
            .map(|(filter, _)| filter.clone())
            .unwrap_or_default(),
        Filter::default()
    );
}

#[test]
fn the_filter_bar_stays_inside_a_narrow_grid_in_both_languages() {
    for vietnamese in [false, true] {
        let mut rig = Rig::with(Setup {
            vietnamese,
            ..Setup::default()
        });
        rig.open_grid_bar();
        let client = size(320.0, 240.0);
        let area = compute(client, 1.0, &rig.env.vm.workspace_frame_info().chrome).image_area;

        let items = rig.composed(PanelKind::FilterBar, client);

        assert!(!items.is_empty());
        for item in &items {
            assert!(
                item.rect.x >= area.x && item.rect.right() <= area.right() + 1e-9,
                "{item:?}"
            );
        }
        assert_apart(&items);
    }
}

#[test]
fn filter_rows_stay_inside_the_left_column_and_do_not_overlap() {
    let long = "lens ".repeat(40);
    for vietnamese in [false, true] {
        let mut rig = Rig::with(Setup {
            vietnamese,
            photos: vec![("1.jpg".to_owned(), photo(&long, 100, 5, true))],
            ..Setup::default()
        });
        rig.choose(&LibraryAction::Read);
        for client in [size(1024.0, 720.0), size(960.0, 500.0)] {
            let layout = compute(client, 1.0, &rig.env.vm.workspace_frame_info().chrome);
            let column = layout.left.expect("left column");

            let items = rig.composed(PanelKind::Filters, client);

            assert!(!items.is_empty());
            for item in &items {
                assert!(
                    item.rect.x >= column.x - 1e-9 && item.rect.right() <= column.right() + 1e-9,
                    "{item:?}"
                );
            }
            assert_apart(&items);
        }
        assert!(rig.built(PanelKind::Filters).tips.iter().any(|(_, tip)| *tip == long));
    }
}
