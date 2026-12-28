//! Photos taken in a row: the grouping, the read, the view model and the panel (no window). Rust-only, no C#
//! counterpart. A queued "bursts" job is a search still going.

use crate::support;

use std::collections::HashMap;
use std::io;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use pr_app::coordinators::bursts::{BurstDeps, BurstPhoto, DEFAULT_GAP_SECONDS, group, read_bursts};
use pr_app::coordinators::develop::{EditAnswer, EditHandle, EditSource, render_platform_image};
use pr_app::coordinators::metadata_index::{CheckedMetadataSource, MetadataSource, PreloadGate};
use pr_app::input::primitives::{PointD, RectD};
use pr_app::localization::burst_texts;
use pr_app::viewmodels::main::{BurstsResultView, BurstsView, WorkspaceStore};
use pr_app::workspace::builder::PanelBuilder;
use pr_app::workspace::interact::Outcome;
use pr_app::workspace::layout::{WorkspaceModule, WorkspaceView};
use pr_app::workspace::panels::{self, PanelKind, PanelSnapshot, ShellSnapshot};
use pr_app::workspace::scene::{ItemKind, SceneItem, WidgetId};
use pr_core::edit::recipe::EditRecipe;
use pr_core::edit::store::Fingerprint;
use pr_core::library::json_store::StoreError;
use pr_core::library::meta::{ExifMeta, Stars, XmpMeta};
use pr_core::library::view::Filter;
use pr_core::metadata::LabelNames;
use pr_core::settings::workspace_settings::{LayoutChoice, WorkspaceSettings, parse_text};
use pr_core::sync::CancelToken;
use pr_core::time::DateTimeUtc;
use support::main_env::MainEnv;
use support::preview_fakes::{TIMEOUT, lock};

const JOB: &str = "bursts";

/// Whole seconds after a fixed moment.
fn at(seconds: i64) -> DateTimeUtc {
    DateTimeUtc::from_ticks(638_000_000_000_000_000 + seconds * 10_000_000).expect("in range")
}

fn photo(path: &str, camera: &str, seconds: Option<i64>) -> BurstPhoto {
    BurstPhoto {
        path: path.to_owned(),
        camera: Some(camera.to_owned()),
        captured: seconds.map(at),
        ..BurstPhoto::default()
    }
}

/// The files of each shot of each run.
fn runs(photos: &[BurstPhoto]) -> Vec<Vec<Vec<String>>> {
    group(photos, DEFAULT_GAP_SECONDS)
        .runs
        .into_iter()
        .map(|run| run.frames)
        .collect()
}

fn frames(names: &[&[&str]]) -> Vec<Vec<String>> {
    names
        .iter()
        .map(|files| files.iter().map(|file| (*file).to_owned()).collect())
        .collect()
}

#[test]
fn a_gap_of_two_seconds_joins_and_of_three_splits() {
    let joined = [photo("a.jpg", "X", Some(0)), photo("b.jpg", "X", Some(2))];
    assert_eq!(runs(&joined), [frames(&[&["a.jpg"], &["b.jpg"]])]);
    let apart = [photo("a.jpg", "X", Some(0)), photo("b.jpg", "X", Some(3))];
    assert!(runs(&apart).is_empty());
    // The gap counts from the shot before, not from the first one.
    let chain = [
        photo("a.jpg", "X", Some(0)),
        photo("b.jpg", "X", Some(2)),
        photo("c.jpg", "X", Some(4)),
        photo("d.jpg", "X", Some(7)),
    ];
    assert_eq!(runs(&chain), [frames(&[&["a.jpg"], &["b.jpg"], &["c.jpg"]])]);
}

#[test]
fn two_cameras_interleaved_make_two_runs_ordered_by_time() {
    let photos = [
        photo("1.jpg", "Y", Some(1)),
        photo("2.jpg", "X", Some(0)),
        photo("3.jpg", "Y", Some(2)),
        photo("4.jpg", "X", Some(1)),
    ];
    assert_eq!(
        runs(&photos),
        [frames(&[&["2.jpg"], &["4.jpg"]]), frames(&[&["1.jpg"], &["3.jpg"]])]
    );
}

