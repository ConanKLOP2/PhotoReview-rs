//! Playing a video in the Loupe and letting it go before file actions, in the real view model over a fake player, fake
//! readers and a fake timer. Rust-only, no C# counterpart. Temporary files and a fake Recycle Bin only.

use crate::support;

use std::any::Any;
use std::io;
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use pr_app::coordinators::presenter::state::VideoPresentSources;
use pr_app::input::feature_keys::FeatureKey;
use pr_app::input::review_command::ReviewCommand;
use pr_app::video::test_support::{FakeVideoPlayer, FakeVideoSource, PlayerCall};
use pr_app::video::{FrameSlot, PlayerEvent, PlayerEventSink, VideoFrame, VideoInfo, VideoPlayer};
use pr_app::viewmodels::main::{
    KeepAwake, SelectKind, SlideTimer, SlideshowSettings, SlideshowStore, VideoPlayback, VideoSettingsStore,
    VideoShell, WorkspaceStore,
};
use pr_core::settings::workspace_settings::{LayoutChoice, WorkspaceSettings};
use support::main_env::MainEnv;
use support::preview_fakes::lock;

/// The lane of the worker that waits for the readers.
const WORKER: &str = "video-settings";
const FILE_ACTION: &str = "FileAction";
const BATCH: &str = "batch-files";

struct Shown;

impl VideoSettingsStore for Shown {
    fn load(&self) -> bool {
        true
    }

    fn save(&self, _show: bool) -> io::Result<()> {
        Ok(())
    }
}

struct DefaultSlideshow;

impl SlideshowStore for DefaultSlideshow {
    fn load(&self) -> SlideshowSettings {
        SlideshowSettings::default()
    }

    fn save(&self, _value: &SlideshowSettings) -> io::Result<()> {
        Ok(())
    }
}

struct NoStore;

impl WorkspaceStore for NoStore {
    fn save(&self, _value: &WorkspaceSettings) -> io::Result<()> {
        Ok(())
    }
}

#[derive(Default)]
struct Shell;

impl VideoShell for Shell {
    fn wait_released(&self, _path: &str, _timeout: Duration) -> bool {
        true
    }

    fn open_externally(&self, _path: &str) -> Result<(), String> {
        Ok(())
    }
}

/// Counts the guards alive.
struct Awake(Arc<AtomicUsize>);

struct Guard(Arc<AtomicUsize>);

impl Drop for Guard {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

impl KeepAwake for Awake {
    fn hold(&self) -> Box<dyn Any> {
        self.0.fetch_add(1, Ordering::SeqCst);
        Box::new(Guard(Arc::clone(&self.0)))
    }
}

type Fire = Box<dyn FnOnce() + Send>;

#[derive(Default)]
struct Timer(Mutex<Vec<Fire>>);

impl SlideTimer for Timer {
    fn start(&self, _time: Duration, fire: Fire) -> Box<dyn Send> {
        lock(&self.0).push(fire);
        Box::new(())
    }
}

/// What the player made by the factory was given.
#[derive(Default)]
struct Made {
    calls: Option<Arc<Mutex<Vec<PlayerCall>>>>,
    sink: Option<PlayerEventSink>,
    slot: Option<Arc<FrameSlot>>,
}

struct Rig {
    env: MainEnv,
    folder: String,
    made: Arc<Mutex<Made>>,
    timer: Arc<Timer>,
    awake: Arc<AtomicUsize>,
}

impl Rig {
    fn new(files: &[&str]) -> Self {
        Self::in_layout(files, LayoutChoice::Classic)
    }

