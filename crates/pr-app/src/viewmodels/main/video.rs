//! Rust-only, no C# counterpart: videos. Its state, events and hooks; `features` calls them.
//!
//! With "Show videos" on, videos are entries like photos; the presenter shows their poster and never decodes the file
//! as a picture. The switch is kept in `video-settings.json`, read and written on a worker.

use std::any::Any;
use std::fmt;
use std::io;
use std::sync::Arc;
use std::time::Duration;

use pr_core::catalog::types::is_video_path;
use pr_core::model::ExifInfoFields;
use pr_core::text::dotnet_path::get_file_name;
use pr_core::text::eq_ignore_case;

use super::features::FeatureEvent;
use super::navigation::OpenPurpose;
use super::slideshow::{KeepAwake, RunnerTimer, SlideTimer};
use super::state::{ChangeSet, MainEvent, MainViewModel};
use super::thumbnails::VideoBadge;
use crate::coordinators::presenter::state::VideoPresentSources;
use crate::coordinators::zoom_detail::catch_job;
use crate::input::feature_keys::FeatureKey;
use crate::localization::video_texts as texts;
use crate::menus::model::{MenuItemKind, MenuItemModel};
use crate::video::controller::{
    PauseReason, PlaybackState, RELEASE_TIMEOUT, ReleaseState, ReleaseTicket, VideoController,
};
use crate::video::{
    FrameSlot, PauseHandle, PlayerEvent, PlayerEventSink, VideoFailure, VideoFrame, VideoInfo, VideoPlayer,
};
use crate::viewmodels::format::context::FormatContext;
use crate::viewmodels::format::exif::{ExifLine, SEPARATOR, format_date_time, format_exif};
use crate::viewmodels::format::status::format_file_size;

/// The menu entry "Show videos".
const SHOW_ID: &str = "Feature.Video.Show";
const WORKER: &str = "video-settings";

/// Where `video-settings.json` is kept. Both calls run on a worker.
pub trait VideoSettingsStore: Send + Sync {
    /// "Show videos"; off when there is nothing to read.
    fn load(&self) -> bool;

    fn save(&self, show: bool) -> io::Result<()>;
}

/// Makes the player, at the first play. It puts its pictures in the slot and reports through the sink.
pub type VideoPlayerFactory = Box<dyn Fn(PlayerEventSink, Arc<FrameSlot>) -> Box<dyn VideoPlayer>>;

/// What playback asks of the system. Both calls block: workers only.
pub trait VideoShell: Send + Sync {
    /// Waits until our own info and poster readers have let `path` go; false when `timeout` passed first.
    fn wait_released(&self, path: &str, timeout: Duration) -> bool;

    /// Opens `path` in the program registered for it.
    fn open_externally(&self, path: &str) -> Result<(), String>;
}

/// What the view model needs to play videos.
pub struct VideoPlayback {
    pub player: VideoPlayerFactory,
    pub shell: Arc<dyn VideoShell>,
    pub keep_awake: Box<dyn KeepAwake>,
    /// Ends the wait for the player; `None` waits on a thread of the runner.
    pub timer: Option<Arc<dyn SlideTimer>>,
}

impl fmt::Debug for VideoPlayback {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("VideoPlayback").finish_non_exhaustive()
    }
}

/// The video shown in the Loupe, for the window that draws its controls.
#[derive(Debug, Clone, PartialEq)]
pub struct VideoView {
    pub path: String,
    /// [`PlaybackState::Idle`] before the first play.
    pub state: PlaybackState,
    pub position: Duration,
    pub duration: Duration,
    pub muted: bool,
    pub dragging: bool,
    /// Empty when not known.
    pub codec: String,
}

/// Files a file action waits for.
struct Release {
    serial: u64,
    paths: Vec<String>,
    /// What the player has not let go yet.
    player: Vec<ReleaseTicket>,
    /// Our info and poster readers have not answered yet.
    readers: bool,
}

impl Release {
    fn pending(&self) -> bool {
        self.readers || !self.player.is_empty()
    }

