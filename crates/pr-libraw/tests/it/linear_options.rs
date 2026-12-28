//! `LinearOptions` and the baseline exposure and default crop of the app's own DNG files (Rust only, no C# twin):
//! over the scripted fakes, and over the real DLL in the ignored tests, which decode a synthetic linear DNG written here and the golden
//! DNG of the app's writer.

use std::path::Path;
use std::sync::Arc;

use crate::support::{self, FakeApi, FakeCodec, FakeImage, Log, Script, memory_source, request};
use pr_core::sync::CancelToken;
use pr_imaging::decode_types::DecodeRequest;
use pr_imaging::decoder_traits::{DecodeError, ImageDecoder};
use pr_imaging::memory_headroom::{MemoryInfo, MemoryInfoSource};
use pr_imaging::pixel_memory::PixelBufferImageCodec;
use pr_imaging::raw_linear::{
    CAMERA_SPACE_UNAVAILABLE_MESSAGE, FIXED_WHITE_UNAVAILABLE_MESSAGE, HighlightMode, LinearImage, LinearOptions,
    LinearRawDecoder, OWN_DNG_CAMERA_SPACE_MESSAGE,
};
use pr_imaging::tiff;
use pr_libraw::decoder::{LINEAR_UNAVAILABLE_MESSAGE, LibRawDecoder, MAX_QUEUED_PRELOAD_DECODES, NativeLibRaw};
use pr_libraw::full_decode_gate::FullDecodeGate;
use pr_test_support::TempRoot;

const GIB: i64 = 1 << 30;
const OWN: &str = "PhotoReviewRs";

// ------------------------------------------------------------------------------------------------ a TIFF writer

struct Field {
    tag: u16,
    field_type: u16,
    count: u32,
    data: Vec<u8>,
}

fn field(tag: u16, field_type: u16, count: usize, data: Vec<u8>) -> Field {
    Field {
        tag,
        field_type,
        count: u32::try_from(count).expect("small field"),
        data,
    }
}

fn ascii(tag: u16, text: &str) -> Field {
    let mut data = text.as_bytes().to_vec();
    data.push(0);
    field(tag, 2, data.len(), data)
}

fn shorts(tag: u16, values: &[u16]) -> Field {
    field(
        tag,
        3,
        values.len(),
        values.iter().flat_map(|v| v.to_le_bytes()).collect(),
    )
}

fn longs(tag: u16, values: &[u32]) -> Field {
    field(
        tag,
        4,
        values.len(),
        values.iter().flat_map(|v| v.to_le_bytes()).collect(),
    )
}

fn rationals(tag: u16, values: &[(u32, u32)]) -> Field {
    let data = values
        .iter()
        .flat_map(|(n, d)| [n.to_le_bytes(), d.to_le_bytes()])
        .flatten()
        .collect();
    field(tag, 5, values.len(), data)
}

fn srationals(tag: u16, values: &[(i32, i32)]) -> Field {
    let data = values
        .iter()
        .flat_map(|(n, d)| [n.to_le_bytes(), d.to_le_bytes()])
        .flatten()
        .collect();
    field(tag, 10, values.len(), data)
}

/// A little-endian TIFF: header, `strip` at offset 8, the long values, then the only IFD (`fields` by ascending tag).
fn tiff_file(fields: &[Field], strip: &[u8]) -> Vec<u8> {
    let mut file = b"II*\0\0\0\0\0".to_vec();
    file.extend_from_slice(strip);
    let ifd = append_ifd(&mut file, fields);
    file[4..8].copy_from_slice(&ifd.to_le_bytes());
    file
}

/// Appends the long values of `fields`, then their IFD, and returns where the IFD starts.
fn append_ifd(file: &mut Vec<u8>, fields: &[Field]) -> u32 {
    let offset = |length: usize| u32::try_from(length).expect("small file");
    let mut entries = Vec::new();
    for field in fields {
        entries.extend_from_slice(&field.tag.to_le_bytes());
        entries.extend_from_slice(&field.field_type.to_le_bytes());
        entries.extend_from_slice(&field.count.to_le_bytes());
        if field.data.len() <= 4 {
            let mut inline = [0u8; 4];
            inline[..field.data.len()].copy_from_slice(&field.data);
            entries.extend_from_slice(&inline);
        } else {
            file.resize(file.len().next_multiple_of(2), 0);
            entries.extend_from_slice(&offset(file.len()).to_le_bytes());
            file.extend_from_slice(&field.data);
        }
    }
    file.resize(file.len().next_multiple_of(2), 0);
    let ifd = offset(file.len());
    file.extend_from_slice(&u16::try_from(fields.len()).expect("few fields").to_le_bytes());
    file.extend_from_slice(&entries);
    file.extend_from_slice(&[0; 4]);
    ifd
}

