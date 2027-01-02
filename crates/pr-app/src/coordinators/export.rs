//! Rust-only, no C# counterpart (`docs/LIGHTROOM-PLAN.md`, E6; ADR-D-2026-12-22): what one export is.
//!
//! An export takes the saved edit of a photo ([`saved_edit`]) and hands it, with the chosen options, to a
//! [`JpegExporter`] that reads, processes and writes the file. Everything here runs on a worker; the view model owns the
//! one running export.
//!
//! Stored versions of the edits ([`run_version_export`]) are exported with their own recipe, never with what the window
//! shows, and only of the picture they were made for.

use std::path::PathBuf;
use std::sync::Arc;

use pr_core::abstractions::FileStat;
use pr_core::edit::export_settings::{ExportChanges, ExportPresetChange, ExportSettings, ExportStore};
pub use pr_core::edit::export_settings::{ExportOptions, ExportTarget, Sharpening, Upscale};
use pr_core::edit::store::{EditStore, Fingerprint, LocalsChange};
use pr_core::edit::versions::Version;
use pr_core::library::json_store::StoreError;
use pr_core::sync::CancelToken;
use pr_imaging::develop::ProfileRefusal;

use super::develop::{EditAnswer, EditLook, EditSource};
use super::lens_lookup::LensRefusal;

/// Thread name of the export job.
pub const EXPORT_THREAD: &str = "PhotoReviewRs.Export";

/// Thread name of the reads and writes of `export.json`.
pub const EXPORT_SETTINGS_THREAD: &str = "PhotoReviewRs.ExportSettings";

/// The JPEG qualities the menu offers.
pub const QUALITY_CHOICES: [i32; 4] = [100, 92, 85, 75];

/// The longest sides the menu offers; `None` keeps the size of the photo.
pub const LONG_SIDE_CHOICES: [Option<i32>; 5] = [None, Some(4096), Some(2560), Some(2048), Some(1600)];

/// The options of a job: known, or still in the store because its first read has not answered or has failed.
#[derive(Debug)]
pub enum ChosenOptions {
    Known(ExportOptions),
    /// `changes`: what was chosen meanwhile.
    Stored {
        store: Arc<ExportStore>,
        changes: ExportChanges,
    },
}

impl ChosenOptions {
    /// Reads the store when the options are not known: call it on a worker only. A damaged or newer file gives the
    /// defaults with the changes; a failure that [`may_read_later`] is returned.
    pub fn resolve(self) -> Result<ExportOptions, StoreError> {
        match self {
            Self::Known(options) => Ok(options),
            Self::Stored { store, changes } => match store.load() {
                Ok(read) => Ok(changes.over(read.last)),
                Err(error) if may_read_later(&error) => Err(error),
                Err(_) => Ok(changes.over(ExportOptions::default())),
            },
        }
    }
}

/// A read of `export.json` that failed this way may work the next time: until then a stored watermark is not known,
/// so nothing is exported.
pub fn may_read_later(error: &StoreError) -> bool {
    matches!(error, StoreError::Busy | StoreError::Io(_))
}

/// What a job of `export.json` reports to the view model.
#[derive(Debug)]
pub enum ExportSettingsEvent {
    Loaded(Result<ExportSettings, StoreError>),
    /// Whether the model that enlarges an export is installed.
    CanEnlarge(bool),
    Written(Result<(), StoreError>),
    /// The preset changes of the options dialog were tried, in their order.
    PresetsStored {
        /// The first change that was not made.
        problem: Option<PresetProblem>,
        /// Those that were, for a file that cannot be read back.
        made: Vec<ExportPresetChange>,
        /// The file after them.
        read: Result<ExportSettings, StoreError>,
    },
}

/// Why a preset change of the options dialog was not made.
#[derive(Debug)]
pub enum PresetProblem {
    /// Another preset took the name meanwhile.
    NameTaken(String),
    /// No room for one more, or no usable name.
    Refused,
    Failed(StoreError),
}

