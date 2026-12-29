//! Rust-only: the HDR JPEG export of `WicJpegExporter`, with a fake sensor decoder and a fake JPEG encoder over an
//! in-memory file system. Only the test of the longest side calls WIC (to resize).
#![cfg(windows)]

use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use pr_app::coordinators::export::{
    ExportEdit, ExportFailure, ExportNote, ExportOptions, ExportRequest, Exported, JpegExporter,
};
use pr_core::abstractions::FileSystem;
use pr_core::edit::blob_store::BlobKey;
use pr_core::edit::export_format::ExportFormat;
use pr_core::edit::export_settings::{Watermark, WatermarkAnchor, WatermarkSource};
use pr_core::edit::local::{Locals, Point, Removal, RemovalMade};
use pr_core::metadata::{LabelNames, Rating, XmpChange, patch_jpeg, verify_jpeg_patch};
use pr_core::sync::CancelToken;
use pr_imaging::decode_types::{DecodeRequest, DecodedImageView, ImageInfo};
use pr_imaging::decoder_traits::{DecodeError, ImageDecoder};
use pr_imaging::develop::{CropRecipe, Geometry, Look, RawRecipe};
use pr_imaging::pixels::{PixelBuffer, PixelLayout};
use pr_imaging::raw_linear::{HighlightMode, LinearImage, LinearRawDecoder};
use pr_imaging::watermark::WatermarkRaster;
use pr_platform_win::wic::export::{ExportContent, ExportError};
use pr_platform_win::wic::export_exif::ExportExif;
use pr_shell::composition::exporter::WicJpegExporter;
use pr_test_support::FakeFileSystem;

const RAW: &str = r"C:\photos\a.cr3";
const JPG: &str = r"C:\photos\a.jpg";
const WIDTH: i32 = 40;
const HEIGHT: i32 = 32;
/// Below white with the scale of the test data, and twice white.
const DIM: u16 = 16_000;
const BRIGHT: u16 = u16::MAX;

/// A RAW is never read as an ordinary picture by these exports.
struct NoDecoder;

impl ImageDecoder for NoDecoder {
    fn decode(&self, _request: &DecodeRequest) -> Result<Arc<dyn DecodedImageView>, DecodeError> {
        panic!("an HDR JPEG is made from the sensor data");
    }

    fn read_info(&self, _path: &str) -> Result<ImageInfo, DecodeError> {
        Err(DecodeError::Canceled)
    }
}

struct Linear {
    image: LinearImage,
    calls: Arc<AtomicUsize>,
}

impl LinearRawDecoder for Linear {
    fn decode_linear(
        &self,
        _request: &DecodeRequest,
        _highlight: HighlightMode,
        _cancel: &CancelToken,
    ) -> Result<LinearImage, DecodeError> {
        self.calls.fetch_add(1, Ordering::Relaxed);
        Ok(self.image.clone())
    }
}

/// An opaque white square of 8 x 8, whatever the picture.
struct Square;

impl WatermarkRaster for Square {
    fn raster(&self, _mark: &Watermark, _width: i32, _height: i32) -> Result<PixelBuffer, String> {
        let mut pixels = PixelBuffer::allocate(8, 8, PixelLayout::Pbgra32).map_err(|error| error.to_string())?;
        pixels.bytes_mut().map_err(|error| error.to_string())?.fill(u8::MAX);
        Ok(pixels)
    }
}

/// The left half below white, the right half `right`.
fn sensor(right: u16) -> LinearImage {
    let row: Vec<u16> = (0..WIDTH)
        .flat_map(|x| [if x < WIDTH / 2 { DIM } else { right }; 3])
        .collect();
    LinearImage {
        width: WIDTH,
        height: HEIGHT,
        rgb: (0..HEIGHT).flat_map(|_| row.clone()).collect(),
        scale: 2.0,
    }
}

fn segment(marker: u8, payload: &[u8]) -> Vec<u8> {
    let mut out = vec![0xFF, marker];
    out.extend_from_slice(&u16::try_from(payload.len() + 2).expect("short").to_be_bytes());
    out.extend_from_slice(payload);
    out
}