/// A TIFF holding only `Software` and `BaselineExposure`.
fn tagged(software: Option<&str>, exposure: Option<(i32, i32)>) -> Vec<u8> {
    let mut fields = Vec::new();
    if let Some(software) = software {
        fields.push(ascii(305, software));
    }
    if let Some(exposure) = exposure {
        fields.push(srationals(50_730, &[exposure]));
    }
    tiff_file(&fields, &[])
}

// ------------------------------------------------------------------------------------------------ fakes

/// A 1 x 1 16-bit bitmap.
fn script() -> Script {
    let mut image = FakeImage::bitmap(1, 1, 3);
    image.data = [100u16, 200, 300].iter().flat_map(|v| v.to_ne_bytes()).collect();
    image.header.bits = 16;
    image.header.data_size = 6;
    Script {
        image: Ok(image),
        pre_mul: [1.0, 0.5, 0.8, 0.0],
        ..Script::default()
    }
}

fn decoder(script: Script, log: &Log) -> LibRawDecoder {
    let codec = Arc::new(FakeCodec {
        log: log.clone(),
        fail: false,
    });
    LibRawDecoder::new(codec, FakeApi::arc(script, log), memory_source(GIB, 0))
        .with_gate(FullDecodeGate::new(MAX_QUEUED_PRELOAD_DECODES))
}

fn options(highlight: HighlightMode, fixed_white: bool) -> LinearOptions {
    LinearOptions { highlight, fixed_white }
}

/// The scale of a decode of `file`, given as the bytes of a request for `path`.
fn scale_of(path: &str, file: Vec<u8>, highlight: HighlightMode) -> f32 {
    let mut request = request(path);
    request.bytes = Some(Arc::from(file));
    decoder(script(), &Log::default())
        .decode_linear(&request, highlight, &CancelToken::new())
        .expect("linear decode")
        .scale
}

#[test]
fn a_fixed_white_decode_switches_the_maximum_adjustment_off_before_the_open() {
    let log = Log::default();

    decoder(script(), &log)
        .decode_linear_with(
            &request("C:\\x.raw"),
            options(HighlightMode::Clip, true),
            &CancelToken::new(),
        )
        .expect("linear decode");

    let lines = log.lines();
    assert_eq!(
        lines[..11],
        [
            "init",
            "progress",
            "set_output_color(1)",
            "set_output_bps(16)",
            "set_no_auto_bright(1)",
            "set_gamma(0,1)",
            "set_gamma(1,1)",
            "set_highlight(0)",
            "set_adjust_maximum_thr(0)",
            "try_set_use_camera_wb(1,16,1)",
            "open_wfile:C:\\x.raw",
        ]
    );
}

#[test]
fn a_runtime_that_cannot_fix_the_white_level_refuses_before_the_open() {
    let cases = [
        (
            Script {
                fixed_white_ok: false,
                ..script()
            },
            FIXED_WHITE_UNAVAILABLE_MESSAGE,
        ),
        (
            Script {
                linear_setters_ok: false,
                ..script()
            },
            LINEAR_UNAVAILABLE_MESSAGE,
        ),
        (
            Script {
                camera_wb_ok: false,
                ..script()
            },
            LINEAR_UNAVAILABLE_MESSAGE,
        ),
    ];
    for (script, message) in cases {
        let log = Log::default();

        let error = decoder(script, &log)
            .decode_linear_with(
                &request("C:\\x.raw"),
                options(HighlightMode::Blend, true),
                &CancelToken::new(),
            )
            .expect_err("refused");

        assert!(matches!(error, DecodeError::NotSupported { .. }), "{error:?}");
        assert_eq!(error.message(), message);
        let lines = log.lines();
        assert!(!lines.iter().any(|line| line.starts_with("open_")), "{lines:?}");
        assert_eq!(lines.last().map(String::as_str), Some("libraw_close"));
    }
}