/// The edit an export applies: what the screen shows.
pub type ExportEdit = EditLook;

/// What the exporter is asked to do.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExportRequest {
    pub source: String,
    pub edit: ExportEdit,
    pub options: ExportOptions,
    /// `None`: the current edit. `Some`: `edit` is that of a stored version, and the file is named after it.
    pub version: Option<ExportVersion>,
    /// What `{n}` of the name pattern stands for: the place of the photo in its export, from 1.
    pub number: usize,
}

/// A stored version of the edits, as an export needs it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ExportVersion {
    pub id: u64,
    /// The picture the version belongs to: another one at the path is not exported.
    pub picture: Fingerprint,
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
    /// Of a 16-bit format: whether the samples of the file are of 16 bits, not 8-bit levels in a larger file. `None` for
    /// an 8-bit format.
    pub levels16: Option<bool>,
    /// What the edit or the options hold that the file does not (a DNG), or that the photo has none of (an HDR JPEG).
    pub notes: Vec<ExportNote>,
}

/// A part of an export that the file does not hold.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum ExportNote {
    Tone,
    Colour,
    /// Sharpening, noise reduction, clarity, haze removal and surface detail.
    Detail,
    Masks,
    Spots,
    Removal,
    /// Straighten and perspective.
    Geometry,
    Lens,
    Vignette,
    Grain,
    Crop,
    /// The longest side.
    Size,
    Watermark,
    /// Nothing is brighter than white: an HDR JPEG was written as a normal one.
    NoHighlights,
    /// The camera profile, whose colours the samples of a DNG do not have.
    CameraProfile,
    /// The output sharpening, which the samples of a DNG do not take.
    Sharpening,
}

/// How far an export is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExportStage {
    Reading,
    Processing,
    Enlarging { upscale: Upscale, percent: u8 },
    Writing,
}

/// Why a photo could not be enlarged.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UpscaleFailure {
    NotInstalled,
    /// The result would be larger than an export can be.
    TooLarge,
    /// Not enough free memory.
    Memory,
    Model(String),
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
    /// The file holds another picture than the one the version was made for.
    OtherPicture,
    /// A removal that is on was made from another picture: it is not drawn, so the file would show the object again.
    RemovalStale,
    /// The version was deleted before it could be read.
    VersionGone,
    /// A DNG holds sensor data, which only a RAW has.
    NeedsRaw,
    /// An HDR JPEG takes its highlights from a RAW developed from its sensor data.
    NeedsSensorDevelop,
    /// A removed object is on: the gain map, made from the sensor data, would show it again.
    HdrRemoval,
    /// Only a reduced stand-in of the photo can be decoded.
    ReducedOnly,
    /// No file name can be made from the photo's path.
    SourcePath,
    NoFreeName,
    /// The chosen target folder is not there or not a full path: nothing was written anywhere else.
    FolderUnavailable(String),
    /// The file name pattern gives no file name.
    NamePattern,
    Decode(String),
    Process(String),
    Write(String),
    /// The watermark that was asked for cannot be drawn: nothing is exported without it.
    Watermark(String),
    /// `export.json` could not be read, so a stored watermark would be missing: nothing is exported.
    SettingsUnreadable,
    /// The sidecar of the photo cannot be read, so its creator or copyright would be missing: nothing is exported.
    PhotoInfo(String),
    /// The edit asks for the correction of the lens database, which has none for the photo.
    LensDatabase(LensRefusal),
    /// The edit asks for the lens profile inside the file; `None`: the file carries none.
    LensProfile(Option<ProfileRefusal>),
    /// The edit names a stored noise reduction picture that cannot be mixed into the photo: not exported without it.
    NoiseBase,
    /// The camera profile of the edit cannot be used: the reason, as the RAW development gives it.
    CameraProfile(String),
    /// The enlargement that was asked for was not made: nothing is exported without it.
    Upscale(UpscaleFailure),
}

