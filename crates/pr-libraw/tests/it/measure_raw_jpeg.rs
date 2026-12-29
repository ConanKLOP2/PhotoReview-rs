//! How far the neutral base of a RAW developed from its sensor data is from the JPEG the camera embedded in the same
//! file: a measuring tool run by hand. It reads the photos, prints numbers and never writes a picture. Rust only.
//!
//! Needs `libraw.dll` next to the test exe and `native/x64/turbojpeg.dll`:
//!
//! ```text
//! PHOTOREVIEW_RS_MEASURE_RAW_DIR=<folder> cargo test -p pr-libraw --release --locked --test it -- measure_raw_jpeg::measure_neutral_base_against_the_camera_jpeg --ignored --nocapture
//! ```
//!
//! The base is the one the app makes with sensor development on and every value neutral ([`neutral_recipe`]); the JPEG is
//! the largest embedded preview, turned upright, as the app's RAW decoder gives it. The files are named by number and
//! extension only. Both pictures are read as sRGB (a camera set to Adobe RGB shifts the colour numbers), and both are
//! averaged in linear light over a grid of cells, after the base is cut at the centre to the shape of the JPEG, so that
//! a border or a lens correction of a few pixels does not decide the result.
//!
//! - `EV`: median over the cells of `log2(luminance of the JPEG / luminance of the base)`; positive = the JPEG is
//!   brighter. Cells near black or white in either picture are left out.
//! - `match`: the camera match the app measures ([`camera_exposure`]), in EV; `EV r1`, `white % r1`, `dE r1`: the same
//!   numbers for the base of rendering 1 with that match.
//! - `L*`: 5th, 50th and 95th percentile of the cells.
//! - `white %` / `black %`: pixels with a channel at 255 / with all channels at 0.
//! - `dE`: CIEDE2000 between the cells, median and 95th percentile.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;

use pr_core::sync::CancelToken;
use pr_imaging::decode_types::DecodeRequest;
use pr_imaging::decoder_traits::{DecodeError, ImageDecoder};
use pr_imaging::develop::camera_match::camera_exposure;
use pr_imaging::develop::raw_base::{RawRecipe, make_base};
use pr_imaging::memory_headroom::{MemoryInfo, MemoryInfoSource};
use pr_imaging::pixel_memory::PixelBufferImageCodec;
use pr_imaging::pixels::{PixelBuffer, PixelLayout};
use pr_imaging::raw_linear::{HighlightMode, LinearImage, LinearRawDecoder};
use pr_imaging_raw::decoder::RawDecoder;
use pr_imaging_raw::is_raw_extension;
use pr_libraw::decoder::{LibRawDecoder, MAX_QUEUED_PRELOAD_DECODES, NativeLibRaw};
use pr_libraw::full_decode_gate::FullDecodeGate;
use pr_test_support::TempRoot;
use pr_turbojpeg::decoder::{EnglishTurboJpegTexts, FineScaleError, NativeDecompressors, TurboJpegDecoder};
use pr_turbojpeg::native::TurboJpegLibrary;

use crate::support::{synthetic_native_ready, synthetic_strict};

const DIR_VAR: &str = "PHOTOREVIEW_RS_MEASURE_RAW_DIR";
/// Cells along the longer side of the compared area.
const GRID: usize = 96;
/// Cells outside this range of relative luminance, in either picture, say nothing about exposure.
const EV_RANGE: std::ops::RangeInclusive<f64> = 0.005..=0.9;

/// What the app develops a RAW with before any value is changed.
fn neutral_recipe() -> RawRecipe {
    RawRecipe {
        source: 1,
        ..RawRecipe::default()
    }
}

// ------------------------------------------------------------------------------------------------ numbers

fn srgb_to_linear(value: f64) -> f64 {
    if value <= 0.040_45 {
        value / 12.92
    } else {
        ((value + 0.055) / 1.055).powf(2.4)
    }
}

fn linear_to_srgb(value: f64) -> f64 {
    if value <= 0.003_130_8 {
        value * 12.92
    } else {
        1.055 * value.powf(1.0 / 2.4) - 0.055
    }
}

