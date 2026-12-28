//! Connects people in the photos to what it needs from the services.

use std::sync::{Arc, OnceLock};

use pr_app::coordinators::faces::{FaceFollow, FacePictureError, FacePictures};
use pr_app::viewmodels::main::{MainViewModel, PeopleDeps};
use pr_core::faces::store::FaceStore;
use pr_core::sync::CancelToken;
use pr_imaging::pixels::PixelBuffer;

use crate::composition::face_pictures::ShellFacePictures;
use crate::composition::registry::SharedServices;

/// The pictures are set up by the first face that is looked for or shown: nothing at start-up.
struct Pictures {
    services: SharedServices,
    built: OnceLock<Option<ShellFacePictures>>,
}

impl FacePictures for Pictures {
    fn load(&self, path: &str, cancel: &CancelToken) -> Result<Arc<PixelBuffer>, FacePictureError> {
        self.built
            .get_or_init(|| ShellFacePictures::new(&self.services).ok())
            .as_ref()
            .ok_or(FacePictureError::Unreadable)?
            .load(path, cancel)
    }
}

/// Nothing is read or written here: the face store is looked at after a move or a rename, and by the panel.
pub fn connect(view_model: &mut MainViewModel, services: &SharedServices) {
    let store = Arc::new(FaceStore::new(services.file_system(), services.paths().faces_dir()));
    view_model.set_face_follow(Arc::new(FaceFollow::new(Arc::clone(&store))));
    view_model.set_people(PeopleDeps {
        store,
        pictures: Arc::new(Pictures {
            services: services.clone(),
            built: OnceLock::new(),
        }),
        file_system: services.file_system(),
    });
}