    fn covers(&self, paths: &[String]) -> bool {
        paths
            .iter()
            .all(|path| self.paths.iter().any(|held| eq_ignore_case(held, path)))
    }
}

#[derive(Default)]
pub(super) struct VideoState {
    playback: Option<VideoPlayback>,
    slot: Arc<FrameSlot>,
    controller: Option<VideoController>,
    /// Play was asked for while the video was still opening.
    play_when_ready: bool,
    muted: bool,
    target: (u32, u32),
    release: Option<Release>,
    release_serial: u64,
    release_timer: Option<Box<dyn Send>>,
    awake: Option<Box<dyn Any>>,
    store: Option<Arc<dyn VideoSettingsStore>>,
    loading: bool,
    /// The setting is read: the menu is on.
    ready: bool,
    show: bool,
    saving: bool,
    /// Changed while a write runs: written again after it.
    unsaved: bool,
    /// The open folder is to be listed again.
    reload: bool,
    /// The load started last lists videos.
    listed: bool,
    /// The photo the load started last was asked for.
    initial_path: Option<String>,
    /// The folder a video was opened in while the switch is off: the status says so once it is shown.
    hint: Option<String>,
}

impl fmt::Debug for VideoState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("VideoState")
            .field("ready", &self.ready)
            .field("show", &self.show)
            .finish_non_exhaustive()
    }
}

/// What a worker of this feature answered.
#[derive(Debug)]
pub enum VideoEvent {
    Loaded(bool),
    Saved(Result<(), String>),
    Player(PlayerEvent),
    /// The player did not let go in time for the release of this serial.
    ReleaseDue(u64),
    /// Our readers answered for the release of this serial.
    ReadersFree(u64),
    OpenedExternally(Result<(), String>),
}

impl VideoBadge {
    /// What the cell shows: the play glyph and, once it is read, the length.
    pub fn text(&self) -> String {
        match self.seconds {
            Some(seconds) => format!("\u{25b6} {}", duration_text(Duration::from_secs(u64::from(seconds)))),
            None => "\u{25b6}".to_owned(),
        }
    }
}

/// Length, frame rate, codec, recording date and file size of a video; a value it does not have is left out.
fn video_facts(info: &VideoInfo, bytes: Option<i64>, ctx: &FormatContext<'_>) -> Vec<String> {
    let mut parts = Vec::new();
    if !info.duration.is_zero() {
        parts.push(duration_text(info.duration));
    }
    if info.fps.is_finite() && info.fps > 0.0 {
        let rate = crate::viewmodels::format::context::format_custom_fixed(info.fps, 2, ctx.numbers);
        parts.push(format!("{rate} fps"));
    }
    if !info.codec.is_empty() {
        parts.push(info.codec.clone());
    }
    if let Some(captured) = info.captured_local {
        parts.push(format_date_time(captured, ctx));
    }
    if let Some(bytes) = bytes {
        parts.push(format_file_size(bytes, ctx));
    }
    parts
}

/// `m:ss`, or `h:mm:ss` from one hour.
fn duration_text(duration: Duration) -> String {
    let seconds = duration.as_secs();
    if seconds >= 3600 {
        format!("{}:{:02}:{:02}", seconds / 3600, seconds / 60 % 60, seconds % 60)
    } else {
        format!("{}:{:02}", seconds / 60, seconds % 60)
    }
}

impl MainViewModel {
    /// Gives the place of `video-settings.json` and reads it on a worker; the menu entry shows once it is read.
    pub fn set_video_settings_store(&mut self, store: Arc<dyn VideoSettingsStore>) {
        self.features.video.store = Some(Arc::clone(&store));
        self.features.video.loading = true;
        let inbox = self.inbox.clone();
        self.runner.run(
            WORKER,
            Box::new(move || {
                let show = catch_job(|| store.load(), |_| false);
                inbox.send(MainEvent::Feature(FeatureEvent::Video(VideoEvent::Loaded(show))));
            }),
        );
    }

    /// Connects what reads the info and poster of a video.
    pub fn set_video_sources(&mut self, sources: VideoPresentSources) {
        self.presenter.set_video_sources(sources);
    }

