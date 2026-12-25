//! Rust-only, no C# counterpart: what one exposure blend ("Blend exposures") is.
//!
//! A blend takes 2 to 7 shots of one scene, looks up the stored quarter turn of each ([`run_merge`]) and hands them to
//! a [`Merger`] that reads them, blends them and writes one new JPEG. No other saved edit is applied. The sources are
//! only read. Everything here runs on a worker.

use std::path::PathBuf;

use pr_core::abstractions::FileStat;
use pr_core::sync::CancelToken;
pub use pr_imaging::merge::plan::OutputSize;

use super::develop::{EditLook, EditSource};
use super::export::saved_edit;

/// Thread name of the merge job.
pub const MERGE_THREAD: &str = "PhotoReviewRs.Merge";

/// The fewest photos of one blend.
pub const MIN_MERGE_PHOTOS: usize = 2;

/// The most photos of one blend.
pub const MAX_MERGE_PHOTOS: usize = 7;

/// The options of one blend. Kept for the session only.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MergeOptions {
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
    /// The photos were decoded smaller than they are, so that the blend fits in memory.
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
    NoFreeName,
    Decode(String),
    Write(String),
}

/// What the running blend reports to the view model.
#[derive(Debug)]
pub enum MergeEvent {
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

/// Reads photos, blends them and writes the JPEG.
pub trait Merger: Send + Sync {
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
