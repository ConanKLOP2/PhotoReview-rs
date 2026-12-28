//! Connects videos to what it needs from the services.

use std::io;
use std::sync::{Arc, OnceLock};

use pr_app::coordinators::presenter::state::VideoPresentSources;
use pr_app::video::{VideoFailure, VideoFrame, VideoInfo, VideoInfoSource, VideoThumbnailSource};
use pr_app::viewmodels::main::{MainViewModel, VideoSettingsStore};
use pr_core::io::physical::PhysicalFileSystem;
use pr_core::library::json_store::JsonStore;
use pr_platform_win::video::info::{ShellVideoInfo, ShellWorkers};
use pr_platform_win::video::thumbnail::ShellVideoThumbnails;
use serde_json::Value;

use crate::composition::registry::SharedServices;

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

/// Gives the view model the video readers and `video-settings.json` (read on a worker).
pub fn connect(view_model: &mut MainViewModel, services: &SharedServices) {
    let shell = Arc::new(ShellVideo::default());
    let viewport = services.viewport_size_source();
    view_model.set_video_sources(VideoPresentSources {
        info: shell.clone(),
        thumbnails: shell,
        max_side: Arc::new(move || {
            let decode_box = viewport.target_decode_box();
            u32::try_from(decode_box.width.max(decode_box.height)).unwrap_or(0)
        }),
    });
    view_model.set_video_settings_store(Arc::new(FileVideoStore {
        store: JsonStore::new(
            Arc::new(PhysicalFileSystem),
            services.paths().video_settings_file(),
            VERSION,
        ),
    }));
}