#[test]
fn equal_times_are_in_natural_name_order() {
    let photos = [
        photo("img10.jpg", "X", Some(0)),
        photo("img2.jpg", "X", Some(0)),
        photo("img9.jpg", "X", Some(0)),
    ];
    assert_eq!(runs(&photos), [frames(&[&["img2.jpg"], &["img9.jpg"], &["img10.jpg"]])]);
}

#[test]
fn a_shot_without_a_time_is_never_grouped_and_is_counted() {
    let mut unreadable = photo("c.jpg", "X", None);
    unreadable.unreadable = true;
    let photos = [photo("a.jpg", "X", Some(0)), photo("b.jpg", "X", None), unreadable];
    let grouped = group(&photos, DEFAULT_GAP_SECONDS);
    assert!(grouped.runs.is_empty());
    assert_eq!(grouped.without_time, 1);
}

#[test]
fn the_files_of_one_shot_are_one_frame_with_the_first_time_there_is() {
    let photos = [
        photo(r"D:\p\a.jpg", "X", None),
        photo(r"D:\p\a.cr2", "X", Some(0)),
        photo(r"D:\p\b.jpg", "X", Some(1)),
        photo(r"D:\p\B.cr2", "X", Some(1)),
    ];
    assert_eq!(
        runs(&photos),
        [frames(&[
            &[r"D:\p\a.jpg", r"D:\p\a.cr2"],
            &[r"D:\p\b.jpg", r"D:\p\B.cr2"]
        ])]
    );
    assert_eq!(group(&photos, DEFAULT_GAP_SECONDS).without_time, 0);
    // Two files of one shot are not a run, and the same name in another folder is another shot.
    assert!(runs(&photos[..2]).is_empty());
    let elsewhere = [photo(r"D:\p\a.jpg", "X", Some(0)), photo(r"D:\q\a.jpg", "X", Some(1))];
    assert_eq!(runs(&elsewhere), [frames(&[&[r"D:\p\a.jpg"], &[r"D:\q\a.jpg"]])]);
    // A pair listed as one entry brings its other file.
    let mut pair = photo(r"D:\p\a.jpg", "X", Some(0));
    pair.others = vec![r"D:\p\a.cr2".to_owned()];
    let both = [pair, photo(r"D:\p\b.jpg", "X", Some(1))];
    assert_eq!(
        runs(&both),
        [frames(&[&[r"D:\p\a.jpg", r"D:\p\a.cr2"], &[r"D:\p\b.jpg"]])]
    );
}

#[test]
fn one_photo_and_no_photo_have_no_run() {
    assert!(runs(&[photo("a.jpg", "X", Some(0))]).is_empty());
    assert!(runs(&[]).is_empty());
}

/// Camera and seconds by file name; a name in `failing` cannot be read, one in `panics` panics. `stars` for filters.
#[derive(Default)]
struct Source {
    shots: Mutex<HashMap<String, (&'static str, i64)>>,
    failing: Mutex<Vec<String>>,
    stars: Mutex<Vec<String>>,
    panics: AtomicBool,
    reads: AtomicUsize,
    /// Holds the 26th read: says it is there, then waits to be let go.
    pause: Mutex<Option<(Sender<()>, Receiver<()>)>>,
}

impl Source {
    fn xmp_of(&self, photo: &str) -> XmpMeta {
        let five = lock(&self.stars).contains(&MainEnv::leaf(photo));
        XmpMeta {
            rating: Stars::from_value(if five { 5 } else { 0 }),
            ..XmpMeta::default()
        }
    }
}

impl CheckedMetadataSource for Source {
    fn stored_label_names(&self) -> LabelNames {
        LabelNames::default()
    }