/// A JPEG in structure only: the frame says the size and the scan holds the blue byte of every pixel.
fn fake_jpeg(pixels: &PixelBuffer) -> Vec<u8> {
    let side = |value: i32| u16::try_from(value).expect("small").to_be_bytes();
    let [high, low] = side(pixels.height());
    let [wide, narrow] = side(pixels.width());
    let mut out = vec![0xFF, 0xD8];
    out.extend(segment(0xC0, &[8, high, low, wide, narrow, 1, 1, 0x11, 0]));
    out.extend(segment(0xDA, &[1, 1, 0, 0, 63, 0]));
    for y in 0..pixels.height() {
        for pixel in pixels.get_row(y).expect("row").chunks_exact(4) {
            out.push(pixel[0]);
            if pixel[0] == 0xFF {
                out.push(0);
            }
        }
    }
    out.extend_from_slice(&[0xFF, 0xD9]);
    out
}

#[derive(Debug, PartialEq, Eq)]
struct Picture {
    width: usize,
    height: usize,
    values: Vec<u8>,
}

impl Picture {
    /// The values in the columns `from..to` of every row in `rows`.
    fn part(&self, from: usize, to: usize, rows: std::ops::Range<usize>) -> Vec<u8> {
        rows.flat_map(|row| self.values[row * self.width + from..row * self.width + to].to_vec())
            .collect()
    }
}

fn read_fake(jpeg: &[u8]) -> Picture {
    let mut at = 2;
    let (mut width, mut height) = (0, 0);
    loop {
        let marker = jpeg[at + 1];
        let length = usize::from(u16::from_be_bytes([jpeg[at + 2], jpeg[at + 3]]));
        if marker == 0xC0 {
            height = usize::from(u16::from_be_bytes([jpeg[at + 5], jpeg[at + 6]]));
            width = usize::from(u16::from_be_bytes([jpeg[at + 7], jpeg[at + 8]]));
        }
        at += 2 + length;
        if marker == 0xDA {
            break;
        }
    }
    let mut values = Vec::new();
    let mut scan = jpeg[at..jpeg.len() - 2].iter();
    while let Some(&value) = scan.next() {
        values.push(value);
        if value == 0xFF {
            scan.next();
        }
    }
    assert_eq!(values.len(), width * height);
    Picture { width, height, values }
}

fn find(bytes: &[u8], wanted: &[u8]) -> Option<usize> {
    (0..bytes.len()).find(|&at| bytes[at..].starts_with(wanted))
}

/// The two pictures of an HDR JPEG, cut as its multi-picture index says.
fn split(file: &[u8]) -> (&[u8], &[u8]) {
    let long = |at: usize| u32::from_be_bytes(file[at..at + 4].try_into().expect("four bytes")) as usize;
    let endian = find(file, b"MPF\0").expect("an index") + 4;
    let entries = endian + long(endian + 42);
    let primary = long(entries + 4);
    let gain = endian + long(entries + 24);
    assert_eq!(gain, primary);
    assert_eq!(primary + long(entries + 20), file.len());
    file.split_at(primary)
}

struct Rig {
    disk: Arc<FakeFileSystem>,
    exporter: WicJpegExporter,
    decodes: Arc<AtomicUsize>,
    encodes: Arc<AtomicUsize>,
}

/// `cancel_at`: cancelled while the picture of that number (from 1) is encoded.
fn rig_with(image: LinearImage, cancel_at: Option<(usize, CancelToken)>) -> Rig {
    let disk = Arc::new(FakeFileSystem::new());
    disk.add_file(RAW, b"sensor");
    disk.add_file(JPG, b"picture");
    let decodes = Arc::new(AtomicUsize::new(0));
    let encodes = Arc::new(AtomicUsize::new(0));
    let counted = Arc::clone(&encodes);
    let exporter = WicJpegExporter::new(
        disk.clone(),
        Arc::new(NoDecoder),
        Box::new(|_: &str, _: &CancelToken| None),
        Box::new(|_: &str| None),
    )
    .with_linear(Arc::new(Linear {
        image,
        calls: Arc::clone(&decodes),
    }))
    .with_raster(Box::new(Square))
    .with_encoder(Box::new(
        move |pixels: Arc<PixelBuffer>, options: &ExportOptions, _: &ExportExif, _: &CancelToken| {
            assert_eq!(options.format, ExportFormat::Jpeg);
            let number = counted.fetch_add(1, Ordering::Relaxed) + 1;
            if let Some((_, cancel)) = cancel_at.as_ref().filter(|(at, _)| *at == number) {
                cancel.cancel();
            }
            Ok::<Box<dyn ExportContent>, ExportError>(Box::new(fake_jpeg(&pixels)))
        },
    ));
    Rig {
        disk,
        exporter,
        decodes,
        encodes,
    }
}