#[test]
fn without_a_fixed_white_level_the_decode_is_the_one_of_decode_linear() {
    let (plain_log, options_log) = (Log::default(), Log::default());
    let refusing = || Script {
        fixed_white_ok: false,
        ..script()
    };

    let plain = decoder(refusing(), &plain_log)
        .decode_linear(&request("C:\\x.raw"), HighlightMode::Blend, &CancelToken::new())
        .expect("linear decode");
    let with_options = decoder(refusing(), &options_log)
        .decode_linear_with(
            &request("C:\\x.raw"),
            options(HighlightMode::Blend, false),
            &CancelToken::new(),
        )
        .expect("linear decode");

    assert_eq!(plain, with_options);
    assert_eq!(plain_log.lines(), options_log.lines());
    assert!(!plain_log.lines().iter().any(|line| line.starts_with("set_adjust")));
}

/// A decoder that only implements `decode_linear`.
struct PlainOnly;

impl LinearRawDecoder for PlainOnly {
    fn decode_linear(
        &self,
        _request: &DecodeRequest,
        highlight: HighlightMode,
        _cancel: &CancelToken,
    ) -> Result<LinearImage, DecodeError> {
        Ok(LinearImage {
            width: 1,
            height: 1,
            rgb: vec![u16::from(highlight == HighlightMode::Blend); 3],
            scale: 1.0,
        })
    }
}

#[test]
fn a_decoder_without_options_decodes_plainly_and_refuses_a_fixed_white_level() {
    let request = request("C:\\x.raw");

    let image = PlainOnly
        .decode_linear_with(&request, options(HighlightMode::Blend, false), &CancelToken::new())
        .expect("forwarded");
    let error = PlainOnly
        .decode_linear_with(&request, options(HighlightMode::Blend, true), &CancelToken::new())
        .expect_err("refused");

    assert_eq!(image.rgb, [1, 1, 1]);
    assert!(matches!(error, DecodeError::NotSupported { .. }), "{error:?}");
    assert_eq!(error.message(), FIXED_WHITE_UNAVAILABLE_MESSAGE);
}

#[test]
fn the_baseline_exposure_of_an_own_dng_multiplies_the_scale() {
    let own = |exposure| tagged(Some(OWN), Some(exposure));

    assert_eq!(scale_of("C:\\a.dng", own((1, 1)), HighlightMode::Clip), 2.0);
    assert_eq!(scale_of("C:\\a.DNG", own((-2, 2)), HighlightMode::Clip), 0.5);
    assert_eq!(scale_of("C:\\a.dng", own((0, 1)), HighlightMode::Clip), 1.0);
    // The blend scale of these multipliers is 2.
    assert_eq!(scale_of("C:\\a.dng", own((2, 1)), HighlightMode::Blend), 8.0);
}

#[test]
fn every_other_file_keeps_its_scale() {
    let own = tagged(Some(OWN), Some((1, 1)));
    let mut truncated = own.clone();
    truncated.truncate(truncated.len() - 20);
    let files = [
        ("C:\\a.raw", own),
        ("C:\\a.dng", tagged(Some("Camera 1.0"), Some((1, 1)))),
        ("C:\\a.dng", tagged(Some("PhotoReviewRs 2"), Some((1, 1)))),
        ("C:\\a.dng", tagged(None, Some((1, 1)))),
        ("C:\\a.dng", tagged(Some(OWN), None)),
        ("C:\\a.dng", tagged(Some(OWN), Some((1, 0)))),
        ("C:\\a.dng", tagged(Some(OWN), Some((100, 1)))),
        ("C:\\a.dng", truncated),
        ("C:\\a.dng", b"not a TIFF at all".to_vec()),
        ("C:\\a.dng", Vec::new()),
    ];
    for (index, (path, file)) in files.into_iter().enumerate() {
        assert_eq!(scale_of(path, file, HighlightMode::Clip), 1.0, "case {index}");
    }
}

#[test]
fn the_baseline_exposure_is_also_read_from_a_file_given_by_path() {
    let root = TempRoot::new("linear-options-baseline");
    let path = root.join("own.dng");
    std::fs::write(&path, tagged(Some(OWN), Some((1, 1)))).expect("write the DNG");
    let request = request(path.to_str().expect("utf-8 temp path"));

    for shared in [false, true] {
        let decoder = decoder(script(), &Log::default());
        let decoder = if shared {
            decoder.with_shared_file_read()
        } else {
            decoder
        };

        let image = decoder
            .decode_linear(&request, HighlightMode::Clip, &CancelToken::new())
            .expect("linear decode");

        assert_eq!(image.scale, 2.0, "shared read: {shared}");
    }
}

