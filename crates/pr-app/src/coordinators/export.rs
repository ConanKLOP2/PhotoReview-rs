//! Rust-only, no C# counterpart (`docs/LIGHTROOM-PLAN.md`, E6; ADR-D-2026-12-22): what one JPEG export is.
//!
//! An export takes the saved edit of a photo ([`saved_edit`]) and hands it, with the chosen options, to a
//! [`JpegExporter`] that reads, processes and writes the file. Everything here runs on a worker; the view model owns the
//! one running export.

use std::path::PathBuf;

use pr_core::abstractions::FileStat;
use pr_core::sync::CancelToken;

use super::develop::{EditAnswer, EditLook, EditSource};

/// Thread name of the export job.
pub const EXPORT_THREAD: &str = "PhotoReviewRs.Export";

/// The JPEG qualities the menu offers.
pub const QUALITY_CHOICES: [i32; 4] = [100, 92, 85, 75];

/// The longest sides the menu offers; `None` keeps the size of the photo.
pub const LONG_SIDE_CHOICES: [Option<i32>; 5] = [None, Some(4096), Some(2560), Some(2048), Some(1600)];

/// The options of one export. Kept for the session only.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ExportOptions {
    pub quality: i32,
    /// A photo with a longer side is made smaller; a smaller one is never enlarged.
    pub longest_side: Option<i32>,
}

impl Default for ExportOptions {
    fn default() -> Self {
        Self {
            quality: 92,
            longest_side: None,
        }
    }
}

/// The edit an export applies: what the screen shows.
pub type ExportEdit = EditLook;

/// What the exporter is asked to do.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExportRequest {
    pub source: String,
    pub edit: ExportEdit,
    pub options: ExportOptions,
}

/// The file an export made.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Exported {
    pub path: PathBuf,
    pub width: i32,
    pub height: i32,
    pub bytes: i64,
    /// The pixels are only the preview embedded in a RAW, not the photo itself.
    pub preview_only: bool,
}

/// How far an export is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExportStage {
    Reading,
    Processing,
    Writing,
}

/// Why an export made no file. The `String`s are the message of the system, in its own language.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ExportFailure {
    Canceled,
    /// The photo or its saved edit could not be read: nothing is exported without the edit.
    EditUnreadable,
    PhotoMissing,
    /// The file is not the one the question of a batch saw: it was not exported.
    Changed,
    /// Only a reduced stand-in of the photo can be decoded.
    ReducedOnly,
    /// No file name can be made from the photo's path.
    SourcePath,
    NoFreeName,
    Decode(String),
    Process(String),
    Write(String),
}

/// Reads a photo and writes its JPEG.
pub trait JpegExporter: Send + Sync {
    /// Reads and writes files: call it on a worker only. `stage` is told when the next step starts.
    fn export(
        &self,
        request: &ExportRequest,
        cancel: &CancelToken,
        stage: &dyn Fn(ExportStage),
    ) -> Result<Exported, ExportFailure>;
}

/// What the running export reports to the view model.
#[derive(Debug)]
pub enum ExportEvent {
    /// The files of a batch were looked at, in the order of the selection; `None`: not found. `Err`: panic text.
    Planned {
        id: u64,
        stats: Result<Vec<Option<FileStat>>, String>,
    },
    Stage {
        id: u64,
        stage: ExportStage,
    },
    /// Always the last event of an export.
    Done {
        id: u64,
        result: Result<Exported, ExportFailure>,
    },
}

/// The saved edit of `photo`.
pub fn saved_edit(edits: Option<&dyn EditSource>, photo: &str) -> Result<ExportEdit, ExportFailure> {
    match edits.map(|edits| edits.lookup(photo)) {
        None | Some(EditAnswer::NoEditsAtAll | EditAnswer::Unchanged) => Ok(ExportEdit::default()),
        Some(EditAnswer::Edit(look)) => Ok(look),
        Some(EditAnswer::Unreadable) => Err(ExportFailure::EditUnreadable),
    }
}

/// The new size of a `width` x `height` image whose longer side exceeds `limit`, keeping the ratio (rounded to the
/// nearest pixel, at least 1). `None` when the image already fits: it is never enlarged.
pub fn fit_longest_side(width: i32, height: i32, limit: Option<i32>) -> Option<(i32, i32)> {
    let limit = limit.filter(|limit| *limit > 0)?;
    let long = width.max(height);
    if width <= 0 || height <= 0 || long <= limit {
        return None;
    }
    let scale = |side: i32| {
        let rounded = i64::from(side)
            .saturating_mul(i64::from(limit))
            .saturating_add(i64::from(long) / 2)
            / i64::from(long);
        i32::try_from(rounded).unwrap_or(limit).max(1)
    };
    Some((scale(width), scale(height)))
}

fn check(cancel: &CancelToken) -> Result<(), ExportFailure> {
    if cancel.is_canceled() {
        Err(ExportFailure::Canceled)
    } else {
        Ok(())
    }
}

/// The whole export job: take `unsaved` (the edit of the photo the window holds, which the saved edits looked up here may
/// not have yet), else look its saved edit up, then let `exporter` do the rest.
pub fn run_export(
    exporter: &dyn JpegExporter,
    edits: Option<&dyn EditSource>,
    unsaved: Option<EditLook>,
    source: String,
    options: ExportOptions,
    cancel: &CancelToken,
    stage: &dyn Fn(ExportStage),
) -> Result<Exported, ExportFailure> {
    check(cancel)?;
    let edit = match unsaved {
        Some(look) => Ok(look),
        None => saved_edit(edits, &source),
    };
    // A cancel during the lookup wins over what the lookup said.
    check(cancel)?;
    let request = ExportRequest {
        source,
        edit: edit?,
        options,
    };
    exporter.export(&request, cancel, stage)
}