fn luminance([red, green, blue]: [f64; 3]) -> f64 {
    0.212_672_9 * red + 0.715_152_2 * green + 0.072_175 * blue
}

/// CIE Lab (D65) of linear sRGB, red first.
fn lab(rgb: [f64; 3]) -> [f64; 3] {
    let [red, green, blue] = rgb;
    let curve = |value: f64| {
        if value > 216.0 / 24389.0 {
            value.cbrt()
        } else {
            (24389.0 / 27.0 * value + 16.0) / 116.0
        }
    };
    let x = curve((0.412_456_4 * red + 0.357_576_1 * green + 0.180_437_5 * blue) / 0.950_47);
    let y = curve(luminance(rgb));
    let z = curve((0.019_333_9 * red + 0.119_192 * green + 0.950_304_1 * blue) / 1.088_83);
    [116.0 * y - 16.0, 500.0 * (x - y), 200.0 * (y - z)]
}

/// CIEDE2000 (Sharma, Wu, Dalal 2005), all weights 1.
fn delta_e_2000([l1, a1, b1]: [f64; 3], [l2, a2, b2]: [f64; 3]) -> f64 {
    let seventh = |chroma: f64| {
        let power = chroma.powi(7);
        (power / (power + 25f64.powi(7))).sqrt()
    };
    let mean_chroma = (a1.hypot(b1) + a2.hypot(b2)) / 2.0;
    let g = 0.5 * (1.0 - seventh(mean_chroma));
    let (a1, a2) = (a1 * (1.0 + g), a2 * (1.0 + g));
    let (c1, c2) = (a1.hypot(b1), a2.hypot(b2));
    let hue = |a: f64, b: f64| {
        if a == 0.0 && b == 0.0 {
            0.0
        } else {
            b.atan2(a).to_degrees().rem_euclid(360.0)
        }
    };
    let (h1, h2) = (hue(a1, b1), hue(a2, b2));
    let grey = c1 * c2 == 0.0;
    let delta_hue = match h2 - h1 {
        _ if grey => 0.0,
        d if d > 180.0 => d - 360.0,
        d if d < -180.0 => d + 360.0,
        d => d,
    };
    let delta_l = l2 - l1;
    let delta_c = c2 - c1;
    let delta_h = 2.0 * (c1 * c2).sqrt() * (delta_hue / 2.0).to_radians().sin();
    let l = (l1 + l2) / 2.0;
    let c = (c1 + c2) / 2.0;
    let h = if grey {
        h1 + h2
    } else if (h1 - h2).abs() <= 180.0 {
        (h1 + h2) / 2.0
    } else if h1 + h2 < 360.0 {
        (h1 + h2 + 360.0) / 2.0
    } else {
        (h1 + h2 - 360.0) / 2.0
    };
    let cos = |degrees: f64| degrees.to_radians().cos();
    let t = 1.0 - 0.17 * cos(h - 30.0) + 0.24 * cos(2.0 * h) + 0.32 * cos(3.0 * h + 6.0) - 0.2 * cos(4.0 * h - 63.0);
    let rotation = 30.0 * (-((h - 275.0) / 25.0).powi(2)).exp();
    let from_middle = (l - 50.0).powi(2);
    let sl = 1.0 + 0.015 * from_middle / (20.0 + from_middle).sqrt();
    let sc = 1.0 + 0.045 * c;
    let sh = 1.0 + 0.015 * c * t;
    let rt = -(2.0 * rotation).to_radians().sin() * 2.0 * seventh(c);
    let (l, c, h) = (delta_l / sl, delta_c / sc, delta_h / sh);
    (l * l + c * c + h * h + rt * c * h).max(0.0).sqrt()
}

/// The nearest-rank `share` (`0..=1`) of `values`; NaN when there are none.
fn percentile(values: &mut [f64], share: f64) -> f64 {
    if values.is_empty() {
        return f64::NAN;
    }
    values.sort_by(f64::total_cmp);
    let index = (share.clamp(0.0, 1.0) * (values.len() - 1) as f64).round() as usize;
    values[index.min(values.len() - 1)]
}

