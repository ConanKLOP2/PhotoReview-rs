//! Connects the slideshow to what it needs from the services.

use std::io;
use std::sync::Arc;

use pr_app::viewmodels::main::{MainViewModel, SlideshowSettings, SlideshowStore};
use pr_core::io::physical::PhysicalFileSystem;
use pr_core::library::json_store::JsonStore;
use pr_platform_win::output::keep_awake::DisplayAwake;

use crate::composition::registry::SharedServices;

/// The `version` of `slideshow.json`.
const VERSION: u64 = 1;

struct FileSlideshowStore {
    store: JsonStore,
}

impl SlideshowStore for FileSlideshowStore {
    fn load(&self) -> SlideshowSettings {
        // Without a file nothing is locked or created at start-up.
        if !self.store.exists() {
            return SlideshowSettings::default();
        }
        // A damaged or newer file gives the defaults and is left as it is.
        self.store
            .read()
            .map(|fields| SlideshowSettings::from_fields(&fields))
            .unwrap_or_default()
    }

    fn save(&self, value: &SlideshowSettings) -> io::Result<()> {
        self.store
            .update(|fields| {
                value.write_fields(fields);
                Ok(true)
            })
            .map_err(io::Error::other)
    }
}

/// Gives the view model `slideshow.json` (read on a worker) and the request that keeps the display on.
pub fn connect(view_model: &mut MainViewModel, services: &SharedServices) {
    view_model.set_slideshow_keep_awake(Box::new(DisplayAwake));
    view_model.set_slideshow_store(Arc::new(FileSlideshowStore {
        store: JsonStore::new(Arc::new(PhysicalFileSystem), services.paths().slideshow_file(), VERSION),
    }));
}