    /// "Show videos".
    pub fn videos_shown(&self) -> bool {
        self.features.video.show && !self.basic_mode()
    }

    /// The video navigated to and what was read about it.
    pub fn current_video(&self) -> Option<(&str, &VideoInfo)> {
        self.presenter.current_video()
    }

    /// The photo information line of a video: name (when the settings show it), size, duration, frame rate, codec,
    /// recording date and file size.
    pub(super) fn video_info_text(&self) -> Option<String> {
        let (path, info) = self.current_video()?;
        let shown = self.presenter.current_photo_info()?;
        // The size is always part of it; the name only when the settings show names.
        let name = self.settings.current().exif_info_fields & ExifInfoFields::FILE_NAME;
        let fields = name | ExifInfoFields::DIMENSIONS;
        let bytes = self.catalog.find(path).and_then(|entry| entry.length);
        Some(self.with_ctx(|ctx| {
            let line = ExifLine {
                file_name: Some(get_file_name(path)),
                width: shown.width,
                height: shown.height,
                exif: None,
                modified_local: None,
                raw_preview_width: 0,
                raw_preview_height: 0,
            };
            let mut parts = vec![format_exif(fields, &line, ctx)];
            parts.extend(video_facts(info, bytes, ctx));
            parts.retain(|part| !part.is_empty());
            parts.join(SEPARATOR)
        }))
    }

    /// The rows the Details panel adds for the video on screen, after its name and size; none for a photo.
    pub(crate) fn video_detail_rows(&self) -> Vec<String> {
        let Some((path, info)) = self.current_video() else {
            return Vec::new();
        };
        let bytes = self.catalog.find(path).and_then(|entry| entry.length);
        self.with_ctx(|ctx| video_facts(info, bytes, ctx))
    }

    /// A video was opened by its path while the switch is off: its folder lists videos.
    pub(super) fn video_show_in(&mut self, folder: &str) {
        self.folder_coordinator.show_videos_in(folder);
        self.features.video.hint = Some(folder.to_owned());
    }

    /// A load of `folder` starts, asked to show `initial_path`.
    pub(super) fn video_load_started(&mut self, folder: &str, initial_path: Option<&str>) {
        let listed = self.videos_shown()
            || self
                .folder_coordinator
                .videos_folder()
                .is_some_and(|shown| eq_ignore_case(shown, folder));
        self.features.video.listed = listed;
        self.features.video.initial_path = initial_path.map(str::to_owned);
    }

    /// Starts a user's load again that runs without the videos the switch asks for. Waiting for it to end would lose a
    /// saved position on a video: the load falls back to a photo, and a reload keeps that one.
    fn video_restart_load(&mut self) -> ChangeSet {
        if !self.videos_shown() || self.features.video.listed || self.is_closed {
            return ChangeSet::default();
        }
        // Taken, so the old load gets no completion of its own: the folder was claimed once and is released once.
        let Some(open) = self.pending_open.take_if(|open| open.purpose == OpenPurpose::User) else {
            return ChangeSet::default();
        };
        let initial_path = self.features.video.initial_path.clone();
        self.start_load(&open.folder, initial_path.as_deref(), open.purpose, open.number)
    }

    fn video_apply_switch(&mut self) {
        let show = self.videos_shown();
        self.folder_coordinator.set_videos_listed(show);
        self.sibling_navigator.set_videos_listed(show);
    }

    /// Lists the open folder again, keeping the current photo, once no open is on its way.
    fn video_reload(&mut self) -> ChangeSet {
        if !self.features.video.reload {
            return ChangeSet::default();
        }
        if self.is_closed {
            self.features.video.reload = false;
            return ChangeSet::default();
        }
        if self.pending_open.is_some() || self.pending_ownerships > 0 {
            return ChangeSet::default();
        }
        self.features.video.reload = false;
        // Nothing was opened yet, or the last load already lists what the switch asks for.
        if self.folder_load_epoch == 0 || self.features.video.listed == self.videos_shown() {
            return ChangeSet::default();
        }
        if let Some(preload) = &self.preload_controller {
            preload.cancel();
            preload.clear_preloaded_keys();
        }
        self.start_settings_reload()
    }