/// One picture seen through the grid.
struct Sampled {
    /// Mean linear light, red first; `None` for a cell no pixel falls into.
    cells: Vec<Option<[f64; 3]>>,
    white_percent: f64,
    black_percent: f64,
}

/// `picture` (`Bgr32`), cut at the centre to the shape `aspect` (width / height), averaged over `across` x `down` cells.
fn sample(picture: &PixelBuffer, aspect: f64, across: usize, down: usize) -> Sampled {
    assert!(matches!(picture.layout(), PixelLayout::Bgr32 | PixelLayout::Pbgra32));
    let width = usize::try_from(picture.width()).expect("width");
    let height = usize::try_from(picture.height()).expect("height");
    let kept_width = ((height as f64 * aspect).round() as usize).clamp(1, width);
    let kept_height = ((width as f64 / aspect).round() as usize).clamp(1, height);
    let (left, top) = ((width - kept_width) / 2, (height - kept_height) / 2);
    let levels: [f64; 256] = std::array::from_fn(|value| srgb_to_linear(value as f64 / 255.0));
    let mut sums = vec![([0.0f64; 3], 0u64); across * down];
    let (mut white, mut black) = (0u64, 0u64);
    for y in 0..kept_height {
        let row = picture
            .get_row(i32::try_from(top + y).expect("row number"))
            .expect("row");
        let line = y * down / kept_height;
        for (x, pixel) in row.chunks_exact(4).skip(left).take(kept_width).enumerate() {
            let [blue, green, red] = [pixel[0], pixel[1], pixel[2]];
            white += u64::from(blue.max(green).max(red) == u8::MAX);
            black += u64::from(blue.max(green).max(red) == 0);
            let (sum, count) = &mut sums[line * across + x * across / kept_width];
            for (total, value) in sum.iter_mut().zip([red, green, blue]) {
                *total += levels[usize::from(value)];
            }
            *count += 1;
        }
    }
    let pixels = (kept_width * kept_height) as f64;
    Sampled {
        cells: sums
            .into_iter()
            .map(|(sum, count)| (count > 0).then(|| sum.map(|total| total / count as f64)))
            .collect(),
        white_percent: white as f64 * 100.0 / pixels,
        black_percent: black as f64 * 100.0 / pixels,
    }
}

#[derive(Debug)]
struct Comparison {
    ev: f64,
    /// 5th, 50th and 95th percentile.
    base_l: [f64; 3],
    jpeg_l: [f64; 3],
    base_white: f64,
    jpeg_white: f64,
    base_black: f64,
    jpeg_black: f64,
    delta_median: f64,
    delta_p95: f64,
}

/// The numbers of the module doc. The JPEG gives the shape of the compared area.
fn compare(base: &PixelBuffer, jpeg: &PixelBuffer) -> Comparison {
    let aspect = f64::from(jpeg.width()) / f64::from(jpeg.height());
    let short = |ratio: f64| ((GRID as f64 * ratio).round() as usize).clamp(1, GRID);
    let (across, down) = if aspect >= 1.0 {
        (GRID, short(1.0 / aspect))
    } else {
        (short(aspect), GRID)
    };
    let base = sample(base, aspect, across, down);
    let jpeg = sample(jpeg, aspect, across, down);
    let (mut evs, mut base_l, mut jpeg_l, mut deltas) = (Vec::new(), Vec::new(), Vec::new(), Vec::new());
    for (one, other) in base.cells.iter().zip(&jpeg.cells) {
        let (Some(one), Some(other)) = (*one, *other) else {
            continue;
        };
        let (from, to) = (luminance(one), luminance(other));
        if EV_RANGE.contains(&from) && EV_RANGE.contains(&to) {
            evs.push((to / from).log2());
        }
        let (one, other) = (lab(one), lab(other));
        base_l.push(one[0]);
        jpeg_l.push(other[0]);
        deltas.push(delta_e_2000(one, other));
    }
    let spread = |values: &mut Vec<f64>| [0.05, 0.5, 0.95].map(|share| percentile(values, share));
    Comparison {
        ev: percentile(&mut evs, 0.5),
        base_l: spread(&mut base_l),
        jpeg_l: spread(&mut jpeg_l),
        base_white: base.white_percent,
        jpeg_white: jpeg.white_percent,
        base_black: base.black_percent,
        jpeg_black: jpeg.black_percent,
        delta_median: percentile(&mut deltas, 0.5),
        delta_p95: percentile(&mut deltas, 0.95),
    }
}

