//! Rust-only (P-521): what a long minimise drops from the preview RAM cache. No C# counterpart.
//!
//! Kept: the current photo, the two Compare photos, the Survey photos and the preload window around the current photo
//! (on the side of travel). Nothing is trimmed while the second window is open: it goes on showing and stepping photos.
//! The source-bytes cache and the disk cache are not touched.

use pr_imaging::preload::policy::{Shape, in_preload_window};
use pr_imaging::preload_order::PreloadWindow;

use super::MainViewModel;

impl MainViewModel {
    /// Stops the preload and drops the previews outside the kept set, freeing them on a worker. `false` (nothing done)
    /// when the view model is closed or the second window is open.
    pub fn trim_for_minimise(&mut self) -> bool {
        if self.is_closed || self.second_screen_view().open {
            return false;
        }
        let mut direction = 1;
        if let Some(preload) = &self.preload_controller {
            // Before the drop, or a live run would fill the cache again.
            preload.suspend_for_trim();
            direction = preload.travel_direction();
        }
        let window = PreloadWindow::from_settings(&self.settings.current());
        let shape = Shape { direction, lead: 0 };
        let center = self.catalog.current_index();
        let mut keep: Vec<String> = (0..self.catalog.count())
            .filter(|&index| {
                i32::try_from(index)
                    .is_ok_and(|index| index == center || in_preload_window(index, center, shape, window))
            })
            .map(|index| self.catalog.path_at(index).to_owned())
            .collect();
        let compare = self.presenter.compare();
        keep.extend(
            [compare.left_path(), compare.right_path()]
                .into_iter()
                .flatten()
                .map(str::to_owned),
        );
        keep.extend(
            self.presenter
                .survey()
                .cells()
                .iter()
                .map(|cell| cell.path().to_owned()),
        );
        let dropped = self.preview_service.retain_cached_paths(&keep);
        if !dropped.is_empty() {
            self.runner.run("pr-ram-trim", Box::new(move || drop(dropped)));
        }
        true
    }

    /// The window is back after a trim whose preload was resumed: preloads around the current photo again.
    pub fn preload_after_trim(&self) {
        if !self.is_closed && self.catalog.current().is_some() {
            self.preload_around(self.catalog.current_index());
        }
    }
}
