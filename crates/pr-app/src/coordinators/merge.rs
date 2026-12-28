//! Rust-only, no C# counterpart: what one exposure blend ("Blend exposures"), panorama ("Make panorama") or HDR merge
//! ("Merge to HDR") is.
//!
//! A blend takes 2 to 7 shots of one scene, a panorama 2 to 12 photos of one row, an HDR merge 2 to 7 RAW shots. The job
//! looks up the stored quarter turn of each ([`run_merge`]) and hands them to a [`Merger`] that reads them, merges them
//! and writes one new file (a JPEG, a DNG for HDR). No other saved edit is applied. The sources are only read.
//! Everything here runs on a worker.

use std::path::{Path, PathBuf};

use pr_core::abstractions::{FileStat, FileSystem};
use pr_core::catalog::types::is_raw_path;
pub use pr_core::edit::export_name::MergeKind;
use pr_core::sync::CancelToken;
use pr_imaging::exif_summary::ExifSummary;
pub use pr_imaging::merge::plan::OutputSize;
use pr_imaging::metadata_reader::{ExifRead, JPEG_HEADER_CHUNK, read_jpeg_header};

use super::develop::{EditLook, EditSource};
use super::export::saved_edit;

/// Thread name of the merge job.
pub const MERGE_THREAD: &str = "PhotoReviewRs.Merge";

/// The fewest photos of one blend.
pub const MIN_MERGE_PHOTOS: usize = 2;

/// The most photos of one blend.
pub const MAX_MERGE_PHOTOS: usize = 7;

/// The most photos of one panorama.
pub const MAX_PANORAMA_PHOTOS: usize = pr_imaging::merge::pano_geometry::MAX_PHOTOS;

/// The options of one blend or panorama. Kept for the session only.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MergeOptions {
    /// What is made. Set by the command, not by an option of the menu.
    pub kind: MergeKind,
    /// Cut a panorama to the largest rectangle without empty places.
    pub trim: bool,
    /// Lay the photos over each other before blending (hand-held shots).
    pub align: bool,
    /// Leave out what moved between the shots.
    pub reduce_moving: bool,
    pub quality: i32,
    /// The largest result; a smaller one is made when memory asks for it.
    pub size: OutputSize,
}

impl Default for MergeOptions {
    fn default() -> Self {
        Self {
            kind: MergeKind::Blend,
            trim: true,
            align: true,
            reduce_moving: false,
            quality: 92,
            size: OutputSize::default(),
        }
    }
}

/// A photo as the question of the blend saw it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MergeCandidate {
    pub path: String,
    pub stat: FileStat,
    /// The edit the window holds for this photo, which the saved edits may not have yet.
    pub unsaved: Option<EditLook>,
}

/// One photo of a [`MergeRequest`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MergePhoto {
    pub path: String,
    /// The file is checked against this before every read.
    pub stat: FileStat,
    /// Stored quarter turns clockwise, `0..=3`.
    pub turns: i32,
}

/// What the merger is asked to do.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MergeRequest {
    pub photos: Vec<MergePhoto>,
    pub options: MergeOptions,
}

/// The file a blend made.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Merged {
    pub path: PathBuf,
    pub width: i32,
    pub height: i32,
    /// Size of the written file.
    pub bytes: i64,
    /// The chosen output size or the free memory made the result smaller than it would have been. The small size of RAW
    /// previews alone does not count: [`Merged::preview_only`] says that.
    pub reduced: bool,
    /// At least one photo is only the preview embedded in a RAW.
    pub preview_only: bool,
    /// Bytes of the source photos read from disk (none for those already in RAM).
    pub source_bytes_read: u64,
}

/// How far a blend is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MergeStage {
    /// `done` of `total` photos are decoded.
    Reading {
        done: usize,
        total: usize,
    },
    Aligning,
    /// `done` of `total` strips are blended.
    Blending {
        done: usize,
        total: usize,
    },
    Writing,
}

/// Why a blend made no file. The `String`s of `Decode` and `Write` are the message of the system, in its own language.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MergeFailure {
    Canceled,
    /// Fewer than [`MIN_MERGE_PHOTOS`].
    TooFewPhotos,
    /// The saved edit of a photo could not be read: nothing is blended without its quarter turn.
    EditUnreadable,
    PhotoMissing,
    /// A file is not the one the question saw.
    Changed,
    /// Only a reduced stand-in of a photo can be decoded.
    ReducedOnly,
    /// The turned photos do not all have the same size.
    SizesDiffer,
    /// The photo of this file name does not lie over the reference photo.
    NoOverlap {
        name: String,
    },
    NotEnoughMemory,
    /// More than [`MAX_MERGE_PHOTOS`], or a photo too large to be processed.
    TooLarge,
    /// An HDR merge takes RAW photos only.
    NeedsRawBracket,
    /// The EXIF of a photo does not say how much light it got.
    ExposureUnknown,
    /// The sensor data cannot be decoded here.
    NoSensorDecoder,
    NoFreeName,
    Decode(String),
    Write(String),
}

