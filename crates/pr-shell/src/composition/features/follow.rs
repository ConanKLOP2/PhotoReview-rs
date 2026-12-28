//! Connects following a folder that receives photos to what it needs from the services.

use std::io;
use std::path::PathBuf;
use std::sync::Arc;

use pr_app::viewmodels::main::{FolderFollower, Followed, MainViewModel};
use pr_core::abstractions::FileSystem;
use pr_core::catalog::review_catalog::NewFile;
use pr_core::output::arrivals::Check;
use pr_platform_win::output::folder_watch::{FolderLooker, FolderWatch, WatchEvent};

use crate::composition::registry::SharedServices;

struct WatchFollower {
    file_system: Arc<dyn FileSystem>,
}

impl FolderFollower for WatchFollower {
    fn follow(
        &self,
        folder: &str,
        raw_enabled: bool,
        webp_heic_enabled: bool,
        video_enabled: bool,
        report: Box<dyn Fn(Followed) + Send>,
    ) -> io::Result<Box<dyn Send>> {
        let root = PathBuf::from(folder);
        let looker = FolderLooker::new(root.clone(), raw_enabled, webp_heic_enabled, video_enabled);
        let file_system = Arc::clone(&self.file_system);
        // The stat is read here, on the watch thread.
        let watch = FolderWatch::start(looker, move |event| match event {
            WatchEvent::Arrived(check) => {
                let path = root.join(check.name());
                let Some(text) = path.to_str().map(str::to_owned) else {
                    return;
                };
                match check {
                    Check::Sidecar(_) => report(Followed::Sidecar(text)),
                    // Gone again: nothing to show.
                    Check::Photo(_) => {
                        if let Some(stat) = file_system.get_file_stat(&path) {
                            report(Followed::Photo(NewFile { path: text, stat }));
                        }
                    }
                }
            }
            WatchEvent::Failed(_) => report(Followed::Failed),
        })?;
        Ok(Box::new(watch))
    }
}

/// Gives the view model the folder watcher; nothing runs until the user turns following on.
pub fn connect(view_model: &mut MainViewModel, services: &SharedServices) {
    view_model.set_folder_follower(Arc::new(WatchFollower {
        file_system: services.file_system(),
    }));
}