    /// The hint of [`video_show_in`](Self::video_show_in), once its folder is on screen.
    fn video_hint(&mut self) -> ChangeSet {
        let state = &self.features.video;
        if state.hint.is_none() || state.loading || self.pending_open.is_some() || self.pending_ownerships > 0 {
            return ChangeSet::default();
        }
        let Some(folder) = self.features.video.hint.take() else {
            return ChangeSet::default();
        };
        if self.features.video.show || !self.shown_folder().is_some_and(|shown| eq_ignore_case(shown, &folder)) {
            return ChangeSet::default();
        }
        let text = texts::shown_for_folder(&self.language());
        self.set_status_text(&text)
    }

    fn video_save(&mut self) {
        let state = &mut self.features.video;
        let Some(store) = state.store.clone() else {
            return;
        };
        if state.saving {
            state.unsaved = true;
            return;
        }
        state.saving = true;
        state.unsaved = false;
        let show = state.show;
        let inbox = self.inbox.clone();
        self.runner.run(
            WORKER,
            Box::new(move || {
                let result = catch_job(|| store.save(show).map_err(|error| error.to_string()), Err);
                inbox.send(MainEvent::Feature(FeatureEvent::Video(VideoEvent::Saved(result))));
            }),
        );
    }

    pub(super) fn video_idle(&self) -> bool {
        let state = &self.features.video;
        !state.loading
            && !state.saving
            && !state.reload
            && state.release.as_ref().is_none_or(|release| !release.pending())
    }

    /// A job runs that no other heavy job may run beside.
    pub(super) fn video_heavy(&self) -> bool {
        false
    }

    /// Cancels the heavy job because the window closes; `video_heavy` stays true until it has cleaned up.
    pub(super) fn video_stop_job(&self) {}

    pub(super) fn video_menu(&self) -> Vec<MenuItemModel> {
        if !self.features.video.ready {
            return Vec::new();
        }
        let text = texts::show_videos(&self.language());
        vec![MenuItemModel {
            id: SHOW_ID.to_owned(),
            kind: MenuItemKind::Toggle,
            automation_name: Some(text.clone()),
            text,
            shortcut_text: None,
            is_enabled: true,
            is_checked: self.features.video.show,
            children: Vec::new(),
        }]
    }

    pub(super) fn video_action(&mut self, id: &str) -> ChangeSet {
        if id != SHOW_ID || !self.features.video.ready || self.is_closed {
            return ChangeSet::default();
        }
        self.features.video.show = !self.features.video.show;
        self.video_apply_switch();
        self.video_save();
        self.features.video.reload = true;
        let mut result = ChangeSet {
            features: true,
            ..ChangeSet::default()
        };
        result.merge(self.video_reload());
        result
    }

    /// Basic mode changed: videos leave the list, or come back to it.
    pub(super) fn video_follow_basic_mode(&mut self) -> ChangeSet {
        if self.basic_mode() {
            // A folder a video was opened in keeps listing them until this.
            self.folder_coordinator.forget_videos_folder();
            self.features.video.hint = None;
        }
        self.video_apply_switch();
        self.features.video.reload = true;
        self.video_reload()
    }

    pub(super) fn video_takes(&self, key: FeatureKey) -> bool {
        matches!(
            key,
            FeatureKey::VideoPlay | FeatureKey::VideoBack | FeatureKey::VideoForward | FeatureKey::VideoMute
        ) && self.video_playable().is_some()
    }

    pub(super) fn video_key(&mut self, key: FeatureKey) -> ChangeSet {
        match key {
            FeatureKey::VideoPlay => self.video_toggle_play(),
            FeatureKey::VideoMute => self.video_toggle_mute(),
            FeatureKey::VideoBack => self.video_on_current(VideoController::skip_back),
            FeatureKey::VideoForward => self.video_on_current(VideoController::skip_forward),
            _ => ChangeSet::default(),
        }
    }

    /// Gives what plays videos; without it a video stays a still poster.
    pub fn set_video_playback(&mut self, playback: VideoPlayback) {
        self.features.video.playback = Some(playback);
    }

