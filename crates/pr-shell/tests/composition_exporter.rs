//! Rust-only (Lightroom E6): `WicJpegExporter` with a fake decoder and a fake encoder over an in-memory file system. No
//! WIC call except in the ignored native tests.
#![cfg(windows)]

use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError, Weak};

use pr_app::coordinators::develop::{EditLook, StoreEditSource, render_platform_image};
use pr_app::coordinators::export::{
    ExportEdit, ExportFailure, ExportNote, ExportOptions, ExportRequest, ExportStage, ExportTarget, ExportVersion,
    Exported, JpegExporter, Sharpening,
};
use pr_app::coordinators::lens_lookup::{LensAnswers, LensBackend, LensRefusal};
use pr_app::coordinators::reduced_picture::{PagePhotoSource, PagePicture, PhotoToPrint};
use pr_core::abstractions::{FileSystem, NullLog, SourceReadPriority};
use pr_core::edit::blob_store::{BlobKey, BlobStore};
use pr_core::edit::export_format::ExportFormat;
use pr_core::edit::export_settings::{Watermark, WatermarkAnchor, WatermarkSource};
use pr_core::edit::local::{Locals, Mask, MaskTone, Point, Shape, Spot, SpotMode};
use pr_core::edit::recipe::EditRecipe;
use pr_core::edit::store::{EditStore, identify};
use pr_core::io::physical::PhysicalFileSystem;
use pr_core::lens::LensStore;
use pr_core::metadata::{TextField, TextValues, read_text};
use pr_core::sync::CancelToken;
use pr_core::time::DateTimeUtc;
use pr_imaging::ai::base_file::{BaseInfo, SourceMark};
use pr_imaging::decode_types::{
    DecodeRequest, DecodedImage, DecodedImageOptions, DecodedImageView, ImageInfo, PlatformImage, SourceBytes,
};
use pr_imaging::decoder_traits::{DecodeError, ImageDecoder};
use pr_imaging::develop::camera_profile::read_profile;
use pr_imaging::develop::raw_base::{make_base, make_base16, make_profiled_base, make_profiled_base16, reduce_rgb16};
use pr_imaging::develop::render::{render_look, render_look_owned};
use pr_imaging::develop::{
    CropRecipe, LensProfile, LensRecipe, Look, ProfileRefusal, ProfileState, RawRecipe, RenderScale, ToneRecipe,
};
use pr_imaging::exif_summary::{ExifRational, ExifSummary};
use pr_imaging::metadata_reader::{ExifRead, ExifReader};
use pr_imaging::pixels::{PixelBuffer, PixelBufferError, PixelLayout};
use pr_imaging::raw_linear::{
    CAMERA_PROFILE_LOST, CAMERA_PROFILE_WITH_NOISE, CameraTag, Denoise, HighlightMode, LinearImage, LinearRawDecoder,
};
use pr_imaging::tiff;
use pr_imaging::watermark::{WatermarkRaster, stamp16};
use pr_platform_win::wic::base_picture::BaseWriter;
use pr_platform_win::wic::export::{ExportContent, ExportError};
use pr_platform_win::wic::export_exif::ExportExif;
use pr_shell::composition::decoders::denoised_source;
use pr_shell::composition::exporter::{FullRawDecode, WicJpegExporter};
use pr_shell::composition::page_source::PagePhotos;
use pr_test_support::{
    FakeFileSystem, FaultInjectionFileSystem, FaultKind, FaultPlan, HookFileSystem, PathHook, TempRoot,
};

const SOURCE: &str = r"C:\photos\a.jpg";
const FIRST: &str = r"C:\photos\Export\a.jpg";
const FOLDER: &str = r"C:\photos\Export";
/// Every channel of the decoded picture.
const GREY: u8 = 100;
const JPEG: [u8; 4] = [0xFF, 0xD8, 0xFF, 0xD9];

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

fn picture(width: i32, height: i32, degraded: bool) -> Result<Arc<dyn DecodedImageView>, DecodeError> {
    let mut pixels = PixelBuffer::allocate(width, height, PixelLayout::Bgr32).expect("allocate");
    pixels.bytes_mut().expect("bytes").fill(GREY);
    let bytes = pixels.byte_count();
    let options = DecodedImageOptions {
        is_degraded_fallback: degraded,
        ..DecodedImageOptions::default()
    };
    let image = DecodedImage::new(PlatformImage::Pixels(Arc::new(pixels)), width, height, bytes, options)
        .expect("decoded image");
    Ok(Arc::new(image))
}

/// Edges and noise for the detail filters to work on: blocks of two greys with a small ripple, each channel its own.
fn textured() -> Result<Arc<dyn DecodedImageView>, DecodeError> {
    let (width, height) = (32_i32, 24_i32);
    let mut pixels = PixelBuffer::allocate(width, height, PixelLayout::Bgr32).expect("allocate");
    let row = usize::try_from(width).expect("width") * 4;
    for (at, byte) in pixels.bytes_mut().expect("bytes").iter_mut().enumerate() {
        let (x, y, channel) = ((at % row) / 4, at / row, at % 4);
        let base: usize = if (x / 4 + y / 4) % 2 == 0 { 70 } else { 170 };
        *byte = u8::try_from(base + (x * 7 + y * 13 + channel * 29) % 23).expect("a byte");
    }
    let bytes = pixels.byte_count();
    let image = DecodedImage::new(
        PlatformImage::Pixels(Arc::new(pixels)),
        width,
        height,
        bytes,
        DecodedImageOptions::default(),
    )
    .expect("decoded image");
    Ok(Arc::new(image))
}

#[derive(Default)]
struct Decoder {
    degraded: bool,
    /// Decodes [`textured`] instead of a flat grey.
    textured: bool,
    /// Cancelled while decoding.
    cancels: Option<CancelToken>,
    /// Deleted while decoding, as a file command that runs beside the export does.
    removes: Option<(Arc<FakeFileSystem>, &'static [&'static str])>,
    calls: Mutex<usize>,
    /// The pixels of the last decode.
    decoded: Mutex<Weak<PixelBuffer>>,
    /// The buffer id of the last decode.
    decoded_id: Mutex<i64>,
}

impl ImageDecoder for Decoder {
    fn decode(&self, request: &DecodeRequest) -> Result<Arc<dyn DecodedImageView>, DecodeError> {
        *lock(&self.calls) += 1;
        assert_eq!((request.target_width, request.target_height), (0, 0), "full resolution");
        assert!(request.apply_orientation);
        if let Some(cancel) = &self.cancels {
            cancel.cancel();
        }
        if let Some((disk, paths)) = &self.removes {
            for path in *paths {
                disk.delete(Path::new(path)).expect("delete");
            }
        }
        let image = if self.textured {
            textured()?
        } else {
            picture(16, 8, self.degraded)?
        };
        if let PlatformImage::Pixels(pixels) = image.platform_image() {
            *lock(&self.decoded) = Arc::downgrade(pixels);
            *lock(&self.decoded_id) = pixels.id();
        }
        Ok(image)
    }

    fn read_info(&self, _path: &str) -> Result<ImageInfo, DecodeError> {
        Err(DecodeError::Canceled)
    }
}

/// The pixels handed to the fake encoder.
type Encoded = Arc<Mutex<Vec<Vec<u8>>>>;

/// What the fake encoders give.
fn jpeg_content() -> Result<Box<dyn ExportContent>, ExportError> {
    Ok(Box::new(JPEG.to_vec()))
}

fn exporter(file_system: Arc<dyn FileSystem>, decoder: Arc<Decoder>) -> (WicJpegExporter, Encoded) {
    let encoded = Encoded::default();
    let seen = Arc::clone(&encoded);
    let exporter = WicJpegExporter::new(
        file_system,
        decoder,
        Box::new(|_: &str, _: &CancelToken| None),
        Box::new(|_: &str| None),
    )
    .with_encoder(Box::new(
        move |pixels: Arc<PixelBuffer>, _options: &ExportOptions, _exif: &ExportExif, _: &CancelToken| {
            lock(&seen).push(pixels.bytes().expect("bytes").to_vec());
            jpeg_content()
        },
    ));
    (exporter, encoded)
}

fn disk() -> Arc<FakeFileSystem> {
    let disk = Arc::new(FakeFileSystem::new());
    disk.add_file(SOURCE, b"original");
    disk
}

fn request(source: &str) -> ExportRequest {
    ExportRequest {
        source: source.to_owned(),
        edit: ExportEdit::default(),
        options: ExportOptions::default(),
        version: None,
        number: 1,
    }
}

fn run(exporter: &WicJpegExporter, request: &ExportRequest) -> Result<Exported, ExportFailure> {
    exporter.export(request, &CancelToken::new(), &|_| {})
}

fn read(disk: &FakeFileSystem, path: &str) -> Vec<u8> {
    let mut bytes = Vec::new();
    disk.open_read_shared(Path::new(path), 4096)
        .expect("open")
        .read_to_end(&mut bytes)
        .expect("read");
    bytes
}

#[test]
fn export_publishes_the_file_and_leaves_the_source_unchanged() {
    let disk = disk();
    let before = disk
        .get_file_stat(Path::new(SOURCE))
        .map(|stat| (stat.length, stat.last_write_utc));
    let (exporter, _) = exporter(disk.clone(), Arc::default());
    let stages = Mutex::new(Vec::new());

    let exported = exporter
        .export(&request(SOURCE), &CancelToken::new(), &|stage| {
            lock(&stages).push(stage)
        })
        .expect("export");

    assert_eq!(exported.path, PathBuf::from(FIRST));
    assert_eq!((exported.width, exported.height, exported.bytes), (16, 8, 4));
    assert_eq!(
        *lock(&stages),
        [ExportStage::Reading, ExportStage::Processing, ExportStage::Writing]
    );
    assert_eq!(read(&disk, SOURCE), b"original");
    assert_eq!(
        disk.get_file_stat(Path::new(SOURCE))
            .map(|stat| (stat.length, stat.last_write_utc)),
        before
    );
}

#[test]
fn a_tiff_is_written_as_tif_beside_the_jpeg_of_the_same_photo() {
    let disk = disk();
    disk.add_file(FIRST, b"keep");
    // The encoder of the product: writing a TIFF calls no WIC.
    let exporter = WicJpegExporter::new(
        disk.clone(),
        Arc::new(Decoder::default()),
        Box::new(|_: &str, _: &CancelToken| None),
        Box::new(|_: &str| None),
    );

    for (format, name, sample_bytes) in [
        (ExportFormat::Tiff8, r"C:\photos\Export\a.tif", 1),
        (ExportFormat::Tiff16, r"C:\photos\Export\a (2).tif", 2),
    ] {
        let mut tiff = request(SOURCE);
        tiff.options.format = format;

        let exported = run(&exporter, &tiff).expect("export");

        assert_eq!(exported.path, PathBuf::from(name));
        let bytes = read(&disk, name);
        assert_eq!(exported.bytes, i64::try_from(bytes.len()).expect("small"));
        assert!(bytes.starts_with(b"II*\0"));
        let pixels = 16 * 8 * 3 * sample_bytes;
        assert!(bytes[bytes.len() - pixels..].iter().all(|&byte| byte == GREY));
    }
    assert_eq!(read(&disk, FIRST), b"keep");
}

#[test]
#[ignore = "native: needs WIC"]
fn a_png_is_written_with_the_depth_of_the_chosen_format() {
    let disk = disk();
    // The encoder of the product.
    let exporter = WicJpegExporter::new(
        disk.clone(),
        Arc::new(Decoder::default()),
        Box::new(|_: &str, _: &CancelToken| None),
        Box::new(|_: &str| None),
    );

    for (format, name, depth) in [
        (ExportFormat::Png8, r"C:\photos\Export\a.png", 8),
        (ExportFormat::Png16, r"C:\photos\Export\a (2).png", 16),
    ] {
        let mut png = request(SOURCE);
        png.options.format = format;

        let exported = run(&exporter, &png).expect("export");

        assert_eq!(exported.path, PathBuf::from(name));
        let bytes = read(&disk, name);
        assert!(bytes.starts_with(b"\x89PNG\r\n\x1a\n"));
        // IHDR: depth, then colour type 2 (RGB).
        assert_eq!(bytes[24..26], [depth, 2]);
    }
}