/// An 8 x 6 picture with the default crop `(1, 2)`, 4 x 3, in one IFD.
fn cropped_dng(software: &str, orientation: u16, exposure: (i32, i32)) -> Vec<u8> {
    let fields = [
        longs(256, &[8]),
        longs(257, &[6]),
        shorts(274, &[orientation]),
        ascii(305, software),
        longs(50_719, &[1, 2]),
        longs(50_720, &[4, 3]),
        srationals(50_730, &[exposure]),
    ];
    tiff_file(&fields, &[])
}

/// The picture LibRaw would give for [`cropped_dng`]: red is the column, green the row, blue `blue`.
fn coordinates(width: u16, height: u16, bits: u16, blue: u16) -> Script {
    let mut image = FakeImage::bitmap(width, height, 3);
    let samples = (0..height).flat_map(move |y| (0..width).flat_map(move |x| [x, y, blue]));
    image.data = if bits == 16 {
        samples.flat_map(u16::to_ne_bytes).collect()
    } else {
        samples.map(|sample| u8::try_from(sample).expect("8 bit")).collect()
    };
    image.header.bits = bits;
    image.header.data_size = u32::try_from(image.data.len()).expect("small picture");
    Script {
        image: Ok(image),
        width: i32::from(width),
        height: i32::from(height),
        ..Script::default()
    }
}

#[test]
fn the_default_crop_of_an_own_dng_is_cut_from_the_turned_picture() {
    // Orientation, the size LibRaw gives, then the corner and size of the crop in it.
    let cases = [
        (1, (8, 6), (1, 2), (4, 3)),
        (3, (8, 6), (3, 1), (4, 3)),
        (6, (6, 8), (1, 1), (3, 4)),
        (8, (6, 8), (2, 3), (3, 4)),
    ];
    for (orientation, (width, height), (left, top), (kept_width, kept_height)) in cases {
        let mut request = request("C:\\a.dng");
        request.bytes = Some(Arc::from(cropped_dng(OWN, orientation, (0, 1))));

        let image = decoder(coordinates(width, height, 16, 7), &Log::default())
            .decode_linear(&request, HighlightMode::Clip, &CancelToken::new())
            .expect("linear decode");

        let want: Vec<u16> = (top..top + kept_height)
            .flat_map(|y| (left..left + kept_width).flat_map(move |x| [x, y, 7]))
            .collect();
        assert_eq!(
            (image.width, image.height),
            (i32::from(kept_width), i32::from(kept_height)),
            "orientation {orientation}"
        );
        assert_eq!(image.rgb, want, "orientation {orientation}");
    }
}

/// The size and BGRA pixels of an 8-bit decode of `file`.
fn pixels_of(script: Script, file: Vec<u8>) -> ((i32, i32), (i32, i32), Vec<u8>) {
    let mut request = request("C:\\a.dng");
    request.bytes = Some(Arc::from(file));
    let image = LibRawDecoder::new(
        PixelBufferImageCodec::shared(),
        FakeApi::arc(script, &Log::default()),
        memory_source(GIB, 0),
    )
    .with_gate(FullDecodeGate::new(MAX_QUEUED_PRELOAD_DECODES))
    .decode(&request)
    .expect("decode");
    let pixels = image.platform_image().as_pixels().expect("pixels");
    (
        (image.pixel_width(), image.pixel_height()),
        (image.original_width(), image.original_height()),
        pixels.bytes().expect("live buffer").to_vec(),
    )
}

#[test]
fn the_8_bit_decode_of_an_own_dng_has_its_crop_and_baseline_exposure() {
    // One stop on the BT.709 samples of LibRaw: 1 to 3 -> 2, 4, 6 (the linear toe) and 100 -> 146.
    let (size, original, pixels) = pixels_of(coordinates(8, 6, 8, 100), cropped_dng(OWN, 1, (1, 1)));

    assert_eq!((size, original), ((4, 3), (4, 3)));
    let doubled = [0u8, 2, 4, 6, 8];
    let want: Vec<u8> = (2..5)
        .flat_map(|y| (1..5).flat_map(move |x| [146, doubled[y], doubled[x], 255]))
        .collect();
    assert_eq!(pixels, want);
}

