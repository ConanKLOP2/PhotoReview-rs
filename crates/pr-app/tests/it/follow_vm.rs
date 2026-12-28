//! Following the open folder: arrivals, the jump to the newest one and when the watch ends. A fake watcher reports real
//! tiny files under a `TempRoot`. Rust-only, no C# counterpart.

use crate::support;
use crate::video_refusals::show_videos;

use std::cell::Cell;
use std::io;
use std::path::Path;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use pr_app::coordinators::metadata_index::{MetadataSource, PreloadGate};
use pr_app::localization::import_texts as texts;
use pr_app::viewmodels::main::{
    FolderFollower, Followed, SelectKind, SlideTimer, SlideshowSettings, SlideshowStore, WorkspaceStore,
};
use pr_core::abstractions::FileSystem;
use pr_core::catalog::review_catalog::NewFile;
use pr_core::io::physical::PhysicalFileSystem;
use pr_core::library::meta::{ExifMeta, FlagValue, Stars, XmpMeta};
use pr_core::library::stacks::StackStore;
use pr_core::library::view::Filter;
use pr_core::metadata::LabelNames;
use pr_core::model::RawPairMode;
use pr_core::settings::workspace_settings::{LayoutChoice, WorkspaceSettings};
use support::main_env::{EnvOptions, MainEnv};
use support::preview_fakes::lock;

const TOGGLE: &str = "Feature.Follow.Toggle";
const JUMP: &str = "Feature.Follow.Jump";

type Report = Box<dyn Fn(Followed) + Send>;

#[derive(Default)]
struct Watcher {
    folders: Mutex<Vec<String>>,
    report: Mutex<Option<Report>>,
    stopped: Arc<AtomicUsize>,
    videos: AtomicBool,
    refuse: AtomicBool,
}

struct Handle(Arc<AtomicUsize>);

impl Drop for Handle {
    fn drop(&mut self) {
        self.0.fetch_add(1, Ordering::SeqCst);
    }
}

impl FolderFollower for Watcher {
    fn follow(
        &self,
        folder: &str,
        _raw: bool,
        _webp_heic: bool,
        videos: bool,
        report: Report,
    ) -> io::Result<Box<dyn Send>> {
        self.videos.store(videos, Ordering::SeqCst);
        if self.refuse.load(Ordering::SeqCst) {
            return Err(io::Error::other("no watch"));
        }
        lock(&self.folders).push(folder.to_owned());
        *lock(&self.report) = Some(report);
        Ok(Box::new(Handle(Arc::clone(&self.stopped))))
    }
}

impl Watcher {
    fn send(&self, file: Followed) {
        if let Some(report) = lock(&self.report).as_ref() {
            report(file);
        }
    }

    fn stopped(&self) -> usize {
        self.stopped.load(Ordering::SeqCst)
    }
}

/// Five stars for every photo whose name does not start with `x`; counts the sidecar reads.
#[derive(Default)]
struct Source {
    reads: Arc<Mutex<Vec<String>>>,
}

impl MetadataSource for Source {
    fn exif(&self, _photo: &str) -> Option<ExifMeta> {
        None
    }

    fn label_names(&self) -> LabelNames {
        LabelNames::default()
    }