#[test]
fn an_existing_target_is_kept_and_the_next_name_is_used() {
    let disk = disk();
    disk.add_file(FIRST, b"keep");
    let (exporter, _) = exporter(disk.clone(), Arc::default());

    let exported = run(&exporter, &request(SOURCE)).expect("export");

    assert_eq!(exported.path, PathBuf::from(r"C:\photos\Export\a (2).jpg"));
    assert_eq!(read(&disk, FIRST), b"keep");
}

#[test]
fn a_disk_failure_reports_write_and_leaves_no_temp_or_new_folder() {
    let disk = disk();
    let faulty = Arc::new(FaultInjectionFileSystem::new(disk.clone()));
    // The first change is the Export folder, the second the temp file.
    faulty.arm(Some(FaultPlan {
        at: 2,
        kind: FaultKind::FailOnce,
    }));
    let (exporter, _) = exporter(faulty, Arc::default());

    let result = run(&exporter, &request(SOURCE));

    assert!(matches!(result, Err(ExportFailure::Write(_))), "{result:?}");
    assert_eq!(disk.all_files(), vec![PathBuf::from(SOURCE)]);
    assert!(!disk.directory_exists(Path::new(FOLDER)));
}

#[test]
fn cancel_during_decode_writes_nothing() {
    let disk = disk();
    let cancel = CancelToken::new();
    let decoder = Arc::new(Decoder {
        cancels: Some(cancel.clone()),
        ..Decoder::default()
    });
    let (exporter, encoded) = exporter(disk.clone(), decoder);

    let result = exporter.export(&request(SOURCE), &cancel, &|_| {});

    assert_eq!(result, Err(ExportFailure::Canceled));
    assert!(lock(&encoded).is_empty());
    assert_eq!(disk.all_files(), vec![PathBuf::from(SOURCE)]);
}

#[test]
fn a_cancel_during_processing_resizes_nothing() {
    let disk = disk();
    let cancel = CancelToken::new();
    let during = cancel.clone();
    let (exporter, encoded) = exporter(disk.clone(), Arc::default());
    // A disposed picture: resizing it fails, so only a cancel seen before the resize gives `Canceled`.
    let exporter = exporter.with_renderer(Box::new(
        move |_: Arc<PixelBuffer>, _: &Look, _: RenderScale, _: &CancelToken| {
            during.cancel();
            let mut pixels = PixelBuffer::allocate(16, 8, PixelLayout::Bgr32).expect("allocate");
            pixels.dispose();
            Ok(Arc::new(pixels))
        },
    ));
    let mut small = request(SOURCE);
    small.options.longest_side = Some(8);

    let result = exporter.export(&small, &cancel, &|_| {});

    assert_eq!(result, Err(ExportFailure::Canceled));
    assert!(lock(&encoded).is_empty());
    assert_eq!(disk.all_files(), vec![PathBuf::from(SOURCE)]);
}

#[test]
fn a_cancel_during_the_render_leaves_no_file() {
    let disk = disk();
    let cancel = CancelToken::new();
    let during = cancel.clone();
    let (exporter, encoded) = exporter(disk.clone(), Arc::default());
    // The token the renderer is given is the export's: cancelling the export stops it.
    let exporter = exporter.with_renderer(Box::new(
        move |pixels: Arc<PixelBuffer>, look: &Look, scale: RenderScale, cancel: &CancelToken| {
            during.cancel();
            assert!(cancel.is_canceled());
            render_look_owned(pixels, look, scale, cancel)
        },
    ));
    let mut edited = request(SOURCE);
    edited.edit.tone = ToneRecipe {
        exposure: 100,
        ..ToneRecipe::default()
    };

    let result = exporter.export(&edited, &cancel, &|_| {});

    assert_eq!(result, Err(ExportFailure::Canceled));
    assert!(lock(&encoded).is_empty());
    assert_eq!(disk.all_files(), vec![PathBuf::from(SOURCE)]);
}

#[test]
fn the_saved_tone_is_applied_to_the_pixels_handed_to_the_encoder() {
    let (exporter, encoded) = exporter(disk(), Arc::default());
    let mut edited = request(SOURCE);
    edited.edit.tone = ToneRecipe {
        exposure: 100,
        ..ToneRecipe::default()
    };

    run(&exporter, &request(SOURCE)).expect("neutral export");
    run(&exporter, &edited).expect("edited export");

    let encoded = lock(&encoded);
    assert_eq!(encoded[0][0], GREY);
    assert!(encoded[1][0] > GREY, "{}", encoded[1][0]);
}

#[test]
fn the_preview_and_the_export_give_equal_bytes_for_the_same_pixels_and_look() {
    let look = ExportEdit {
        tone: ToneRecipe {
            exposure: 70,
            temperature: 25,
            contrast: 20,
            ..ToneRecipe::default()
        },
        crop: Some(CropRecipe {
            size: 500,
            ..CropRecipe::default()
        }),
        ..Look::default()
    };
    let decoded = picture(16, 8, false).expect("picture");
    let preview = render_platform_image(decoded.platform_image(), &look, RenderScale::FULL, &CancelToken::new())
        .expect("render")
        .expect("an edited preview");
    let preview = preview.as_pixels().expect("pixels");
    let (exporter, encoded) = exporter(disk(), Arc::default());
    let mut edited = request(SOURCE);
    edited.edit = look;

    let exported = run(&exporter, &edited).expect("export");

    assert_eq!((exported.width, exported.height), (preview.width(), preview.height()));
    assert_eq!(*lock(&encoded), [preview.bytes().expect("bytes").to_vec()]);
}

#[test]
fn an_export_of_a_photo_with_only_a_mask_equals_the_screen_render() {
    let mask = Mask {
        on: true,
        invert: false,
        shape: Shape::Linear {
            from: Point { x: 0, y: 0 },
            to: Point { x: 100_000, y: 0 },
        },
        range: None,
        tone: MaskTone {
            exposure: 100,
            saturation: 40,
            ..MaskTone::default()
        },
    };
    let recipe = EditRecipe {
        locals: Some(Arc::new(Locals {
            masks: vec![Arc::new(mask)],
            spots: Vec::new(),
            removals: Vec::new(),
        })),
        ..EditRecipe::default()
    };
    let look = Look::of(&recipe);
    let decoded = textured().expect("picture");
    let preview = render_platform_image(decoded.platform_image(), &look, RenderScale::FULL, &CancelToken::new())
        .expect("render")
        .expect("an edited preview");
    let preview = preview.as_pixels().expect("pixels");
    let (exporter, encoded) = exporter(
        disk(),
        Arc::new(Decoder {
            textured: true,
            ..Decoder::default()
        }),
    );
    let mut edited = request(SOURCE);
    edited.edit = look;

    run(&exporter, &edited).expect("export");

    let unedited = decoded.platform_image().as_pixels().expect("pixels");
    assert_ne!(preview.bytes().expect("bytes"), unedited.bytes().expect("bytes"));
    assert_eq!(*lock(&encoded), [preview.bytes().expect("bytes").to_vec()]);
}

#[test]
fn a_photo_with_only_spots_is_rendered_and_exported_as_on_screen() {
    // A disc of one pixel radius, from a dark block onto a bright one.
    let spot = Spot {
        mode: SpotMode::Clone,
        target: Point { x: 12_500, y: 50_000 },
        source: Point { x: 25_000, y: 50_000 },
        radius: 3_000,
        feather: 0,
        opacity: 100,
    };
    let look = Look::of(&EditRecipe {
        locals: Some(Arc::new(Locals {
            masks: Vec::new(),
            spots: vec![spot],
            removals: Vec::new(),
        })),
        ..EditRecipe::default()
    });
    let decoded = textured().expect("picture");
    let preview = render_platform_image(decoded.platform_image(), &look, RenderScale::FULL, &CancelToken::new())
        .expect("render")
        .expect("an edited preview");
    let preview = preview.as_pixels().expect("pixels");
    let (exporter, encoded) = exporter(
        disk(),
        Arc::new(Decoder {
            textured: true,
            ..Decoder::default()
        }),
    );
    let mut edited = request(SOURCE);
    edited.edit = look;

    run(&exporter, &edited).expect("export");

    let unedited = decoded.platform_image().as_pixels().expect("pixels");
    assert_ne!(preview.bytes().expect("bytes"), unedited.bytes().expect("bytes"));
    assert_eq!(*lock(&encoded), [preview.bytes().expect("bytes").to_vec()]);
}

#[test]
fn an_export_with_lens_mask_presence_tone_crop_and_turn_equals_the_screen_render() {
    let mask = Mask {
        on: true,
        invert: false,
        shape: Shape::Linear {
            from: Point { x: 0, y: 0 },
            to: Point { x: 100_000, y: 0 },
        },
        range: None,
        tone: MaskTone {
            exposure: 100,
            saturation: 40,
            ..MaskTone::default()
        },
    };
    let mut recipe = EditRecipe {
        exposure: -30,
        contrast: 20,
        crop: Some(CropRecipe {
            size: 750,
            ..CropRecipe::default()
        }),
        locals: Some(Arc::new(Locals {
            masks: vec![Arc::new(mask)],
            spots: Vec::new(),
            removals: Vec::new(),
        })),
        ..EditRecipe::default()
    };
    recipe.lens.distortion = 80;
    recipe.lens.falloff = 60;
    recipe.develop.presence.clarity = 50;
    recipe.develop.presence.dehaze = 40;
    recipe.geometry.turns = 1;
    let look = Look::of(&recipe);
    let decoded = textured().expect("picture");
    let preview = render_platform_image(decoded.platform_image(), &look, RenderScale::FULL, &CancelToken::new())
        .expect("render")
        .expect("an edited preview");
    let preview = preview.as_pixels().expect("pixels");
    let (exporter, encoded) = exporter(
        disk(),
        Arc::new(Decoder {
            textured: true,
            ..Decoder::default()
        }),
    );
    let mut edited = request(SOURCE);
    edited.edit = look;

    let exported = run(&exporter, &edited).expect("export");

    assert_eq!((exported.width, exported.height), (preview.width(), preview.height()));
    assert_eq!(*lock(&encoded), [preview.bytes().expect("bytes").to_vec()]);
}

#[test]
fn an_export_with_sharpening_noise_reduction_and_a_vignette_equals_the_screen_render() {
    let mut recipe = EditRecipe::default();
    recipe.develop.detail.sharpen = 100;
    recipe.develop.detail.radius = 5;
    recipe.develop.detail.noise_luminance = 40;
    recipe.develop.detail.noise_color = 40;
    recipe.develop.vignette.amount = -80;
    recipe.geometry.turns = 1;
    recipe.crop = Some(CropRecipe {
        size: 750,
        ..CropRecipe::default()
    });
    let decoded = textured().expect("picture");
    let screen = |recipe: &EditRecipe| {
        let image = render_platform_image(
            decoded.platform_image(),
            &ExportEdit::of(recipe),
            RenderScale::FULL,
            &CancelToken::new(),
        )
        .expect("render")
        .expect("an edited picture");
        image.as_pixels().expect("pixels").bytes().expect("bytes").to_vec()
    };
    let expected = screen(&recipe);
    // Each of the filters changes this picture, so equal bytes below mean the export ran it.
    let mut without = recipe.clone();
    without.develop.detail.sharpen = 0;
    assert_ne!(screen(&without), expected, "sharpening");
    let mut without = recipe.clone();
    without.develop.detail.noise_luminance = 0;
    without.develop.detail.noise_color = 0;
    assert_ne!(screen(&without), expected, "noise reduction");
    let mut without = recipe.clone();
    without.develop.vignette.amount = 0;
    assert_ne!(screen(&without), expected, "vignette");

    let disk = disk();
    let decoder = Arc::new(Decoder {
        textured: true,
        ..Decoder::default()
    });
    let (exporter, encoded) = exporter(disk.clone(), decoder);
    let mut edited = request(SOURCE);
    edited.edit = ExportEdit::of(&recipe);

    run(&exporter, &edited).expect("export");

    assert_eq!(*lock(&encoded), [expected]);
    assert_eq!(read(&disk, SOURCE), b"original");
}