// ------------------------------------------------------------------------------------------------ decoding

struct Decoders {
    sensor: LibRawDecoder,
    camera: RawDecoder,
}

/// `None` (skip, or a failure in strict mode) without one of the two DLLs.
fn decoders() -> Option<Decoders> {
    if !synthetic_native_ready() {
        return None;
    }
    let library_path = pr_test_support::golden::repo_root()
        .join("native")
        .join("x64")
        .join("turbojpeg.dll");
    let library = match TurboJpegLibrary::load(&library_path) {
        Ok(library) => library,
        Err(error) => {
            assert!(
                !synthetic_strict(),
                "turbojpeg.dll is required in strict mode: {error:?}"
            );
            eprintln!("skipped native test: turbojpeg.dll unusable ({error:?})");
            return None;
        }
    };
    // Admission is not what is measured.
    let memory: Arc<dyn MemoryInfoSource> = Arc::new(|| MemoryInfo {
        total_available: 64 << 30,
        load: 0,
    });
    let sensor = LibRawDecoder::new(
        PixelBufferImageCodec::shared(),
        Arc::new(NativeLibRaw),
        Arc::clone(&memory),
    )
    .with_gate(FullDecodeGate::new(MAX_QUEUED_PRELOAD_DECODES))
    .with_shared_file_read();
    let jpeg = TurboJpegDecoder::new(
        PixelBufferImageCodec::shared(),
        Arc::new(
            |_: &PixelBuffer, _: i32, _: i32| -> Result<PixelBuffer, FineScaleError> {
                Err(FineScaleError::Failed(DecodeError::Other {
                    message: "a full-size preview decode unexpectedly required fine scaling".to_owned(),
                }))
            },
        ),
        memory,
        Arc::new(NativeDecompressors::with_library(library)),
        Arc::new(EnglishTurboJpegTexts),
    );
    Some(Decoders {
        sensor,
        camera: RawDecoder::new(Arc::new(jpeg)),
    })
}

fn sensor_data(decoders: &Decoders, path: &Path) -> Result<LinearImage, String> {
    decoders
        .sensor
        .decode_linear(&DecodeRequest::new(path, 0), HighlightMode::Blend, &CancelToken::new())
        .map_err(|error| format!("sensor decode: {error}"))
}

fn neutral_base(decoders: &Decoders, path: &Path) -> Result<PixelBuffer, String> {
    let linear = sensor_data(decoders, path)?;
    make_base(&linear, &neutral_recipe(), i64::MAX).map_err(|error| format!("base: {error}"))
}

/// The base of rendering 1 with the camera match `exposure`.
fn matched_base(linear: &LinearImage, exposure: i32) -> Result<PixelBuffer, String> {
    let recipe = RawRecipe {
        base_exposure: Some(exposure),
        ..RawRecipe::switched_on()
    };
    make_base(linear, &recipe, i64::MAX).map_err(|error| format!("base: {error}"))
}

/// The numbers of one RAW file.
struct Measured {
    base: PixelBuffer,
    jpeg_width: i32,
    jpeg_height: i32,
    neutral: Comparison,
    /// The camera match of the app, hundredths of an EV, and the numbers of rendering 1 with it.
    exposure: i32,
    matched: Comparison,
}