#[test]
fn the_8_bit_decode_of_another_dng_keeps_every_sample() {
    let (size, _, pixels) = pixels_of(coordinates(8, 6, 8, 100), cropped_dng("Camera 1.0", 1, (1, 1)));

    assert_eq!(size, (8, 6));
    assert_eq!(pixels[..8], [100, 0, 0, 255, 100, 0, 1, 255]);
}

#[test]
fn the_size_of_an_own_dng_is_that_of_its_default_crop() {
    let root = TempRoot::new("linear-options-size");
    let path = root.join("own.dng");
    std::fs::write(&path, cropped_dng(OWN, 6, (0, 1))).expect("write the DNG");

    let info = decoder(coordinates(6, 8, 8, 0), &Log::default())
        .read_info(path.to_str().expect("utf-8 temp path"))
        .expect("size");

    assert_eq!((info.pixel_width, info.pixel_height), (3, 4));
}

// ------------------------------------------------------------------------------------------------ the real DLL

/// What a linear DNG says about itself, read back from the file.
#[derive(Debug)]
struct Expected {
    /// Stored size, before the orientation.
    width: usize,
    height: usize,
    orientation: u16,
    neutral: [f64; 3],
    scale: f32,
    /// `DefaultCropOrigin` then `DefaultCropSize`; the whole picture when the file has none or is not the app's.
    crop: [usize; 4],
    /// Stored samples, row by row, R, G, B.
    samples: Vec<u16>,
}

/// One entry of an IFD: its type and every element of its value.
fn entry(file: &[u8], ifd: usize, tag: u16) -> Option<(u16, Vec<u8>)> {
    let le = tiff::try_read_header(file)?.little_endian;
    let at = i32::try_from(ifd).ok()?;
    let count = tiff::read_u16(file, at, le);
    (0..i32::from(count)).map(|i| at + 2 + 12 * i).find_map(|at| {
        if tiff::read_u16(file, at, le) != tag {
            return None;
        }
        let field_type = tiff::read_u16(file, at + 2, le);
        let value = tiff::try_get_value_span(file, at, field_type, tiff::read_u32(file, at + 4, le), le)?;
        Some((field_type, value.to_vec()))
    })
}

/// The integers of a tag; empty when it is absent.
fn integers(file: &[u8], ifd: usize, tag: u16) -> Vec<i64> {
    let le = tiff::try_read_header(file).expect("TIFF").little_endian;
    entry(file, ifd, tag).map_or_else(Vec::new, |(field_type, value)| {
        let size = usize::try_from(tiff::type_size(field_type)).expect("known type");
        value
            .chunks_exact(size)
            .map(|element| tiff::read_unsigned(element, field_type, le).expect("integer"))
            .collect()
    })
}

fn number(file: &[u8], ifd: usize, tag: u16) -> usize {
    usize::try_from(integers(file, ifd, tag)[0]).expect("not negative")
}

/// Reads the raw picture of a linear DNG: the first SubIFD, or IFD0 when there is none.
fn read_linear_dng(file: &[u8]) -> Expected {
    let header = tiff::try_read_header(file).expect("TIFF header");
    let le = header.little_endian;
    let ifd0 = usize::try_from(header.ifd0_offset).expect("offset");
    let raw = integers(file, ifd0, 330)
        .first()
        .map_or(ifd0, |&offset| usize::try_from(offset).expect("offset"));
    assert_eq!(number(file, raw, 262), 34_892, "LinearRaw");
    assert_eq!(number(file, raw, 259), 1, "uncompressed");
    assert_eq!(integers(file, raw, 258), [16, 16, 16]);
    let strips = integers(file, raw, 273)
        .into_iter()
        .zip(integers(file, raw, 279))
        .flat_map(|(offset, length)| {
            let offset = usize::try_from(offset).expect("offset");
            let length = usize::try_from(length).expect("length");
            file[offset..offset + length].iter().copied()
        })
        .collect::<Vec<u8>>();
    let samples = strips
        .chunks_exact(2)
        .map(|pair| {
            let pair = [pair[0], pair[1]];
            if le {
                u16::from_le_bytes(pair)
            } else {
                u16::from_be_bytes(pair)
            }
        })
        .collect();
    let (_, neutral) = entry(file, ifd0, 50_728).expect("AsShotNeutral");
    let neutral = [0, 1, 2].map(|i| tiff::read_rational(&neutral[i * 8..], 5, le).expect("rational").value());
    let own = entry(file, ifd0, 305)
        .is_some_and(|(field_type, value)| tiff::read_ascii(&value, field_type).as_deref() == Some(OWN));
    let scale = match entry(file, ifd0, 50_730) {
        Some((_, value)) if own => {
            let word = |at: usize| tiff::read_unsigned(&value[at..], 9, le).expect("SRATIONAL") as f64;
            (word(0) / word(4)).exp2() as f32
        }
        _ => 1.0,
    };
    let (width, height) = (number(file, raw, 256), number(file, raw, 257));
    let origin = integers(file, raw, 50_719);
    let kept = integers(file, raw, 50_720);
    let crop = if own && !origin.is_empty() && !kept.is_empty() {
        [origin[0], origin[1], kept[0], kept[1]].map(|value| usize::try_from(value).expect("not negative"))
    } else {
        [0, 0, width, height]
    };
    Expected {
        width,
        height,
        crop,
        orientation: u16::try_from(integers(file, ifd0, 274).first().copied().unwrap_or(1)).expect("orientation"),
        neutral,
        scale,
        samples,
    }
}

