//! Connects the second window on another screen to what it needs from the services.

use std::io;
use std::path::PathBuf;
use std::sync::Arc;

use pr_app::viewmodels::main::{MainViewModel, SecondScreenStore};
use pr_core::io::physical::PhysicalFileSystem;
use pr_core::settings::second_screen::{self, SecondScreenSettings};

use crate::composition::registry::SharedServices;

struct FileSecondScreenStore {
    path: PathBuf,
}

impl SecondScreenStore for FileSecondScreenStore {
    fn load(&self) -> SecondScreenSettings {
        second_screen::load(&PhysicalFileSystem, &self.path)
    }

    fn save(&self, value: &SecondScreenSettings) -> io::Result<()> {
        second_screen::save(&PhysicalFileSystem, &self.path, value)
    }
}

/// Gives the view model the place of `second-screen.json`. Nothing is read and nothing shows until the shell calls
/// `MainViewModel::start_second_screen`, so tests and smoke runs stay closed.
pub fn connect(view_model: &mut MainViewModel, services: &SharedServices) {
    view_model.set_second_screen_store(Arc::new(FileSecondScreenStore {
        path: services.paths().second_screen_file(),
    }));
}
