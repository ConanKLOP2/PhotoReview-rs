//! Places from GPS: what is read and when, the switch over the stacks, the groups and the map button. View model with a
//! fake location reader and a fake browser; real files under a `TempRoot`, the real stack store, a fake Recycle Bin.
//! Rust-only, no C# counterpart.

use crate::support;

use std::collections::HashMap;
use std::io;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use pr_app::coordinators::locations::{
    CurrentPlace, PlaceDeps, PlaceRead, PlaceTarget, PlacesView, UrlOpener, read_places,
};
use pr_app::coordinators::metadata_index::{MetadataSource, PreloadGate};
use pr_app::localization::place_texts;
use pr_app::services::contracts::ClipboardService;
use pr_app::viewmodels::main::WorkspaceStore;
use pr_app::workspace::interact::Outcome;
use pr_app::workspace::panels::{self, PanelAction, PanelKind, PanelSnapshot, ShellSnapshot, places};
use pr_app::workspace::scene::WidgetId;
use pr_core::abstractions::SourceReadPriority;
use pr_core::io::physical::PhysicalFileSystem;
use pr_core::library::meta::{ExifMeta, FlagValue, Stars, XmpMeta};
use pr_core::library::stacks::StackStore;
use pr_core::library::view::Filter;
use pr_core::metadata::LabelNames;
use pr_core::metadata::gps::GeoPoint;
use pr_core::settings::workspace_settings::{LayoutChoice, WorkspaceSettings};
use pr_core::sync::CancelToken;
use pr_imaging::gps::{LocationRead, LocationReader};
use support::main_env::{EnvOptions, MainEnv};

const FOUR: [&str; 4] = ["a.jpg", "b.jpg", "c.jpg", "d.jpg"];
const JOB: &str = "places";

struct NoStore;

impl WorkspaceStore for NoStore {
    fn save(&self, _value: &WorkspaceSettings) -> io::Result<()> {
        Ok(())
    }
}

/// Positions by file name; counts the reads.
#[derive(Default)]
struct Reader {
    places: Mutex<HashMap<String, LocationRead>>,
    reads: AtomicUsize,
}

impl LocationReader for Reader {
    fn read_location(&self, path: &str, _priority: SourceReadPriority) -> LocationRead {
        self.reads.fetch_add(1, Ordering::SeqCst);
        if !std::path::Path::new(path).exists() {
            return LocationRead::Failed("open error");
        }
        let places = self.places.lock().expect("places");
        places
            .get(&MainEnv::leaf(path))
            .copied()
            .unwrap_or(LocationRead::Absent)
    }
}

#[derive(Default)]
struct Browser {
    opened: Mutex<Vec<String>>,
    fails: bool,
}

impl UrlOpener for Browser {
    fn open(&self, url: &str) -> Result<(), String> {
        self.opened.lock().expect("opened").push(url.to_owned());
        if self.fails {
            Err("no browser".to_owned())
        } else {
            Ok(())
        }
    }
}

#[derive(Default)]
struct Clipboard(Arc<Mutex<Vec<String>>>);

impl ClipboardService for Clipboard {
    fn try_set_text(&self, text: &str) -> bool {
        self.0.lock().expect("clipboard").push(text.to_owned());
        true
    }
}

/// Five stars for `a.jpg` and `b.jpg`.
struct FiveStarsForTwo;

impl MetadataSource for FiveStarsForTwo {
    fn exif(&self, _photo: &str) -> Option<ExifMeta> {
        None
    }

    fn label_names(&self) -> LabelNames {
        LabelNames::default()
    }

