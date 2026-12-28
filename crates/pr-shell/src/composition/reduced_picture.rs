//! Rust-only, no C# counterpart: the production [`ReducedPictureSource`], for the app and for a process without its
//! shared services.

use std::path::Path;
use std::sync::Arc;

use pr_app::coordinators::develop::{EditLook, EditSource, StoreEditSource};
use pr_app::coordinators::export::{ExportEdit, ExportFailure, drawable_edit};
use pr_app::coordinators::lens_lookup::{LensAnswers, LensBackend};
use pr_app::coordinators::metadata_index::ExifReaders;
use pr_app::coordinators::reduced_picture::{ReducedPicture, ReducedPictureError, ReducedPictureSource, is_plain_jpeg};
use pr_core::abstractions::{FileSystem, NullLog, PhysicalSourceReader};
use pr_core::app_paths::AppPaths;
use pr_core::lens::LensStore;
use pr_core::model::enums::DecoderBackend;
use pr_core::sync::CancelToken;
use pr_imaging::decoder_traits::ImageDecoder;
use pr_platform_win::cng_sha256::CngSha256Provider;
use pr_platform_win::physical_memory::WindowsPhysicalMemory;
use pr_platform_win::wic::cache_image::encode_jpeg;
use pr_platform_win::wic::decoder::WicDirectDecoder;

use super::decoders::{DecoderDeps, denoised_source, linear_decoder};
use super::exporter::WicJpegExporter;
use super::platform::WicFineScaler;
use super::registry::{exif_readers, routing_decorator};
use super::texts::LocalizedTexts;

const JPEG_QUALITY: i32 = 85;
/// The longest sides a caller can get.
const SHORTEST_SIDE: i32 = 64;
const LONGEST_SIDE: i32 = 2048;

/// See the module documentation.
#[derive(Debug)]
pub struct ReducedPictures {
    exporter: Arc<WicJpegExporter>,
    edits: Arc<StoreEditSource>,
}

impl ReducedPictures {
    /// `edits` must be [`StoreEditSource::read_only`].
    pub(super) fn new(exporter: Arc<WicJpegExporter>, edits: StoreEditSource) -> Self {
        Self {
            exporter,
            edits: Arc::new(edits),
        }
    }
}

pub(super) fn refusal(failure: ExportFailure) -> ReducedPictureError {
    match failure {
        ExportFailure::Canceled => ReducedPictureError::Canceled,
        ExportFailure::PhotoMissing => ReducedPictureError::Missing,
        ExportFailure::EditUnreadable => ReducedPictureError::EditUnreadable,
        ExportFailure::RemovalStale
        | ExportFailure::LensDatabase(_)
        | ExportFailure::LensProfile(_)
        | ExportFailure::CameraProfile(_)
        | ExportFailure::NoiseBase => ReducedPictureError::EditNotDrawable(format!("{failure:?}")),
        other => ReducedPictureError::Unreadable(format!("{other:?}")),
    }
}

fn check(cancel: &CancelToken) -> Result<(), ReducedPictureError> {
    if cancel.is_canceled() {
        Err(ReducedPictureError::Canceled)
    } else {
        Ok(())
    }
}

/// The edit to draw `photo` with, read as an export reads it: `held` wins over the saved one.
pub(super) fn edit_to_draw(
    exporter: &WicJpegExporter,
    edits: &dyn EditSource,
    held: Option<EditLook>,
    photo: &str,
    cancel: &CancelToken,
) -> Result<ExportEdit, ReducedPictureError> {
    check(cancel)?;
    let edit = drawable_edit(Some(edits), held, photo);
    check(cancel)?;
    edit.map_err(|failure| {
        // The lookup of a photo that is gone cannot tell it from one that cannot be read.
        if failure == ExportFailure::EditUnreadable && !exporter.has_file(photo) {
            ReducedPictureError::Missing
        } else {
            refusal(failure)
        }
    })
}