fn measure_file(decoders: &Decoders, path: &Path) -> Result<Measured, String> {
    let image = decoders
        .camera
        .decode(&DecodeRequest::new(path, 0))
        .map_err(|error| format!("camera JPEG: {error}"))?;
    if image.embedded_preview_size().is_none() {
        return Err("no embedded JPEG".to_owned());
    }
    let codec = PixelBufferImageCodec::shared();
    let lease = codec
        .to_pixels(image.platform_image())
        .map_err(|error| format!("camera JPEG pixels: {error}"))?;
    let jpeg = lease.pixels().ok_or("camera JPEG without pixels")?;
    let linear = sensor_data(decoders, path)?;
    let base = make_base(&linear, &neutral_recipe(), i64::MAX).map_err(|error| format!("base: {error}"))?;
    let exposure = camera_exposure(&linear, jpeg);
    Ok(Measured {
        neutral: compare(&base, jpeg),
        matched: compare(&matched_base(&linear, exposure)?, jpeg),
        jpeg_width: jpeg.width(),
        jpeg_height: jpeg.height(),
        exposure,
        base,
    })
}

fn raw_files(dir: &Path) -> Vec<PathBuf> {
    let mut paths: Vec<PathBuf> = std::fs::read_dir(dir)
        .expect("read the RAW folder")
        .map(|entry| entry.expect("entry of the RAW folder").path())
        .filter(|path| path.is_file() && is_raw_extension(path.to_str()))
        .collect();
    paths.sort();
    paths
}

#[test]
#[ignore = "manual: measurement run by hand, needs libraw.dll, turbojpeg.dll and a RAW folder"]
fn measure_neutral_base_against_the_camera_jpeg() {
    let Some(dir) = std::env::var_os(DIR_VAR) else {
        eprintln!("skipped: set {DIR_VAR}=<folder> to run the measurement");
        return;
    };
    let decoders = decoders().expect("libraw.dll and turbojpeg.dll are needed");
    let files = raw_files(Path::new(&dir));
    assert!(!files.is_empty(), "no RAW file in the folder of {DIR_VAR}");

    println!(
        "\n| file | base | JPEG | EV | L* base 5/50/95 | L* JPEG 5/50/95 | white % base/JPEG | black % base/JPEG | dE median | dE p95 | match | EV r1 | white % r1 | dE r1 |"
    );
    println!("| --- | --- | --- | ---: | --- | --- | --- | --- | ---: | ---: | ---: | ---: | ---: | ---: |");
    let (mut evs, mut deltas) = (Vec::new(), Vec::new());
    let (mut matched_evs, mut matched_deltas) = (Vec::new(), Vec::new());
    // One after the other: a full-size base and its sensor data are large.
    for (index, path) in files.iter().enumerate() {
        let extension = path
            .extension()
            .map(|extension| extension.to_string_lossy().to_ascii_lowercase())
            .unwrap_or_default();
        let label = format!("{} .{extension}", index + 1);
        match measure_file(&decoders, path) {
            Ok(Measured {
                base,
                jpeg_width,
                jpeg_height,
                neutral: c,
                exposure,
                matched,
            }) => {
                println!(
                    "| {label} | {}x{} | {jpeg_width}x{jpeg_height} | {:+.2} | {:.0}/{:.0}/{:.0} | {:.0}/{:.0}/{:.0} | {:.2}/{:.2} | {:.2}/{:.2} | {:.1} | {:.1} | {:+.2} | {:+.2} | {:.2} | {:.1} |",
                    base.width(),
                    base.height(),
                    c.ev,
                    c.base_l[0],
                    c.base_l[1],
                    c.base_l[2],
                    c.jpeg_l[0],
                    c.jpeg_l[1],
                    c.jpeg_l[2],
                    c.base_white,
                    c.jpeg_white,
                    c.base_black,
                    c.jpeg_black,
                    c.delta_median,
                    c.delta_p95,
                    f64::from(exposure) / 100.0,
                    matched.ev,
                    matched.base_white,
                    matched.delta_median,
                );
                matched_evs.extend(Some(matched.ev).filter(|ev| ev.is_finite()));
                matched_deltas.push(matched.delta_median);
                evs.extend(Some(c.ev).filter(|ev| ev.is_finite()));
                deltas.push(c.delta_median);
            }
            // The file name stays out of the output.
            Err(error) => {
                let error = error.replace(&path.display().to_string(), "<file>");
                println!("| {label} | failed: {error} |");
            }
        }
    }
    println!(
        "\nmedian of {} files: EV {:+.2}, dE {:.1}",
        deltas.len(),
        percentile(&mut evs, 0.5),
        percentile(&mut deltas, 0.5)
    );
    println!(
        "rendering 1: EV {:+.2}, dE {:.1}",
        percentile(&mut matched_evs, 0.5),
        percentile(&mut matched_deltas, 0.5)
    );
}