    fn xmp(&self, photo: &str, _names: &LabelNames) -> XmpMeta {
        let stars = match MainEnv::leaf(photo).as_str() {
            "a.jpg" | "b.jpg" => 5,
            _ => 0,
        };
        XmpMeta {
            rating: Stars::from_value(stars),
            flag: FlagValue::Unflagged,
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

fn point(latitude: f64, longitude: f64) -> GeoPoint {
    GeoPoint::new(latitude, longitude, None).expect("valid")
}

struct Rig {
    env: MainEnv,
    reader: Arc<Reader>,
    browser: Arc<Browser>,
}

impl Rig {
    /// A folder of `FOUR` in the workspace layout: `places` by index, `stacks` collapsed (indices, top first).
    fn new(places: &[(usize, LocationRead)], stacks: &[&[usize]]) -> Self {
        Self::with(EnvOptions::default(), Browser::default(), places, stacks)
    }

    fn with(options: EnvOptions, browser: Browser, places: &[(usize, LocationRead)], stacks: &[&[usize]]) -> Self {
        let mut env = MainEnv::with_options(options);
        env.vm.set_workspace_store(
            Arc::new(NoStore),
            WorkspaceSettings {
                layout: LayoutChoice::Workspace,
                ..WorkspaceSettings::default()
            },
        );
        let file = env.root.join("data").join("stacks.json");
        let store = Arc::new(StackStore::new(Arc::new(PhysicalFileSystem), file));
        env.vm.set_stack_store(Arc::clone(&store));
        let reader = Arc::new(Reader::default());
        for &(at, read) in places {
            reader.places.lock().expect("places").insert(FOUR[at].to_owned(), read);
        }
        let browser = Arc::new(browser);
        env.vm.set_places(PlaceDeps {
            reader: reader.clone(),
            file_system: Arc::new(PhysicalFileSystem),
            runner: env.runner.clone(),
            opener: browser.clone(),
        });
        let (folder, paths) = env.images("album", &FOUR);
        for members in stacks {
            let members: Vec<String> = members.iter().map(|&at| paths[at].clone()).collect();
            assert!(store.group(&members, true).expect("group"));
        }
        env.open(&folder);
        Self { env, reader, browser }
    }

    fn reads(&self) -> usize {
        self.reader.reads.load(Ordering::SeqCst)
    }

    fn view(&self) -> PlacesView {
        self.env.vm.places_view().expect("connected")
    }

    fn open_panel(&mut self) {
        self.env.vm.want_panels(&[PanelKind::Places]);
        self.env.settle();
    }

    fn read_all(&mut self) {
        self.env.vm.read_all_places();
        self.env.settle();
    }

    fn only_with_place(&mut self, on: bool) {
        self.env.vm.set_place_filter(on);
        self.env.settle();
    }
}

fn found(latitude: f64, longitude: f64) -> LocationRead {
    LocationRead::Found(point(latitude, longitude))
}

#[test]
fn nothing_is_read_while_the_section_is_closed_and_the_photo_once_it_is_open() {
    let mut rig = Rig::new(&[(0, found(10.0, 106.0))], &[]);
    rig.env.vm.want_panels(&[]);
    rig.env.settle();
    assert_eq!(rig.reads(), 0);
    assert_eq!(rig.view().current, CurrentPlace::Reading);

    rig.open_panel();
    rig.open_panel();

    assert_eq!(rig.reads(), 1);
    assert_eq!(
        rig.view().current,
        CurrentPlace::Found {
            point: point(10.0, 106.0),
            city: None,
            country: None,
        }
    );
    assert_eq!(rig.view().summary.with, 1);
    assert!(rig.browser.opened.lock().expect("opened").is_empty());
}

#[test]
fn read_places_counts_the_folder_and_groups_it() {
    let places = [
        (0, found(10.0, 106.0)),
        (1, found(20.0, 30.0)),
        (2, found(20.0, 30.0)),
        (3, LocationRead::Failed("test")),
    ];
    let mut rig = Rig::new(&places, &[]);

    rig.read_all();

    assert_eq!(rig.reads(), 4);
    let view = rig.view();
    assert_eq!(view.running, None);
    assert_eq!(
        (view.summary.with, view.summary.without, view.summary.unreadable),
        (3, 0, 1)
    );
    let rows: Vec<(&str, usize)> = view
        .summary
        .rows
        .iter()
        .map(|row| (row.name.as_str(), row.members.len()))
        .collect();
    assert_eq!(rows, [("10.000, 106.000", 1), ("20.000, 30.000", 2)]);
}

#[test]
fn the_map_opens_only_on_a_click_and_its_numbers_have_a_dot_in_vietnamese() {
    let options = EnvOptions {
        vietnamese: true,
        ..EnvOptions::default()
    };
    let mut rig = Rig::with(options, Browser::default(), &[(0, found(-0.5, 7.25))], &[]);
    let copied = Arc::new(Mutex::new(Vec::new()));
    rig.env.vm.set_clipboard(Box::new(Clipboard(Arc::clone(&copied))));
    rig.open_panel();
    assert!(rig.browser.opened.lock().expect("opened").is_empty());

    let snapshot = panels::read(PanelKind::Places, &rig.env.vm, &ShellSnapshot::default());
    let PanelSnapshot::Places(shown) = &snapshot else {
        panic!("the places panel");
    };
    let point = point(-0.5, 7.25);
    let click = |index: u32| Outcome::Click {
        id: WidgetId {
            owner: PanelKind::Places.owner(),
            index,
        },
        at: Default::default(),
        ctrl: false,
        shift: false,
    };
    // The fixed items: copy, then open.
    assert_eq!(
        places::action(&click(0x4000_0000), None, shown),
        Some(places::Action::Copy(point))
    );
    let open = panels::action(&click(0x4000_0001), None, &snapshot).expect("open");
    assert_eq!(open, PanelAction::Places(places::Action::OpenMap(point)));

    panels::apply(&mut rig.env.vm, &open);
    rig.env.vm.copy_place(point);
    rig.env.settle();

    assert_eq!(
        *rig.browser.opened.lock().expect("opened"),
        ["https://www.openstreetmap.org/?mlat=-0.500000&mlon=7.250000#map=15/-0.500000/7.250000"]
    );
    assert_eq!(*copied.lock().expect("clipboard"), ["-0.500000, 7.250000"]);
}

#[test]
fn a_map_that_cannot_open_is_said_without_its_address() {
    let browser = Browser {
        fails: true,
        ..Browser::default()
    };
    let mut rig = Rig::with(EnvOptions::default(), browser, &[], &[]);

    rig.env.vm.open_place_map(point(10.0, 106.0));
    rig.env.settle();

    assert_eq!(rig.env.vm.status_text(), place_texts::open_failed("en"));
}

#[test]
fn the_switch_reads_the_photos_and_shows_those_with_a_place_until_it_is_off() {
    let mut rig = Rig::new(&[(0, found(10.0, 106.0)), (2, found(10.0, 106.0))], &[]);

    rig.only_with_place(true);

    assert_eq!(rig.reads(), 4);
    assert_eq!(rig.env.names(), ["a.jpg", "c.jpg"]);
    assert!(rig.view().only_with_place);

    rig.only_with_place(false);

    assert_eq!(rig.env.names(), FOUR);
}

#[test]
fn the_switch_works_before_the_stacks_and_a_restored_photo_keeps_its_place() {
    let mut rig = Rig::new(&[(0, found(10.0, 106.0)), (2, found(10.0, 106.0))], &[&[1, 2]]);
    assert_eq!(rig.env.names(), ["a.jpg", "b.jpg", "d.jpg"]);

    rig.only_with_place(true);
    // Of the stack only c has a place, and one photo is no stack.
    assert_eq!(rig.env.names(), ["a.jpg", "c.jpg"]);

    rig.env.vm.recycle();
    rig.env.settle();
    assert_eq!(rig.env.names(), ["c.jpg"]);

    rig.env.vm.undo();
    rig.env.settle();
    assert_eq!(rig.env.names(), ["a.jpg", "c.jpg"]);
    assert!(rig.view().only_with_place);

    rig.only_with_place(false);
    assert_eq!(rig.env.names(), ["a.jpg", "b.jpg", "d.jpg"]);
}

#[test]
fn the_switch_goes_off_with_a_message_when_no_photo_has_a_place() {
    let mut rig = Rig::new(&[], &[]);

    rig.only_with_place(true);

    assert!(!rig.view().only_with_place);
    assert_eq!(rig.env.names(), FOUR);
    assert_eq!(rig.env.vm.status_text(), place_texts::none_match("en"));
}

#[test]
fn a_click_on_a_place_opens_its_stack_and_selects_its_photos() {
    let places = [(0, found(10.0, 106.0)), (1, found(20.0, 30.0)), (2, found(20.0, 30.0))];
    let mut rig = Rig::new(&places, &[&[1, 2]]);
    rig.read_all();
    let view = rig.view();

    rig.env
        .vm
        .select_place(view.folder_epoch, &view.summary.rows[1].members);
    rig.env.settle();

    assert_eq!(rig.env.names(), FOUR);
    let selected: Vec<String> = rig
        .env
        .vm
        .selected_photos()
        .iter()
        .map(|path| MainEnv::leaf(path))
        .collect();
    assert_eq!(selected, ["b.jpg", "c.jpg"]);
}

#[test]
fn what_a_worker_found_for_the_folder_left_is_dropped() {
    let mut rig = Rig::new(&[(0, found(10.0, 106.0))], &[]);
    rig.env.vm.read_all_places();
    assert!(rig.env.runner.run_tagged(JOB), "the read is queued");
    let (other, _) = rig.env.images("other", &["a.jpg"]);

    rig.env.open(&other);

    let view = rig.view();
    assert_eq!(view.running, None);

    // Back in the folder left: nothing of the late read was kept.
    let album = rig.env.folder("album");
    rig.env.open(&album);

    let view = rig.view();
    assert_eq!((view.summary.with, view.summary.without), (0, 0));
    assert_eq!(view.current, CurrentPlace::Reading);
}

#[test]
fn the_switch_goes_off_when_the_folder_changes() {
    let mut rig = Rig::new(&[(0, found(10.0, 106.0))], &[]);
    rig.only_with_place(true);
    assert_eq!(rig.env.names(), ["a.jpg"]);
    let (other, _) = rig.env.images("other", &["a.jpg", "z.jpg"]);

    rig.env.open(&other);

    assert!(!rig.view().only_with_place);
    assert_eq!(rig.env.names(), ["a.jpg", "z.jpg"]);
}

#[test]
fn a_photo_removed_while_it_is_read_is_read_again_after_undo() {
    let mut rig = Rig::new(&[(0, found(10.0, 106.0)), (2, found(10.0, 106.0))], &[]);
    rig.env.vm.set_place_filter(true);
    rig.env.settle_holding("the read to wait", &[JOB], |_| false);
    rig.env.vm.recycle();
    rig.env.settle_holding("the photo to go", &[JOB], |_| false);
    assert_eq!(rig.env.names(), ["b.jpg", "c.jpg", "d.jpg"]);

    assert!(rig.env.runner.run_tagged(JOB), "the read is queued");
    rig.env.settle();
    assert_eq!(rig.env.names(), ["c.jpg"]);

    rig.env.vm.undo();
    rig.env.settle();

    assert_eq!(rig.env.names(), ["a.jpg", "c.jpg"]);
    assert_eq!(rig.view().summary.unreadable, 0);
}

#[test]
fn the_switch_gives_way_to_a_library_filter_that_still_matches() {
    let mut rig = Rig::new(&[(0, found(10.0, 106.0)), (2, found(10.0, 106.0))], &[]);
    rig.env
        .vm
        .set_metadata_index(Arc::new(FiveStarsForTwo), Arc::new(IdleGate));
    let filter = Filter {
        ratings: vec![Stars::from_value(5)],
        ..Filter::default()
    };
    rig.env.vm.apply_library_view(filter.clone(), None);
    rig.env.settle();
    assert_eq!(rig.env.names(), ["a.jpg", "b.jpg"]);
    rig.only_with_place(true);
    assert_eq!(rig.env.names(), ["a.jpg"]);

    rig.env.vm.recycle();
    rig.env.settle();

    assert_eq!(rig.env.vm.library_view(), Some((&filter, None)));
    assert_eq!(rig.env.names(), ["b.jpg"]);
    assert!(!rig.view().only_with_place);
    assert_eq!(rig.env.vm.status_text(), place_texts::none_match("en"));
}

#[test]
fn city_and_country_come_from_the_sidecar_and_a_cancelled_read_reports_nothing() {
    let env = MainEnv::new();
    let folder = env.folder("raw");
    let raw = env.add_image(&folder, "a.nef");
    let sidecar = "<x:xmpmeta xmlns:x=\"adobe:ns:meta/\"><rdf:RDF \
        xmlns:rdf=\"http://www.w3.org/1999/02/22-rdf-syntax-ns#\"><rdf:Description \
        xmlns:exif=\"http://ns.adobe.com/exif/1.0/\" xmlns:photoshop=\"http://ns.adobe.com/photoshop/1.0/\" \
        exif:GPSLatitude=\"10,46.5N\" exif:GPSLongitude=\"106,41.4E\" photoshop:City=\"Saigon\" \
        photoshop:Country=\"Vietnam\"/></rdf:RDF></x:xmpmeta>";
    std::fs::write(std::path::Path::new(&folder).join("a.xmp"), sidecar).expect("sidecar");
    let targets = [PlaceTarget {
        path: raw.clone(),
        files: vec![raw.clone()],
    }];
    let reader = Reader::default();
    let renames = Mutex::new(Vec::new());
    let cancel = CancelToken::new();
    let mut reads: Vec<(String, PlaceRead)> = Vec::new();

    let done = read_places(
        &reader,
        &PhysicalFileSystem,
        None,
        &targets,
        &renames,
        &cancel,
        &mut |batch| reads.extend(batch),
    );

    assert_eq!(done, Some(()));
    assert_eq!(reads.len(), 1);
    let read = &reads[0].1;
    assert_eq!(read.city.as_deref(), Some("Saigon"));
    assert_eq!(read.country.as_deref(), Some("Vietnam"));
    let position = read.point.expect("position");
    assert_eq!(pr_core::places::coordinates_text(position), "10.775000, 106.690000");
    assert_eq!(reader.reads.load(Ordering::SeqCst), 0, "the sidecar wins");

    cancel.cancel();
    let done = read_places(
        &reader,
        &PhysicalFileSystem,
        None,
        &targets,
        &renames,
        &cancel,
        &mut |_| panic!("nothing is reported"),
    );
    assert_eq!(done, None);
}

#[test]
fn the_texts_exist_in_both_languages() {
    let all = |code: &str| {
        [
            place_texts::panel(code),
            place_texts::reading(code),
            place_texts::no_place(code),
            place_texts::unreadable(code),
            place_texts::altitude(code, 12.0),
            place_texts::copy(code),
            place_texts::open_map(code),
            place_texts::read_places(code),
            place_texts::stop(code),
            place_texts::progress(code, 1, 2),
            place_texts::counts(code, 1, 2, 3),
            place_texts::only_with_place(code),
            place_texts::more(code, 2),
            place_texts::none_match(code),
            place_texts::hidden_by_filter(code),
            place_texts::copied(code),
            place_texts::copy_failed(code),
            place_texts::open_failed(code),
            place_texts::read_failed(code),
        ]
    };
    for (english, vietnamese) in all("en").iter().zip(&all("vi")) {
        assert_ne!(english, vietnamese);
        assert!(!english.is_empty() && !vietnamese.is_empty());
    }
}