/// Reads a photo and writes its export.
pub trait JpegExporter: Send + Sync {
    /// Reads and writes files: call it on a worker only. `stage` is told when the next step starts.
    fn export(
        &self,
        request: &ExportRequest,
        cancel: &CancelToken,
        stage: &dyn Fn(ExportStage),
    ) -> Result<Exported, ExportFailure>;

    /// Whether the model that enlarges an export is installed. It looks at files: call it on a worker only.
    fn can_enlarge(&self) -> bool {
        false
    }

    /// [`Self::export`] of several requests of one photo, so that it can be read once. One result for each request, in
    /// their order; a failed one does not stop the others. Call it on a worker only.
    fn export_each(
        &self,
        requests: &[ExportRequest],
        cancel: &CancelToken,
        stage: &dyn Fn(ExportStage),
    ) -> Vec<Result<Exported, ExportFailure>> {
        requests
            .iter()
            .map(|request| self.export(request, cancel, stage))
            .collect()
    }
}

/// What became of one file of a version export.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VersionExport {
    /// The id and name of the version; `None` for the current edit.
    pub version: Option<(u64, String)>,
    pub result: Result<Exported, ExportFailure>,
}

/// What the running export reports to the view model.
#[derive(Debug)]
pub enum ExportEvent {
    /// The files of a batch were looked at, in the order of the selection; `None`: not found. `Err`: panic text.
    Planned {
        id: u64,
        stats: Result<Vec<Option<FileStat>>, String>,
        /// The options of the whole batch; `None`: `export.json` could not be read.
        options: Option<ExportOptions>,
        /// The folder the options choose is not there.
        folder_missing: bool,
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
    /// Takes the place of `Done` for an export of versions.
    VersionsDone {
        id: u64,
        results: Vec<VersionExport>,
    },
}

/// `look` when all of it can be drawn.
fn whole_look(look: ExportEdit) -> Result<ExportEdit, ExportFailure> {
    if look
        .removals()
        .iter()
        .any(|removal| removal.on && removal.pixels.is_none())
    {
        Err(ExportFailure::RemovalStale)
    } else {
        Ok(look)
    }
}

/// The saved edit of `photo`.
pub fn saved_edit(edits: Option<&dyn EditSource>, photo: &str) -> Result<ExportEdit, ExportFailure> {
    match edits.map(|edits| edits.lookup(photo)) {
        None | Some(EditAnswer::NoEditsAtAll | EditAnswer::Unchanged) => Ok(ExportEdit::default()),
        Some(EditAnswer::Edit(look)) => Ok(look),
        Some(EditAnswer::Unreadable | EditAnswer::Unloadable) => Err(ExportFailure::EditUnreadable),
    }
}

/// The edit a picture of `photo` is made with: `held` (what the window shows) when given, else the saved one. Refused
/// when it cannot be read, or would not be drawn whole.
pub fn drawable_edit(
    edits: Option<&dyn EditSource>,
    held: Option<EditLook>,
    photo: &str,
) -> Result<ExportEdit, ExportFailure> {
    let look = match held {
        Some(look) => look,
        None => saved_edit(edits, photo)?,
    };
    whole_look(look)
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
/// not have yet), else look its saved edit up, then let `exporter` do the rest. `number`: [`ExportRequest::number`].
// The arguments are those of one job, taken apart into the request at once.
#[allow(clippy::too_many_arguments)]
pub fn run_export(
    exporter: &dyn JpegExporter,
    edits: Option<&dyn EditSource>,
    unsaved: Option<EditLook>,
    source: String,
    options: ExportOptions,
    number: usize,
    cancel: &CancelToken,
    stage: &dyn Fn(ExportStage),
) -> Result<Exported, ExportFailure> {
    check(cancel)?;
    let edit = drawable_edit(edits, unsaved, &source);
    // A cancel during the lookup wins over what the lookup said.
    check(cancel)?;
    let request = ExportRequest {
        source,
        edit: edit?,
        options,
        version: None,
        number,
    };
    exporter.export(&request, cancel, stage)
}

/// One export of versions.
#[derive(Debug, Clone)]
pub struct VersionExportJob {
    pub source: String,
    /// The picture whose versions are asked for.
    pub picture: Fingerprint,
    /// `Some`: that version only. `None`: the current edit and every version.
    pub only: Option<u64>,
    /// The current edit as [`run_export`] takes it; not used with `only`.
    pub unsaved: Option<EditLook>,
    pub options: ExportOptions,
}

/// The look of a version, with its own local adjustments. One that says nothing about them is exported without any.
fn version_look(
    edits: Option<&dyn EditSource>,
    version: &Version,
    picture: Fingerprint,
) -> Result<ExportEdit, ExportFailure> {
    if !version.readable {
        return Err(ExportFailure::EditUnreadable);
    }
    let mut recipe = version.recipe.clone();
    if let LocalsChange::Set(key) = version.locals {
        let locals = edits.and_then(|edits| edits.load_locals(key).ok());
        let locals = locals.ok_or(ExportFailure::EditUnreadable)?;
        recipe.locals = Some(locals.for_picture(picture));
    }
    whole_look(EditLook::of(&recipe))
}

/// The id and name of the version a file holds (`None`: the current edit), and why it cannot be asked for.
type VersionFile = (Option<(u64, String)>, Option<ExportFailure>);

/// The job of a version export: reads the versions from `store` (not from a list the window holds, which another window
/// may have changed), then lets `exporter` write one file for each. Every file of it has a result, also one that could
/// not be asked for.
pub fn run_version_export(
    exporter: &dyn JpegExporter,
    store: &EditStore,
    edits: Option<&dyn EditSource>,
    job: VersionExportJob,
    cancel: &CancelToken,
    stage: &dyn Fn(ExportStage),
) -> Vec<VersionExport> {
    let VersionExportJob {
        source,
        picture,
        only,
        unsaved,
        options,
    } = job;
    let failed = |failure| {
        vec![VersionExport {
            version: None,
            result: Err(failure),
        }]
    };
    if let Err(failure) = check(cancel) {
        return failed(failure);
    }
    let Ok(mut versions) = store.versions(&source, picture) else {
        return failed(ExportFailure::EditUnreadable);
    };
    if let Some(id) = only {
        versions.retain(|version| version.id == id);
        if versions.is_empty() {
            return failed(ExportFailure::VersionGone);
        }
    }
    let request = |edit, version| ExportRequest {
        source: source.clone(),
        edit,
        options: options.clone(),
        version,
        number: 1,
    };
    // Each file: its version, and `Some` when it has no request.
    let mut files: Vec<VersionFile> = Vec::new();
    let mut requests = Vec::new();
    if only.is_none() {
        let current = match unsaved {
            Some(look) => Ok(look),
            None => saved_edit(edits, &source),
        };
        match current.and_then(whole_look) {
            Ok(edit) => {
                requests.push(request(edit, None));
                files.push((None, None));
            }
            Err(failure) => files.push((None, Some(failure))),
        }
    }
    for version in versions {
        let refused = match version_look(edits, &version, picture) {
            Ok(look) => {
                let asked = ExportVersion {
                    id: version.id,
                    picture,
                };
                requests.push(request(look, Some(asked)));
                None
            }
            Err(failure) => Some(failure),
        };
        files.push((Some((version.id, version.name)), refused));
    }
    // A cancel during the reads wins over what they said.
    let mut results = match check(cancel) {
        Ok(()) => exporter.export_each(&requests, cancel, stage),
        Err(failure) => vec![Err(failure); requests.len()],
    }
    .into_iter();
    files
        .into_iter()
        .map(|(version, refused)| VersionExport {
            version,
            result: match refused {
                Some(failure) => Err(failure),
                // An exporter that gave too few results did not write this one.
                None => results.next().unwrap_or(Err(ExportFailure::Canceled)),
            },
        })
        .collect()
}