// ------------------------------------------------------------------------------------------------ checks of the tool

/// A picture of one grey.
fn grey_picture(width: i32, height: i32, value: u8) -> PixelBuffer {
    let mut picture = PixelBuffer::allocate(width, height, PixelLayout::Bgr32).expect("picture");
    for pixel in picture.bytes_mut().expect("bytes").chunks_exact_mut(4) {
        pixel.copy_from_slice(&[value, value, value, u8::MAX]);
    }
    picture
}

/// The sRGB grey `stops` brighter than the grey of `value`.
fn brighter(value: u8, stops: f64) -> u8 {
    let linear = srgb_to_linear(f64::from(value) / 255.0) * stops.exp2();
    (linear_to_srgb(linear.min(1.0)) * 255.0).round() as u8
}

fn centre_grey(picture: &PixelBuffer) -> u8 {
    let row = picture.get_row(picture.height() / 2).expect("row");
    row[usize::try_from(picture.width() / 2).expect("column") * 4 + 1]
}

#[test]
fn a_reference_half_a_stop_brighter_than_the_neutral_base_is_reported_as_half_a_stop() {
    // 18 % grey sensor data.
    let linear = LinearImage {
        width: 120,
        height: 80,
        rgb: vec![11_796; 120 * 80 * 3],
        scale: 1.0,
    };
    let base = make_base(&linear, &neutral_recipe(), i64::MAX).expect("base");
    let reference = grey_picture(60, 40, brighter(centre_grey(&base), 0.5));

    let result = compare(&base, &reference);

    assert!((result.ev - 0.5).abs() <= 0.05, "{result:?}");
    assert!(result.delta_median > 1.0, "{result:?}");
    assert!(result.jpeg_l[1] > result.base_l[1], "{result:?}");
    let same = compare(&base, &base);
    assert!(same.ev.abs() < 1e-9 && same.delta_p95 < 1e-9, "{same:?}");
}

#[test]
fn the_base_is_cut_at_the_centre_to_the_shape_of_the_jpeg_before_it_is_compared() {
    // White bars left and right of a grey square; the JPEG is the grey square alone.
    let mut base = grey_picture(200, 100, 118);
    let stride = usize::try_from(base.stride()).expect("stride");
    for line in base.bytes_mut().expect("bytes").chunks_exact_mut(stride) {
        for (x, pixel) in line.chunks_exact_mut(4).enumerate() {
            if !(50..150).contains(&x) {
                pixel.copy_from_slice(&[255, 255, 255, 255]);
            }
        }
    }
    let jpeg = grey_picture(50, 50, 118);

    let result = compare(&base, &jpeg);

    assert!(result.ev.abs() < 1e-9 && result.delta_p95 < 1e-9, "{result:?}");
    assert_eq!(result.base_white, 0.0);
}

#[test]
fn clipped_pixels_are_counted_in_percent_of_the_picture() {
    let mut picture = grey_picture(10, 10, 100);
    let bytes = picture.bytes_mut().expect("bytes");
    bytes[..4].copy_from_slice(&[0, 0, 255, 255]);
    bytes[4..8].copy_from_slice(&[0, 0, 0, 255]);
    bytes[8..12].copy_from_slice(&[0, 0, 1, 255]);

    let sampled = sample(&picture, 1.0, 2, 2);

    assert_eq!((sampled.white_percent, sampled.black_percent), (1.0, 1.0));
}