/// What the planning of a blend found out about one file.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MergeSeen {
    pub stat: FileStat,
    /// See [`exposure_of`].
    pub exposure: Option<f64>,
}

/// Light that reached the sensor, as far as the EXIF says: time times ISO over the F-number squared.
#[must_use]
pub fn exposure_of(exif: Option<&ExifSummary>) -> Option<f64> {
    let exif = exif?;
    let time = exif.exposure_time?.value();
    let f_number = exif.f_number.map_or(1.0, |number| number.value());
    let light = time * f64::from(exif.iso.unwrap_or(100)) / (f_number * f_number);
    (light.is_finite() && light > 0.0).then_some(light)
}

/// Stops between the darkest and the brightest photo; `None` when an exposure is unknown.
#[must_use]
pub fn exposure_range(seen: &[MergeSeen]) -> Option<f64> {
    let mut lights = seen.iter().map(|one| one.exposure);
    let first = lights.next()??;
    let (mut low, mut high) = (first, first);
    for light in lights {
        let light = light?;
        low = low.min(light);
        high = high.max(light);
    }
    Some((high / low).log2())
}

/// Looks at the files before the question: the stat of each (`None`: not found) and its exposure. EXIF comes from
/// `cached` when it has it, else from the header of the file, a RAW one through `raw` ([`Merger::raw_exif`]). Reads
/// files: worker only.
pub fn look_at(
    file_system: &dyn FileSystem,
    paths: &[String],
    cached: &dyn Fn(&str) -> Option<ExifSummary>,
    raw: &dyn Fn(&str) -> Option<ExifSummary>,
    cancel: &CancelToken,
) -> Vec<Option<MergeSeen>> {
    paths
        .iter()
        .map(|path| {
            if cancel.is_canceled() {
                return None;
            }
            let stat = file_system.get_file_stat(Path::new(path))?;
            let exif = if is_raw_path(path) {
                // A cached preview may hold the EXIF without the values the exposure is made of.
                cached(path)
                    .filter(|exif| exposure_of(Some(exif)).is_some())
                    .or_else(|| raw(path))
            } else {
                cached(path).or_else(|| header_exif(file_system, path))
            };
            Some(MergeSeen {
                stat,
                exposure: exposure_of(exif.as_ref()),
            })
        })
        .collect()
}

fn header_exif(file_system: &dyn FileSystem, path: &str) -> Option<ExifSummary> {
    let mut stream = file_system.open_read_shared(Path::new(path), JPEG_HEADER_CHUNK).ok()?;
    match read_jpeg_header(&mut *stream) {
        ExifRead::Found(summary) => Some(summary),
        ExifRead::Absent | ExifRead::Failed => None,
    }
}

/// What the planning and the running blend report to the view model.
#[derive(Debug)]
pub enum MergeEvent {
    /// The files were looked at ([`look_at`]); the question is next.
    Planned {
        id: u64,
        seen: Result<Vec<Option<MergeSeen>>, String>,
    },
    Stage {
        id: u64,
        stage: MergeStage,
    },
    /// Always the last event of a blend.
    Done {
        id: u64,
        result: Result<Merged, MergeFailure>,
    },
}

/// Reads photos, blends them and writes the new file.
pub trait Merger: Send + Sync {
    /// The EXIF in the header of a RAW; `None` when it cannot be read. Reads the file: worker only.
    fn raw_exif(&self, _path: &str) -> Option<ExifSummary> {
        None
    }

    /// Reads and writes files: call it on a worker only. `stage` is told when the next step starts. A failure writes
    /// nothing.
    fn merge(
        &self,
        request: &MergeRequest,
        cancel: &CancelToken,
        stage: &dyn Fn(MergeStage),
    ) -> Result<Merged, MergeFailure>;
}

fn check(cancel: &CancelToken) -> Result<(), MergeFailure> {
    if cancel.is_canceled() {
        Err(MergeFailure::Canceled)
    } else {
        Ok(())
    }
}

/// The whole job: takes the quarter turn of each photo (from its unsaved edit, else its saved one), then lets `merger`
/// do the rest.
pub fn run_merge(
    merger: &dyn Merger,
    edits: Option<&dyn EditSource>,
    photos: Vec<MergeCandidate>,
    options: MergeOptions,
    cancel: &CancelToken,
    stage: &dyn Fn(MergeStage),
) -> Result<Merged, MergeFailure> {
    let mut request = MergeRequest {
        photos: Vec::with_capacity(photos.len()),
        options,
    };
    for photo in photos {
        check(cancel)?;
        let look = match photo.unsaved {
            Some(look) => Ok(look),
            None => saved_edit(edits, &photo.path),
        };
        // A cancel during the lookup wins over what the lookup said.
        check(cancel)?;
        let turns = look
            .map_err(|_| MergeFailure::EditUnreadable)?
            .geometry
            .turns
            .rem_euclid(4);
        request.photos.push(MergePhoto {
            path: photo.path,
            stat: photo.stat,
            turns,
        });
    }
    merger.merge(&request, cancel, stage)
}