#[test]
fn an_export_with_a_colour_mix_a_crop_and_a_turn_equals_the_screen_render() {
    let mut recipe = EditRecipe::default();
    recipe.develop.mix.hue = [100; 8];
    recipe.develop.mix.saturation = [100; 8];
    recipe.develop.mix.luminance = [-100; 8];
    recipe.geometry.turns = 1;
    recipe.crop = Some(CropRecipe {
        size: 750,
        ..CropRecipe::default()
    });
    let decoded = textured().expect("picture");
    let screen = |recipe: &EditRecipe| {
        let image = render_platform_image(
            decoded.platform_image(),
            &ExportEdit::of(recipe),
            RenderScale::FULL,
            &CancelToken::new(),
        )
        .expect("render")
        .expect("an edited picture");
        image.as_pixels().expect("pixels").bytes().expect("bytes").to_vec()
    };
    let expected = screen(&recipe);
    // Each axis changes this picture, so equal bytes below mean the export ran it.
    let mut without = recipe.clone();
    without.develop.mix.hue = [0; 8];
    assert_ne!(screen(&without), expected, "hue");
    let mut without = recipe.clone();
    without.develop.mix.saturation = [0; 8];
    assert_ne!(screen(&without), expected, "saturation");
    let mut without = recipe.clone();
    without.develop.mix.luminance = [0; 8];
    assert_ne!(screen(&without), expected, "luminance");

    let disk = disk();
    let decoder = Arc::new(Decoder {
        textured: true,
        ..Decoder::default()
    });
    let (exporter, encoded) = exporter(disk.clone(), decoder);
    let mut edited = request(SOURCE);
    edited.edit = ExportEdit::of(&recipe);

    run(&exporter, &edited).expect("export");

    assert_eq!(*lock(&encoded), [expected]);
    assert_eq!(read(&disk, SOURCE), b"original");
}

#[test]
fn the_renderer_is_given_the_scale_of_the_decoded_picture() {
    // A decoded picture that is smaller than the photo it stands for, as the preview of a RAW is.
    let smaller: FullRawDecode = Box::new(|_: &str, _: &CancelToken| {
        let mut pixels = PixelBuffer::allocate(16, 8, PixelLayout::Bgr32).expect("allocate");
        pixels.bytes_mut().expect("bytes").fill(GREY);
        let bytes = pixels.byte_count();
        let options = DecodedImageOptions {
            downscaled: true,
            original_width: 64,
            original_height: 32,
            ..DecodedImageOptions::default()
        };
        let image =
            DecodedImage::new(PlatformImage::Pixels(Arc::new(pixels)), 16, 8, bytes, options).expect("decoded image");
        Some(Ok(Arc::new(image) as Arc<dyn DecodedImageView>))
    });
    let raw = r"C:\photos\b.cr3";
    let disk = disk();
    disk.add_file(raw, b"raw");
    let seen = Arc::new(Mutex::new(Vec::new()));
    let record = |seen: &Arc<Mutex<Vec<RenderScale>>>| {
        let seen = Arc::clone(seen);
        Box::new(
            move |pixels: Arc<PixelBuffer>, look: &Look, scale: RenderScale, cancel: &CancelToken| {
                lock(&seen).push(scale);
                render_look_owned(pixels, look, scale, cancel)
            },
        )
    };
    let full_decode = WicJpegExporter::new(
        disk.clone(),
        Arc::new(Decoder::default()),
        smaller,
        Box::new(|_: &str| None),
    )
    .with_encoder(Box::new(
        |_: Arc<PixelBuffer>, _: &ExportOptions, _: &ExportExif, _: &CancelToken| jpeg_content(),
    ))
    .with_renderer(record(&seen));
    let (ordinary, _) = exporter(disk, Arc::default());
    let ordinary = ordinary.with_renderer(record(&seen));

    run(&ordinary, &request(SOURCE)).expect("jpeg export");
    run(&full_decode, &request(raw)).expect("raw export");

    assert_eq!(*lock(&seen), [RenderScale::FULL, RenderScale::of((16, 8), (64, 32))]);
}

#[test]
fn a_degraded_decode_is_refused() {
    let disk = disk();
    let decoder = Arc::new(Decoder {
        degraded: true,
        ..Decoder::default()
    });
    let (exporter, _) = exporter(disk.clone(), decoder);

    assert_eq!(run(&exporter, &request(SOURCE)), Err(ExportFailure::ReducedOnly));
    assert_eq!(disk.all_files(), vec![PathBuf::from(SOURCE)]);
}

#[test]
fn a_missing_source_reports_photo_missing() {
    let (exporter, _) = exporter(Arc::new(FakeFileSystem::new()), Arc::default());

    assert_eq!(run(&exporter, &request(SOURCE)), Err(ExportFailure::PhotoMissing));
}

#[test]
fn a_raw_uses_the_full_decode_when_it_is_offered() {
    let raw = r"C:\photos\b.cr3";
    let disk = disk();
    disk.add_file(raw, b"raw");
    let decoder = Arc::new(Decoder::default());
    let full: FullRawDecode = Box::new(|_: &str, _: &CancelToken| {
        Some(picture(32, 16, false).map_err(|error| ExportFailure::Decode(error.to_string())))
    });
    let exporter = WicJpegExporter::new(disk, decoder.clone(), full, Box::new(|_: &str| None)).with_encoder(Box::new(
        |_: Arc<PixelBuffer>, _: &ExportOptions, _: &ExportExif, _: &CancelToken| jpeg_content(),
    ));

    let exported = run(&exporter, &request(raw)).expect("export");

    assert_eq!((exported.width, exported.height), (32, 16));
    assert!(!exported.preview_only);
    assert_eq!(*lock(&decoder.calls), 0);
}

#[test]
fn a_raw_without_the_full_decode_is_reported_as_preview_only() {
    let raw = r"C:\photos\b.cr3";
    let disk = disk();
    disk.add_file(raw, b"raw");
    // The fake decoder does not mark its picture as downscaled, like a RAW without a declared sensor size.
    let (exporter, _) = exporter(disk, Arc::default());

    assert!(run(&exporter, &request(raw)).expect("raw export").preview_only);
    assert!(!run(&exporter, &request(SOURCE)).expect("jpeg export").preview_only);
}

#[test]
fn an_edited_export_holds_one_full_size_buffer_when_it_is_encoded() {
    let decoder = Arc::new(Decoder::default());
    let watched = Arc::clone(&decoder);
    let seen = Arc::new(Mutex::new(Vec::new()));
    let record = Arc::clone(&seen);
    let exporter = WicJpegExporter::new(
        disk(),
        decoder,
        Box::new(|_: &str, _: &CancelToken| None),
        Box::new(|_: &str| None),
    )
    .with_encoder(Box::new(
        move |pixels: Arc<PixelBuffer>, _: &ExportOptions, _: &ExportExif, _: &CancelToken| {
            let is_the_decoded_one = pixels.id() == *lock(&watched.decoded_id);
            let decoded_alive = lock(&watched.decoded).upgrade().is_some();
            lock(&record).push((is_the_decoded_one, decoded_alive));
            jpeg_content()
        },
    ));
    let mut toned = request(SOURCE);
    toned.edit.tone = ToneRecipe {
        exposure: 100,
        ..ToneRecipe::default()
    };
    let mut cropped = request(SOURCE);
    cropped.edit.crop = Some(CropRecipe {
        size: 500,
        ..CropRecipe::default()
    });

    run(&exporter, &toned).expect("toned export");
    run(&exporter, &cropped).expect("cropped export");
    run(&exporter, &request(SOURCE)).expect("neutral export");

    // A tone is painted over the decoded buffer (its first `Arc` is given up), a crop replaces it, and a neutral export
    // encodes it as it is.
    assert_eq!(*lock(&seen), [(true, false), (false, false), (true, true)]);
}

#[test]
fn the_source_bytes_are_released_before_the_render() {
    let handed = Arc::new(Mutex::new(None::<Weak<[u8]>>));
    let keep = Arc::clone(&handed);
    let alive = Arc::new(Mutex::new(Vec::new()));
    let in_render = Arc::clone(&alive);
    let in_encode = Arc::clone(&alive);
    let watched_by_render = Arc::clone(&handed);
    let watched_by_encode = Arc::clone(&handed);
    let exporter = WicJpegExporter::new(
        disk(),
        Arc::new(Decoder::default()),
        Box::new(|_: &str, _: &CancelToken| None),
        Box::new(move |_: &str| {
            let bytes: SourceBytes = Arc::from(b"original".to_vec());
            *lock(&keep) = Some(Arc::downgrade(&bytes));
            Some(bytes)
        }),
    )
    .with_renderer(Box::new(
        move |pixels: Arc<PixelBuffer>, look: &Look, scale: RenderScale, cancel: &CancelToken| {
            let state = lock(&watched_by_render).as_ref().map(|bytes| bytes.upgrade().is_some());
            lock(&in_render).push(state);
            render_look_owned(pixels, look, scale, cancel)
        },
    ))
    .with_encoder(Box::new(
        move |_: Arc<PixelBuffer>, _: &ExportOptions, _: &ExportExif, _: &CancelToken| {
            let state = lock(&watched_by_encode).as_ref().map(|bytes| bytes.upgrade().is_some());
            lock(&in_encode).push(state);
            jpeg_content()
        },
    ));

    run(&exporter, &request(SOURCE)).expect("export");

    // Handed out, and gone at both steps.
    assert_eq!(*lock(&alive), [Some(false), Some(false)]);
}

#[test]
#[ignore = "native: needs WIC"]
fn export_resizes_to_the_longest_side_and_survives_damaged_exif() {
    let disk = disk();
    let exporter = WicJpegExporter::new(
        disk.clone(),
        Arc::new(Decoder::default()),
        Box::new(|_: &str, _: &CancelToken| None),
        Box::new(|_: &str| None),
    );
    let mut small = request(SOURCE);
    small.options.longest_side = Some(8);

    let exported = run(&exporter, &small).expect("export");

    assert_eq!((exported.width, exported.height), (8, 4));
    assert!(read(&disk, FIRST).starts_with(&[0xFF, 0xD8]));
}

fn exposed(exposure: i32) -> ExportEdit {
    ExportEdit {
        tone: ToneRecipe {
            exposure,
            ..ToneRecipe::default()
        },
        ..Look::default()
    }
}

/// The request of the version `id`, made for the file that holds `content`.
fn of_version(id: u64, content: &[u8], edit: ExportEdit) -> ExportRequest {
    let picture = identify(&mut std::io::Cursor::new(content))
        .expect("identity")
        .fingerprint;
    ExportRequest {
        edit,
        version: Some(ExportVersion { id, picture }),
        ..request(SOURCE)
    }
}

/// The current edit and two versions; each only changes the tone, so a render into the shared picture would show.
fn versions() -> Vec<ExportRequest> {
    let current = ExportRequest {
        edit: exposed(100),
        ..request(SOURCE)
    };
    vec![
        current,
        of_version(2, b"original", exposed(-60)),
        of_version(3, b"original", exposed(40)),
    ]
}

/// What the screen shows of the textured picture for each request.
fn screens(requests: &[ExportRequest]) -> Vec<Vec<u8>> {
    let decoded = textured().expect("picture");
    requests
        .iter()
        .map(|request| {
            let image = render_platform_image(
                decoded.platform_image(),
                &request.edit,
                RenderScale::FULL,
                &CancelToken::new(),
            )
            .expect("render")
            .expect("an edited picture");
            image.as_pixels().expect("pixels").bytes().expect("bytes").to_vec()
        })
        .collect()
}

fn textured_decoder() -> Arc<Decoder> {
    Arc::new(Decoder {
        textured: true,
        ..Decoder::default()
    })
}

fn each(exporter: &WicJpegExporter, requests: &[ExportRequest]) -> Vec<Result<PathBuf, ExportFailure>> {
    exporter
        .export_each(requests, &CancelToken::new(), &|_| {})
        .into_iter()
        .map(|result| result.map(|exported| exported.path))
        .collect()
}

fn written(name: &str) -> Result<PathBuf, ExportFailure> {
    Ok(Path::new(FOLDER).join(name))
}

#[test]
fn versions_are_rendered_from_one_decode_as_the_screen_shows_them() {
    let disk = disk();
    let decoder = textured_decoder();
    let (exporter, encoded) = exporter(disk.clone(), decoder.clone());
    let requests = versions();

    let results = each(&exporter, &requests);

    assert_eq!(results, [written("a.jpg"), written("a v2.jpg"), written("a v3.jpg")]);
    assert_eq!(*lock(&encoded), screens(&requests));
    assert_eq!(*lock(&decoder.calls), 1);
    assert_eq!(read(&disk, SOURCE), b"original");
}

