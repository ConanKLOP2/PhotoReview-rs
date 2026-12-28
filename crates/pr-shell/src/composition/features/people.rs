//! Connects people in the photos to what it needs from the services.

use std::sync::Arc;

use pr_app::coordinators::faces::FaceFollow;
use pr_app::viewmodels::main::MainViewModel;
use pr_core::faces::store::FaceStore;

use crate::composition::registry::SharedServices;

/// Nothing is read or written here: the face store is looked at after a move or a rename only.
pub fn connect(view_model: &mut MainViewModel, services: &SharedServices) {
    let store = FaceStore::new(services.file_system(), services.paths().faces_dir());
    view_model.set_face_follow(Arc::new(FaceFollow::new(Arc::new(store))));
}
