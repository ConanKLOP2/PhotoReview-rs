//! Connects photo books to what it needs from the services: `output-settings.json`. The pictures, the composer and the
//! PDF file are those of printing.

use std::sync::Arc;

use pr_app::viewmodels::main::MainViewModel;
use pr_core::io::physical::PhysicalFileSystem;
use pr_core::library::json_store::JsonStore;
use pr_core::output::pdf::MAX_BYTES;

use crate::composition::registry::SharedServices;

/// The `version` of `output-settings.json`.
const VERSION: u64 = 1;

pub fn connect(view_model: &mut MainViewModel, services: &SharedServices) {
    let store = JsonStore::new(
        Arc::new(PhysicalFileSystem),
        services.paths().output_settings_file(),
        VERSION,
    );
    view_model.set_photo_book(Arc::new(store), MAX_BYTES);
}
