//! Rust-only, no C# counterpart (`docs/LIGHTROOM-PLAN.md`, C6): the survey view of the presenter.
//!
//! Previews load one at a time, the selected cell first, so the disk is read in sequence and closing the survey means
//! the other files are never read; opening it stops the preload for the same reason. Selecting a cell makes it the current photo without presenting it. Any present and
//! [`ImagePresenter::clear_presentation`] end the survey, and so does a rename; a Move or Recycle of a cell only takes
//! that cell away (C7).

use std::sync::Arc;

use pr_core::catalog::types::is_video_path;
use pr_core::sync::CancelToken;
use pr_core::text::dotnet_path::get_file_name;
use pr_core::text::eq_ignore_case;
use pr_core::text::ignore_case_key;
use pr_imaging::decode_types::DecodedImage;
use pr_imaging::service::PreviewError;

use crate::coordinators::zoom_detail::catch_job;
use crate::misc::app_log::AppLog;
use crate::viewmodels::format::status;
use crate::viewmodels::survey::{MAX_SURVEY_CELLS, MIN_SURVEY_CELLS, SurveyViewModel};

use super::compare_pair::load_compare_preview_blocking;
use super::present_a::catalog_count;
use super::present_b::PresentFailure;
use super::state::{ImagePresenter, PresenterChanges, PresenterEnv, PresenterEvent};

/// Rust-only (R7b): see [`ImagePresenter::on_survey_preview`].
const MAX_REWRITE_RELOADS: u8 = 3;

/// Thread name of the job that loads one survey preview.
const SURVEY_PREVIEW_THREAD: &str = "PhotoReviewRs.SurveyPreview";

/// The loads of the open survey.
#[derive(Debug)]
pub(super) struct SurveyLoad {
    /// The navigation token taken when the survey opened; a result with another one belongs to an earlier survey.
    token: i64,
    cancel: CancelToken,
    /// The path whose preview is being loaded.
    pub(super) in_flight: Option<String>,
}

impl ImagePresenter {
    /// The survey view (no cells while it is closed).
    pub fn survey(&self) -> &SurveyViewModel {
        &self.survey
    }

    /// Identifies the open survey (a reopen gets another one); `None` while it is closed.
    pub fn survey_id(&self) -> Option<i64> {
        self.survey_load.as_ref().map(|load| load.token)
    }

    /// Opens a survey of `paths` with `selected` selected: supersedes the present in progress, clears the single and
    /// Compare views and starts loading the previews. Nothing changes unless there are 2 to 4 paths, all of them in the
    /// catalog, and `selected` is one of them.
    pub fn open_survey(
        &mut self,
        env: &mut PresenterEnv<'_>,
        mut paths: Vec<String>,
        selected: &str,
    ) -> PresenterChanges {
        // Rust-only: the survey never shows a video.
        paths.retain(|path| !is_video_path(path));
        if !(MIN_SURVEY_CELLS..=MAX_SURVEY_CELLS).contains(&paths.len())
            || paths.iter().any(|path| env.catalog.index_of(path) < 0)
            || !paths.iter().any(|path| eq_ignore_case(path, selected))
        {
            return PresenterChanges::NONE;
        }
        self.end_survey();
        self.track_superseded_navigation();
        self.last_present_started_from_ram = false;
        let token = self.clock.next_navigation();

        if let Some(superseded) = self.viewer_decode_cancel.take() {
            superseded.cancel();
        }
        let effects = self.zoom_detail.reset();
        self.apply_zoom_effects(effects);
        self.multi_detail.reset();
        self.develop.leave_photo(); // Rust-only (E3): the survey shows unedited previews, nothing is rendered beside it
        if !self.compare.clear(&env.format).is_empty() {
            self.changes |= PresenterChanges::COMPARE;
        }
        self.current_photo_info = None;
        self.info_while_original_shown = None;
        self.changes |= PresenterChanges::PHOTO_INFO;

        if !self.survey.start(paths, selected) {
            // Unreachable: the count was checked above.
            return self.take_changes();
        }
        self.changes |= PresenterChanges::SURVEY;
        self.survey_load = Some(SurveyLoad {
            token,
            cancel: CancelToken::new(),
            in_flight: None,
        });

        self.show_survey_selection(env);
        // No preload beside the survey's own reads; the present that ends the survey starts it again.
        self.preload.cancel();
        self.update_current_image(None, 0, 0, None);
        self.load_next_survey_cell();
        self.take_changes()
    }

    /// Selects the cell `index`; it becomes the current photo. The load in progress goes on.
    pub fn survey_select(&mut self, env: &mut PresenterEnv<'_>, index: usize) -> PresenterChanges {
        if !self.survey.select(index) {
            return PresenterChanges::NONE;
        }
        self.show_survey_selection(env);
        self.take_changes()
    }

    /// Removes the selected cell from the survey (no disk change) and returns its path. May leave one cell; the caller
    /// then closes the survey.
    pub fn survey_drop_selected(&mut self, env: &mut PresenterEnv<'_>) -> (Option<String>, PresenterChanges) {
        let Some(dropped) = self.survey.drop_selected() else {
            return (None, PresenterChanges::NONE);
        };
        self.changes |= PresenterChanges::SURVEY;
        self.show_survey_selection(env);
        if self.survey.cells().len() >= MIN_SURVEY_CELLS {
            self.load_next_survey_cell();
        }
        (Some(dropped), self.take_changes())
    }