    fn try_exif(&self, photo: &str) -> io::Result<Option<ExifMeta>> {
        assert!(!self.panics.load(Ordering::SeqCst), "asked to panic");
        let before = self.reads.fetch_add(1, Ordering::SeqCst);
        let pause = if before == 25 { lock(&self.pause).take() } else { None };
        if let Some((reached, release)) = pause {
            reached.send(()).expect("the test waits");
            release.recv_timeout(TIMEOUT).expect("let go");
        }
        let name = MainEnv::leaf(photo);
        if lock(&self.failing).contains(&name) {
            return Err(io::Error::other("unreadable"));
        }
        Ok(lock(&self.shots).get(&name).map(|&(camera, seconds)| ExifMeta {
            camera: Some(camera.to_owned()),
            captured: Some(at(seconds)),
            ..ExifMeta::default()
        }))
    }

    fn try_xmp(
        &self,
        photo: &str,
        _sidecar: Option<&Path>,
        _names: &LabelNames,
        _embedded: bool,
    ) -> io::Result<XmpMeta> {
        Ok(self.xmp_of(photo))
    }
}

impl MetadataSource for Source {
    fn exif(&self, _photo: &str) -> Option<ExifMeta> {
        None
    }

    fn label_names(&self) -> LabelNames {
        LabelNames::default()
    }

    fn xmp(&self, photo: &str, _names: &LabelNames) -> XmpMeta {
        self.xmp_of(photo)
    }
}

struct Idle;

impl PreloadGate for Idle {
    fn wait_idle(&self, _timeout: Duration) -> bool {
        true
    }
}

struct NoEdits;

impl EditSource for NoEdits {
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

struct NoStore;

impl WorkspaceStore for NoStore {
    fn save(&self, _value: &WorkspaceSettings) -> io::Result<()> {
        Ok(())
    }
}

#[test]
fn the_read_reports_progress_counts_failures_and_stops_when_cancelled() {
    let source = Source::default();
    lock(&source.failing).push("7.jpg".to_owned());
    let photos: Vec<BurstPhoto> = (0..60)
        .map(|number| BurstPhoto {
            path: format!("{number}.jpg"),
            ..BurstPhoto::default()
        })
        .collect();
    let mut told = Vec::new();
    let renames = Mutex::default();
    let found = read_bursts(
        &source,
        &Idle,
        photos.clone(),
        &renames,
        &CancelToken::new(),
        &mut |done| told.push(done),
    )
    .expect("not cancelled");
    assert_eq!(told, [25, 50]);
    assert_eq!(found.unreadable, ["7.jpg"]);
    assert_eq!(found.grouped.without_time, 59);

    let cancel = CancelToken::new();
    cancel.cancel();
    assert_eq!(
        read_bursts(&source, &Idle, photos, &renames, &cancel, &mut |_| {}),
        None
    );
}

#[test]
fn videos_are_not_read_and_make_no_run() {
    let source = Source::default();
    lock(&source.shots)
        .extend([("a.mp4", 0), ("b.MOV", 1), ("c.jpg", 100)].map(|(name, seconds)| (name.to_owned(), ("X", seconds))));
    let photos: Vec<BurstPhoto> = ["a.mp4", "b.MOV", "c.jpg"]
        .map(|path| BurstPhoto {
            path: path.to_owned(),
            ..BurstPhoto::default()
        })
        .into();
    let renames = Mutex::default();
    let found = read_bursts(&source, &Idle, photos, &renames, &CancelToken::new(), &mut |_| {}).expect("not cancelled");
    assert!(found.grouped.runs.is_empty());
    assert_eq!(found.grouped.without_time, 0);
    assert_eq!(source.reads.load(Ordering::SeqCst), 1);
    assert_eq!(found.photos.len(), 1);
}

struct Rig {
    env: MainEnv,
    source: Arc<Source>,
}

impl Rig {
    /// `shots` (name, seconds; `None`: no capture time) of one camera, open in the grid of the workspace.
    fn new(shots: &[(&str, Option<i64>)]) -> Self {
        let mut env = MainEnv::new();
        env.vm.set_workspace_store(
            Arc::new(NoStore),
            WorkspaceSettings {
                layout: LayoutChoice::Workspace,
                ..WorkspaceSettings::default()
            },
        );
        let source = Arc::new(Source::default());
        lock(&source.shots).extend(
            shots
                .iter()
                .filter_map(|&(name, seconds)| Some((name.to_owned(), ("X", seconds?)))),
        );
        let runner = env.runner.clone();
        env.vm.set_bursts(BurstDeps {
            source: source.clone(),
            gate: Arc::new(Idle),
            runner,
        });
        let names: Vec<&str> = shots.iter().map(|&(name, _)| name).collect();
        let (folder, _) = env.images("album", &names);
        env.open(&folder);
        env.vm.show_view(WorkspaceView::Grid);
        env.settle();
        Self { env, source }
    }