    /// The video of the current entry while it is shown alone in the Loupe.
    pub(super) fn video_in_loupe(&self) -> Option<&str> {
        if self.is_closed
            || self.is_edit_mode()
            || self.multi_view_visible()
            || self.presenter.survey().is_open()
            || (self.workspace_layout_on() && self.workspace.grid)
        {
            return None;
        }
        let path = self.catalog.current()?.path();
        is_video_path(path).then_some(path)
    }

    /// As [`video_in_loupe`](Self::video_in_loupe), when it may be played now; a slideshow shows the poster.
    fn video_playable(&self) -> Option<&str> {
        if self.features.video.playback.is_none() || self.slideshow_running() || self.basic_mode() {
            return None;
        }
        self.video_in_loupe()
    }

    /// The controller, while the video on screen is the one it has open.
    fn video_open_controller(&self) -> Option<&VideoController> {
        let path = self.video_in_loupe()?;
        self.features
            .video
            .controller
            .as_ref()
            .filter(|controller| controller.path().is_some_and(|open| eq_ignore_case(open, path)))
    }

    fn video_on_current(&mut self, act: impl FnOnce(&mut VideoController)) -> ChangeSet {
        if self.video_open_controller().is_none() {
            return ChangeSet::default();
        }
        if let Some(controller) = self.features.video.controller.as_mut() {
            act(controller);
        }
        self.video_changed()
    }

    /// Plays or pauses the video on screen; the first call makes the player and opens the file.
    pub fn video_toggle_play(&mut self) -> ChangeSet {
        let Some(path) = self.video_playable().map(str::to_owned) else {
            return ChangeSet::default();
        };
        // Nothing is opened under a file command that is about to move or delete, nor while the window waits to close.
        if self.close_deferred.get() || self.file_action_gate.is_held() || !self.queued_file_commands.is_empty() {
            return ChangeSet::default();
        }
        if self.video_open_controller().is_some() {
            let state = &mut self.features.video;
            if let Some(controller) = state.controller.as_mut() {
                if controller.state() == PlaybackState::Opening {
                    state.play_when_ready = !state.play_when_ready;
                } else {
                    controller.toggle_play();
                }
            }
            return self.video_changed();
        }
        let inbox = self.inbox.clone();
        let state = &mut self.features.video;
        let Some(playback) = state.playback.as_ref() else {
            return ChangeSet::default();
        };
        let slot = Arc::clone(&state.slot);
        let (muted, target) = (state.muted, state.target);
        let controller = state.controller.get_or_insert_with(|| {
            let sink: PlayerEventSink = Arc::new(move |event| {
                inbox.send(MainEvent::Feature(FeatureEvent::Video(VideoEvent::Player(event))));
            });
            VideoController::new((playback.player)(sink, slot))
        });
        controller.set_muted(muted);
        if target != (0, 0) {
            controller.set_target_size(target.0, target.1);
        }
        controller.open(&path);
        state.play_when_ready = true;
        state.release = None;
        self.video_changed()
    }

    pub fn video_toggle_mute(&mut self) -> ChangeSet {
        if self.video_playable().is_none() {
            return ChangeSet::default();
        }
        let state = &mut self.features.video;
        state.muted = !state.muted;
        if let Some(controller) = state.controller.as_mut() {
            controller.set_muted(state.muted);
        }
        self.video_changed()
    }

    /// The seek bar was taken at `target`.
    pub fn video_seek_begin(&mut self, target: Duration) -> ChangeSet {
        self.video_on_current(|controller| {
            controller.begin_drag();
            controller.drag_to(target);
        })
    }

    pub fn video_seek_drag(&mut self, target: Duration) -> ChangeSet {
        self.video_on_current(|controller| controller.drag_to(target))
    }

    pub fn video_seek_end(&mut self) -> ChangeSet {
        match self.features.video.controller.as_mut() {
            Some(controller) if controller.dragging() => {
                controller.end_drag();
                self.video_changed()
            }
            _ => ChangeSet::default(),
        }
    }

