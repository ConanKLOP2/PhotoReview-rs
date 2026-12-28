//! Connects videos to what it needs from the services.

use std::io;
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use pr_app::coordinators::presenter::state::VideoPresentSources;
use pr_app::video::{
    FrameSlot, PlayerEventSink, VideoFailure, VideoFrame, VideoInfo, VideoInfoSource, VideoPlayer, VideoThumbnailSource,
};
use pr_app::viewmodels::main::{MainViewModel, VideoPlayback, VideoSettingsStore, VideoShell};
use pr_core::io::physical::PhysicalFileSystem;
use pr_core::library::json_store::JsonStore;
use pr_platform_win::output::keep_awake::DisplayAwake;
use pr_platform_win::shell_viewing::video_feature::open_in_default_program;
use pr_platform_win::video::info::{ShellVideoInfo, ShellWorkers};
use pr_platform_win::video::player::MediaEnginePlayer;
use pr_platform_win::video::thumbnail::ShellVideoThumbnails;
use serde_json::Value;

use crate::composition::registry::SharedServices;
use crate::composition::workspace_thumbnails::started_video_workers;

/// The `version` of `video-settings.json`.
const VERSION: u64 = 1;
const SHOW_FIELD: &str = "showVideos";

struct FileVideoStore {
    store: JsonStore,
}

impl VideoSettingsStore for FileVideoStore {
    fn load(&self) -> bool {
        // Without a file nothing is locked or created at start-up.
        if !self.store.exists() {
            return false;
        }
        // A damaged or newer file gives the default and is left as it is.
        self.store
            .read()
            .ok()
            .and_then(|fields| fields.get(SHOW_FIELD).and_then(Value::as_bool))
            .unwrap_or(false)
    }

    fn save(&self, show: bool) -> io::Result<()> {
        self.store
            .update(|fields| {
                fields.insert(SHOW_FIELD.to_owned(), show.into());
                Ok(true)
            })
            .map_err(io::Error::other)
    }
}

/// The shell's video readers; their threads start with the first video, not with the window.
#[derive(Default)]
struct ShellVideo(OnceLock<Arc<ShellWorkers>>);

impl ShellVideo {
    fn workers(&self) -> Arc<ShellWorkers> {
        Arc::clone(self.0.get_or_init(|| Arc::new(ShellWorkers::new())))
    }
}

impl VideoInfoSource for ShellVideo {
    fn info(&self, path: &str) -> Result<VideoInfo, VideoFailure> {
        ShellVideoInfo::new(self.workers()).info(path)
    }
}

impl VideoThumbnailSource for ShellVideo {
    fn thumbnail(&self, path: &str, max_side: u32) -> Result<VideoFrame, VideoFailure> {
        ShellVideoThumbnails::new(self.workers()).thumbnail(path, max_side)
    }
}

impl VideoShell for ShellVideo {
    fn wait_released(&self, path: &str, timeout: Duration) -> bool {
        let started = Instant::now();
        // Without workers nothing was ever read.
        let shown = self.0.get().is_none_or(|workers| workers.wait_released(path, timeout));
        // The thumbnails of the grid and the metadata index read on workers of their own.
        let listed = started_video_workers()
            .is_none_or(|workers| workers.wait_released(path, timeout.saturating_sub(started.elapsed())));
        shown && listed
    }

    fn open_externally(&self, path: &str) -> Result<(), String> {
        open_in_default_program(path)
    }
}

/// Gives the view model the video readers and `video-settings.json` (read on a worker).
pub fn connect(view_model: &mut MainViewModel, services: &SharedServices) {
    let shell = Arc::new(ShellVideo::default());
    let viewport = services.viewport_size_source();
    view_model.set_video_sources(VideoPresentSources {
        info: shell.clone(),
        thumbnails: shell.clone(),
        max_side: Arc::new(move || {
            let decode_box = viewport.target_decode_box();
            u32::try_from(decode_box.width.max(decode_box.height)).unwrap_or(0)
        }),
    });
    // The player and its thread are made at the first play.
    view_model.set_video_playback(VideoPlayback {
        player: Box::new(|sink: PlayerEventSink, slot: Arc<FrameSlot>| {
            Box::new(MediaEnginePlayer::new(sink, slot)) as Box<dyn VideoPlayer>
        }),
        shell,
        keep_awake: Box::new(DisplayAwake),
        timer: None,
    });
    view_model.set_video_settings_store(Arc::new(FileVideoStore {
        store: JsonStore::new(
            Arc::new(PhysicalFileSystem),
            services.paths().video_settings_file(),
            VERSION,
        ),
    }));
}