    fn in_layout(files: &[&str], layout: LayoutChoice) -> Self {
        let mut env = MainEnv::new();
        env.vm.set_workspace_store(
            Arc::new(NoStore),
            WorkspaceSettings {
                layout,
                ..WorkspaceSettings::default()
            },
        );
        let made = Arc::new(Mutex::new(Made::default()));
        let timer = Arc::new(Timer::default());
        let awake = Arc::new(AtomicUsize::new(0));
        let (folder, paths) = env.images("album", files);
        // The videos can be read, so their posters load.
        let source = Arc::new(FakeVideoSource {
            videos: paths
                .into_iter()
                .filter(|path| path.ends_with(".mp4"))
                .map(|path| (path, VideoInfo::default()))
                .collect(),
        });
        env.vm.set_video_sources(VideoPresentSources {
            info: source.clone(),
            thumbnails: source,
            max_side: Arc::new(|| 1280),
        });
        env.vm.set_video_settings_store(Arc::new(Shown));
        let given = Arc::clone(&made);
        env.vm.set_video_playback(VideoPlayback {
            player: Box::new(move |sink: PlayerEventSink, slot: Arc<FrameSlot>| {
                let player = FakeVideoPlayer::default();
                let mut made = lock(&given);
                made.calls = Some(player.calls());
                made.sink = Some(sink);
                made.slot = Some(slot);
                Box::new(player) as Box<dyn VideoPlayer>
            }),
            shell: Arc::new(Shell),
            keep_awake: Box::new(Awake(Arc::clone(&awake))),
            timer: Some(timer.clone()),
        });
        env.settle();
        env.open(&folder);
        Self {
            env,
            folder,
            made,
            timer,
            awake,
        }
    }

    fn press(&mut self, key: FeatureKey) {
        self.env.vm.apply_feature_command(ReviewCommand::feature(key));
    }

    fn calls(&self) -> Vec<PlayerCall> {
        lock(&self.made)
            .calls
            .as_ref()
            .map(|calls| lock(calls).clone())
            .unwrap_or_default()
    }

    fn report(&mut self, event: PlayerEvent) {
        let sink = lock(&self.made).sink.clone();
        sink.unwrap_or_else(|| panic!("no player was made"))(event);
        self.env.pump();
    }

    /// Plays the current video: the key, then the player's answer.
    fn play(&mut self) {
        self.press(FeatureKey::VideoPlay);
        self.report(PlayerEvent::Ready {
            generation: 1,
            info: VideoInfo {
                duration: Duration::from_secs(12),
                ..VideoInfo::default()
            },
        });
        assert_eq!(self.calls().last(), Some(&PlayerCall::Play));
        assert_eq!(self.awake.load(Ordering::SeqCst), 1);
    }

    /// The command was given: the player was told to close and nothing has acted yet.
    fn assert_waiting(&mut self) {
        self.env.pump();
        assert_eq!(self.calls().last(), Some(&PlayerCall::Close));
        assert_eq!(self.awake.load(Ordering::SeqCst), 0);
        assert_eq!(self.env.runner.count_of(FILE_ACTION), 0);
        assert_eq!(self.env.runner.count_of(BATCH), 0);
        assert_eq!(self.env.runner.count_of(WORKER), 1);
    }

    /// The readers answer, then the player lets the file go.
    fn let_go(&mut self) {
        assert!(self.env.runner.run_tagged(WORKER));
        self.env.pump();
        assert_eq!(self.env.runner.count_of(FILE_ACTION), 0, "the player still holds it");
        self.report(PlayerEvent::Released { generation: 1 });
    }

    fn exists(&self, name: &str) -> bool {
        Path::new(&self.folder).join(name).exists()
    }