/// Decodes `path` with a fixed white level and compares every sample with the file: the stored value times the camera
/// white balance, within 1 %. The picture is the default crop of the stored one (which the decoder cuts, LibRaw does
/// not), turned as `Orientation` says.
fn assert_libraw_reads_back(path: &Path) {
    let expected = read_linear_dng(&std::fs::read(path).expect("read the DNG"));
    let memory: Arc<dyn MemoryInfoSource> = Arc::new(|| MemoryInfo {
        total_available: 64 * GIB,
        load: 0,
    });
    let image = LibRawDecoder::new(PixelBufferImageCodec::shared(), Arc::new(NativeLibRaw), memory)
        .with_gate(FullDecodeGate::new(MAX_QUEUED_PRELOAD_DECODES))
        .decode_linear_with(
            &DecodeRequest::new(path.to_str().expect("utf-8 path"), 0),
            options(HighlightMode::Clip, true),
            &CancelToken::new(),
        )
        .expect("LibRaw decodes the linear DNG");

    let stride = expected.width;
    let [left, top, width, height] = expected.crop;
    let size = if expected.orientation >= 5 {
        (height, width)
    } else {
        (width, height)
    };
    assert_eq!(
        (image.width, image.height),
        (
            i32::try_from(size.0).expect("width"),
            i32::try_from(size.1).expect("height")
        )
    );
    assert!(
        (image.scale - expected.scale).abs() <= expected.scale * 1e-6,
        "scale {} instead of {}",
        image.scale,
        expected.scale
    );
    let largest = expected.neutral.into_iter().fold(0.0, f64::max);
    for y in 0..size.1 {
        for x in 0..size.0 {
            let (from_x, from_y) = match expected.orientation {
                1 => (x, y),
                3 => (width - 1 - x, height - 1 - y),
                6 => (y, height - 1 - x),
                8 => (width - 1 - y, x),
                other => panic!("orientation {other} is not covered by this test"),
            };
            for (channel, neutral) in expected.neutral.iter().enumerate() {
                let at = ((top + from_y) * stride + left + from_x) * 3 + channel;
                let stored = f64::from(expected.samples[at]);
                let want = (stored * largest / neutral).min(65_535.0);
                let got = f64::from(image.rgb[(y * size.0 + x) * 3 + channel]);
                assert!(
                    (got - want).abs() <= want * 0.01 + 32.0,
                    "({x}, {y}) channel {channel}: {got} instead of {want}"
                );
            }
        }
    }
}

const WIDTH: u16 = 32;
const HEIGHT: u16 = 24;

/// Red grows to the right, green downwards, blue is bright (0.8 of white, so that an adapted white level would show).
fn synthetic_pixels() -> Vec<u8> {
    (0..HEIGHT)
        .flat_map(|y| (0..WIDTH).flat_map(move |x| [2_000 + x * 400, 3_000 + y * 500, 52_000]))
        .flat_map(u16::to_le_bytes)
        .collect()
}

/// XYZ to linear sRGB (D65), in units of 1 / 10 000.
const MATRIX: [i32; 9] = [32_406, -15_372, -4_986, -9_689, 18_758, 415, 557, -2_040, 10_570];