// The published test pairs 1, 7, 9, 17 and 25 of Sharma, Wu and Dalal.
#[test]
fn delta_e_2000_matches_the_published_pairs() {
    let pairs = [
        ([50.0, 2.6772, -79.7751], [50.0, 0.0, -82.7485], 2.0425),
        ([50.0, 0.0, 0.0], [50.0, -1.0, 2.0], 2.3669),
        ([50.0, 2.49, -0.001], [50.0, -2.49, 0.0009], 7.1792),
        ([50.0, 2.5, 0.0], [73.0, 25.0, -18.0], 27.1492),
        ([60.2574, -34.0099, 36.2677], [60.4626, -34.1751, 39.4387], 1.2644),
    ];
    for (one, other, expected) in pairs {
        let got = delta_e_2000(one, other);
        assert!((got - expected).abs() < 5e-5, "{one:?} {other:?}: {got} != {expected}");
    }
}

/// Writes a DNG of one sensor grey whose preview is one JPEG grey, with the builder of `make-synthetic-raw.py`.
/// `false` (skip) when no python runs.
fn write_grey_dng(root: &TempRoot, out: &Path, jpeg_grey: u8) -> bool {
    const GENERATOR: &str = include_str!("../../../../tools/dev/make-synthetic-raw.py");
    // 18 % of the range above the black level.
    const WRITE: &str = "\
import runpy, sys
g = runpy.run_path(sys.argv[1])
grey = int(sys.argv[3])
level = g['BLACK_LEVEL'] + round(0.18 * (g['WHITE_LEVEL'] - g['BLACK_LEVEL']))
raw = level.to_bytes(2, 'little') * (160 * 96)
jpeg = g['encode_jpeg'](lambda x, y: (grey, grey, grey), 160, 96)
with open(sys.argv[2], 'wb') as out:
    out.write(g['build_dng'](160, 96, preview_size=(160, 96), raw=raw, jpeg=jpeg)[0])
";
    let script = root.join("make-synthetic-raw.py");
    std::fs::write(&script, GENERATOR).expect("write the generator into the temp root");
    for python in ["python", "python3", "py"] {
        let status = Command::new(python)
            .args(["-I", "-c", WRITE])
            .arg(&script)
            .arg(out)
            .arg(jpeg_grey.to_string())
            .status();
        if let Ok(status) = status {
            assert!(status.success(), "the generator failed: {status}");
            return true;
        }
    }
    assert!(!synthetic_strict(), "python is required in strict synthetic-RAW mode");
    eprintln!("skipped: no python on PATH, the synthetic RAW generator cannot run");
    false
}

#[test]
#[ignore = "native: needs libraw.dll and turbojpeg.dll"]
fn a_synthetic_dng_with_a_preview_half_a_stop_brighter_is_reported_as_half_a_stop_and_left_unchanged() {
    let Some(decoders) = decoders() else {
        return;
    };
    let root = TempRoot::new("measure-raw-jpeg");
    // The grey of the base first: the preview of the measured file is made from it.
    let probe = root.join("probe.dng");
    if !write_grey_dng(&root, &probe, 128) {
        return;
    }
    let base = neutral_base(&decoders, &probe).expect("base of the synthetic DNG");
    let path = root.join("grey.dng");
    assert!(write_grey_dng(&root, &path, brighter(centre_grey(&base), 0.5)));
    let before = std::fs::read(&path).expect("read the DNG");

    let measured = measure_file(&decoders, &path).expect("measure the synthetic DNG");
    let result = measured.neutral;

    assert_eq!((measured.jpeg_width, measured.jpeg_height), (160, 96));
    // A gain on the light, not the 0.5 EV between the encoded pictures.
    assert!((30..=60).contains(&measured.exposure), "{}", measured.exposure);
    assert!(measured.matched.ev.abs() <= 0.05, "{:?}", measured.matched);
    assert!((result.ev - 0.5).abs() <= 0.05, "{result:?}");
    assert_eq!(std::fs::read(&path).expect("read the DNG again"), before);
}