fn rig() -> Rig {
    rig_with(sensor(BRIGHT), None)
}

fn developed() -> ExportEdit {
    Look {
        raw: RawRecipe {
            source: 1,
            ..RawRecipe::default()
        },
        ..Look::default()
    }
}

fn request(edit: ExportEdit) -> ExportRequest {
    ExportRequest {
        source: RAW.to_owned(),
        edit,
        options: ExportOptions {
            format: ExportFormat::JpegHdr,
            ..ExportOptions::default()
        },
        version: None,
        number: 1,
    }
}

fn run(rig: &Rig, request: &ExportRequest) -> Result<Exported, ExportFailure> {
    rig.exporter.export(request, &CancelToken::new(), &|_| {})
}

fn read(disk: &FakeFileSystem, path: &Path) -> Vec<u8> {
    let mut bytes = Vec::new();
    disk.open_read_shared(path, 4096)
        .expect("open")
        .read_to_end(&mut bytes)
        .expect("read");
    bytes
}

/// The published file of `request` and what was said about it.
fn exported(rig: &Rig, request: &ExportRequest) -> (Exported, Vec<u8>) {
    let done = run(rig, request).expect("an export");
    let file = read(&rig.disk, &done.path);
    (done, file)
}

/// The plain JPEG export of the same edit and options.
fn plain(request: &ExportRequest) -> Picture {
    let mut request = request.clone();
    request.options.format = ExportFormat::Jpeg;
    read_fake(&exported(&rig(), &request).1)
}

#[test]
fn a_highlight_above_white_gets_gain_beside_the_picture_of_the_jpeg_export() {
    let rig = rig();
    let request = request(developed());

    let (done, file) = exported(&rig, &request);

    assert_eq!(done.path, PathBuf::from(r"C:\photos\Export\a.jpg"));
    assert_eq!((done.width, done.height), (WIDTH, HEIGHT));
    assert_eq!(done.bytes, i64::try_from(file.len()).expect("small"));
    assert!(done.notes.is_empty());
    assert_eq!(rig.decodes.load(Ordering::Relaxed), 1);
    let (primary, gain) = split(&file);
    assert_eq!(read_fake(primary), plain(&request));
    let gain_picture = read_fake(gain);
    assert_eq!((gain_picture.width, gain_picture.height), (10, 8));
    assert!(gain_picture.part(0, 5, 0..8).iter().all(|&value| value == 0));
    assert!(gain_picture.part(5, 10, 0..8).iter().all(|&value| value == 255));
    assert!(find(gain, b"hdrgm:GainMapMax=\"1\"").is_some());
}

#[test]
fn the_gain_is_turned_as_the_picture_is() {
    let mut edit = developed();
    edit.geometry = Geometry {
        turns: 1,
        ..Geometry::default()
    };
    let request = request(edit);

    let (done, file) = exported(&rig(), &request);

    assert_eq!((done.width, done.height), (HEIGHT, WIDTH));
    let (primary, gain) = split(&file);
    assert_eq!(read_fake(primary), plain(&request));
    let gain = read_fake(gain);
    assert_eq!((gain.width, gain.height), (8, 10));
    // Clockwise: the right half is now the lower one.
    assert!(gain.part(0, 8, 0..5).iter().all(|&value| value == 0));
    assert!(gain.part(0, 8, 5..10).iter().all(|&value| value > 250));
}

#[test]
fn the_gain_is_cropped_as_the_picture_is() {
    let mut edit = developed();
    // The right half.
    edit.crop = Some(CropRecipe {
        ratio_width: 5,
        ratio_height: 8,
        size: 1000,
        offset_x: 1000,
        offset_y: 0,
    });

    let (done, file) = exported(&rig(), &request(edit));

    assert_eq!((done.width, done.height), (20, HEIGHT));
    let gain = read_fake(split(&file).1);
    assert_eq!((gain.width, gain.height), (5, 8));
    assert!(gain.values.iter().all(|&value| value > 250), "{:?}", gain.values);
}