#[test]
fn without_memory_for_a_second_buffer_the_photo_is_decoded_again() {
    let decoder = textured_decoder();
    let (exporter, encoded) = exporter(disk(), decoder.clone());
    // A picture that something else still holds would have to be copied: there is no room for that.
    let exporter = exporter.with_renderer(Box::new(
        |pixels: Arc<PixelBuffer>, look: &Look, scale: RenderScale, cancel: &CancelToken| {
            if Arc::strong_count(&pixels) > 1 {
                return Err(PixelBufferError::OutOfMemory { byte_count: 1 }.into());
            }
            render_look_owned(pixels, look, scale, cancel)
        },
    ));
    let requests = versions();

    let results = each(&exporter, &requests);

    assert!(results.iter().all(Result::is_ok), "{results:?}");
    assert_eq!(*lock(&encoded), screens(&requests));
    // The first one is read a second time, then each of the others once.
    assert_eq!(*lock(&decoder.calls), 4);
}

#[test]
fn a_failing_version_does_not_stop_the_others() {
    let (exporter, _) = exporter(disk(), textured_decoder());
    let exporter = exporter.with_renderer(Box::new(
        |pixels: Arc<PixelBuffer>, look: &Look, scale: RenderScale, cancel: &CancelToken| {
            if look.tone.exposure == -60 {
                return Err(PixelBufferError::Disposed.into());
            }
            render_look_owned(pixels, look, scale, cancel)
        },
    ));

    let results = each(&exporter, &versions());

    assert!(matches!(results[1], Err(ExportFailure::Process(_))), "{results:?}");
    assert_eq!(results[0], written("a.jpg"));
    assert_eq!(results[2], written("a v3.jpg"));
}

#[test]
fn a_version_of_another_picture_writes_nothing() {
    let disk = disk();
    let (exporter, encoded) = exporter(disk.clone(), Arc::default());
    let requests = [request(SOURCE), of_version(2, b"the picture before", exposed(10))];

    let results = each(&exporter, &requests);

    assert_eq!(
        results,
        [Err(ExportFailure::OtherPicture), Err(ExportFailure::OtherPicture)]
    );
    assert_eq!(run(&exporter, &requests[1]), Err(ExportFailure::OtherPicture));
    assert!(lock(&encoded).is_empty());
    assert_eq!(disk.all_files(), vec![PathBuf::from(SOURCE)]);
}

#[test]
fn a_version_is_checked_against_the_file_not_the_bytes_in_ram() {
    let disk = disk();
    let exporter = WicJpegExporter::new(
        disk,
        Arc::new(Decoder::default()),
        Box::new(|_: &str, _: &CancelToken| None),
        Box::new(|_: &str| Some(SourceBytes::from(b"the picture before".to_vec()))),
    )
    .with_encoder(Box::new(
        |_: Arc<PixelBuffer>, _: &ExportOptions, _: &ExportExif, _: &CancelToken| jpeg_content(),
    ));

    let old = run(&exporter, &of_version(2, b"the picture before", exposed(10)));
    let new = run(&exporter, &of_version(2, b"original", exposed(10)));

    assert_eq!(old, Err(ExportFailure::OtherPicture));
    assert!(new.is_ok(), "{new:?}");
}

#[test]
fn an_existing_version_file_is_kept_and_the_next_name_is_used() {
    let disk = disk();
    disk.add_file(r"C:\photos\Export\a v2.jpg", b"keep");
    let (exporter, _) = exporter(disk.clone(), Arc::default());

    let results = each(&exporter, &[of_version(2, b"original", exposed(10))]);

    assert_eq!(results, [written("a v2 (2).jpg")]);
    assert_eq!(read(&disk, r"C:\photos\Export\a v2.jpg"), b"keep");
}

const RAW_SOURCE: &str = r"C:\photos\a.cr3";

/// The sensor data; `None`: the decode fails. The second value is what the file says about its lens profile.
struct Linear(Option<LinearImage>, ProfileState);

/// A 6 x 4 mid grey.
fn sensor_data() -> LinearImage {
    LinearImage {
        width: 6,
        height: 4,
        rgb: vec![32_768; 6 * 4 * 3],
        scale: 1.0,
    }
}

impl LinearRawDecoder for Linear {
    fn decode_linear(
        &self,
        _request: &DecodeRequest,
        _highlight: HighlightMode,
        _cancel: &CancelToken,
    ) -> Result<LinearImage, DecodeError> {
        self.0.clone().ok_or_else(|| DecodeError::InvalidData {
            message: "broken".to_owned(),
        })
    }

    fn lens_profile(&self, _request: &DecodeRequest, _width: i32, _height: i32) -> ProfileState {
        self.1.clone()
    }
}

fn from_sensor() -> ExportRequest {
    let mut request = request(RAW_SOURCE);
    request.edit = Look {
        raw: RawRecipe {
            source: 1,
            exposure: 50,
            ..RawRecipe::default()
        },
        ..Look::default()
    };
    request
}

#[test]
fn a_raw_from_sensor_data_is_exported_at_full_size_and_never_from_its_preview() {
    let disk = disk();
    disk.add_file(RAW_SOURCE, b"sensor");
    let preview = Arc::new(Decoder::default());
    let (exporter, encoded) = exporter(disk, Arc::clone(&preview));
    let exporter = exporter.with_linear(Arc::new(Linear(Some(sensor_data()), ProfileState::None)));
    let request = from_sensor();

    let exported = run(&exporter, &request).expect("export");

    assert_eq!((exported.width, exported.height, exported.preview_only), (6, 4, false));
    assert_eq!(exported.levels16, None);
    assert_eq!(*lock(&preview.calls), 0);
    let base = make_base(&sensor_data(), &request.edit.raw, i64::MAX).expect("base");
    assert_eq!(*lock(&encoded), [base.bytes().expect("bytes").to_vec()]);
}

/// 40 x 30 with every sample different.
fn sensor_gradient() -> LinearImage {
    LinearImage {
        width: 40,
        height: 30,
        rgb: (0..3_600u16).map(|at| at * 17).collect(),
        scale: 1.0,
    }
}

#[test]
fn a_16_bit_export_of_sensor_values_and_a_turn_writes_16_bit_samples() {
    let disk = disk();
    disk.add_file(RAW_SOURCE, b"sensor");
    let (exporter, encoded) = exporter(disk.clone(), Arc::default());
    let exporter = exporter.with_linear(Arc::new(Linear(Some(sensor_gradient()), ProfileState::None)));
    let (exporter, drawn) = with_raster(exporter, false);
    let mut request = marked(from_sensor());
    request.edit.geometry.turns = 1;
    request.options.format = ExportFormat::Tiff16;
    request.options.longest_side = Some(20);

    let exported = run(&exporter, &request).expect("export");

    assert_eq!(
        (exported.width, exported.height, exported.levels16),
        (15, 20, Some(true))
    );
    let mark = request.options.watermark.as_deref().expect("mark");
    assert_eq!(*lock(&drawn), [(mark.clone(), 15, 20)]);
    let developed = make_base16(sensor_gradient(), &request.edit).expect("picture");
    let mut expected = reduce_rgb16(&developed, 15, 20).expect("reduced");
    let mut white = PixelBuffer::allocate(1, 1, PixelLayout::Pbgra32).expect("allocate");
    white.bytes_mut().expect("bytes").fill(u8::MAX);
    stamp16(&mut expected, &white, mark).expect("stamp");
    let file = read(&disk, r"C:\photos\Export\a.tif");
    let samples: Vec<u16> = file[file.len() - 15 * 20 * 6..]
        .chunks_exact(2)
        .map(|bytes| u16::from_le_bytes([bytes[0], bytes[1]]))
        .collect();
    assert_eq!(samples, expected.data());
    // Not 8-bit levels in 16 bits.
    assert!(samples.iter().any(|sample| sample % 257 != 0));
    // The 16-bit writers, not the encoder of the 8-bit picture.
    assert!(lock(&encoded).is_empty());
}

#[test]
fn a_16_bit_version_is_checked_against_the_file_not_the_bytes_in_ram() {
    let disk = disk();
    disk.add_file(RAW_SOURCE, b"sensor");
    let exporter = WicJpegExporter::new(
        disk.clone(),
        Arc::new(Decoder::default()),
        Box::new(|_: &str, _: &CancelToken| None),
        Box::new(|_: &str| Some(SourceBytes::from(b"the picture before".to_vec()))),
    )
    .with_linear(Arc::new(Linear(Some(sensor_data()), ProfileState::None)));
    let version_of = |content: &[u8]| {
        let mut request = from_sensor();
        request.options.format = ExportFormat::Tiff16;
        request.version = of_version(2, content, ExportEdit::default()).version;
        request
    };

    let old = run(&exporter, &version_of(b"the picture before"));

    assert_eq!(old, Err(ExportFailure::OtherPicture));
    let mut files = disk.all_files();
    files.sort();
    assert_eq!(files, [PathBuf::from(RAW_SOURCE), PathBuf::from(SOURCE)]);

    let new = run(&exporter, &version_of(b"sensor")).expect("export");

    assert_eq!(new.levels16, Some(true));
}

#[test]
fn a_16_bit_export_with_more_than_sensor_values_keeps_8_bit_levels() {
    let disk = disk();
    disk.add_file(RAW_SOURCE, b"sensor");
    let (exporter, encoded) = exporter(disk, Arc::default());
    let exporter = exporter.with_linear(Arc::new(Linear(Some(sensor_data()), ProfileState::None)));
    let mut request = from_sensor();
    request.edit.lens = LensRecipe {
        distortion: 10,
        ..LensRecipe::default()
    };
    request.options.format = ExportFormat::Tiff16;

    let exported = run(&exporter, &request).expect("export");

    assert_eq!(exported.levels16, Some(false));
    assert_eq!(lock(&encoded).len(), 1);
}

#[test]
fn a_raw_whose_sensor_data_cannot_be_decoded_is_not_exported() {
    let disk = disk();
    disk.add_file(RAW_SOURCE, b"sensor");
    let preview = Arc::new(Decoder::default());
    let (without, encoded_without) = exporter(disk.clone(), Arc::clone(&preview));
    let (failing, encoded_failing) = exporter(disk, Arc::clone(&preview));
    let failing = failing.with_linear(Arc::new(Linear(None, ProfileState::None)));

    assert!(matches!(run(&without, &from_sensor()), Err(ExportFailure::Decode(_))));
    assert_eq!(
        run(&failing, &from_sensor()),
        Err(ExportFailure::Decode("broken".to_owned()))
    );

    assert_eq!(*lock(&preview.calls), 0);
    assert!(lock(&encoded_without).is_empty() && lock(&encoded_failing).is_empty());
}

#[test]
fn spots_masks_and_lens_values_are_exported_on_the_sensor_picture() {
    // Columns of changing grey, so that a copied spot shows.
    let sensor = LinearImage {
        width: 640,
        height: 320,
        rgb: (0..320)
            .flat_map(|_| (0..640_u16).flat_map(|x| [5_000 + (x % 64) * 800; 3]))
            .collect(),
        scale: 1.0,
    };
    let mask = Mask {
        on: true,
        invert: false,
        shape: Shape::Linear {
            from: Point { x: 50_000, y: 0 },
            to: Point { x: 50_000, y: 60_000 },
        },
        range: None,
        tone: MaskTone {
            exposure: 100,
            ..MaskTone::default()
        },
    };
    let spot = Spot {
        mode: SpotMode::Clone,
        target: Point { x: 25_000, y: 50_000 },
        source: Point { x: 72_000, y: 50_000 },
        radius: 3_000,
        feather: 25,
        opacity: 100,
    };
    let recipe = EditRecipe {
        lens: LensRecipe {
            distortion: 40,
            falloff: 30,
            ..LensRecipe::default()
        },
        raw: RawRecipe {
            source: 1,
            exposure: 50,
            ..RawRecipe::default()
        },
        locals: Some(Arc::new(Locals {
            masks: vec![Arc::new(mask)],
            spots: vec![spot],
            removals: Vec::new(),
        })),
        ..EditRecipe::default()
    };
    let disk = disk();
    disk.add_file(RAW_SOURCE, b"sensor");
    let preview = Arc::new(Decoder::default());
    let (exporter, encoded) = exporter(disk, Arc::clone(&preview));
    let exporter = exporter.with_linear(Arc::new(Linear(Some(sensor.clone()), ProfileState::None)));
    let mut request = request(RAW_SOURCE);
    request.edit = Look::of(&recipe);

    let exported = run(&exporter, &request).expect("export");

    assert_eq!((exported.width, exported.height), (640, 320));
    assert_eq!(*lock(&preview.calls), 0);
    let base = make_base(&sensor, &recipe.raw, i64::MAX).expect("base");
    let whole = render_look(&base, &request.edit).expect("render").expect("edited");
    let without_spot = render_look(&base, &request.edit.without_spots())
        .expect("render")
        .expect("edited");
    let encoded = lock(&encoded);
    assert!(
        encoded[0] == whole.bytes().expect("bytes"),
        "every edit is in the export"
    );
    assert!(encoded[0] != without_spot.bytes().expect("bytes"), "the spot too");
}

