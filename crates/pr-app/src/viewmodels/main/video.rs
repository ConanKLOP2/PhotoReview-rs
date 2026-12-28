//! Rust-only, no C# counterpart: videos. Its state, events and hooks; `features` calls them.
//!
//! With "Show videos" on, videos are entries like photos; the presenter shows their poster and never decodes the file
//! as a picture. The switch is kept in `video-settings.json`, read and written on a worker.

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
use super::state::{ChangeSet, MainEvent, MainViewModel};
use super::thumbnails::VideoBadge;
use crate::coordinators::presenter::state::VideoPresentSources;
use crate::coordinators::zoom_detail::catch_job;
use crate::input::feature_keys::FeatureKey;
use crate::localization::video_texts as texts;
use crate::menus::model::{MenuItemKind, MenuItemModel};
use crate::video::VideoInfo;
use crate::viewmodels::format::exif::{ExifLine, SEPARATOR, format_date_time, format_exif};

/// The menu entry "Show videos".
const SHOW_ID: &str = "Feature.Video.Show";
const WORKER: &str = "video-settings";

/// Where `video-settings.json` is kept. Both calls run on a worker.
pub trait VideoSettingsStore: Send + Sync {
    /// "Show videos"; off when there is nothing to read.
    fn load(&self) -> bool;

    fn save(&self, show: bool) -> io::Result<()>;
}

#[derive(Default)]
pub(super) struct VideoState {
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
        self.features.video.show
    }

    /// The video navigated to and what was read about it.
    pub fn current_video(&self) -> Option<(&str, &VideoInfo)> {
        self.presenter.current_video()
    }

    /// The photo information line of a video: name (when the settings show it), size, duration, frame rate, codec and
    /// recording date.
    pub(super) fn video_info_text(&self) -> Option<String> {
        let (path, info) = self.current_video()?;
        let shown = self.presenter.current_photo_info()?;
        // The size is always part of it; the name only when the settings show names.
        let name = self.settings.current().exif_info_fields & ExifInfoFields::FILE_NAME;
        let fields = name | ExifInfoFields::DIMENSIONS;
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
            parts.retain(|part| !part.is_empty());
            parts.join(SEPARATOR)
        }))
    }

    /// A video was opened by its path while the switch is off: its folder lists videos.
    pub(super) fn video_show_in(&mut self, folder: &str) {
        self.folder_coordinator.show_videos_in(folder);
        self.features.video.hint = Some(folder.to_owned());
    }

    /// A load of `folder` starts, asked to show `initial_path`.
    pub(super) fn video_load_started(&mut self, folder: &str, initial_path: Option<&str>) {
        let listed = self.features.video.show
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
        if !self.features.video.show || self.features.video.listed || self.is_closed {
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
        let show = self.features.video.show;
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
        if self.folder_load_epoch == 0 || self.features.video.listed == self.features.video.show {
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
        !self.features.video.loading && !self.features.video.saving && !self.features.video.reload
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

    pub(super) fn video_takes(&self, _key: FeatureKey) -> bool {
        false
    }

    pub(super) fn video_key(&mut self, _key: FeatureKey) -> ChangeSet {
        ChangeSet::default()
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
        }
    }

    pub(super) fn video_pumped(&mut self) -> ChangeSet {
        let mut result = self.video_reload();
        result.merge(self.video_hint());
        result
    }

    pub(super) fn video_source_left(&mut self) {}

    pub(super) fn video_close(&mut self) {}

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
