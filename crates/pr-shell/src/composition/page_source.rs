//! Rust-only, no C# counterpart: the production `PagePhotoSource`, over the exporter and the saved edits.
//!
//! A page picture is what an export of the photo would be, reduced: same decode, same edit, refused where the export is.
//! The export watermark is not applied: it belongs to exported files, and a page has its own texts.

use std::sync::Arc;

use pr_app::coordinators::develop::EditSource;
use pr_app::coordinators::reduced_picture::{PagePhotoSource, PagePicture, PhotoToPrint, ReducedPictureError};
use pr_core::sync::CancelToken;

use super::exporter::WicJpegExporter;
use super::reduced_picture::{edit_to_draw, refusal};

/// See the module documentation.
pub struct PagePhotos {
    exporter: Arc<WicJpegExporter>,
    edits: Arc<dyn EditSource>,
}

impl std::fmt::Debug for PagePhotos {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PagePhotos").finish_non_exhaustive()
    }
}

impl PagePhotos {
    /// `edits`: the saved edits as the exports of this process read them.
    pub fn new(exporter: Arc<WicJpegExporter>, edits: Arc<dyn EditSource>) -> Self {
        Self { exporter, edits }
    }
}

impl PagePhotoSource for PagePhotos {
    fn picture_sizes(
        &self,
        photo: &PhotoToPrint,
        sizes: &[i32],
        cancel: &CancelToken,
    ) -> Result<Vec<PagePicture>, ReducedPictureError> {
        // The window or another process may have saved since the last picture.
        self.edits.reset();
        let edit = edit_to_draw(&self.exporter, &*self.edits, photo.held.clone(), &photo.path, cancel)?;
        // The exporter takes a side below 1 for no limit.
        let sizes: Vec<i32> = sizes.iter().map(|&side| side.max(1)).collect();
        let rendered = self
            .exporter
            .render_sizes(&photo.path, &edit, &sizes, cancel)
            .map_err(refusal)?;
        Ok(rendered
            .pictures
            .into_iter()
            .map(|pixels| PagePicture {
                pixels,
                preview_only: rendered.preview_only,
                original_width: rendered.full_width,
                original_height: rendered.full_height,
            })
            .collect())
    }
}