    fn current(&self) -> String {
        self.env
            .vm
            .catalog()
            .current()
            .map(|entry| MainEnv::leaf(entry.path()))
            .unwrap_or_default()
    }
}

#[test]
fn the_video_keys_are_on_only_for_a_video_so_space_on_a_photo_stays_skip() {
    let mut rig = Rig::new(&["a.jpg", "b.mp4"]);
    assert!(!rig.env.vm.feature_keys().contains(FeatureKey::VideoPlay));

    rig.env.vm.next();
    rig.env.settle();

    let keys = rig.env.vm.feature_keys();
    for key in [
        FeatureKey::VideoPlay,
        FeatureKey::VideoBack,
        FeatureKey::VideoForward,
        FeatureKey::VideoMute,
    ] {
        assert!(keys.contains(key), "{key:?}");
    }
}

#[test]
fn the_player_is_made_at_the_first_play_and_navigation_stops_it() {
    let mut rig = Rig::new(&["a.mp4", "b.jpg"]);
    assert!(lock(&rig.made).calls.is_none());

    rig.play();
    rig.env.vm.next();
    rig.env.settle();

    assert_eq!(rig.current(), "b.jpg");
    assert_eq!(rig.calls().last(), Some(&PlayerCall::Close));
    assert_eq!(rig.awake.load(Ordering::SeqCst), 0);
}

#[test]
fn two_readers_see_the_same_frame_and_a_frame_of_another_open_is_not_shown() {
    let mut rig = Rig::new(&["a.mp4"]);
    rig.play();
    let slot = lock(&rig.made).slot.clone().unwrap_or_else(|| panic!("no slot"));
    let frame = |generation| VideoFrame {
        pixels: Arc::new(vec![0; 4]),
        width: 1,
        height: 1,
        generation,
    };

    let sequence = slot.put(frame(1));
    for _ in 0..2 {
        assert_eq!(rig.env.vm.video_frame().map(|(sequence, _)| sequence), Some(sequence));
    }
    slot.put(frame(7));

    assert!(rig.env.vm.video_frame().is_none());
}

#[test]
fn delete_while_playing_releases_before_the_file_is_recycled() {
    let mut rig = Rig::new(&["a.mp4", "b.jpg"]);
    rig.play();

    rig.env.vm.recycle();
    rig.assert_waiting();
    rig.let_go();
    rig.env.settle();

    assert!(!rig.exists("a.mp4"));
    assert!(rig.exists("b.jpg"));
}

#[test]
fn move_while_playing_releases_first() {
    let mut rig = Rig::new(&["a.mp4", "b.jpg"]);
    rig.play();

    rig.env.vm.run_action(0);
    rig.assert_waiting();
    assert!(rig.exists("a.mp4"));
    rig.let_go();
    rig.env.settle();

    assert!(!rig.exists("a.mp4"));
}

#[test]
fn rename_while_playing_releases_first() {
    let mut rig = Rig::new(&["a.mp4", "b.jpg"]);
    rig.play();

    rig.env.vm.rename_current("other");
    rig.assert_waiting();
    assert!(rig.exists("a.mp4"));
    rig.let_go();
    rig.env.settle();

    assert!(rig.exists("other.mp4"));
    assert!(!rig.exists("a.mp4"));
}

#[test]
fn a_batch_with_the_playing_video_releases_before_it_plans() {
    let mut rig = Rig::in_layout(&["a.mp4", "b.jpg", "c.jpg"], LayoutChoice::Workspace);
    rig.play();
    let epoch = rig.env.vm.folder_load_epoch();
    let second = rig.env.vm.catalog().paths()[1].clone();
    rig.env.vm.select_photo(&second, epoch, SelectKind::Range);
    assert_eq!(rig.env.vm.selected_count(), 2);

    rig.env.vm.recycle();
    rig.assert_waiting();
    assert!(rig.env.runner.run_tagged(WORKER));
    rig.env.pump();
    assert_eq!(rig.env.runner.count_of(BATCH), 0);
    rig.report(PlayerEvent::Released { generation: 1 });
    assert_eq!(rig.env.runner.count_of(BATCH), 1);
    rig.env.settle();

    assert!(!rig.exists("a.mp4"));
    assert!(!rig.exists("b.jpg"));
    assert!(rig.exists("c.jpg"));
}

#[test]
fn undo_while_playing_releases_first() {
    let mut rig = Rig::new(&["a.mp4", "b.jpg"]);
    rig.env.vm.next();
    rig.env.settle();
    rig.env.vm.run_action(0);
    rig.env.settle();
    assert_eq!(rig.current(), "a.mp4");
    rig.play();

    rig.env.vm.undo();
    rig.assert_waiting();
    assert!(!rig.exists("b.jpg"));
    rig.let_go();
    rig.env.settle();

    assert!(rig.exists("b.jpg"));
}

#[test]
fn a_key_pressed_while_waiting_cannot_change_the_target() {
    let mut rig = Rig::new(&["a.mp4", "b.jpg"]);
    rig.play();
    rig.env.vm.recycle();
    rig.assert_waiting();

    rig.env.vm.next();
    rig.env
        .settle_holding("the next photo", &[WORKER], |env| env.vm.catalog().current_index() == 1);
    rig.let_go();
    rig.env.settle();

    assert!(rig.exists("a.mp4"));
    assert!(rig.exists("b.jpg"));
}

#[test]
fn after_a_timeout_the_action_goes_on() {
    let mut rig = Rig::new(&["a.mp4", "b.jpg"]);
    rig.play();
    rig.env.vm.recycle();
    rig.assert_waiting();
    assert!(rig.env.runner.run_tagged(WORKER));
    rig.env.pump();
    assert_eq!(rig.env.runner.count_of(FILE_ACTION), 0);

    let fire = lock(&rig.timer.0)
        .pop()
        .unwrap_or_else(|| panic!("no wait was started"));
    fire();
    rig.env.settle();

    assert!(!rig.exists("a.mp4"));
}

#[test]
fn a_key_held_behind_a_delete_that_waited_runs_once_the_files_are_let_go() {
    let mut rig = Rig::new(&["b.jpg"]);
    // A folder of its own, opened at the video while the Explorer order is still asked for.
    let (folder, files) = rig.env.images("ordered", &["a.mp4", "b.jpg", "c.jpg"]);
    rig.env.explorer.set_order(files.clone());
    rig.env
        .vm
        .open_folder(&folder, Some(&files[0]))
        .unwrap_or_else(|error| panic!("open: {error}"));
    rig.env
        .settle_holding("the video to be presented", &["Explorer"], |_| false);
    rig.folder = folder;
    rig.play();

    rig.env.vm.recycle();
    rig.env.vm.next();
    rig.env
        .settle_holding("the order, up to the wait for the readers", &[WORKER], |_| false);
    rig.assert_waiting();
    rig.let_go();
    // Never idle while a key stays held: this is what fails when it is not run.
    rig.env.settle();

    assert!(!rig.exists("a.mp4"));
    assert!(rig.exists("b.jpg"));
    assert!(rig.exists("c.jpg"));
    // The delete moved on to b.jpg and the held Right then applied there, as with a photo; a dropped key stays on b.jpg.
    assert_eq!(rig.current(), "c.jpg");
}

#[test]
fn a_slideshow_shows_a_video_as_a_still_poster_without_controls() {
    let mut rig = Rig::new(&["a.mp4", "b.jpg"]);
    rig.env.vm.set_slideshow_timer(rig.timer.clone());
    // The show starts only once its settings are read.
    rig.env.vm.set_slideshow_store(Arc::new(DefaultSlideshow));
    rig.env.settle();
    assert!(rig.env.vm.video_view().is_some());

    rig.env.vm.apply_feature("Feature.Slideshow.Start");
    rig.env.settle();

    assert_eq!(rig.current(), "a.mp4");
    assert!(
        rig.env.vm.feature_keys().contains(FeatureKey::SlideStop),
        "the show runs"
    );
    assert!(rig.env.vm.video_view().is_none());
    assert!(!rig.env.vm.feature_keys().contains(FeatureKey::VideoPlay));
}

#[test]
fn a_dialog_can_stop_the_player_without_the_view_model() {
    let mut rig = Rig::new(&["a.mp4"]);
    assert!(rig.env.vm.video_pause_handle().is_none());
    rig.play();

    let pause = rig.env.vm.video_pause_handle().unwrap_or_else(|| panic!("no handle"));
    pause();

    assert_eq!(rig.calls().last(), Some(&PlayerCall::Pause));
}

#[test]
fn a_deferred_close_stops_the_player_and_play_stays_off() {
    let mut rig = Rig::new(&["a.mp4"]);
    rig.play();
    assert!(rig.env.gate.try_enter());

    assert!(rig.env.vm.defer_close_for_file_action());
    rig.env.vm.show_close_deferred_status();
    // A close can also wait without a file action (metadata, export, a library scan): the gate alone must not be what
    // refuses the play.
    rig.env.gate.exit();
    let calls = rig.calls();
    rig.press(FeatureKey::VideoPlay);

    assert_eq!(calls.last(), Some(&PlayerCall::Close));
    assert_eq!(rig.calls(), calls);
    assert_eq!(rig.awake.load(Ordering::SeqCst), 0);
}

#[test]
fn a_zoom_of_a_video_goes_back_to_fit_and_a_zoom_of_a_photo_stays() {
    let mut rig = Rig::new(&["a.mp4", "b.jpg"]);

    let _ = rig.env.viewer.borrow_mut().set_zoom(2.0);
    rig.env.vm.on_viewer_zoom_mode_changed();
    assert!(rig.env.viewer.borrow().is_fit());

    rig.env.vm.next();
    rig.env.settle();
    let _ = rig.env.viewer.borrow_mut().set_zoom(2.0);
    rig.env.vm.on_viewer_zoom_mode_changed();
    assert!(!rig.env.viewer.borrow().is_fit());
}

#[test]
fn closing_while_playing_stops_the_player() {
    let mut rig = Rig::new(&["a.mp4"]);
    rig.play();

    rig.env.vm.close_session();

    assert_eq!(rig.calls().last(), Some(&PlayerCall::Close));
    assert_eq!(rig.awake.load(Ordering::SeqCst), 0);
}