/// A 32 x 24 linear DNG in one IFD: baseline exposure 1 EV and a default crop inside the picture.
fn synthetic_linear_dng(orientation: u16) -> Vec<u8> {
    let pixels = synthetic_pixels();
    let matrix = MATRIX.map(|value| (value, 10_000));
    let length = u32::try_from(pixels.len()).expect("small picture");
    let fields = [
        longs(254, &[0]),
        longs(256, &[u32::from(WIDTH)]),
        longs(257, &[u32::from(HEIGHT)]),
        shorts(258, &[16, 16, 16]),
        shorts(259, &[1]),
        shorts(262, &[34_892]),
        ascii(271, "PhotoReview"),
        ascii(272, "Synthetic"),
        longs(273, &[8]),
        shorts(274, &[orientation]),
        shorts(277, &[3]),
        longs(278, &[u32::from(HEIGHT)]),
        longs(279, &[length]),
        shorts(284, &[1]),
        ascii(305, OWN),
        field(50_706, 1, 4, vec![1, 4, 0, 0]),
        field(50_707, 1, 4, vec![1, 2, 0, 0]),
        ascii(50_708, "PhotoReview Synthetic"),
        shorts(50_714, &[0, 0, 0]),
        longs(50_717, &[65_535, 65_535, 65_535]),
        longs(50_719, &[2, 2]),
        longs(50_720, &[28, 20]),
        srationals(50_721, &matrix),
        rationals(50_728, &[(1, 2), (1, 1), (4, 5)]),
        srationals(50_730, &[(1, 1)]),
        shorts(50_778, &[21]),
    ];
    tiff_file(&fields, &pixels)
}

/// The same picture laid out as the app's DNG writer does it: IFD0 is a JPEG preview with the DNG tags, its `SubIFD`
/// the raw picture, and each row of the colour matrix is scaled by the neutral of its channel.
fn synthetic_writer_layout_dng(orientation: u16) -> Vec<u8> {
    // SOI, a baseline frame header of 8 x 6 with three components, EOI.
    const PREVIEW: [u8; 23] = [
        0xFF, 0xD8, 0xFF, 0xC0, 0, 17, 8, 0, 6, 0, 8, 3, 1, 0x11, 0, 2, 0x11, 1, 3, 0x11, 1, 0xFF, 0xD9,
    ];
    let pixels = synthetic_pixels();
    let length = u32::try_from(pixels.len()).expect("small picture");
    let neutral_tenths = [5, 10, 8];
    let matrix: [(i32, i32); 9] = std::array::from_fn(|i| (MATRIX[i] * neutral_tenths[i / 3] / 10, 10_000));

    let mut file = b"II*\0\0\0\0\0".to_vec();
    file.extend_from_slice(&PREVIEW);
    file.resize(file.len().next_multiple_of(2), 0);
    let strip = u32::try_from(file.len()).expect("small file");
    file.extend_from_slice(&pixels);
    let raw = [
        longs(254, &[0]),
        longs(256, &[u32::from(WIDTH)]),
        longs(257, &[u32::from(HEIGHT)]),
        shorts(258, &[16, 16, 16]),
        shorts(259, &[1]),
        shorts(262, &[34_892]),
        longs(273, &[strip]),
        shorts(277, &[3]),
        longs(278, &[u32::from(HEIGHT)]),
        longs(279, &[length]),
        shorts(284, &[1]),
        shorts(50_714, &[0, 0, 0]),
        shorts(50_717, &[65_535, 65_535, 65_535]),
        longs(50_719, &[2, 2]),
        longs(50_720, &[28, 20]),
    ];
    let raw = append_ifd(&mut file, &raw);
    let main = [
        longs(254, &[1]),
        longs(256, &[8]),
        longs(257, &[6]),
        shorts(258, &[8, 8, 8]),
        shorts(259, &[7]),
        shorts(262, &[6]),
        ascii(271, "PhotoReview"),
        ascii(272, "Synthetic"),
        longs(273, &[8]),
        shorts(274, &[orientation]),
        shorts(277, &[3]),
        longs(278, &[6]),
        longs(279, &[23]),
        shorts(284, &[1]),
        ascii(305, OWN),
        longs(330, &[raw]),
        field(50_706, 1, 4, vec![1, 4, 0, 0]),
        field(50_707, 1, 4, vec![1, 2, 0, 0]),
        ascii(50_708, "PhotoReview Synthetic"),
        srationals(50_721, &matrix),
        rationals(50_728, &[(1, 2), (1, 1), (4, 5)]),
        srationals(50_730, &[(1, 1)]),
        shorts(50_778, &[21]),
    ];
    let main = append_ifd(&mut file, &main);
    file[4..8].copy_from_slice(&main.to_le_bytes());
    file
}