#[test]
fn the_longest_side_makes_the_gain_map_coarser_too() {
    let mut request = request(developed());
    request.options.longest_side = Some(20);

    let (done, file) = exported(&rig(), &request);

    assert_eq!((done.width, done.height), (20, 16));
    let gain = read_fake(split(&file).1);
    assert_eq!((gain.width, gain.height), (5, 4));
    // The middle cell covers one dim and one bright cell: log2(1.5) of one stop.
    assert_eq!(gain.part(0, 5, 0..1), [0, 0, 149, 255, 255]);
}

#[test]
fn there_is_no_gain_under_the_watermark() {
    let mut request = request(developed());
    request.options.watermark = Some(Arc::new(Watermark {
        source: WatermarkSource::Text {
            text: "Me".to_owned(),
            white: true,
            shadow: false,
        },
        anchor: WatermarkAnchor::BottomRight,
        size: 10,
        opacity: 100,
        margin: 0,
    }));

    let (_, file) = exported(&rig(), &request);

    let (primary, gain) = split(&file);
    assert_eq!(read_fake(primary), plain(&request));
    let gain = read_fake(gain);
    assert_eq!(gain.part(8, 10, 6..8), [0; 4]);
    assert!(gain.part(5, 10, 0..6).iter().all(|&value| value == 255));
    assert!(gain.part(5, 8, 6..8).iter().all(|&value| value == 255));
}

#[test]
fn a_photo_with_nothing_above_white_is_a_normal_jpeg_with_a_note() {
    let rig = rig_with(sensor(DIM), None);
    let request = request(developed());

    let (done, file) = exported(&rig, &request);

    assert_eq!(done.notes, [ExportNote::NoHighlights]);
    assert_eq!(find(&file, b"MPF\0"), None);
    assert_eq!(rig.encodes.load(Ordering::Relaxed), 1);
    assert_eq!(read_fake(&file).width, 40);
}

#[test]
fn what_cannot_be_an_hdr_jpeg_is_refused_before_anything_is_decoded() {
    let mut in_jpeg = request(developed());
    in_jpeg.source = JPG.to_owned();
    let mut removed = developed();
    removed.locals = Some(Arc::new(Locals {
        removals: vec![Arc::new(Removal {
            on: true,
            strokes: Vec::new(),
            patch: BlobKey::parse(&"0".repeat(64)).expect("a key"),
            pixels: None,
            area: (Point { x: 0, y: 0 }, Point { x: 50_000, y: 50_000 }),
            opacity: 100,
            feather: 0,
            raw: RawRecipe::default(),
            made: RemovalMade { of: None, noise: None },
        })],
        ..Locals::default()
    }));
    let cases = [
        (request(Look::default()), ExportFailure::NeedsSensorDevelop),
        (in_jpeg, ExportFailure::NeedsSensorDevelop),
        (request(removed), ExportFailure::HdrRemoval),
    ];
    for (request, failure) in cases {
        let rig = rig();

        let results = rig
            .exporter
            .export_each(std::slice::from_ref(&request), &CancelToken::new(), &|_| {});

        assert_eq!(results, [Err(failure)]);
        assert_eq!(rig.decodes.load(Ordering::Relaxed), 0);
        assert_eq!(rig.disk.all_files().len(), 2);
    }
}

#[test]
fn a_cancel_while_either_picture_is_encoded_leaves_nothing() {
    for number in [1, 2] {
        let cancel = CancelToken::new();
        let rig = rig_with(sensor(BRIGHT), Some((number, cancel.clone())));

        let result = rig.exporter.export(&request(developed()), &cancel, &|_| {});

        assert_eq!(result, Err(ExportFailure::Canceled), "{number}");
        assert_eq!(rig.encodes.load(Ordering::Relaxed), number);
        assert_eq!(rig.disk.all_files().len(), 2, "{number}");
    }
}

#[test]
fn a_rating_written_into_the_file_keeps_the_gain_map() {
    let (_, file) = exported(&rig(), &request(developed()));
    let gain = split(&file).1.to_vec();

    let change = XmpChange::Rating(Rating::new(4).expect("four stars"));
    let rated = patch_jpeg(&file, &change, &LabelNames::default(), "2030-01-01T00:00:00Z")
        .expect("patched")
        .expect("changed");

    verify_jpeg_patch(&file, &rated).expect("verified");
    let (primary, kept) = split(&rated);
    assert_eq!(kept, gain);
    assert!(primary.ends_with(&[0xFF, 0xD9]));
    assert!(find(primary, b"Container:Directory").is_some());
    assert!(find(primary, b"Rating").is_some());
}