#[test]
fn an_export_applies_the_lens_profile_as_the_screen_does_and_refuses_without_it() {
    // Columns of changing grey, so that a bent picture shows.
    let sensor = LinearImage {
        width: 64,
        height: 48,
        rgb: (0..64 * 48)
            .flat_map(|at: u32| {
                let value = u16::try_from((at % 64) * 1000).expect("sample");
                [value; 3]
            })
            .collect(),
        scale: 1.0,
    };
    let profile = Arc::new(LensProfile {
        warp: Some([[1.0, -0.1, 0.0, 0.0]; 3]),
        vignette: Some([0.3, 0.0, 0.0, 0.0, 0.0]),
        vignette_after_warp: true,
    });
    let disk = disk();
    disk.add_file(RAW_SOURCE, b"sensor");
    let (with, encoded) = exporter(disk.clone(), Arc::new(Decoder::default()));
    let with = with.with_linear(Arc::new(Linear(
        Some(sensor.clone()),
        ProfileState::Usable(Arc::clone(&profile)),
    )));
    let mut request = from_sensor();
    request.edit.raw.profile = 1;

    run(&with, &request).expect("export");

    let base = make_base(&sensor, &request.edit.raw, i64::MAX).expect("base");
    let look = Look {
        profile: Some(profile),
        ..request.edit.clone()
    };
    let screen = render_look(&base, &look).expect("render").expect("a new picture");
    assert_eq!(*lock(&encoded), [screen.bytes().expect("bytes").to_vec()]);
    assert_ne!(screen.bytes().expect("bytes"), base.bytes().expect("bytes"));

    for (state, expected) in [
        (ProfileState::None, None),
        (
            ProfileState::Refused(ProfileRefusal::Damaged),
            Some(ProfileRefusal::Damaged),
        ),
    ] {
        let (without, encoded) = exporter(disk.clone(), Arc::new(Decoder::default()));
        let without = without.with_linear(Arc::new(Linear(Some(sensor.clone()), state)));

        assert_eq!(run(&without, &request), Err(ExportFailure::LensProfile(expected)));
        assert!(lock(&encoded).is_empty());
    }
}

/// One camera and one 50 mm lens with barrel distortion.
const LENS_DATABASE: &str = r#"<lensdatabase version="2">
    <mount><name>Acme A</name></mount>
    <camera><maker>Acme</maker><model>Acme One</model><mount>Acme A</mount><cropfactor>1.5</cropfactor></camera>
    <lens>
        <maker>Acme</maker><model>Acme 50mm f/2</model><mount>Acme A</mount><cropfactor>1.5</cropfactor>
        <calibration><distortion model="poly3" focal="50" k1="-0.02"/></calibration>
    </lens>
</lensdatabase>"#;