    /// Pauses from outside the controls; nothing resumes by itself.
    pub fn video_pause(&mut self, reason: PauseReason) -> ChangeSet {
        let state = &mut self.features.video;
        state.play_when_ready = false;
        match state.controller.as_mut() {
            Some(controller) if controller.state() == PlaybackState::Playing => {
                controller.pause_for(reason);
                self.video_changed()
            }
            _ => ChangeSet::default(),
        }
    }

    /// The size in pixels the pictures are shown at.
    pub fn video_set_target_size(&mut self, width: u32, height: u32) {
        let state = &mut self.features.video;
        if state.target == (width, height) || width == 0 || height == 0 {
            return;
        }
        state.target = (width, height);
        if let Some(controller) = state.controller.as_mut() {
            controller.set_target_size(width, height);
        }
    }

    /// What the window shows of the video in the Loupe; `None` without one or without playback.
    pub fn video_view(&self) -> Option<VideoView> {
        // Also none during a slideshow: its video is a still poster that takes no click.
        let path = self.video_playable()?.to_owned();
        let known = self
            .current_video()
            .filter(|(shown, _)| eq_ignore_case(shown, &path))
            .map(|(_, info)| info);
        let open = self.video_open_controller();
        let info = open.and_then(VideoController::info).or(known);
        Some(VideoView {
            state: open.map_or(PlaybackState::Idle, VideoController::state),
            position: open.map_or(Duration::ZERO, VideoController::position),
            duration: info.map_or(Duration::ZERO, |info| info.duration),
            muted: self.features.video.muted,
            dragging: open.is_some_and(VideoController::dragging),
            codec: info.map(|info| info.codec.clone()).unwrap_or_default(),
            path,
        })
    }

    /// The newest picture of the video on screen and its sequence number. Looking does not take it, so two windows can
    /// show the same one.
    pub fn video_frame(&self) -> Option<(u64, VideoFrame)> {
        let generation = self.video_open_controller()?.generation();
        self.features
            .video
            .slot
            .peek()
            .filter(|(_, frame)| frame.generation == generation)
    }

    /// Hands the video on screen to the program registered for it, on a worker.
    pub fn video_open_externally(&mut self) -> ChangeSet {
        let Some(path) = self.video_playable().map(str::to_owned) else {
            return ChangeSet::default();
        };
        let Some(shell) = self
            .features
            .video
            .playback
            .as_ref()
            .map(|playback| Arc::clone(&playback.shell))
        else {
            return ChangeSet::default();
        };
        let result = self.video_pause(PauseReason::Dialog);
        let inbox = self.inbox.clone();
        self.runner.run(
            WORKER,
            Box::new(move || {
                let opened = catch_job(|| shell.open_externally(&path), Err);
                inbox.send(MainEvent::Feature(FeatureEvent::Video(VideoEvent::OpenedExternally(
                    opened,
                ))));
            }),
        );
        result
    }

    /// Stops the player when the video it has open is no longer the one on screen.
    pub fn video_follow(&mut self) -> ChangeSet {
        let Some(open) = self.features.video.controller.as_ref().and_then(VideoController::path) else {
            return ChangeSet::default();
        };
        if self.video_in_loupe().is_some_and(|shown| eq_ignore_case(shown, open)) {
            return ChangeSet::default();
        }
        self.video_stop()
    }

    /// Stops the player without the view model, for a dialog opened while it is borrowed; the caller still calls
    /// [`video_pause`](Self::video_pause) once it can.
    pub fn video_pause_handle(&self) -> Option<PauseHandle> {
        self.features.video.controller.as_ref()?.pause_handle()
    }

    pub(super) fn video_stop(&mut self) -> ChangeSet {
        self.features.video.play_when_ready = false;
        match self.features.video.controller.as_mut() {
            Some(controller) if controller.path().is_some() => {
                controller.stop();
                self.video_changed()
            }
            _ => ChangeSet::default(),
        }
    }

    /// Keeps the display on exactly while the video plays.
    fn video_changed(&mut self) -> ChangeSet {
        let state = &mut self.features.video;
        let wanted = state
            .controller
            .as_ref()
            .is_some_and(VideoController::keep_awake_wanted);
        if !wanted {
            state.awake = None;
        } else if state.awake.is_none() {
            state.awake = state.playback.as_ref().map(|playback| playback.keep_awake.hold());
        }
        ChangeSet {
            features: true,
            ..ChangeSet::default()
        }
    }

