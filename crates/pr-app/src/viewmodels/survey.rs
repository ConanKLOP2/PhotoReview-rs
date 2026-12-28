//! Rust-only, no C# counterpart (`docs/LIGHTROOM-PLAN.md`, C6): the state of the survey view (2 to 4 photos side by
//! side) and the photos marked for it.
//!
//! Pure module: no I/O. The presenter owns the [`SurveyViewModel`] and fills its images; the main view model owns the
//! [`SurveyMarks`].

use std::sync::Arc;

use pr_core::catalog::review_catalog::ReviewCatalog;
use pr_core::catalog::types::is_video_path;
use pr_core::file_actions::rename::PathKeyMap;
use pr_core::text::eq_ignore_case;
use pr_imaging::decode_types::DecodedImage;

/// A survey of fewer photos is not a survey.
pub const MIN_SURVEY_CELLS: usize = 2;
/// The most photos a survey shows (the layouts of C5), and so the most marks.
pub const MAX_SURVEY_CELLS: usize = 4;

/// One photo of the survey.
#[derive(Debug, Clone)]
pub struct SurveyCell {
    path: String,
    image: Option<Arc<DecodedImage>>,
    failed: bool,
}

impl SurveyCell {
    pub fn path(&self) -> &str {
        &self.path
    }

    /// The preview, `None` while it is not loaded.
    pub fn image(&self) -> Option<&Arc<DecodedImage>> {
        self.image.as_ref()
    }

    /// The preview could not be loaded; the cell stays and is not tried again.
    pub fn failed(&self) -> bool {
        self.failed
    }
}

/// The cells of the open survey and the selected one. No cells: no survey.
#[derive(Debug, Default)]
pub struct SurveyViewModel {
    cells: Vec<SurveyCell>,
    selected: usize,
}

impl SurveyViewModel {
    pub fn is_open(&self) -> bool {
        !self.cells.is_empty()
    }

    /// The cells in reading order.
    pub fn cells(&self) -> &[SurveyCell] {
        &self.cells
    }

    pub fn selected_index(&self) -> usize {
        self.selected
    }

    pub fn selected_path(&self) -> Option<&str> {
        self.cells.get(self.selected).map(SurveyCell::path)
    }

    /// Opens a survey of `paths` with `selected` selected (the first cell when it is not one of them). False, with
    /// nothing changed, unless there are [`MIN_SURVEY_CELLS`] to [`MAX_SURVEY_CELLS`] paths.
    pub fn start(&mut self, paths: Vec<String>, selected: &str) -> bool {
        if !(MIN_SURVEY_CELLS..=MAX_SURVEY_CELLS).contains(&paths.len()) {
            return false;
        }
        self.selected = paths
            .iter()
            .position(|path| eq_ignore_case(path, selected))
            .unwrap_or(0);
        self.cells = paths
            .into_iter()
            .map(|path| SurveyCell {
                path,
                image: None,
                failed: false,
            })
            .collect();
        true
    }

    /// False when `index` is out of range or already selected.
    pub fn select(&mut self, index: usize) -> bool {
        if index >= self.cells.len() || index == self.selected {
            return false;
        }
        self.selected = index;
        true
    }

    /// Removes the selected cell and returns its path. The selection stays at the same place, or on the new last cell.
    pub fn drop_selected(&mut self) -> Option<String> {
        if self.selected >= self.cells.len() {
            return None;
        }
        let removed = self.cells.remove(self.selected);
        self.selected = self.selected.min(self.cells.len().saturating_sub(1));
        Some(removed.path)
    }

    /// Keeps the cells whose path `keep` accepts. True when the selected cell is one of them; when it is not, the
    /// selection falls on the first cell and the caller must not act on it.
    pub fn retain_cells(&mut self, mut keep: impl FnMut(&str) -> bool) -> bool {
        let selected = self.cells.get(self.selected).map(|cell| cell.path.clone());
        self.cells.retain(|cell| keep(&cell.path));
        let position = selected.and_then(|path| self.cells.iter().position(|cell| eq_ignore_case(&cell.path, &path)));
        self.selected = position.unwrap_or(0);
        position.is_some()
    }

    /// Keeps the cells whose path `keep` accepts, for a file action that took a photo away. A kept selected cell stays
    /// selected; a removed one passes the selection to the cell that took its place, or to the new last cell.
    pub fn remove_keeping_place(&mut self, mut keep: impl FnMut(&str) -> bool) {
        let selected = self.selected;
        let mut index = 0;
        let mut before = 0;
        self.cells.retain(|cell| {
            let kept = keep(&cell.path);
            if kept && index < selected {
                before += 1;
            }
            index += 1;
            kept
        });
        self.selected = before.min(self.cells.len().saturating_sub(1));
    }