/// Every file is a photo of that camera with the named lens; the reads are counted.
struct LensExif(&'static str, Mutex<usize>);

impl ExifReader for LensExif {
    fn read_exif(&self, _path: &str, _priority: SourceReadPriority) -> ExifRead {
        *lock(&self.1) += 1;
        ExifRead::Found(ExifSummary {
            camera_make: Some("Acme".to_owned()),
            camera_model: Some("Acme One".to_owned()),
            lens_model: Some(self.0.to_owned()),
            focal_length: Some(ExifRational::new(50, 1)),
            ..ExifSummary::default()
        })
    }
}

fn lens_answers(folder: &Path, disk: &Arc<FakeFileSystem>, exif: &Arc<LensExif>) -> Arc<LensAnswers> {
    Arc::new(LensAnswers::new(LensBackend {
        store: Arc::new(LensStore::new(folder.to_path_buf())),
        exif: Arc::clone(exif) as Arc<dyn ExifReader>,
        file_system: Arc::clone(disk) as Arc<dyn FileSystem>,
        log: Arc::new(NullLog),
    }))
}

#[test]
fn an_export_corrects_by_the_lens_database_as_the_screen_does_and_refuses_without_an_answer() {
    const PHOTO: &str = r"C:\photos\a.tif";
    let root = TempRoot::new("export-lens");
    std::fs::write(root.join("small.xml"), LENS_DATABASE).expect("write");
    let disk = disk();
    disk.add_file(PHOTO, b"tiff");
    let textured_decoder = || {
        Arc::new(Decoder {
            textured: true,
            ..Decoder::default()
        })
    };
    let mut plain = request(PHOTO);
    plain.edit.tone.exposure = 20;
    let mut corrected = plain.clone();
    corrected.edit.lens.database = 1;

    let exif = Arc::new(LensExif("Acme 50mm f/2", Mutex::new(0)));
    let lens = lens_answers(root.path(), &disk, &exif);
    let (with, encoded) = exporter(disk.clone(), textured_decoder());
    let with = with.with_lens(Arc::clone(&lens));

    run(&with, &plain).expect("export");
    assert_eq!(*lock(&exif.1), 0, "a photo with the switch off is not asked about");
    run(&with, &corrected).expect("export");

    let decoded = textured().expect("decoded");
    let PlatformImage::Pixels(pixels) = decoded.platform_image() else {
        panic!("pixels");
    };
    let screen = Look {
        database: lens.read(PHOTO, None).profile(),
        ..corrected.edit.clone()
    };
    let screen = render_look(pixels, &screen).expect("render").expect("a new picture");
    let encoded = lock(&encoded);
    assert_eq!(encoded[1], screen.bytes().expect("bytes"));
    assert_ne!(encoded[1], encoded[0]);

    let unknown = Arc::new(LensExif("Zeta 35mm", Mutex::new(0)));
    let refusing = [
        (None, LensRefusal::NotInstalled),
        (
            Some(lens_answers(&root.join("gone"), &disk, &exif)),
            LensRefusal::NotInstalled,
        ),
        (
            Some(lens_answers(root.path(), &disk, &unknown)),
            LensRefusal::UnknownLens,
        ),
    ];
    for (answers, expected) in refusing {
        let (without, encoded) = exporter(disk.clone(), textured_decoder());
        let without = match answers {
            Some(answers) => without.with_lens(answers),
            None => without,
        };

        // One file without the answer does not stop the other of the same photo.
        let results = without.export_each(&[corrected.clone(), plain.clone()], &CancelToken::new(), &|_| {});

        assert_eq!(results[0], Err(ExportFailure::LensDatabase(expected)), "{results:?}");
        assert!(results[1].is_ok(), "{results:?}");
        assert_eq!(lock(&encoded).len(), 1);
    }
}

/// What the fake raster was asked to draw: the mark and the size of the picture.
type Drawn = Arc<Mutex<Vec<(Watermark, i32, i32)>>>;

/// Gives one white pixel for every watermark, or refuses.
struct Raster {
    refuses: bool,
    calls: Drawn,
}

impl WatermarkRaster for Raster {
    fn raster(&self, mark: &Watermark, width: i32, height: i32) -> Result<PixelBuffer, String> {
        lock(&self.calls).push((mark.clone(), width, height));
        if self.refuses {
            return Err("no picture".to_owned());
        }
        let mut pixel = PixelBuffer::allocate(1, 1, PixelLayout::Pbgra32).expect("allocate");
        pixel.bytes_mut().expect("bytes").fill(u8::MAX);
        Ok(pixel)
    }
}

/// The request with a watermark in the bottom right corner at 60 percent.
fn marked(mut request: ExportRequest) -> ExportRequest {
    request.options.watermark = Some(Arc::new(Watermark {
        source: WatermarkSource::Image {
            path: r"C:\logos\me.png".to_owned(),
        },
        anchor: WatermarkAnchor::BottomRight,
        size: 20,
        opacity: 60,
        margin: 3,
    }));
    request
}

/// The flat grey picture with the mark of [`marked`] on it once: white at 60 percent over 100 is 193.
fn marked_once(bytes: &[u8]) {
    let (rest, last) = bytes.split_at(bytes.len() - 4);
    assert_eq!(last, [193, 193, 193, GREY]);
    assert!(rest.iter().all(|&byte| byte == GREY));
}

/// [`exporter`] with a fake raster that records its calls.
fn with_raster(exporter: WicJpegExporter, refuses: bool) -> (WicJpegExporter, Drawn) {
    let calls = Drawn::default();
    let raster = Raster {
        refuses,
        calls: Arc::clone(&calls),
    };
    (exporter.with_raster(Box::new(raster)), calls)
}

#[test]
fn a_watermark_leaves_the_decoded_picture_unchanged() {
    let disk = disk();
    disk.add_file(RAW_SOURCE, b"original");
    let decoded = picture(16, 8, false).expect("picture");
    let held = Arc::clone(&decoded);
    // A RAW with the full decode on: its picture comes from the closure, which keeps holding it, like a cache.
    let full: FullRawDecode = Box::new(move |_: &str, _: &CancelToken| Some(Ok(Arc::clone(&held))));
    let encoded = Encoded::default();
    let seen = Arc::clone(&encoded);
    let exporter = WicJpegExporter::new(disk, Arc::new(Decoder::default()), full, Box::new(|_: &str| None))
        .with_encoder(Box::new(
            move |pixels: Arc<PixelBuffer>, _: &ExportOptions, _: &ExportExif, _: &CancelToken| {
                lock(&seen).push(pixels.bytes().expect("bytes").to_vec());
                jpeg_content()
            },
        ));
    let (exporter, _) = with_raster(exporter, false);

    run(&exporter, &marked(request(RAW_SOURCE))).expect("export");

    marked_once(&lock(&encoded)[0]);
    let kept = decoded.platform_image().as_pixels().expect("pixels");
    assert!(kept.bytes().expect("bytes").iter().all(|&byte| byte == GREY));
}

#[test]
fn every_file_of_one_decode_is_marked_once_from_one_raster() {
    let decoder = Arc::new(Decoder::default());
    let (exporter, encoded) = exporter(disk(), decoder.clone());
    let (exporter, calls) = with_raster(exporter, false);
    let requests = [
        marked(request(SOURCE)),
        marked(of_version(2, b"original", ExportEdit::default())),
        marked(of_version(3, b"original", ExportEdit::default())),
    ];

    let results = each(&exporter, &requests);

    assert_eq!(results, [written("a.jpg"), written("a v2.jpg"), written("a v3.jpg")]);
    let encoded = lock(&encoded);
    assert_eq!(encoded.len(), 3);
    encoded.iter().for_each(|bytes| marked_once(bytes));
    assert_eq!(lock(&calls).len(), 1);
    assert_eq!(*lock(&decoder.calls), 1);
}

#[test]
fn another_size_or_another_mark_of_one_decode_is_drawn_anew() {
    let (exporter, _) = exporter(disk(), Arc::default());
    let (exporter, calls) = with_raster(exporter, false);
    // An edited file comes out smaller, like a crop.
    let exporter = exporter.with_renderer(Box::new(
        |pixels: Arc<PixelBuffer>, look: &Look, _: RenderScale, _: &CancelToken| {
            if look.tone.exposure == 0 {
                return Ok(pixels);
            }
            let mut small = PixelBuffer::allocate(8, 4, PixelLayout::Bgr32).expect("allocate");
            small.bytes_mut().expect("bytes").fill(GREY);
            Ok(Arc::new(small))
        },
    ));
    let mut requests = [
        marked(request(SOURCE)),
        marked(of_version(2, b"original", ExportEdit::default())),
        marked(of_version(3, b"original", exposed(100))),
    ];
    for request in &mut requests[1..] {
        Arc::make_mut(request.options.watermark.as_mut().expect("a mark")).opacity = 100;
    }

    let results = each(&exporter, &requests);

    assert_eq!(results, [written("a.jpg"), written("a v2.jpg"), written("a v3.jpg")]);
    let mark = |at: usize| requests[at].options.watermark.as_deref().expect("a mark").clone();
    assert_eq!(*lock(&calls), [(mark(0), 16, 8), (mark(1), 16, 8), (mark(2), 8, 4)]);
}

#[test]
#[ignore = "native: needs WIC"]
fn the_watermark_is_drawn_on_the_resized_picture() {
    let (exporter, encoded) = exporter(disk(), Arc::default());
    let (exporter, calls) = with_raster(exporter, false);
    let mut small = marked(request(SOURCE));
    small.options.longest_side = Some(8);

    run(&exporter, &small).expect("export");

    let mark = small.options.watermark.as_deref().expect("a mark").clone();
    assert_eq!(*lock(&calls), [(mark, 8, 4)]);
    let encoded = lock(&encoded);
    let bytes = &encoded[0];
    assert_eq!(bytes.len(), 8 * 4 * 4);
    // One white pixel at 60 percent in the corner, not scaled with the picture.
    assert_eq!(bytes[bytes.len() - 4..][..3], [193, 193, 193]);
    assert_eq!(bytes[..3], [GREY; 3]);
}

#[test]
fn without_a_watermark_nothing_is_drawn() {
    let (exporter, encoded) = exporter(disk(), Arc::default());
    let (exporter, calls) = with_raster(exporter, true);

    run(&exporter, &request(SOURCE)).expect("export");

    assert!(lock(&encoded)[0].iter().all(|&byte| byte == GREY));
    assert!(lock(&calls).is_empty());
}

#[test]
fn a_watermark_that_cannot_be_drawn_leaves_no_file_and_no_folder() {
    let disk = disk();
    let (refusing, encoded) = exporter(disk.clone(), Arc::default());
    let (refusing, _) = with_raster(refusing, true);

    let result = run(&refusing, &marked(request(SOURCE)));

    assert_eq!(result, Err(ExportFailure::Watermark("no picture".to_owned())));

    // Switched on with nothing to draw: refused before the raster is asked.
    let (empty, empty_encoded) = exporter(disk.clone(), Arc::default());
    let (empty, asked) = with_raster(empty, false);
    let mut blank = marked(request(SOURCE));
    Arc::make_mut(blank.options.watermark.as_mut().expect("a mark")).source =
        WatermarkSource::Image { path: String::new() };
    let result = run(&empty, &blank);
    assert!(matches!(result, Err(ExportFailure::Watermark(_))), "{result:?}");
    assert!(lock(&asked).is_empty());
    assert!(lock(&empty_encoded).is_empty());

    // The raster of the product: a picture that is missing or too large is refused before anything is decoded.
    let (product, product_encoded) = exporter(disk.clone(), Arc::default());
    let missing = run(&product, &marked(request(SOURCE)));
    assert!(matches!(missing, Err(ExportFailure::Watermark(_))), "{missing:?}");
    disk.add_file(r"C:\logos\me.png", &vec![0; 20 * 1024 * 1024 + 1]);
    let large = run(&product, &marked(request(SOURCE)));
    assert!(matches!(large, Err(ExportFailure::Watermark(_))), "{large:?}");

    assert!(lock(&encoded).is_empty());
    assert!(lock(&product_encoded).is_empty());
    assert!(!disk.directory_exists(Path::new(FOLDER)));
}

// ---- texts ------------------------------------------------------------------------------------------------------------

const PAIRED_RAW: &str = r"C:\photos\a.cr3";
const SIDECAR: &str = r"C:\photos\a.xmp";

fn xmp(attributes: &str, inside: &str) -> String {
    format!(
        "<x:xmpmeta xmlns:x=\"adobe:ns:meta/\"><rdf:RDF xmlns:rdf=\"http://www.w3.org/1999/02/22-rdf-syntax-ns#\">\
         <rdf:Description xmlns:xmp=\"http://ns.adobe.com/xap/1.0/\" xmlns:dc=\"http://purl.org/dc/elements/1.1/\" \
         xmlns:photoshop=\"http://ns.adobe.com/photoshop/1.0/\" {attributes}>{inside}</rdf:Description>\
         </rdf:RDF></x:xmpmeta>"
    )
}

fn xmp_rights(text: &str) -> String {
    format!("<dc:rights><rdf:Alt><rdf:li xml:lang=\"x-default\">{text}</rdf:li></rdf:Alt></dc:rights>")
}

/// SOI, `packet` as the XMP segment, EOI.
fn jpeg_with_xmp(packet: &str) -> Vec<u8> {
    let header = b"http://ns.adobe.com/xap/1.0/\0";
    let length = u16::try_from(2 + header.len() + packet.len()).expect("one segment");
    let mut jpeg = vec![0xFF, 0xD8, 0xFF, 0xE1];
    jpeg.extend_from_slice(&length.to_be_bytes());
    jpeg.extend_from_slice(header);
    jpeg.extend_from_slice(packet.as_bytes());
    jpeg.extend_from_slice(&[0xFF, 0xD9]);
    jpeg
}

/// The exporter of the product; a TIFF calls no WIC.
fn product(disk: &Arc<FakeFileSystem>) -> WicJpegExporter {
    WicJpegExporter::new(
        disk.clone(),
        Arc::new(Decoder::default()),
        Box::new(|_: &str, _: &CancelToken| None),
        Box::new(|_: &str| None),
    )
}

fn as_tiff(mut request: ExportRequest) -> ExportRequest {
    request.options.format = ExportFormat::Tiff8;
    request
}

/// The texts of tag 700 of the TIFF at `path`.
fn tiff_texts(disk: &FakeFileSystem, path: &Path) -> TextValues {
    let file = read(disk, path.to_str().expect("path"));
    let entry = (0..i32::from(tiff::read_u16(&file, 8, true)))
        .map(|index| 10 + index * 12)
        .find(|&entry| tiff::read_u16(&file, entry, true) == 700)
        .expect("XMP tag");
    let field_type = tiff::read_u16(&file, entry + 2, true);
    let count = tiff::read_u32(&file, entry + 4, true);
    let packet = tiff::try_get_value_span(&file, entry, field_type, count, true).expect("packet");
    read_text(packet).expect("parses")
}

fn copyright(text: &str) -> TextValues {
    let mut texts = TextValues::default();
    texts.values[TextField::Copyright.index()] = vec![text.to_owned()];
    texts
}

#[test]
fn a_rated_jpeg_of_a_pair_keeps_the_copyright_of_its_own_xmp_and_no_place() {
    let disk = Arc::new(FakeFileSystem::new());
    disk.add_file(
        SOURCE,
        &jpeg_with_xmp(&xmp("photoshop:City=\"Hue\"", &xmp_rights("(c) Inner"))),
    );
    disk.add_file(PAIRED_RAW, b"raw");
    disk.add_file(SIDECAR, xmp("xmp:Rating=\"4\"", "").as_bytes());

    let exported = run(&product(&disk), &as_tiff(request(SOURCE))).expect("export");

    assert_eq!(tiff_texts(&disk, &exported.path), copyright("(c) Inner"));
}

#[test]
fn a_raw_and_every_version_take_the_texts_of_the_sidecar() {
    let disk = disk();
    disk.add_file(PAIRED_RAW, b"raw");
    disk.add_file(SIDECAR, xmp("", &xmp_rights("(c) Side")).as_bytes());
    let exporter = product(&disk);

    let raw = run(&exporter, &as_tiff(request(PAIRED_RAW))).expect("RAW");
    assert_eq!(tiff_texts(&disk, &raw.path), copyright("(c) Side"));

    let requests = [
        as_tiff(request(SOURCE)),
        as_tiff(of_version(2, b"original", exposed(10))),
    ];
    for path in each(&exporter, &requests) {
        assert_eq!(tiff_texts(&disk, &path.expect("export")), copyright("(c) Side"));
    }
}

#[test]
fn a_broken_sidecar_fails_the_export_and_leaves_no_file() {
    let disk = disk();
    disk.add_file(PAIRED_RAW, b"raw");
    disk.add_file(SIDECAR, b"<x:xmpmeta");
    let before = disk.all_files();

    let result = run(&product(&disk), &as_tiff(request(SOURCE)));

    assert!(matches!(result, Err(ExportFailure::PhotoInfo(_))), "{result:?}");
    assert_eq!(disk.all_files(), before);
    assert!(!disk.directory_exists(Path::new(FOLDER)));
}

#[test]
fn a_photo_and_sidecar_removed_during_the_decode_keep_the_copyright() {
    let disk = disk();
    disk.add_file(PAIRED_RAW, b"raw");
    disk.add_file(SIDECAR, xmp("", &xmp_rights("(c) Side")).as_bytes());
    let decoder = Arc::new(Decoder {
        removes: Some((disk.clone(), &[SOURCE, SIDECAR])),
        ..Decoder::default()
    });
    let exporter = WicJpegExporter::new(
        disk.clone(),
        decoder,
        Box::new(|_: &str, _: &CancelToken| None),
        Box::new(|_: &str| None),
    );

    let exported = run(&exporter, &as_tiff(request(SOURCE))).expect("export");

    assert!(!disk.file_exists(Path::new(SIDECAR)));
    assert_eq!(tiff_texts(&disk, &exported.path), copyright("(c) Side"));
}

#[test]
fn a_photo_that_is_gone_is_not_exported_from_the_bytes_in_ram() {
    let disk = Arc::new(FakeFileSystem::new());
    let exporter = WicJpegExporter::new(
        disk.clone(),
        Arc::new(Decoder::default()),
        Box::new(|_: &str, _: &CancelToken| None),
        Box::new(|_: &str| Some(SourceBytes::from(b"original".as_slice()))),
    );

    let result = run(&exporter, &as_tiff(request(SOURCE)));

    assert_eq!(result, Err(ExportFailure::PhotoMissing));
    assert!(disk.all_files().is_empty());
}

/// A stored denoised picture of [`sensor_data`] with every sample 40 000, in a blob store under `folder`.
fn stored_noise(folder: &Path) -> BlobKey {
    let blobs = BlobStore::new(Arc::new(PhysicalFileSystem), folder.to_path_buf());
    let mut writer = BaseWriter::create(folder.join("picture.tmp"), 6, 4).expect("writer");
    writer.write_rows(&[40_000; 6 * 4 * 3]).expect("rows");
    let info = BaseInfo {
        scale: 1.0,
        highlight: HighlightMode::Blend,
        source: SourceMark::of(&sensor_data()),
    };
    writer.finish(&blobs, info).expect("stored")
}

fn with_noise(mut request: ExportRequest, base: BlobKey, strength: u8) -> ExportRequest {
    request.edit.noise = Some(Denoise { base, strength });
    request
}

/// An exporter of [`sensor_data`] that reads denoised pictures from `folder`; no engine and no model is there.
fn denoising(folder: &Path, data: LinearImage) -> (WicJpegExporter, Encoded) {
    let disk = disk();
    disk.add_file(RAW_SOURCE, b"sensor");
    let (exporter, encoded) = exporter(disk, Arc::default());
    let exporter = exporter
        .with_linear(Arc::new(Linear(Some(data), ProfileState::None)))
        .with_denoised(denoised_source(Arc::new(PhysicalFileSystem), folder.to_path_buf()));
    (exporter, encoded)
}

#[test]
fn an_export_reads_the_stored_denoised_picture_at_its_strength_every_time() {
    let root = TempRoot::new("export-noise");
    let key = stored_noise(root.path());
    let (exporter, encoded) = denoising(root.path(), sensor_data());
    let request = with_noise(from_sensor(), key, 50);

    run(&exporter, &request).expect("export");
    run(&exporter, &request).expect("export again");

    // Half way from 32 768 to 40 000, as the screen mixes it.
    let mixed = LinearImage {
        rgb: vec![36_384; 6 * 4 * 3],
        ..sensor_data()
    };
    let base = make_base(&mixed, &request.edit.raw, i64::MAX).expect("base");
    let expected = base.bytes().expect("bytes").to_vec();
    assert_eq!(*lock(&encoded), [expected.clone(), expected]);
}

#[test]
fn a_16_bit_export_holds_the_same_denoised_picture() {
    let root = TempRoot::new("export-noise-16");
    let key = stored_noise(root.path());
    let disk = disk();
    disk.add_file(RAW_SOURCE, b"sensor");
    let (exporter, encoded) = exporter(disk.clone(), Arc::default());
    let exporter = exporter
        .with_linear(Arc::new(Linear(Some(sensor_data()), ProfileState::None)))
        .with_denoised(denoised_source(Arc::new(PhysicalFileSystem), root.path().to_path_buf()));
    let mut request = with_noise(from_sensor(), key, 100);
    request.options.format = ExportFormat::Tiff16;

    let exported = run(&exporter, &request).expect("export");

    assert_eq!(exported.levels16, Some(true));
    assert!(lock(&encoded).is_empty());
    let mixed = LinearImage {
        rgb: vec![40_000; 6 * 4 * 3],
        ..sensor_data()
    };
    let expected = make_base16(mixed, &request.edit).expect("picture");
    let file = read(&disk, r"C:\photos\Export\a.tif");
    let samples: Vec<u16> = file[file.len() - 6 * 4 * 6..]
        .chunks_exact(2)
        .map(|bytes| u16::from_le_bytes([bytes[0], bytes[1]]))
        .collect();
    assert_eq!(samples, expected.data());
}

#[test]
fn a_photo_without_its_denoised_picture_is_refused_alone_in_a_batch() {
    let root = TempRoot::new("export-noise-missing");
    let key = stored_noise(root.path());
    let missing = BlobKey::parse(&"0".repeat(64)).expect("key");
    let (exporter, encoded) = denoising(root.path(), sensor_data());

    let lost = with_noise(from_sensor(), missing, 50);
    assert_eq!(run(&exporter, &lost), Err(ExportFailure::NoiseBase));
    assert!(lock(&encoded).is_empty());

    let results = each(&exporter, &[lost, with_noise(from_sensor(), key, 50)]);

    assert_eq!(results[0], Err(ExportFailure::NoiseBase));
    assert!(results[1].is_ok(), "{results:?}");
    assert_eq!(lock(&encoded).len(), 1);
}

#[test]
fn a_decode_of_another_size_than_the_denoised_picture_is_refused() {
    let root = TempRoot::new("export-noise-size");
    let key = stored_noise(root.path());
    let (exporter, encoded) = denoising(root.path(), sensor_gradient());

    let result = run(&exporter, &with_noise(from_sensor(), key, 50));

    assert_eq!(result, Err(ExportFailure::NoiseBase));
    assert!(lock(&encoded).is_empty());
}

#[test]
fn a_reduced_picture_of_a_raw_does_not_read_the_file_into_memory() {
    let disk = disk();
    disk.add_file(RAW_SOURCE, b"sensor");
    let files = Arc::new(HookFileSystem::new(Arc::clone(&disk)));
    let opened = Arc::new(Mutex::new(Vec::new()));
    let seen = Arc::clone(&opened);
    let hook: PathHook = Arc::new(move |path: &Path| {
        lock(&seen).push(path.to_path_buf());
        None
    });
    files.set_open_read_hook(Some(hook));
    let (exporter, _) = exporter(files, Arc::default());
    let exporter = exporter.with_linear(Arc::new(Linear(Some(sensor_data()), ProfileState::None)));
    let render = |photo: &str, edit: &ExportEdit| {
        lock(&opened).clear();
        exporter
            .render_reduced(photo, edit, 64, &CancelToken::new())
            .expect("render");
        lock(&opened).iter().filter(|path| *path == Path::new(photo)).count()
    };

    // The embedded preview, then the sensor data.
    assert_eq!(render(RAW_SOURCE, &ExportEdit::default()), 0);
    assert_eq!(render(RAW_SOURCE, &from_sensor().edit), 0);
    // A JPEG is read once, for its decoder.
    assert_eq!(render(SOURCE, &ExportEdit::default()), 1);
}

fn widths_and_heights(pictures: &[Arc<PixelBuffer>]) -> Vec<(i32, i32)> {
    pictures
        .iter()
        .map(|picture| (picture.width(), picture.height()))
        .collect()
}

#[test]
fn several_sizes_of_a_picture_come_from_one_decode() {
    let decoder = Arc::new(Decoder::default());
    let (exporter, _) = exporter(disk(), Arc::clone(&decoder));

    let rendered = exporter
        .render_sizes(SOURCE, &ExportEdit::default(), &[8, 4, 100], &CancelToken::new())
        .expect("render");

    assert_eq!(*lock(&decoder.calls), 1);
    assert_eq!(widths_and_heights(&rendered.pictures), [(8, 4), (4, 2), (16, 8)]);
    assert_eq!((rendered.full_width, rendered.full_height), (16, 8));
    assert!(!rendered.preview_only);
}

#[test]
fn a_reduced_raw_says_that_it_is_only_the_preview() {
    let disk = disk();
    disk.add_file(RAW_SOURCE, b"sensor");
    let (exporter, _) = exporter(disk, Arc::default());

    let rendered = exporter
        .render_reduced(RAW_SOURCE, &ExportEdit::default(), 8, &CancelToken::new())
        .expect("render");

    assert!(rendered.preview_only);
    assert_eq!((rendered.pixels.width(), rendered.pixels.height()), (8, 4));
    assert_eq!((rendered.full_width, rendered.full_height), (16, 8));
}

#[test]
fn a_page_picture_takes_the_held_look_before_the_saved_one() {
    let root = TempRoot::new("page-source");
    let photo = root.join("a.jpg");
    std::fs::write(&photo, b"original").expect("write the photo");
    let photo = photo.to_string_lossy().into_owned();
    let edits_file = root.join("edits.json");
    let fingerprint = identify(&mut std::io::Cursor::new(b"original"))
        .expect("identity")
        .fingerprint;
    let square = EditRecipe {
        crop: Some(CropRecipe {
            ratio_width: 1,
            ratio_height: 1,
            size: 1000,
            ..CropRecipe::default()
        }),
        ..EditRecipe::default()
    };
    EditStore::new(Arc::new(PhysicalFileSystem), edits_file.clone())
        .save(&photo, fingerprint, &square)
        .expect("save");
    let edits = StoreEditSource::new(Arc::new(PhysicalFileSystem), edits_file, Box::new(|_: &str| None)).read_only();
    let (exporter, _) = exporter(Arc::new(PhysicalFileSystem), Arc::default());
    let pages = PagePhotos::new(Arc::new(exporter), Arc::new(edits));
    let picture = |held: Option<EditLook>| -> PagePicture {
        let photo = PhotoToPrint {
            path: photo.clone(),
            held,
        };
        pages.picture(&photo, 100, &CancelToken::new()).expect("picture")
    };

    let saved = picture(None);
    assert_eq!((saved.original_width, saved.original_height), (8, 8));
    assert_eq!((saved.pixels.width(), saved.pixels.height()), (8, 8));

    let held = picture(Some(EditLook::default()));
    assert_eq!((held.original_width, held.original_height), (16, 8));
}

#[test]
fn a_page_picture_sees_an_edit_saved_after_an_earlier_picture() {
    let root = TempRoot::new("page-source-saved-later");
    let photo = root.join("a.jpg");
    std::fs::write(&photo, b"original").expect("write the photo");
    let photo = photo.to_string_lossy().into_owned();
    let edits_file = root.join("edits.json");
    let fingerprint = identify(&mut std::io::Cursor::new(b"original"))
        .expect("identity")
        .fingerprint;
    let edits = StoreEditSource::new(
        Arc::new(PhysicalFileSystem),
        edits_file.clone(),
        Box::new(|_: &str| None),
    )
    .read_only();
    let (exporter, _) = exporter(Arc::new(PhysicalFileSystem), Arc::default());
    let pages = PagePhotos::new(Arc::new(exporter), Arc::new(edits));
    let to_print = PhotoToPrint {
        path: photo.clone(),
        held: None,
    };
    let size = || {
        let picture = pages.picture(&to_print, 100, &CancelToken::new()).expect("picture");
        (picture.original_width, picture.original_height)
    };
    assert_eq!(size(), (16, 8));

    let square = EditRecipe {
        crop: Some(CropRecipe {
            ratio_width: 1,
            ratio_height: 1,
            size: 1000,
            ..CropRecipe::default()
        }),
        ..EditRecipe::default()
    };
    EditStore::new(Arc::new(PhysicalFileSystem), edits_file)
        .save(&photo, fingerprint, &square)
        .expect("save");

    assert_eq!(size(), (8, 8));
}

/// A decoder of [`sensor_gradient`] in the colours of the camera "Maker Model 1".
struct CameraLinear;

fn camera_tag() -> CameraTag {
    CameraTag {
        multipliers: [1.0; 3],
        make: "Maker".to_owned(),
        model: "Model 1".to_owned(),
    }
}

impl LinearRawDecoder for CameraLinear {
    fn decode_linear(
        &self,
        _request: &DecodeRequest,
        _highlight: HighlightMode,
        _cancel: &CancelToken,
    ) -> Result<LinearImage, DecodeError> {
        Ok(sensor_gradient())
    }

    fn decode_camera(
        &self,
        _request: &DecodeRequest,
        _highlight: HighlightMode,
        _cancel: &CancelToken,
    ) -> Result<(LinearImage, CameraTag), DecodeError> {
        Ok((sensor_gradient(), camera_tag()))
    }
}

/// A little-endian `.dcp` of the camera "Maker Model 1": XYZ to linear sRGB as its colour matrix, one stop darker.
fn darker_profile() -> Vec<u8> {
    let fraction = |value: f64| {
        let top = (value * 10_000_000.0).round() as i32;
        [top.to_le_bytes(), 10_000_000_i32.to_le_bytes()].concat()
    };
    let matrix: Vec<u8> = [
        3.240_454_2,
        -1.537_138_5,
        -0.498_531_4,
        -0.969_266_0,
        1.876_010_8,
        0.041_556_0,
        0.055_643_4,
        -0.204_025_9,
        1.057_225_2,
    ]
    .into_iter()
    .flat_map(fraction)
    .collect();
    let entries: [(u16, u16, u32, Vec<u8>); 4] = [
        (50708, 2, 14, b"Maker Model 1\0".to_vec()),
        (50721, 10, 9, matrix),
        (50778, 3, 1, 21_u32.to_le_bytes().to_vec()),
        (51109, 10, 1, fraction(-1.0)),
    ];
    let mut file = b"IIRC".to_vec();
    file.extend(8_u32.to_le_bytes());
    file.extend(4_u16.to_le_bytes());
    let mut data_at = 8 + 2 + 12 * 4 + 4_u32;
    let mut data = Vec::new();
    for (tag, field_type, count, value) in entries {
        file.extend(tag.to_le_bytes());
        file.extend(field_type.to_le_bytes());
        file.extend(count.to_le_bytes());
        if value.len() <= 4 {
            file.extend(value);
        } else {
            file.extend(data_at.to_le_bytes());
            data_at += u32::try_from(value.len()).expect("length");
            data.extend(value);
        }
    }
    file.extend([0; 4]);
    file.extend(data);
    file
}

/// An exporter of [`CameraLinear`] that reads the stored files from `folder`, and a request with `profile`.
fn profiled_export(folder: &Path, profile: BlobKey) -> (Arc<FakeFileSystem>, WicJpegExporter, Encoded, ExportRequest) {
    let disk = disk();
    disk.add_file(RAW_SOURCE, b"sensor");
    let (exporter, encoded) = exporter(disk.clone(), Arc::default());
    let exporter = exporter
        .with_linear(Arc::new(CameraLinear))
        .with_denoised(denoised_source(Arc::new(PhysicalFileSystem), folder.to_path_buf()));
    let mut request = from_sensor();
    request.edit.raw.camera_profile = Some(profile);
    (disk, exporter, encoded, request)
}

fn store_profile(folder: &Path) -> BlobKey {
    BlobStore::new(Arc::new(PhysicalFileSystem), folder.to_path_buf())
        .put_profile(&darker_profile())
        .expect("stored")
}

#[test]
fn an_8_bit_and_a_16_bit_export_develop_with_the_camera_profile() {
    let root = TempRoot::new("export-profile");
    let key = store_profile(root.path());
    let (disk, exporter, encoded, mut request) = profiled_export(root.path(), key);
    let profile = read_profile(&darker_profile()).expect("profile");

    run(&exporter, &request).expect("export");

    let base =
        make_profiled_base(&sensor_gradient(), &camera_tag(), &request.edit.raw, &profile, i64::MAX).expect("base");
    assert_eq!(*lock(&encoded), [base.bytes().expect("bytes").to_vec()]);
    let plain = make_base(&sensor_gradient(), &request.edit.raw, i64::MAX).expect("base");
    assert_ne!(base.bytes().expect("bytes"), plain.bytes().expect("bytes"));

    request.options.format = ExportFormat::Tiff16;
    let exported = run(&exporter, &request).expect("export");

    assert_eq!(exported.levels16, Some(true));
    let expected = make_profiled_base16(sensor_gradient(), &camera_tag(), &request.edit, &profile).expect("picture");
    let file = read(&disk, r"C:\photos\Export\a.tif");
    let samples: Vec<u16> = file[file.len() - 40 * 30 * 6..]
        .chunks_exact(2)
        .map(|bytes| u16::from_le_bytes([bytes[0], bytes[1]]))
        .collect();
    assert_eq!(samples, expected.data());
}

#[test]
fn an_export_whose_camera_profile_cannot_be_used_is_refused() {
    let root = TempRoot::new("export-profile-missing");
    let key = store_profile(root.path());
    let missing = BlobKey::parse(&"0".repeat(64)).expect("key");
    let (_, exporter, encoded, lost) = profiled_export(root.path(), missing);

    for format in [ExportFormat::Jpeg, ExportFormat::Tiff16] {
        let mut request = lost.clone();
        request.options.format = format;
        assert_eq!(
            run(&exporter, &request),
            Err(ExportFailure::CameraProfile(CAMERA_PROFILE_LOST.to_owned()))
        );
    }
    let mut noisy = lost;
    noisy.edit.raw.camera_profile = Some(key);
    noisy.edit.noise = Some(Denoise {
        base: missing,
        strength: 50,
    });
    assert_eq!(
        run(&exporter, &noisy),
        Err(ExportFailure::CameraProfile(CAMERA_PROFILE_WITH_NOISE.to_owned()))
    );
    assert!(lock(&encoded).is_empty());
}

#[test]
fn an_hdr_jpeg_develops_its_base_with_the_camera_profile() {
    let root = TempRoot::new("export-profile-hdr");
    let key = store_profile(root.path());
    let (_disk, exporter, encoded, mut request) = profiled_export(root.path(), key);
    // No sample is above white then, so only the base is encoded.
    request.edit.raw.exposure = 0;
    request.options.format = ExportFormat::JpegHdr;

    let exported = run(&exporter, &request).expect("export");

    assert_eq!(exported.notes, [ExportNote::NoHighlights]);
    let profile = read_profile(&darker_profile()).expect("profile");
    let base =
        make_profiled_base(&sensor_gradient(), &camera_tag(), &request.edit.raw, &profile, i64::MAX).expect("base");
    assert_eq!(*lock(&encoded), [base.bytes().expect("bytes").to_vec()]);
}

#[test]
fn a_chosen_folder_and_name_pattern_are_used_for_the_export() {
    let disk = disk();
    disk.add_dir(r"D:\out");
    let (exporter, _) = exporter(disk.clone(), Arc::default());
    let mut asked = request(SOURCE);
    asked.options.target = ExportTarget {
        name_pattern: Some("{date}_{n}_{name}".to_owned()),
        folder: Some(r"D:\out".to_owned()),
    };

    let exported = run(&exporter, &asked).expect("exported");

    let name = Path::new(SOURCE).file_stem().expect("stem").to_string_lossy();
    assert_eq!(
        exported.path,
        Path::new(r"D:\out").join(format!("no-date_001_{name}.jpg"))
    );
}

#[test]
fn an_unusable_target_is_refused_before_the_photo_is_decoded() {
    for (target, expected) in [
        (
            ExportTarget {
                folder: Some(r"E:\gone".to_owned()),
                ..ExportTarget::default()
            },
            ExportFailure::FolderUnavailable(r"E:\gone".to_owned()),
        ),
        (
            ExportTarget {
                name_pattern: Some("a/b".to_owned()),
                ..ExportTarget::default()
            },
            ExportFailure::NamePattern,
        ),
    ] {
        let disk = disk();
        let decoder = Arc::new(Decoder::default());
        let (exporter, _) = exporter(disk.clone(), Arc::clone(&decoder));
        let mut asked = request(SOURCE);
        asked.options.target = target;

        assert_eq!(run(&exporter, &asked), Err(expected.clone()));
        let each = exporter.export_each(&[asked.clone(), asked], &CancelToken::new(), &|_| {});
        assert_eq!(each, [Err(expected.clone()), Err(expected)]);
        assert_eq!(*lock(&decoder.calls), 0);
    }
}

/// The header reader of the app: the same answer for every file, and what it was asked.
struct Dates {
    taken: Option<DateTimeUtc>,
    asked: Mutex<Vec<String>>,
}

impl ExifReader for Dates {
    fn read_exif(&self, path: &str, _priority: SourceReadPriority) -> ExifRead {
        lock(&self.asked).push(path.to_owned());
        self.taken.map_or(ExifRead::Absent, |taken| {
            ExifRead::Found(ExifSummary {
                date_taken: Some(taken),
                ..ExifSummary::default()
            })
        })
    }
}

#[test]
fn the_date_of_a_file_without_an_export_exif_block_comes_from_the_header_reader() {
    // 2024-03-09 in ticks.
    let taken = DateTimeUtc::from_ticks(638_455_392_000_000_000);
    for (source, pattern, taken, name, asked) in [
        (r"C:\photos\a.heic", "{date}", taken, "2024-03-09.jpg", true),
        (r"C:\photos\a.heic", "{date}", None, "no-date.jpg", true),
        // No date is asked for, and a JPEG has nothing else to read.
        (r"C:\photos\a.heic", "{name}", taken, "a.jpg", false),
        (r"C:\photos\a.jpg", "{date}", taken, "no-date.jpg", false),
    ] {
        let disk = Arc::new(FakeFileSystem::new());
        disk.add_file(source, b"original");
        let dates = Arc::new(Dates {
            taken,
            asked: Mutex::default(),
        });
        let (exporter, _) = exporter(disk, Arc::default());
        let exporter = exporter.with_capture_dates(dates.clone());
        let mut wanted = request(source);
        wanted.options.target.name_pattern = Some(pattern.to_owned());

        let exported = run(&exporter, &wanted).expect("export");

        assert_eq!(exported.path, Path::new(FOLDER).join(name), "{source} {pattern}");
        assert_eq!(*lock(&dates.asked) == [source], asked, "{source} {pattern}");
    }
}

/// What the encoder was given of the XMP of one export.
fn xmp_of_export(disk: Arc<FakeFileSystem>, keywords_rating: bool) -> Result<String, ExportFailure> {
    let seen = Arc::new(Mutex::new(String::new()));
    let packet = Arc::clone(&seen);
    let exporter = WicJpegExporter::new(
        disk,
        Arc::new(Decoder::default()),
        Box::new(|_: &str, _: &CancelToken| None),
        Box::new(|_: &str| None),
    )
    .with_encoder(Box::new(
        move |_: Arc<PixelBuffer>, _: &ExportOptions, exif: &ExportExif, _: &CancelToken| {
            let bytes = exif.insert_into(&JPEG, 1, 1).expect("fits");
            *lock(&packet) = String::from_utf8_lossy(&bytes).into_owned();
            jpeg_content()
        },
    ));
    let mut wanted = request(SOURCE);
    wanted.options.keywords_rating = keywords_rating;
    run(&exporter, &wanted)?;
    let text = lock(&seen).clone();
    Ok(text)
}

#[test]
fn rating_label_and_keywords_are_in_the_file_only_when_asked_for() {
    let disk = disk();
    // A lone JPEG has no sidecar; the RAW beside it owns one.
    disk.add_file(r"C:\photos\a.nef", b"raw");
    let subject = "<dc:subject><rdf:Bag><rdf:li>Harbour</rdf:li></rdf:Bag></dc:subject>";
    disk.add_file(SIDECAR, xmp("xmp:Rating=\"4\" xmp:Label=\"Green\"", subject).as_bytes());

    let kept = xmp_of_export(disk.clone(), true).expect("export");
    for wanted in ["Rating=\"4\"", "Green", "Harbour"] {
        assert!(kept.contains(wanted), "{wanted}: {kept}");
    }
    let plain = xmp_of_export(disk, false).expect("export");
    for unwanted in ["Rating", "Green", "Harbour"] {
        assert!(!plain.contains(unwanted), "{unwanted}: {plain}");
    }
}

#[test]
fn keywords_that_cannot_be_read_refuse_only_an_export_that_asks_for_them() {
    let disk = disk();
    // A lone JPEG has no sidecar; the RAW beside it owns one.
    disk.add_file(r"C:\photos\a.nef", b"raw");
    disk.add_file(SIDECAR, xmp("", "<dc:subject>one</dc:subject>").as_bytes());

    let asked = xmp_of_export(disk.clone(), true);

    assert!(matches!(asked, Err(ExportFailure::PhotoInfo(_))), "{asked:?}");
    assert!(xmp_of_export(disk, false).is_ok());
}

#[test]
fn sharpening_changes_the_exported_pixels_only_when_chosen() {
    let pixels_of = |sharpening| {
        let decoder = Arc::new(Decoder {
            textured: true,
            ..Decoder::default()
        });
        let (exporter, encoded) = exporter(disk(), decoder);
        let mut wanted = request(SOURCE);
        wanted.options.sharpening = sharpening;
        let requests = [wanted.clone(), wanted];
        for result in exporter.export_each(&requests, &CancelToken::new(), &|_| {}) {
            result.expect("export");
        }
        let encoded = lock(&encoded).clone();
        // The picture the requests share is not sharpened twice.
        assert_eq!(encoded[0], encoded[1], "{sharpening:?}");
        encoded[0].clone()
    };
    let plain = pixels_of(Sharpening::None);
    let decoded = textured().expect("picture");
    let PlatformImage::Pixels(decoded) = decoded.platform_image() else {
        unreachable!("pixels");
    };
    assert_eq!(plain, decoded.bytes().expect("bytes"));
    for choice in [Sharpening::Screen, Sharpening::MattePaper, Sharpening::GlossyPaper] {
        assert_ne!(pixels_of(choice), plain, "{choice:?}");
    }
}

/// [`Linear`] of a file whose embedded JPEG gives a camera match of 1.66 EV.
struct Matching;

impl LinearRawDecoder for Matching {
    fn decode_linear(
        &self,
        _request: &DecodeRequest,
        _highlight: HighlightMode,
        _cancel: &CancelToken,
    ) -> Result<LinearImage, DecodeError> {
        Ok(sensor_data())
    }

    fn camera_exposure(&self, _request: &DecodeRequest, _image: &LinearImage) -> Option<i32> {
        Some(166)
    }
}

#[test]
fn an_unstored_camera_match_develops_the_base_and_reaches_the_render() {
    let disk = disk();
    disk.add_file(RAW_SOURCE, b"sensor");
    let (exporter, encoded) = exporter(disk, Arc::default());
    let seen = Arc::new(Mutex::new(Vec::new()));
    let rendered = Arc::clone(&seen);
    let exporter = exporter.with_linear(Arc::new(Matching)).with_renderer(Box::new(
        move |pixels: Arc<PixelBuffer>, look: &Look, _: RenderScale, _: &CancelToken| {
            lock(&rendered).push(look.raw.base_exposure);
            Ok(pixels)
        },
    ));
    let mut request = from_sensor();
    request.edit.raw.rendering = 1;
    assert_eq!(request.edit.raw.base_exposure, None);

    run(&exporter, &request).expect("export");
    exporter
        .render_reduced(RAW_SOURCE, &request.edit, 64, &CancelToken::new())
        .expect("render");

    assert_eq!(*lock(&seen), [Some(166), Some(166)]);
    let matched = RawRecipe {
        base_exposure: Some(166),
        ..request.edit.raw
    };
    let base = make_base(&sensor_data(), &matched, i64::MAX).expect("base");
    assert_eq!(*lock(&encoded), [base.bytes().expect("bytes").to_vec()]);
}