    /// Two runs apart: `b`, `c` and `d`, `e`; `a` has no time.
    fn two_runs() -> Self {
        Self::new(&[
            ("a.jpg", None),
            ("b.jpg", Some(0)),
            ("c.jpg", Some(1)),
            ("d.jpg", Some(100)),
            ("e.jpg", Some(101)),
        ])
    }

    fn find(&mut self) {
        self.env.vm.find_bursts();
        self.env.settle();
    }

    fn view(&self) -> BurstsView {
        self.env.vm.bursts_view().expect("connected")
    }

    fn result(&self) -> Arc<BurstsResultView> {
        self.view().result.expect("a result")
    }

    /// The number of shots of each row.
    fn rows(&self) -> Vec<usize> {
        self.result().rows.iter().map(|row| row.photos).collect()
    }

    /// A click on the row at `at`.
    fn select(&mut self, at: usize) {
        let view = self.view();
        let run = self.result().rows[at].run;
        self.env.vm.select_burst(view.folder_epoch, view.search, run);
        self.env.settle();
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
        MainEnv::leaf(self.env.vm.catalog().current().expect("a photo").path())
    }

    fn built(&self, language: &str) -> Vec<SceneItem> {
        let snapshot = panels::read(PanelKind::Bursts, &self.env.vm, &ShellSnapshot::default());
        let area = RectD {
            x: 0.0,
            y: 0.0,
            width: 240.0,
            height: 600.0,
        };
        let mut builder = PanelBuilder::new(PanelKind::Bursts.owner(), area, language);
        panels::build(&snapshot, &mut builder);
        builder.finish(false).items
    }