#[test]
fn the_synthetic_linear_dng_reads_back_as_written() {
    for file in [synthetic_linear_dng(6), synthetic_writer_layout_dng(6)] {
        let expected = read_linear_dng(&file);

        assert_eq!((expected.width, expected.height, expected.orientation), (32, 24, 6));
        assert_eq!(expected.neutral, [0.5, 1.0, 0.8]);
        assert_eq!(expected.scale, 2.0);
        assert_eq!(expected.crop, [2, 2, 28, 20]);
        assert_eq!(expected.samples.len(), 32 * 24 * 3);
        assert_eq!(expected.samples[..6], [2_000, 3_000, 52_000, 2_400, 3_000, 52_000]);
    }
}

#[test]
#[ignore = "native: needs libraw.dll"]
fn libraw_reads_back_a_linear_dng_with_a_fixed_white_level() {
    if !support::synthetic_native_ready() {
        return;
    }
    let root = TempRoot::new("linear-options-native");
    for orientation in [1, 6] {
        let files = [
            ("flat", synthetic_linear_dng(orientation)),
            ("writer-layout", synthetic_writer_layout_dng(orientation)),
        ];
        for (layout, file) in files {
            let path = root.join(format!("{layout}-{orientation}.dng"));
            std::fs::write(&path, file).expect("write the DNG");

            assert_libraw_reads_back(&path);
        }
    }
}

/// LibRaw refuses a picture with a side below 22 pixels ("unsupported file format"), so the writer's small byte golden
/// cannot be read back here.
#[test]
#[ignore = "native: needs libraw.dll and the golden DNG of the app's writer"]
fn libraw_reads_back_the_golden_dng_of_the_writer() {
    if !support::synthetic_native_ready() {
        return;
    }
    let root = pr_test_support::golden::repo_root();
    let found = [
        "tests/fixtures/dng/linear-u16-32x24.dng",
        "crates/pr-platform-win/tests/fixtures/dng/linear-u16-32x24.dng",
        "crates/pr-platform-win/tests/linear-u16-32x24.dng",
    ]
    .into_iter()
    .map(|relative| root.join(relative))
    .find(|path| path.is_file());
    let Some(path) = found else {
        eprintln!("skipped: the golden linear-u16-32x24.dng of the DNG writer is not in this tree yet");
        return;
    };

    assert_libraw_reads_back(&path);
}

#[test]
fn a_decoder_that_cannot_give_the_camera_colours_says_so() {
    let log = Log::default();

    let plain = PlainOnly
        .decode_camera(&request("C:\\x.raw"), HighlightMode::Blend, &CancelToken::new())
        .expect_err("refused");
    // The session of the fake reports no camera multiplier, as a runtime without the symbol does.
    let without = decoder(script(), &log)
        .decode_camera(&request("C:\\x.raw"), HighlightMode::Blend, &CancelToken::new())
        .expect_err("refused");

    for error in [plain, without] {
        assert!(matches!(error, DecodeError::NotSupported { .. }), "{error:?}");
        assert_eq!(error.message(), CAMERA_SPACE_UNAVAILABLE_MESSAGE);
    }
    let lines = log.lines();
    assert!(lines.iter().any(|line| line == "set_output_color(0)"), "{lines:?}");
    assert!(
        lines.iter().any(|line| line == "try_set_use_camera_wb(0,16,1)"),
        "{lines:?}"
    );
}

#[test]
fn an_own_dng_gives_no_camera_colours() {
    let log = Log::default();
    let mut request = request("C:\\a.dng");
    request.bytes = Some(Arc::from(tagged(Some(OWN), None)));

    let error = decoder(script(), &log)
        .decode_camera(&request, HighlightMode::Blend, &CancelToken::new())
        .expect_err("refused");

    assert!(matches!(error, DecodeError::NotSupported { .. }), "{error:?}");
    assert_eq!(error.message(), OWN_DNG_CAMERA_SPACE_MESSAGE);
    let lines = log.lines();
    assert!(!lines.iter().any(|line| line == "unpack"), "{lines:?}");
}