    /// Takes out the cells whose file left the catalog. False when the selected cell was one of them: the catalog's
    /// current photo stays as it is and the caller must end the survey. May leave one cell, as a drop does.
    pub fn survey_remove_unlisted(&mut self, env: &mut PresenterEnv<'_>) -> (bool, PresenterChanges) {
        if !self.survey.is_open() {
            return (true, PresenterChanges::NONE);
        }
        let selected_kept = self.survey.retain_cells(|path| env.catalog.index_of(path) >= 0);
        self.changes |= PresenterChanges::SURVEY;
        if selected_kept {
            // The position and the count in the status line moved.
            self.show_survey_selection(env);
        }
        (selected_kept, self.take_changes())
    }

    /// A file action took a photo out of the catalog: its cell goes at once (the selection moves to the cell in its
    /// place) and nothing is presented. The load of a removed cell is cancelled. May leave one cell; the caller then
    /// closes the survey.
    pub fn survey_remove_acted(&mut self, env: &mut PresenterEnv<'_>) -> PresenterChanges {
        if !self.survey.is_open() {
            return PresenterChanges::NONE;
        }
        self.survey.remove_keeping_place(|path| env.catalog.index_of(path) >= 0);
        self.changes |= PresenterChanges::SURVEY;
        // The file that is being moved must not be read any further.
        if let Some(load) = self.survey_load.as_mut()
            && load.in_flight.as_deref().is_some_and(|loading| {
                !self
                    .survey
                    .cells()
                    .iter()
                    .any(|cell| eq_ignore_case(cell.path(), loading))
            })
        {
            load.cancel.cancel();
            load.cancel = CancelToken::new();
            load.in_flight = None;
        }
        self.show_survey_selection(env);
        if self.survey.cells().len() >= MIN_SURVEY_CELLS {
            self.load_next_survey_cell();
        }
        self.take_changes()
    }

    /// Cancels the loads and closes the survey; nothing when it is not open.
    pub(super) fn end_survey(&mut self) {
        if let Some(load) = self.survey_load.take() {
            load.cancel.cancel();
        }
        if self.survey.clear() {
            self.changes |= PresenterChanges::SURVEY;
        }
    }

    /// One preview arrived. Accepted only for the load in progress of the open survey; a failed cell stays and the next
    /// one is loaded.
    pub(super) fn on_survey_preview(
        &mut self,
        env: &mut PresenterEnv<'_>,
        token: i64,
        path: String,
        result: Result<Arc<DecodedImage>, PreviewError>,
    ) {
        // The survey's own token, not `is_navigation_current`: a missing-item run may bump the clock without ending the
        // survey, and the load must still end.
        let Some(load) = self.survey_load.as_mut() else {
            return;
        };
        if load.token != token || load.in_flight.as_deref() != Some(path.as_str()) {
            return;
        }
        load.in_flight = None;
        // Rust-only (R7b): the photo was rewritten while it was decoded: the cell is asked for again, a few times.
        if matches!(result, Err(PreviewError::SourceChanged { .. })) && self.is_rewriting(&path) {
            let reloads = self.survey_reloads.entry(ignore_case_key(&path)).or_default();
            if *reloads < MAX_REWRITE_RELOADS {
                *reloads += 1;
                self.load_next_survey_cell();
                return;
            }
        }
        match result {
            Ok(image) => {
                if self.survey.set_image(&path, image) {
                    self.changes |= PresenterChanges::SURVEY;
                }
            }
            // A canceled result of a load nobody canceled fails the cell too, or it would be asked for again for ever.
            Err(error) => {
                if self.survey.set_failed(&path) {
                    self.changes |= PresenterChanges::SURVEY;
                    AppLog::global().error(&format!("Survey preview failed path={path}"), Some(&error));
                    if !error.is_canceled() {
                        let text = status::image_error(
                            get_file_name(&path),
                            &PresentFailure::Preview(error).describe(&env.format),
                            &env.format,
                        );
                        self.update_error_status(text);
                    }
                }
            }
        }
        self.load_next_survey_cell();
    }

    /// Starts the next preview unless one is in progress.
    fn load_next_survey_cell(&mut self) {
        let Some(load) = self.survey_load.as_mut() else {
            return;
        };
        if load.in_flight.is_some() {
            return;
        }
        let Some(path) = self.survey.next_unloaded().map(str::to_owned) else {
            return;
        };
        load.in_flight = Some(path.clone());
        let token = load.token;
        let cancel = load.cancel.clone();
        let service = Arc::clone(&self.preview_service);
        let delay = Arc::clone(&self.busy_retry_delay);
        let inbox = self.inbox.clone();
        self.runner.run(
            SURVEY_PREVIEW_THREAD,
            Box::new(move || {
                let result = catch_job(
                    || load_compare_preview_blocking(&service, &path, &cancel, &delay),
                    |text| Err(PreviewError::Panicked(text)),
                );
                inbox.send(PresenterEvent::SurveyPreview { token, path, result });
            }),
        );
    }

    /// Makes the selected cell the current photo and shows its position in the status line.
    fn show_survey_selection(&mut self, env: &mut PresenterEnv<'_>) {
        let Some(path) = self.survey.selected_path().map(str::to_owned) else {
            return;
        };
        let index = env.catalog.index_of(&path);
        if index >= 0 {
            env.catalog.set_current(index);
        }
        self.current_navigation_path = Some(path);
        self.changes |= PresenterChanges::CURRENT_PATH | PresenterChanges::SURVEY;
        let text = status::index_only(env.catalog.current_index(), catalog_count(env), &env.format);
        self.update_status(text, false);
    }
}