    /// The files the player may still hold.
    pub(super) fn video_player_paths(&self) -> Vec<String> {
        self.features
            .video
            .controller
            .as_ref()
            .map(VideoController::held_paths)
            .unwrap_or_default()
    }

    /// Asked by a file action before it acts on `paths`: true while the player or our own readers may still have one of
    /// its videos open. The caller keeps its turn in `after_writes`; `resume_after_writes` runs when the files are let
    /// go or the wait timed out, and the action then reports a sharing failure itself.
    pub(super) fn video_holds(&mut self, paths: &[String]) -> bool {
        let state = &mut self.features.video;
        let Some(shell) = state.playback.as_ref().map(|playback| Arc::clone(&playback.shell)) else {
            return false;
        };
        if state.release.as_ref().is_some_and(Release::pending) {
            return true;
        }
        let videos: Vec<String> = paths.iter().filter(|path| is_video_path(path)).cloned().collect();
        if videos.is_empty() || state.release.as_ref().is_some_and(|release| release.covers(&videos)) {
            return false;
        }
        state.play_when_ready = false;
        state.release_serial = state.release_serial.wrapping_add(1);
        let serial = state.release_serial;
        let mut player = Vec::new();
        if let Some(controller) = state.controller.as_mut() {
            for path in &videos {
                if let ReleaseState::Waiting(ticket) = controller.release(path, Duration::ZERO) {
                    player.push(ticket);
                }
            }
        }
        if !player.is_empty() {
            let timer = state
                .playback
                .as_ref()
                .and_then(|playback| playback.timer.clone())
                .unwrap_or_else(|| Arc::new(RunnerTimer(Arc::clone(&self.runner))) as Arc<dyn SlideTimer>);
            let inbox = self.inbox.clone();
            state.release_timer = Some(timer.start(
                RELEASE_TIMEOUT,
                Box::new(move || {
                    inbox.send(MainEvent::Feature(FeatureEvent::Video(VideoEvent::ReleaseDue(serial))));
                }),
            ));
        }
        let inbox = self.inbox.clone();
        let waited = videos.clone();
        self.runner.run(
            WORKER,
            Box::new(move || {
                catch_job(
                    || {
                        for path in &waited {
                            // A reader that is still busy is left to the action, which then reports the failure.
                            shell.wait_released(path, RELEASE_TIMEOUT);
                        }
                    },
                    |_| (),
                );
                inbox.send(MainEvent::Feature(FeatureEvent::Video(VideoEvent::ReadersFree(serial))));
            }),
        );
        state.release = Some(Release {
            serial,
            paths: videos,
            player,
            readers: true,
        });
        // The player was told to stop: the display may sleep again.
        self.video_changed();
        true
    }

    /// Takes the waits of the player that are over at `now`; once nothing is left, the waiting file action goes on.
    fn video_release_progress(&mut self, now: Duration) -> ChangeSet {
        let state = &mut self.features.video;
        let ended = state
            .controller
            .as_mut()
            .map(|controller| controller.take_ended_releases(now))
            .unwrap_or_default();
        let Some(release) = state.release.as_mut() else {
            return ChangeSet::default();
        };
        let was_pending = release.pending();
        release
            .player
            .retain(|ticket| !ended.iter().any(|(over, _)| over == ticket));
        if release.player.is_empty() {
            state.release_timer = None;
        }
        if was_pending && !release.pending() {
            self.video_resume_file_action()
        } else {
            ChangeSet::default()
        }
    }

    /// The files are let go: the waiting file action goes on, then the keys held behind it.
    fn video_resume_file_action(&mut self) -> ChangeSet {
        let mut result = self.resume_after_writes();
        result.merge(self.run_parked());
        result
    }