    /// The next cell to load: the selected one first, then in reading order. Loaded and failed cells are skipped.
    pub fn next_unloaded(&self) -> Option<&str> {
        self.cells
            .get(self.selected)
            .into_iter()
            .chain(&self.cells)
            .find(|cell| cell.image.is_none() && !cell.failed)
            .map(SurveyCell::path)
    }

    /// Puts the preview on the cell of `path`; false when there is no such cell.
    pub fn set_image(&mut self, path: &str, image: Arc<DecodedImage>) -> bool {
        let Some(cell) = self.cell_mut(path) else {
            return false;
        };
        cell.image = Some(image);
        cell.failed = false;
        true
    }

    /// Marks the cell of `path` as failed; false when there is no such cell.
    pub fn set_failed(&mut self, path: &str) -> bool {
        let Some(cell) = self.cell_mut(path) else {
            return false;
        };
        cell.failed = true;
        true
    }

    /// Closes the survey and releases the images; true when it was open.
    pub fn clear(&mut self) -> bool {
        let was_open = self.is_open();
        self.cells.clear();
        self.selected = 0;
        was_open
    }

    fn cell_mut(&mut self, path: &str) -> Option<&mut SurveyCell> {
        self.cells.iter_mut().find(|cell| eq_ignore_case(&cell.path, path))
    }
}

/// What [`SurveyMarks::toggle`] did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MarkOutcome {
    Marked,
    Unmarked,
    /// [`MAX_SURVEY_CELLS`] photos are marked already.
    Full,
    /// Nothing to mark now (no photo, survey open, window closed).
    Refused,
}

/// The photos marked for the next survey, by catalog entry path.
#[derive(Debug, Default)]
pub struct SurveyMarks {
    paths: Vec<String>,
}

impl SurveyMarks {
    pub fn toggle(&mut self, path: &str) -> MarkOutcome {
        if self.contains(path) {
            self.remove(path);
            MarkOutcome::Unmarked
        } else if self.paths.len() >= MAX_SURVEY_CELLS {
            MarkOutcome::Full
        } else {
            self.paths.push(path.to_owned());
            MarkOutcome::Marked
        }
    }

    pub fn contains(&self, path: &str) -> bool {
        self.paths.iter().any(|marked| eq_ignore_case(marked, path))
    }

    pub fn remove(&mut self, path: &str) {
        self.paths.retain(|marked| !eq_ignore_case(marked, path));
    }

    /// Follows a rename: a mark takes the new name of its file. A mark that only shares its name with a destination
    /// belonged to a file that is gone, so it is dropped rather than passed to the renamed photo.
    pub fn retarget(&mut self, renames: &PathKeyMap) {
        self.paths.retain(|marked| {
            renames.contains_key(marked) || !renames.iter().any(|(_, new)| eq_ignore_case(new, marked))
        });
        for path in &mut self.paths {
            if let Some(renamed) = renames.get(path) {
                *path = renamed.clone();
            }
        }
    }

    /// Keeps the marks `keep` accepts.
    pub fn retain(&mut self, mut keep: impl FnMut(&str) -> bool) {
        self.paths.retain(|marked| keep(marked));
    }

    pub fn clear(&mut self) {
        self.paths.clear();
    }

    /// The marked paths, in the order they were marked.
    pub fn paths(&self) -> &[String] {
        &self.paths
    }
}

/// The photos a survey opened now would show: the marked ones still in the catalog when there are at least
/// [`MIN_SURVEY_CELLS`] of them, in catalog order; else the current entry and the ones after it. Empty when that gives
/// fewer than [`MIN_SURVEY_CELLS`]. The cell of the current entry uses `presented` (the JPEG or RAW member on screen)
/// when given.
pub fn survey_paths(catalog: &ReviewCatalog, marks: &SurveyMarks, presented: Option<&str>) -> Vec<String> {
    let mut indexes: Vec<usize> = marks
        .paths()
        .iter()
        .filter_map(|path| usize::try_from(catalog.index_of(path)).ok())
        // Rust-only: the survey never shows a video.
        .filter(|&index| !is_video_path(catalog.path_at(index)))
        .collect();
    indexes.sort_unstable();
    indexes.dedup();

    let current = usize::try_from(catalog.current_index()).ok();
    if indexes.len() < MIN_SURVEY_CELLS {
        indexes = current.map_or_else(Vec::new, |first| {
            (first..catalog.count())
                .filter(|&index| !is_video_path(catalog.path_at(index)))
                .take(MAX_SURVEY_CELLS)
                .collect()
        });
    }
    indexes.truncate(MAX_SURVEY_CELLS);
    if indexes.len() < MIN_SURVEY_CELLS {
        return Vec::new();
    }
    indexes
        .into_iter()
        .map(|index| match presented {
            Some(presented) if current == Some(index) => presented.to_owned(),
            _ => catalog.path_at(index).to_owned(),
        })
        .collect()
}
