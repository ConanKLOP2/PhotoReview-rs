//! Connects stacks of photos to what it needs from the services.

use std::sync::Arc;

use pr_app::viewmodels::main::MainViewModel;
use pr_core::library::stacks::StackStore;

use crate::composition::registry::SharedServices;

pub fn connect(view_model: &mut MainViewModel, services: &SharedServices) {
    view_model.set_stack_store(Arc::new(StackStore::new(
        services.file_system(),
        services.paths().stacks_file(),
    )));
}
