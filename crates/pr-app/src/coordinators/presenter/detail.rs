//! Rust-only (no C# source): connects the Compare view to its [`MultiDetailLoader`](crate::coordinators::multi_detail)
//! (docs/LIGHTROOM-PLAN.md, C4): which cells need their original, which image each cell is drawn from, and the
//! "preview only" note of the status line.

use pr_core::catalog::types::is_raw_path;
use pr_core::text::dotnet_path::get_file_name;
use pr_imaging::decode_types::DecodedImageView;

use crate::input::primitives::RectD;
use crate::localization::feature_texts::{FeatureText, text_for};

use super::state::{ImagePresenter, PresenterChanges, PresenterEnv};

/// Between the compare status and the note.
const NOTE_SEPARATOR: &str = " | ";

impl ImagePresenter {
    /// Call after a gesture changed the Compare view. Returns the accumulated changes.
    pub fn refresh_multi_detail(&mut self, env: &mut PresenterEnv<'_>) -> PresenterChanges {
        self.update_multi_detail(env);
        self.take_changes()
    }

    /// Call when the Compare cells may have moved without a gesture (window size, DPI, status panel height): what is
    /// past a preview depends on them. Returns the accumulated changes.
    pub fn compare_layout_changed(
        &mut self,
        env: &mut PresenterEnv<'_>,
        contents: [RectD; 2],
        dpi_scale: f64,
    ) -> PresenterChanges {
        if self.compare.set_geometry(contents, dpi_scale) {
            self.update_multi_detail(env);
        }
        self.take_changes()
    }

    /// Asks for the originals of the cells zoomed past their preview (the selected one first), puts the held ones on
    /// those cells (the others show their preview) and keeps the status note. Nothing while a present is in flight.
    pub(super) fn update_multi_detail(&mut self, env: &mut PresenterEnv<'_>) {
        if !self.multi_view_visible() {
            self.multi_detail.reset();
            return;
        }
        if self.navigation.is_some() {
            return;
        }
        let selected = usize::from(self.compare.is_right_selected());
        let paths = [
            self.compare.left_path().map(str::to_owned),
            self.compare.right_path().map(str::to_owned),
        ];
        let mut wanted: Vec<&str> = Vec::new();
        let mut originals = [None, None];
        let mut preview_only: Vec<&str> = Vec::new();
        for side in [selected, 1 - selected] {
            let Some(path) = paths[side].as_deref() else {
                continue;
            };
            let image = if side == 0 {
                self.compare.left_image()
            } else {
                self.compare.right_image()
            };
            // A preview that is not downscaled already is the full picture.
            if !image.is_some_and(|image| image.downscaled()) || !self.compare.is_past_preview(side) {
                continue;
            }
            // Without the RAW full decoder a RAW has no more pixels than its embedded JPEG.
            let eligible = self.preview_service.is_raw_full_decode_request(path) || !is_raw_path(path);
            if !eligible || self.multi_detail.has_failed(path) {
                preview_only.push(get_file_name(path));
                continue;
            }
            wanted.push(path);
            originals[side] = self.multi_detail.original(path).cloned();
        }
        self.multi_detail.request(&wanted);
        if !self.compare.set_originals(originals).is_empty() {
            self.changes |= PresenterChanges::COMPARE;
        }
        self.show_preview_note(env, &preview_only);
    }

    /// Adds or removes the note after the compare status; any other status (an error, an action result) is left alone.
    fn show_preview_note(&mut self, env: &mut PresenterEnv<'_>, files: &[&str]) {
        let base = self.compare.status_text();
        if base.is_empty() || self.status_needs_attention || !self.status_text.starts_with(base) {
            return;
        }
        let rest = &self.status_text[base.len()..];
        if !(rest.is_empty() || rest.starts_with(NOTE_SEPARATOR)) {
            return;
        }
        let text = if files.is_empty() {
            base.to_owned()
        } else {
            let note = text_for(
                env.format.texts.code(),
                FeatureText::PreviewOnly {
                    files: &files.join(", "),
                },
            );
            format!("{base}{NOTE_SEPARATOR}{note}")
        };
        if text != self.status_text {
            self.update_status(text, false);
        }
    }
}