impl ReducedPictureSource for ReducedPictures {
    fn render(
        &self,
        photo: &str,
        held: Option<EditLook>,
        longest_side: i32,
        cancel: &CancelToken,
    ) -> Result<ReducedPicture, ReducedPictureError> {
        check(cancel)?;
        // Another process may have saved since the last picture.
        self.edits.reset();
        let edit = edit_to_draw(&self.exporter, &*self.edits, held, photo, cancel)?;
        let side = longest_side.clamp(SHORTEST_SIDE, LONGEST_SIDE);
        let pixels = self
            .exporter
            .render_reduced(photo, &edit, side, cancel)
            .map_err(refusal)?
            .pixels;
        let mut jpeg = Vec::new();
        encode_jpeg(&pixels, &mut jpeg, JPEG_QUALITY)
            .map_err(|error| ReducedPictureError::Unreadable(error.to_string()))?;
        // What leaves here must not carry the metadata of the photo.
        if !is_plain_jpeg(&jpeg) {
            return Err(ReducedPictureError::Unreadable("the JPEG is not plain".to_owned()));
        }
        check(cancel)?;
        Ok(ReducedPicture {
            jpeg,
            width: pixels.width(),
            height: pixels.height(),
            edited: !edit.is_neutral(),
        })
    }
}

/// The decoders of a process without the app's shared services.
fn standalone_decoders() -> DecoderDeps {
    DecoderDeps {
        source_reader: Arc::new(PhysicalSourceReader),
        codec: pr_imaging::pixel_memory::PixelBufferImageCodec::shared(),
        memory_info: Arc::new(WindowsPhysicalMemory),
        libraw_api: Arc::new(pr_libraw::decoder::NativeLibRaw),
        fine_scaler: Arc::new(WicFineScaler),
        turbojpeg_texts: Arc::new(LocalizedTexts),
    }
}

/// The EXIF header readers of the app for a process without its shared services.
pub fn standalone_exif_readers() -> ExifReaders {
    exif_readers(&standalone_decoders())
}

/// [`ReducedPictures`] for a process without the app's shared services: the same decoders, over the edits under
/// `paths` and the lens database in `program_folder`. It keeps no picture cache, session or journal.
pub fn standalone(
    file_system: Arc<dyn FileSystem>,
    paths: &AppPaths,
    program_folder: &Path,
    raw_enabled: bool,
    webp_heic_enabled: bool,
) -> Result<ReducedPictures, String> {
    let deps = standalone_decoders();
    let webp = super::factories::create_webp_heic_decoder(&deps, None, None, None);
    let decorate = routing_decorator(
        deps.clone(),
        webp,
        Arc::new(move || webp_heic_enabled),
        Arc::new(move || raw_enabled),
        None,
    );
    let wic: Arc<dyn ImageDecoder> = Arc::new(WicDirectDecoder::new(
        Arc::clone(&deps.codec),
        Some(Arc::clone(&deps.source_reader)),
        Arc::clone(&deps.memory_info),
    ));
    let lens = LensBackend {
        store: Arc::new(LensStore::new(program_folder.join("Lensfun").join("db"))),
        exif: Arc::new(exif_readers(&deps)),
        file_system: Arc::clone(&file_system),
        log: Arc::new(NullLog),
    };
    let exporter = WicJpegExporter::new(
        Arc::clone(&file_system),
        decorate(DecoderBackend::WicDirect, wic),
        // The embedded preview of a RAW is enough at these sizes.
        Box::new(|_: &str, _: &CancelToken| None),
        Box::new(|_: &str| None),
    )
    .with_linear(linear_decoder(&deps))
    .with_denoised(denoised_source(Arc::clone(&file_system), paths.edit_blobs_dir()))
    .with_lens(Arc::new(LensAnswers::new(lens)));
    let edits = StoreEditSource::new(file_system, paths.edits_file(), Box::new(|_: &str| None))
        .with_sha256(Arc::new(CngSha256Provider))
        .read_only();
    Ok(ReducedPictures::new(Arc::new(exporter), edits))
}