    fn video_player_event(&mut self, event: PlayerEvent) -> ChangeSet {
        let state = &mut self.features.video;
        let Some(controller) = state.controller.as_mut() else {
            return ChangeSet::default();
        };
        let before = controller.state();
        let ready = matches!(event, PlayerEvent::Ready { .. });
        let position = matches!(event, PlayerEvent::Position { .. });
        let failed = matches!(&event, PlayerEvent::Failed { failure, .. } if *failure != VideoFailure::NoAudio);
        let changed = controller.handle(event);
        if changed && ready && std::mem::take(&mut state.play_when_ready) {
            controller.play();
        }
        if changed && failed {
            state.play_when_ready = false;
        }
        let after = controller.state();
        // A new picture only invalidates the window, which looks after every pump: no change set, so that nothing else
        // is laid out thirty times a second.
        let mut result = if changed && (!position || before != after) {
            self.video_changed()
        } else {
            ChangeSet::default()
        };
        result.merge(self.video_release_progress(Duration::ZERO));
        result
    }

    pub(super) fn video_event(&mut self, event: VideoEvent) -> ChangeSet {
        match event {
            VideoEvent::Loaded(show) => {
                self.features.video.loading = false;
                self.features.video.ready = true;
                self.features.video.show = show;
                self.video_apply_switch();
                // A folder opened before the setting was read may be listed without videos.
                self.features.video.reload = show;
                let mut result = ChangeSet {
                    features: true,
                    ..ChangeSet::default()
                };
                result.merge(self.video_restart_load());
                result
            }
            VideoEvent::Saved(result) => {
                self.features.video.saving = false;
                if let Err(error) = result {
                    self.log.warn(&format!("Could not save the video settings: {error}"));
                }
                if self.features.video.unsaved {
                    self.video_save();
                }
                ChangeSet::default()
            }
            VideoEvent::Player(event) => self.video_player_event(event),
            VideoEvent::ReleaseDue(serial) => {
                if self.features.video.release.as_ref().map(|release| release.serial) == Some(serial) {
                    self.video_release_progress(RELEASE_TIMEOUT)
                } else {
                    ChangeSet::default()
                }
            }
            VideoEvent::ReadersFree(serial) => {
                let release = self.features.video.release.as_mut();
                let Some(release) = release.filter(|release| release.serial == serial && release.readers) else {
                    return ChangeSet::default();
                };
                release.readers = false;
                if release.pending() {
                    ChangeSet::default()
                } else {
                    self.video_resume_file_action()
                }
            }
            VideoEvent::OpenedExternally(result) => match result {
                Ok(()) => ChangeSet::default(),
                Err(error) => {
                    self.log.warn(&format!("Could not open the video: {error}"));
                    let name = self
                        .video_in_loupe()
                        .map(|path| get_file_name(path).to_owned())
                        .unwrap_or_default();
                    let text = texts::failed(&self.language(), &name, VideoFailure::Io);
                    self.set_failure_status(&text)
                }
            },
        }
    }

    pub(super) fn video_pumped(&mut self) -> ChangeSet {
        let mut result = self.video_reload();
        result.merge(self.video_hint());
        result.merge(self.video_follow());
        if self.slideshow_running() {
            result.merge(self.video_pause(PauseReason::Slideshow));
        }
        // The release belongs to one turn at the gate.
        if !self.file_action_gate.is_held() {
            self.features.video.release = None;
        }
        result
    }

    /// The folder on screen is left: its video is let go first.
    pub(super) fn video_source_left(&mut self) {
        self.video_stop();
    }

    pub(super) fn video_close(&mut self) {
        self.video_stop();
        self.features.video.release_timer = None;
    }

    /// Esc: true when this call stopped something.
    pub(super) fn video_cancel(&mut self) -> bool {
        false
    }

    /// The video part of the badge of the cell of `path`; `None` for a photo. The length is there once the video was
    /// presented in this folder load.
    pub(super) fn video_badge(&self, path: &str) -> Option<VideoBadge> {
        is_video_path(path).then(|| VideoBadge {
            seconds: self
                .presenter
                .video_info(path)
                .filter(|info| !info.duration.is_zero())
                .map(|info| u32::try_from(info.duration.as_secs()).unwrap_or(u32::MAX)),
        })
    }
}