    fn xmp(&self, photo: &str, _names: &LabelNames) -> XmpMeta {
        let name = MainEnv::leaf(photo);
        lock(&self.reads).push(name.clone());
        let stars = if name.starts_with('x') { 0 } else { 5 };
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

struct NoStore;

impl WorkspaceStore for NoStore {
    fn save(&self, _value: &WorkspaceSettings) -> io::Result<()> {
        Ok(())
    }
}

struct Rig {
    env: MainEnv,
    watcher: Arc<Watcher>,
    folder: String,
    paths: Vec<String>,
    /// Time past the start, for the "the user has not moved" rule.
    later: Rc<Cell<Duration>>,
}

impl Rig {
    fn unopened(files: &[&str], mut env: MainEnv) -> Self {
        let watcher = Arc::new(Watcher::default());
        env.vm
            .set_folder_follower(Arc::clone(&watcher) as Arc<dyn FolderFollower>);
        let start = Instant::now();
        let later = Rc::new(Cell::new(Duration::ZERO));
        let clock = Rc::clone(&later);
        env.vm.set_follow_clock(Box::new(move || start + clock.get()));
        let (folder, paths) = env.images("shoot", files);
        Self {
            env,
            watcher,
            folder,
            paths,
            later,
        }
    }

    /// An open folder of `files` that is followed.
    fn following(files: &[&str]) -> Self {
        let mut rig = Self::unopened(files, MainEnv::new());
        rig.env.open(&rig.folder);
        rig.feature(TOGGLE);
        rig
    }

    fn feature(&mut self, id: &str) {
        self.env.vm.apply_feature(id);
        self.env.settle();
    }

    /// Writes `name` into the followed folder.
    fn write(&self, name: &str) -> NewFile {
        let path = self.env.add_image(&self.folder, name);
        let stat = PhysicalFileSystem.get_file_stat(Path::new(&path)).expect("stat");
        NewFile { path, stat }
    }

    /// The watcher reports every one of `names`, then one pump adds them.
    fn arrive(&mut self, names: &[&str]) {
        for name in names {
            let file = self.write(name);
            self.watcher.send(Followed::Photo(file));
        }
        self.env.settle();
    }

    fn current(&self) -> String {
        self.env
            .vm
            .catalog()
            .current()
            .map(|entry| MainEnv::leaf(entry.path()))
            .unwrap_or_default()
    }

    fn toggle_entry(&self) -> Option<bool> {
        self.env
            .vm
            .feature_menu()
            .iter()
            .flat_map(|item| item.children.iter())
            .find(|item| item.id == TOGGLE)
            .map(|item| item.is_checked)
    }
}

fn arrived(count: usize) -> String {
    texts::follow_arrived("en", count)
}

#[test]
fn following_is_off_at_start_and_the_toggle_starts_and_stops_the_watch() {
    let mut rig = Rig::unopened(&["a.jpg"], MainEnv::new());
    assert_eq!(rig.toggle_entry(), None);
    rig.env.open(&rig.folder);
    assert_eq!(rig.toggle_entry(), Some(false));

    rig.feature(TOGGLE);
    assert_eq!(rig.toggle_entry(), Some(true));
    assert_eq!(lock(&rig.watcher.folders).len(), 1);
    assert_eq!(rig.env.vm.status_text(), texts::follow_on("en"));
    assert!(rig.env.vm.folder_title().contains(&texts::follow_mark("en")));

    rig.feature(TOGGLE);
    assert_eq!(rig.toggle_entry(), Some(false));
    assert_eq!(rig.watcher.stopped(), 1);
    assert!(!rig.env.vm.folder_title().contains(&texts::follow_mark("en")));

    // A report of the stopped watch is dropped.
    rig.arrive(&["b.jpg"]);
    assert_eq!(rig.env.names(), ["a.jpg"]);
}

#[test]
fn a_watch_that_cannot_start_leaves_following_off() {
    let mut rig = Rig::unopened(&["a.jpg"], MainEnv::new());
    rig.watcher.refuse.store(true, Ordering::SeqCst);
    rig.env.open(&rig.folder);

    rig.feature(TOGGLE);

    assert!(!rig.env.vm.is_following());
    assert_eq!(rig.env.vm.status_text(), texts::follow_not_started("en", "no watch"));
}

#[test]
fn a_folder_change_stops_the_watch() {
    let mut rig = Rig::following(&["a.jpg"]);
    let (other, _) = rig.env.images("other", &["z.jpg"]);

    rig.env.open(&other);

    assert!(!rig.env.vm.is_following());
    assert_eq!(rig.watcher.stopped(), 1);
    assert_eq!(rig.toggle_entry(), Some(false));
    rig.arrive(&["b.jpg"]);
    assert_eq!(rig.env.names(), ["z.jpg"]);
}

#[test]
fn arrivals_are_added_in_one_pump_at_their_place_and_counted() {
    let mut rig = Rig::following(&["a.jpg", "c.jpg"]);
    let version = rig.env.vm.catalog().structural_version();
    rig.env.preload.clear_events();

    rig.arrive(&["d.jpg", "b.jpg"]);

    assert_eq!(rig.env.names(), ["a.jpg", "b.jpg", "c.jpg", "d.jpg"]);
    assert_eq!(rig.env.vm.catalog().structural_version(), version + 1);
    assert_eq!(rig.current(), "a.jpg");
    assert_eq!(rig.env.vm.status_text(), arrived(2));
    assert_eq!(rig.env.preload.preload_centers(), [0]);
}

#[test]
fn arrivals_wait_while_the_file_action_gate_is_held() {
    let mut rig = Rig::following(&["a.jpg"]);
    assert!(rig.env.gate.try_enter());

    rig.arrive(&["b.jpg", "c.jpg"]);
    assert_eq!(rig.env.names(), ["a.jpg"]);

    rig.env.gate.exit();
    rig.env.settle();
    assert_eq!(rig.env.names(), ["a.jpg", "b.jpg", "c.jpg"]);
    assert_eq!(rig.env.vm.status_text(), arrived(2));
}

#[test]
fn the_jump_waits_until_the_user_has_not_moved_for_three_seconds() {
    let mut rig = Rig::following(&["a.jpg", "b.jpg"]);
    rig.feature(JUMP);

    rig.arrive(&["c.jpg"]);
    assert_eq!(rig.current(), "c.jpg");

    rig.env.vm.previous();
    rig.env.settle();
    rig.later.set(Duration::from_secs(2));
    rig.arrive(&["d.jpg"]);
    assert_eq!(rig.current(), "b.jpg");
    assert_eq!(rig.env.vm.status_text(), arrived(1));

    rig.later.set(Duration::from_secs(3));
    rig.arrive(&["e.jpg"]);
    assert_eq!(rig.current(), "e.jpg");
}

#[test]
fn without_the_jump_option_the_photo_on_screen_stays() {
    let mut rig = Rig::following(&["a.jpg"]);

    rig.arrive(&["b.jpg"]);

    assert_eq!(rig.current(), "a.jpg");
    assert_eq!(rig.env.vm.status_text(), arrived(1));
}

#[test]
fn an_empty_folder_shows_the_first_arrival() {
    let mut rig = Rig::following(&[]);

    rig.arrive(&["a.jpg"]);

    assert_eq!(rig.env.names(), ["a.jpg"]);
    assert_eq!(rig.current(), "a.jpg");
}

#[test]
fn a_filtered_view_shows_the_arrivals_it_matches_and_keeps_the_selection() {
    let mut env = MainEnv::new();
    env.vm.set_workspace_store(
        Arc::new(NoStore),
        WorkspaceSettings {
            layout: LayoutChoice::Workspace,
            ..WorkspaceSettings::default()
        },
    );
    env.vm
        .set_metadata_index(Arc::new(Source::default()), Arc::new(IdleGate));
    let mut rig = Rig::unopened(&["a.jpg", "b.jpg", "x1.jpg"], env);
    rig.env.open(&rig.folder);
    let filter = Filter {
        ratings: vec![Stars::from_value(5)],
        ..Filter::default()
    };
    rig.env.vm.apply_library_view(filter, None);
    rig.env.settle();
    assert_eq!(rig.env.names(), ["a.jpg", "b.jpg"]);
    rig.feature(TOGGLE);
    let epoch = rig.env.vm.folder_load_epoch();
    rig.env.vm.select_photo(&rig.paths[1], epoch, SelectKind::Toggle);
    rig.env.settle();
    let selected = rig.env.vm.selected_photos();
    assert_eq!(selected.len(), 2);

    // Nothing shown changes: the selection stays.
    rig.arrive(&["x2.jpg"]);
    assert_eq!(rig.env.names(), ["a.jpg", "b.jpg"]);
    assert_eq!(rig.env.vm.selected_photos(), selected);

    rig.arrive(&["c.jpg", "x3.jpg"]);
    assert_eq!(rig.env.names(), ["a.jpg", "b.jpg", "c.jpg"]);
    assert_eq!(rig.env.vm.selected_photos(), selected);
}

#[test]
fn a_collapsed_stack_stays_folded_when_photos_arrive() {
    let mut env = MainEnv::new();
    env.vm.set_workspace_store(
        Arc::new(NoStore),
        WorkspaceSettings {
            layout: LayoutChoice::Workspace,
            ..WorkspaceSettings::default()
        },
    );
    let store = Arc::new(StackStore::new(
        Arc::new(PhysicalFileSystem),
        env.root.join("data").join("stacks.json"),
    ));
    env.vm.set_stack_store(Arc::clone(&store));
    let mut rig = Rig::unopened(&["a.jpg", "b.jpg"], env);
    assert!(store.group(&rig.paths, true).expect("group"));
    rig.env.open(&rig.folder);
    assert_eq!(rig.env.names(), ["a.jpg"]);
    rig.feature(TOGGLE);

    rig.arrive(&["c.jpg"]);

    assert_eq!(rig.env.names(), ["a.jpg", "c.jpg"]);
    assert_eq!(rig.env.vm.status_text(), arrived(1));
}

/// A followed folder of `p.jpg` where JPEG and RAW pair, showing the JPEG.
fn pairing_rig() -> Rig {
    let env = MainEnv::with_options(EnvOptions {
        settings: Box::new(|settings| {
            settings.raw_support_enabled = true;
            settings.raw_pair_mode = RawPairMode::PreferJpeg;
        }),
        ..EnvOptions::default()
    });
    let mut rig = Rig::unopened(&["p.jpg"], env);
    rig.env.open(&rig.folder);
    rig.feature(TOGGLE);
    rig
}

#[test]
fn a_raw_after_its_jpeg_joins_it() {
    let mut rig = pairing_rig();

    rig.arrive(&["q.jpg"]);
    rig.arrive(&["q.cr3"]);

    assert_eq!(rig.env.names(), ["p.jpg", "q.jpg"]);
}

#[test]
fn a_jpeg_after_its_raw_takes_the_entry() {
    let mut rig = pairing_rig();

    rig.arrive(&["q.cr3"]);
    rig.arrive(&["q.jpg"]);

    assert_eq!(rig.env.names(), ["p.jpg", "q.jpg"]);
}

#[test]
fn a_late_sidecar_reads_the_values_of_its_photo_again() {
    let mut env = MainEnv::new();
    let source = Source::default();
    let reads = Arc::clone(&source.reads);
    env.vm.set_metadata_index(Arc::new(source), Arc::new(IdleGate));
    let mut rig = Rig::unopened(&["a.jpg", "b.jpg"], env);
    rig.env.open(&rig.folder);
    let filter = Filter {
        ratings: vec![Stars::from_value(5)],
        ..Filter::default()
    };
    rig.env.vm.apply_library_view(filter, None);
    rig.env.settle();
    rig.feature(TOGGLE);
    lock(&reads).clear();

    let sidecar = rig.env.add_image(&rig.folder, "b.xmp");
    rig.watcher.send(Followed::Sidecar(sidecar));
    rig.env.settle();

    assert_eq!(*lock(&reads), ["b.jpg"]);
}

#[test]
fn a_folder_that_cannot_be_read_is_said_and_still_followed() {
    let mut rig = Rig::following(&["a.jpg"]);

    rig.watcher.send(Followed::Failed);
    rig.env.settle();

    assert!(rig.env.vm.is_following());
    assert_eq!(rig.env.vm.status_text(), texts::follow_unreadable("en"));
}

/// A workspace window over a metadata index, showing the five star photos of `files`.
fn filtered_rig(files: &[&str]) -> Rig {
    let mut env = MainEnv::new();
    env.vm.set_workspace_store(
        Arc::new(NoStore),
        WorkspaceSettings {
            layout: LayoutChoice::Workspace,
            ..WorkspaceSettings::default()
        },
    );
    env.vm
        .set_metadata_index(Arc::new(Source::default()), Arc::new(IdleGate));
    let mut rig = Rig::unopened(files, env);
    rig.env.open(&rig.folder);
    let filter = Filter {
        ratings: vec![Stars::from_value(5)],
        ..Filter::default()
    };
    rig.env.vm.apply_library_view(filter, None);
    rig.env.settle();
    rig.feature(TOGGLE);
    rig
}

#[test]
fn the_jump_works_under_a_filter_that_reads_values_first() {
    let mut rig = filtered_rig(&["a.jpg", "b.jpg"]);
    rig.feature(JUMP);

    rig.arrive(&["c.jpg"]);

    assert_eq!(rig.current(), "c.jpg");
}

#[test]
fn an_arrival_under_a_filter_waits_while_compare_is_open() {
    let mut rig = filtered_rig(&["a.jpg", "b.jpg"]);
    // Without a pair, Compare shows two selected photos.
    let epoch = rig.env.vm.folder_load_epoch();
    rig.env.vm.select_photo(&rig.paths[1], epoch, SelectKind::Toggle);
    rig.env.settle();
    rig.env.vm.toggle_compare();
    rig.env.settle();
    assert!(rig.env.vm.multi_view_visible());

    rig.arrive(&["c.jpg"]);
    assert!(rig.env.vm.multi_view_visible());
    assert_eq!(rig.env.names(), ["a.jpg", "b.jpg"]);

    rig.env.vm.toggle_compare();
    rig.env.settle();
    assert_eq!(rig.env.names(), ["a.jpg", "b.jpg", "c.jpg"]);
}

#[test]
fn a_selection_kept_by_compare_survives_an_arrival() {
    let mut env = MainEnv::new();
    env.vm.set_workspace_store(
        Arc::new(NoStore),
        WorkspaceSettings {
            layout: LayoutChoice::Workspace,
            ..WorkspaceSettings::default()
        },
    );
    let mut rig = Rig::unopened(&["a.jpg", "b.jpg", "c.jpg"], env);
    rig.env.open(&rig.folder);
    rig.feature(TOGGLE);
    let epoch = rig.env.vm.folder_load_epoch();
    // Two selected photos: Compare shows them, whether or not they are a pair.
    rig.env.vm.select_photo(&rig.paths[1], epoch, SelectKind::Toggle);
    rig.env.settle();
    let selected = rig.env.vm.selected_photos();
    assert_eq!(selected.len(), 2);
    rig.env.vm.toggle_compare();
    rig.env.settle();
    assert!(rig.env.vm.multi_view_visible());

    rig.arrive(&["d.jpg"]);
    rig.env.vm.toggle_compare();
    rig.env.settle();

    assert_eq!(rig.env.vm.selected_photos(), selected);
}

#[test]
fn arrivals_wait_while_the_name_box_of_rename_is_up() {
    let mut rig = Rig::following(&["a.jpg", "b.jpg"]);
    rig.feature(JUMP);
    rig.env.vm.prompt_rename_current();
    let plan = rig.env.vm.take_rename_prompt().expect("name box");

    rig.arrive(&["c.jpg"]);
    assert_eq!(rig.env.names(), ["a.jpg", "b.jpg"]);
    assert_eq!(rig.current(), "a.jpg");

    rig.env.vm.finish_rename_prompt(plan.source(), None);
    rig.env.settle();
    assert_eq!(rig.env.names(), ["a.jpg", "b.jpg", "c.jpg"]);
}

struct NoTimer;

impl SlideTimer for NoTimer {
    fn start(&self, _time: Duration, _fire: Box<dyn FnOnce() + Send>) -> Box<dyn Send> {
        Box::new(())
    }
}

struct SlideStore;

impl SlideshowStore for SlideStore {
    fn load(&self) -> SlideshowSettings {
        SlideshowSettings::default()
    }

    fn save(&self, _value: &SlideshowSettings) -> io::Result<()> {
        Ok(())
    }
}

#[test]
fn the_jump_does_not_take_the_photo_from_a_slideshow() {
    let mut env = MainEnv::new();
    env.vm.set_slideshow_timer(Arc::new(NoTimer));
    env.vm.set_slideshow_store(Arc::new(SlideStore));
    let mut rig = Rig::unopened(&["a.jpg", "b.jpg"], env);
    rig.env.open(&rig.folder);
    rig.feature(TOGGLE);
    rig.feature(JUMP);
    rig.feature("Feature.Slideshow.Start");
    let shown = rig.current();

    rig.arrive(&["c.jpg"]);

    assert_eq!(rig.current(), shown);
    assert_eq!(rig.env.names(), ["a.jpg", "b.jpg", "c.jpg"]);
}

#[test]
fn the_title_loses_the_mark_when_the_next_folder_cannot_be_read() {
    let mut rig = Rig::following(&["a.jpg"]);
    let gone = rig.env.root.join("gone").to_string_lossy().into_owned();

    rig.env.open(&gone);

    assert!(!rig.env.vm.is_following());
    assert!(!rig.env.vm.folder_title().contains(&texts::follow_mark("en")));
}

#[test]
fn arrivals_wait_while_the_right_click_menu_is_up() {
    let mut rig = Rig::following(&["a.jpg", "b.jpg"]);
    rig.feature(JUMP);
    rig.env.vm.follow_menu_shown(true);
    let offered = rig.env.vm.menu_file_target();

    rig.arrive(&["c.jpg"]);
    assert_eq!(rig.env.names(), ["a.jpg", "b.jpg"]);
    assert_eq!(rig.current(), "a.jpg");
    assert_eq!(rig.env.vm.menu_file_target(), offered);

    rig.env.vm.follow_menu_shown(false);
    rig.env.settle();
    assert_eq!(rig.env.names(), ["a.jpg", "b.jpg", "c.jpg"]);
    assert_eq!(rig.current(), "c.jpg");
}

#[test]
fn no_jump_while_the_photo_is_held_or_just_after() {
    let mut rig = Rig::following(&["a.jpg", "b.jpg"]);
    rig.feature(JUMP);
    rig.env.vm.follow_photo_held(true);
    rig.later.set(Duration::from_secs(10));

    rig.arrive(&["c.jpg"]);
    assert_eq!(rig.current(), "a.jpg");
    assert_eq!(rig.env.vm.status_text(), arrived(1));

    rig.env.vm.follow_photo_held(false);
    rig.later.set(Duration::from_secs(12));
    rig.arrive(&["d.jpg"]);
    assert_eq!(rig.current(), "a.jpg");

    rig.later.set(Duration::from_secs(13));
    rig.arrive(&["e.jpg"]);
    assert_eq!(rig.current(), "e.jpg");
}

#[test]
fn the_watch_takes_videos_only_while_the_switch_is_on() {
    for on in [false, true] {
        let mut rig = Rig::unopened(&["a.jpg"], MainEnv::new());
        rig.env.open(&rig.folder);
        if on {
            show_videos(&mut rig.env);
            assert!(rig.env.vm.videos_shown());
        }
        rig.feature(TOGGLE);

        assert_eq!(rig.watcher.videos.load(Ordering::SeqCst), on);
    }
}