    /// A click on the panel item whose text starts with `start`.
    fn click(&mut self, start: &str) {
        let item = self
            .built("en")
            .into_iter()
            .find(|item| text_of(item).is_some_and(|text| text.starts_with(start)))
            .unwrap_or_else(|| panic!("no item {start}"));
        let snapshot: PanelSnapshot = panels::read(PanelKind::Bursts, &self.env.vm, &ShellSnapshot::default());
        let outcome = Outcome::Click {
            id: WidgetId {
                owner: PanelKind::Bursts.owner(),
                index: item.id.index,
            },
            at: PointD::default(),
            ctrl: false,
            shift: false,
        };
        let action = panels::action(&outcome, None, &snapshot).expect("the item does something");
        panels::apply(&mut self.env.vm, &action);
        self.env.settle();
    }
}

fn text_of(item: &SceneItem) -> Option<&str> {
    match &item.kind {
        ItemKind::Label { text } | ItemKind::Button { text, .. } | ItemKind::Header { text, .. } => Some(text),
        _ => None,
    }
}

fn texts(items: &[SceneItem]) -> Vec<&str> {
    items.iter().filter_map(text_of).collect()
}

#[test]
fn a_search_shows_its_progress_and_ends_with_the_runs() {
    let mut rig = Rig::two_runs();
    assert!(rig.view().can_find);
    rig.env.vm.find_bursts();
    assert_eq!(rig.view().running, Some((0, 5)));
    assert!(!rig.view().can_find);
    assert!(!rig.env.vm.is_idle());
    // A second click starts nothing.
    rig.env.vm.find_bursts();
    assert_eq!(rig.env.runner.count_of(JOB), 1);

    rig.env.settle();
    assert_eq!(rig.view().running, None);
    assert_eq!(rig.rows(), [2, 2]);
    let result = rig.result();
    assert_eq!((result.without_time, result.unreadable, result.more), (1, 0, 0));
    assert_eq!(result.rows[0].names, "b.jpg, c.jpg");
}

#[test]
fn stop_a_folder_change_and_a_close_drop_the_search() {
    let mut rig = Rig::two_runs();
    rig.env.vm.find_bursts();
    rig.env.vm.stop_bursts();
    assert_eq!(rig.view().running, None);
    rig.env.settle();
    assert_eq!(rig.view().result, None);
    assert_eq!(
        rig.source.reads.load(Ordering::SeqCst),
        0,
        "the worker was told to stop"
    );

    // A result goes with its folder.
    let (other, _) = rig.env.images("other", &["x.jpg", "y.jpg"]);
    let (third, _) = rig.env.images("third", &["v.jpg", "w.jpg"]);
    rig.find();
    assert!(rig.view().result.is_some());
    rig.env.vm.open_folder(&third, None).expect("open");
    assert_eq!(rig.view().result, None);
    // The list is still the old one until the folder is read.
    assert!(!rig.view().can_find);
    rig.env.vm.find_bursts();
    assert_eq!(rig.env.runner.count_of(JOB), 0);
    rig.env.settle();
    assert_eq!(rig.view().result, None);

    rig.env.vm.find_bursts();
    rig.env.vm.open_folder(&other, None).expect("open");
    assert_eq!(rig.view().running, None, "cancelled with the folder");
    rig.env.settle();
    assert_eq!(rig.view().result, None);

    rig.env.vm.find_bursts();
    rig.env.vm.close_session();
    assert_eq!(rig.view().running, None);
}

#[test]
fn photos_that_could_not_be_read_are_counted_apart() {
    let mut rig = Rig::two_runs();
    lock(&rig.source.failing).push("d.jpg".to_owned());
    rig.find();
    assert_eq!(rig.rows(), [2]);
    let result = rig.result();
    // `e` is alone now; `a` has no time.
    assert_eq!((result.without_time, result.unreadable), (1, 1));
}

#[test]
fn a_worker_that_panics_ends_the_search_with_a_message() {
    let mut rig = Rig::two_runs();
    rig.source.panics.store(true, Ordering::SeqCst);
    rig.find();
    assert!(rig.view().failed);
    assert_eq!(rig.view().running, None);
    assert_eq!(rig.env.vm.status_text(), burst_texts::failed("en"));
}

#[test]
fn a_run_follows_a_rename_and_loses_what_is_deleted_until_undo() {
    let mut rig = Rig::new(&[("b.jpg", Some(0)), ("c.jpg", Some(1)), ("d.jpg", Some(2))]);
    rig.find();
    assert_eq!(rig.rows(), [3]);

    rig.env.vm.rename_current("zz");
    rig.env.settle();
    assert_eq!(rig.rows(), [3]);
    assert_eq!(rig.result().rows[0].names, "zz.jpg, c.jpg, d.jpg");

    rig.env.vm.recycle();
    rig.env.settle();
    assert_eq!(rig.rows(), [2]);
    rig.env.vm.recycle();
    rig.env.settle();
    assert!(rig.result().rows.is_empty(), "one shot is no run");
    rig.env.vm.undo();
    rig.env.settle();
    assert_eq!(rig.rows(), [2]);
}

#[test]
fn another_gap_after_a_rename_groups_the_photo_by_its_new_name() {
    let mut rig = Rig::new(&[("b.jpg", Some(0)), ("c.jpg", Some(1)), ("d.jpg", Some(2))]);
    rig.find();
    rig.env.vm.rename_current("zz");
    rig.env.settle();

    rig.env.vm.set_burst_gap(5);
    rig.env.settle();

    assert_eq!(rig.rows(), [3]);
    assert_eq!(rig.result().rows[0].names, "zz.jpg, c.jpg, d.jpg");
}

#[test]
fn a_name_freed_by_a_delete_and_given_to_another_photo_does_not_join_the_run() {
    let mut rig = Rig::new(&[
        ("b.jpg", Some(0)),
        ("c.jpg", Some(1)),
        ("d.jpg", Some(2)),
        ("q.jpg", None),
    ]);
    rig.find();
    assert_eq!(rig.rows(), [3]);
    rig.env.vm.recycle();
    rig.env.settle();
    rig.env.vm.next();
    rig.env.settle();
    rig.env.vm.next();
    rig.env.settle();
    assert_eq!(rig.current(), "q.jpg");
    rig.env.vm.rename_current("b");
    rig.env.settle();
    assert_eq!(rig.current(), "b.jpg");

    assert_eq!(rig.rows(), [2]);
    assert_eq!(rig.result().rows[0].names, "c.jpg, d.jpg");
    rig.select(0);
    assert_eq!(rig.selected(), ["c.jpg", "d.jpg"]);
}

#[test]
fn a_photo_renamed_before_it_is_read_stays_in_its_run() {
    let mut rig = Rig::new(&[("b.jpg", Some(0)), ("c.jpg", Some(1))]);
    rig.env.vm.find_bursts();
    rig.env.vm.rename_current("zz");
    rig.env.settle_holding("the rename", &[JOB], |_| false);
    assert_eq!(rig.env.runner.count_of(JOB), 1);
    // The disk now knows the new name only.
    lock(&rig.source.failing).push("b.jpg".to_owned());
    lock(&rig.source.shots).insert("zz.jpg".to_owned(), ("X", 0));
    rig.env.settle();

    assert_eq!(rig.rows(), [2]);
    let result = rig.result();
    assert_eq!(result.rows[0].names, "zz.jpg, c.jpg");
    assert_eq!(result.unreadable, 0);
}

#[test]
fn a_photo_deleted_before_it_is_read_is_not_counted_as_unreadable() {
    let mut rig = Rig::new(&[("b.jpg", Some(0)), ("c.jpg", Some(1))]);
    rig.env.vm.find_bursts();
    rig.env.vm.recycle();
    rig.env.settle_holding("the delete", &[JOB], |_| false);
    lock(&rig.source.failing).push("b.jpg".to_owned());
    rig.env.settle();
    assert_eq!(rig.result().unreadable, 0);

    rig.env.vm.undo();
    rig.env.settle();
    assert_eq!(rig.result().unreadable, 1, "it is back, and it was not read");
}

#[test]
fn the_panel_is_told_how_far_the_read_is() {
    let names: Vec<String> = (0..30).map(|number| format!("{number:02}.jpg")).collect();
    let shots: Vec<(&str, Option<i64>)> = names.iter().map(|name| (name.as_str(), None)).collect();
    let mut rig = Rig::new(&shots);
    rig.env.vm.find_bursts();
    let runner = rig.env.runner.clone();
    std::thread::scope(|scope| {
        let (reached, is_reached) = channel();
        let (let_go, release) = channel();
        *lock(&rig.source.pause) = Some((reached, release));
        scope.spawn(move || runner.run_tagged(JOB));
        is_reached.recv_timeout(TIMEOUT).expect("the 26th read");
        rig.env.pump();
        assert_eq!(rig.view().running, Some((25, 30)));
        let_go.send(()).expect("the worker waits");
    });
    rig.env.settle();
    assert_eq!(rig.view().running, None);
}

#[test]
fn only_200_runs_get_a_row_and_the_others_are_counted() {
    let names: Vec<(String, i64)> = (0..201)
        .flat_map(|run| {
            [
                (format!("{run:03}a.jpg"), run * 10),
                (format!("{run:03}b.jpg"), run * 10 + 1),
            ]
        })
        .collect();
    let shots: Vec<(&str, Option<i64>)> = names
        .iter()
        .map(|(name, seconds)| (name.as_str(), Some(*seconds)))
        .collect();
    let mut rig = Rig::new(&shots);
    rig.find();
    let result = rig.result();
    assert_eq!((result.rows.len(), result.more), (200, 1));
    assert!(texts(&rig.built("en")).contains(&burst_texts::more("en", 1).as_str()));
}

#[test]
fn the_names_of_a_run_are_cut_and_cleaned() {
    // 21 files in one run; then a name with a right-to-left override and 70 letters.
    let mut names: Vec<(String, i64)> = (0..21).map(|number| (format!("r{number:02}.jpg"), number)).collect();
    names.push((format!("\u{202E}{}.jpg", "x".repeat(70)), 1000));
    names.push(("y.jpg".to_owned(), 1001));
    let shots: Vec<(&str, Option<i64>)> = names
        .iter()
        .map(|(name, seconds)| (name.as_str(), Some(*seconds)))
        .collect();
    let mut rig = Rig::new(&shots);
    rig.find();
    let result = rig.result();
    let first: Vec<String> = (0..20).map(|number| format!("r{number:02}.jpg")).collect();
    assert_eq!(result.rows[0].names, format!("{}, \u{2026}", first.join(", ")));
    assert_eq!(result.rows[1].names, format!("{}\u{2026}, y.jpg", "x".repeat(59)));
}

#[test]
fn a_click_from_outside_the_run_selects_exactly_its_photos() {
    let mut rig = Rig::two_runs();
    rig.find();
    assert_eq!(rig.current(), "a.jpg");

    rig.click("2 photos, ");
    assert_eq!(rig.selected(), ["b.jpg", "c.jpg"]);
    assert_eq!(rig.current(), "b.jpg");

    // From one run to the other.
    rig.select(1);
    assert_eq!(rig.selected(), ["d.jpg", "e.jpg"]);
    assert_eq!(rig.current(), "d.jpg");

    // Also when its first photo is on screen already.
    rig.env.vm.previous();
    rig.env.settle();
    assert!(rig.selected().is_empty(), "navigation out of it ends it");
    rig.select(0);
    assert_eq!(rig.selected(), ["b.jpg", "c.jpg"]);
}

#[test]
fn a_stale_click_does_nothing() {
    let mut rig = Rig::two_runs();
    rig.find();
    let view = rig.view();
    rig.env.vm.select_burst(view.folder_epoch - 1, view.search, 0);
    rig.env.vm.select_burst(view.folder_epoch, view.search + 1, 0);
    rig.env.vm.select_burst(view.folder_epoch, view.search, 9);
    rig.env.settle();
    assert!(rig.selected().is_empty());
    assert_eq!(rig.current(), "a.jpg");
}

#[test]
fn a_filter_keeps_the_runs_and_only_shown_photos_are_selected() {
    let mut rig = Rig::new(&[
        ("a.jpg", None),
        ("b.jpg", Some(0)),
        ("c.jpg", Some(1)),
        ("d.jpg", Some(100)),
        ("e.jpg", Some(101)),
        ("f.jpg", Some(102)),
    ]);
    rig.find();
    lock(&rig.source.stars).extend(["a.jpg", "b.jpg", "d.jpg", "e.jpg"].map(str::to_owned));
    rig.env.vm.set_metadata_index(rig.source.clone(), Arc::new(Idle));
    let five = Filter {
        ratings: vec![Stars::from_value(5)],
        ..Filter::default()
    };
    rig.env.vm.apply_library_view(five, None);
    rig.env.settle();
    assert_eq!(rig.env.names(), ["a.jpg", "b.jpg", "d.jpg", "e.jpg"]);
    assert_eq!(rig.rows(), [2, 3], "hidden photos are still in the folder");

    // Only `b` of the first run is shown.
    rig.select(0);
    assert!(rig.selected().is_empty());
    assert_eq!(rig.current(), "a.jpg");
    assert_eq!(rig.env.vm.status_text(), burst_texts::hidden_by_filter("en"));

    rig.select(1);
    assert_eq!(rig.selected(), ["d.jpg", "e.jpg"], "the hidden photo is never counted");
    assert_eq!(rig.current(), "d.jpg");
}

#[test]
fn a_click_does_nothing_in_compare_survey_develop_and_classic() {
    let mut rig = Rig::two_runs();
    rig.env
        .vm
        .set_develop(Arc::new(NoEdits), Arc::new(render_platform_image));
    rig.find();

    for view in [WorkspaceView::Compare, WorkspaceView::Survey] {
        rig.env.vm.show_view(view);
        rig.env.settle();
        assert!(!rig.view().selectable, "{view:?}");
        let current = rig.current();
        rig.select(1);
        assert!(rig.selected().is_empty(), "{view:?}");
        assert_eq!(rig.current(), current, "{view:?}");
        rig.env.vm.show_view(WorkspaceView::Grid);
        rig.env.settle();
    }

    rig.env.vm.show_module(WorkspaceModule::Develop);
    rig.env.settle();
    assert!(!rig.view().selectable);
    let current = rig.current();
    rig.select(1);
    assert_eq!(rig.current(), current);
    rig.env.vm.show_module(WorkspaceModule::Library);
    rig.env.settle();

    rig.env.vm.switch_layout();
    rig.env.settle();
    let current = rig.current();
    rig.select(1);
    assert!(rig.selected().is_empty());
    assert_eq!(rig.current(), current);
}

#[test]
fn the_panel_shows_the_runs_in_both_languages_and_starts_closed() {
    let mut rig = Rig::two_runs();
    assert!(rig.env.vm.closed_sections().contains("bursts"));
    let old = parse_text(r#"{"layout":"workspace","known":30,"closed":["curve"]}"#);
    assert!(old.closed.is_some_and(|closed| closed.contains("bursts")));

    assert!(texts(&rig.built("en")).contains(&burst_texts::find("en").as_str()));
    rig.click("Find bursts");
    for language in ["en", "vi"] {
        let items = rig.built(language);
        let shown = texts(&items);
        assert_eq!(shown[0], burst_texts::panel(language));
        let row = if language == "en" { "2 photos, " } else { "2 ảnh, " };
        assert_eq!(
            shown.iter().filter(|text| text.starts_with(row)).count(),
            2,
            "{shown:?}"
        );
        let joined = shown.join(" ");
        assert!(joined.contains(&burst_texts::without_time(language, 1)), "{joined}");
        assert!(!joined.contains(&burst_texts::unreadable(language, 0)), "{joined}");
    }
    assert_eq!(burst_texts::more("en", 3), "and 3 more");
    assert_eq!(burst_texts::more("vi", 3), "và 3 loạt nữa");
}

#[test]
fn a_folder_without_runs_says_so_and_without_a_source_the_panel_is_empty() {
    let mut rig = Rig::new(&[("a.jpg", Some(0)), ("b.jpg", Some(60))]);
    rig.find();
    let joined = texts(&rig.built("en")).join(" ");
    assert!(joined.contains(&burst_texts::none_found("en")), "{joined}");

    let env = MainEnv::new();
    assert_eq!(env.vm.bursts_view(), None);
    let snapshot = panels::read(PanelKind::Bursts, &env.vm, &ShellSnapshot::default());
    let mut builder = PanelBuilder::new(PanelKind::Bursts.owner(), RectD::default(), "en");
    panels::build(&snapshot, &mut builder);
    assert!(builder.finish(false).items.is_empty());
}
