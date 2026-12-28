//! Rust-only: the linear DNG writer. The files are read back by the small reader below; the golden file in
//! `tests/fixtures/dng` is also what `pr-imaging-raw` reads. All pictures are synthetic.
#![cfg(windows)]

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use pr_core::metadata::{TextField, TextValues};
use pr_core::sync::CancelToken;
use pr_platform_win::wic::cache_image::EncodeError;
use pr_platform_win::wic::export::{ExportContent, ExportError, publish_new_file};
use pr_platform_win::wic::export_dng::{DngContent, DngSpec};
use pr_platform_win::wic::export_exif::ExportExif;
use pr_test_support::FakeFileSystem;
use pr_test_support::raw::{TiffBytes, at, long};

const GOLDEN: &[u8] = include_bytes!("../fixtures/dng/linear-u16-8x6.dng");
/// The same picture at 32 x 24: LibRaw refuses a side below 22 pixels, so this is the one it reads back.
const LARGE: &[u8] = include_bytes!("../fixtures/dng/linear-u16-32x24.dng");
const MODEL: &str = "Synthetic linear camera";
/// SOI, a baseline frame header of 8 x 6 with three components, EOI.
const PREVIEW: [u8; 23] = [
    0xFF, 0xD8, 0xFF, 0xC0, 0, 17, 8, 0, 6, 0, 8, 3, 1, 0x11, 0, 2, 0x11, 1, 3, 0x11, 1, 0xFF, 0xD9,
];

fn samples(width: u32, height: u32) -> Vec<u16> {
    (0..width * height * 3)
        .map(|index| ((index * 4099) % 65536) as u16)
        .collect()
}

/// The picture of the golden file.
fn spec(exif: &ExportExif) -> DngSpec<'_> {
    DngSpec {
        width: 8,
        height: 6,
        samples: samples(8, 6),
        neutral: [0.5, 1.0, 0.625],
        baseline_exposure: 1.5,
        crop: Some((1, 1, 6, 4)),
        orientation: 6,
        preview_jpeg: PREVIEW.to_vec(),
        preview_width: 8,
        preview_height: 6,
        exif,
        xmp: None,
        camera_model: MODEL.to_owned(),
    }
}

fn sized(exif: &ExportExif, width: u32, height: u32) -> DngSpec<'_> {
    DngSpec {
        width,
        height,
        samples: samples(width, height),
        crop: None,
        ..spec(exif)
    }
}

fn bytes_of(content: &DngContent) -> Vec<u8> {
    let mut out = Vec::new();
    content.write_to(&mut out).expect("written");
    out
}

fn dng(spec: DngSpec<'_>) -> Vec<u8> {
    bytes_of(&DngContent::new(spec).expect("dng"))
}

fn u16_at(file: &[u8], at: usize) -> u16 {
    u16::from_le_bytes(file[at..at + 2].try_into().expect("two bytes"))
}

fn u32_at(file: &[u8], at: usize) -> u32 {
    u32::from_le_bytes(file[at..at + 4].try_into().expect("four bytes"))
}

struct Value {
    field_type: u16,
    count: u32,
    bytes: Vec<u8>,
}

impl Value {
    /// The elements of a SHORT or LONG value.
    fn numbers(&self) -> Vec<u32> {
        match self.field_type {
            3 => (0..self.count as usize)
                .map(|i| u32::from(u16_at(&self.bytes, i * 2)))
                .collect(),
            4 => (0..self.count as usize).map(|i| u32_at(&self.bytes, i * 4)).collect(),
            other => panic!("type {other} is not a whole number"),
        }
    }

    /// `(numerator, denominator)` of each rational, the numerator signed for SRATIONAL.
    fn rationals(&self) -> Vec<(i64, i64)> {
        (0..self.count as usize)
            .map(|i| {
                let numerator = u32_at(&self.bytes, i * 8);
                let numerator = if self.field_type == 10 {
                    i64::from(numerator as i32)
                } else {
                    i64::from(numerator)
                };
                (numerator, i64::from(u32_at(&self.bytes, i * 8 + 4)))
            })
            .collect()
    }
}

fn ifd(file: &[u8], offset: u32) -> BTreeMap<u16, Value> {
    let offset = offset as usize;
    let count = usize::from(u16_at(file, offset));
    let mut tags = BTreeMap::new();
    let mut previous = 0;
    for index in 0..count {
        let entry = offset + 2 + index * 12;
        let tag = u16_at(file, entry);
        assert!(tag > previous, "tags ascend");
        previous = tag;
        let field_type = u16_at(file, entry + 2);
        let values = u32_at(file, entry + 4);
        let size = match field_type {
            1 | 2 | 7 => 1,
            3 => 2,
            4 => 4,
            5 | 10 => 8,
            other => panic!("type {other}"),
        } * values as usize;
        let start = if size <= 4 {
            entry + 8
        } else {
            u32_at(file, entry + 8) as usize
        };
        let value = Value {
            field_type,
            count: values,
            bytes: file[start..start + size].to_vec(),
        };
        tags.insert(tag, value);
    }
    assert_eq!(u32_at(file, offset + 2 + count * 12), 0, "no next IFD");
    tags
}

fn main_ifd(file: &[u8]) -> BTreeMap<u16, Value> {
    assert_eq!(&file[..4], b"II*\0");
    ifd(file, u32_at(file, 4))
}

fn raw_ifd(file: &[u8]) -> BTreeMap<u16, Value> {
    ifd(file, main_ifd(file)[&330].numbers()[0])
}

/// The samples of the raw picture, from its strips, which must follow each other up to the end of the file.
fn strip_samples(file: &[u8]) -> Vec<u16> {
    let raw = raw_ifd(file);
    let offsets = raw[&273].numbers();
    let counts = raw[&279].numbers();
    assert_eq!(offsets.len(), counts.len());
    assert_eq!(offsets[0] % 2, 0);
    let mut end = offsets[0];
    for (&offset, &count) in offsets.iter().zip(&counts) {
        assert_eq!(offset, end);
        end += count;
    }
    assert_eq!(end as usize, file.len());
    file[offsets[0] as usize..]
        .chunks_exact(2)
        .map(|pair| u16::from_le_bytes([pair[0], pair[1]]))
        .collect()
}

#[test]
fn the_golden_picture_is_written_byte_for_byte() {
    let exif = ExportExif::of(&[]);
    let content = DngContent::new(spec(&exif)).expect("dng");

    let file = bytes_of(&content);

    assert!(content.is_complete());
    assert_eq!(content.extension(), "dng");
    assert_eq!(content.byte_len(), file.len() as u64);
    assert_eq!(bytes_of(&content), file, "a second writing gives the same bytes");
    assert_eq!(file, GOLDEN);
}

#[test]
fn the_first_directory_is_the_preview_with_the_dng_tags() {
    let file = dng(spec(&ExportExif::of(&[])));
    let main = main_ifd(&file);

    for (tag, expected) in [
        (254, vec![1]),
        (256, vec![8]),
        (257, vec![6]),
        (258, vec![8, 8, 8]),
        (259, vec![7]),
        (262, vec![6]),
        (274, vec![6]),
        (277, vec![3]),
        (278, vec![6]),
        (279, vec![23]),
        (284, vec![1]),
        (50778, vec![21]),
    ] {
        assert_eq!(main[&tag].numbers(), expected, "tag {tag}");
    }
    let start = main[&273].numbers()[0] as usize;
    assert_eq!(file[start..start + PREVIEW.len()], PREVIEW);
    assert!(!main.contains_key(&271), "no Make without a source");
    assert_eq!(main[&272].bytes, b"Synthetic linear camera\0");
    assert_eq!(main[&305].bytes, b"PhotoReviewRs\0");
    assert_eq!(main[&50708].bytes, b"Synthetic linear camera\0");
    assert_eq!(main[&50706].bytes, [1, 4, 0, 0]);
    assert_eq!(main[&50707].bytes, [1, 2, 0, 0]);
    // XYZ to linear sRGB with the rows scaled by the neutral: 0.5, 1, 0.625.
    let matrix = [
        16_202_271, -7_685_693, -2_492_657, -9_692_660, 18_760_108, 415_560, 347_771, -1_275_162, 6_607_658,
    ];
    assert_eq!(main[&50721].field_type, 10);
    assert_eq!(main[&50721].rationals(), matrix.map(|value| (value, 10_000_000)));
    assert_eq!(main[&50728].field_type, 5);
    assert_eq!(
        main[&50728].rationals(),
        [(500_000, 1_000_000), (1_000_000, 1_000_000), (625_000, 1_000_000)]
    );
    assert_eq!(main[&50730].field_type, 10);
    assert_eq!(main[&50730].rationals(), [(1_500_000, 1_000_000)]);
    let exif = ifd(&file, main[&34665].numbers()[0]);
    assert_eq!(exif[&0xA002].numbers(), [6]);
    assert_eq!(exif[&0xA003].numbers(), [4]);
}

#[test]
fn the_sub_directory_is_the_linear_picture() {
    let file = dng(spec(&ExportExif::of(&[])));
    let raw = raw_ifd(&file);

    for (tag, expected) in [
        (254, vec![0]),
        (256, vec![8]),
        (257, vec![6]),
        (258, vec![16, 16, 16]),
        (259, vec![1]),
        (262, vec![34892]),
        (277, vec![3]),
        (284, vec![1]),
        (50714, vec![0, 0, 0]),
        (50717, vec![65535, 65535, 65535]),
        (50719, vec![1, 1]),
        (50720, vec![6, 4]),
    ] {
        assert_eq!(raw[&tag].numbers(), expected, "tag {tag}");
    }
    assert_eq!(strip_samples(&file), samples(8, 6));
}

#[test]
fn white_balanced_samples_keep_the_srgb_matrix() {
    let exif = ExportExif::of(&[]);
    let file = dng(DngSpec {
        neutral: [1.0; 3],
        ..spec(&exif)
    });

    let numerators = [
        32_404_542,
        -15_371_385,
        -4_985_314,
        -9_692_660,
        18_760_108,
        415_560,
        556_434,
        -2_040_259,
        10_572_252,
    ];
    assert_eq!(
        main_ifd(&file)[&50721].rationals(),
        numerators.map(|value| (value, 10_000_000))
    );
}

#[test]
fn a_negative_exposure_and_the_whole_picture_are_written() {
    let exif = ExportExif::of(&[]);
    let file = dng(DngSpec {
        baseline_exposure: -0.25,
        ..sized(&exif, 3, 5)
    });

    assert_eq!(main_ifd(&file)[&50730].rationals(), [(-250_000, 1_000_000)]);
    let raw = raw_ifd(&file);
    assert_eq!(raw[&50719].numbers(), [0, 0]);
    assert_eq!(raw[&50720].numbers(), [3, 5]);
}

#[test]
fn odd_sizes_keep_every_sample() {
    let exif = ExportExif::of(&[]);
    // The last has rows longer than a strip and more than one band of samples.
    for (width, height, strips) in [(1, 1, 1), (3, 5, 1), (30_001, 3, 3)] {
        let file = dng(sized(&exif, width, height));

        assert_eq!(raw_ifd(&file)[&273].count, strips, "{width}x{height}");
        assert_eq!(strip_samples(&file), samples(width, height), "{width}x{height}");
    }
}

#[test]
fn a_size_of_zero_and_samples_that_do_not_fill_the_size_are_refused() {
    let exif = ExportExif::of(&[]);
    for (width, height, count) in [(0, 6, 0), (8, 0, 0), (8, 6, 143), (8, 6, 145)] {
        let result = DngContent::new(DngSpec {
            width,
            height,
            samples: vec![0; count],
            crop: None,
            ..spec(&exif)
        });

        assert!(
            matches!(result, Err(ExportError::BadContent)),
            "{width}x{height}, {count}: {result:?}"
        );
    }
}

#[test]
fn a_picture_above_four_gib_is_refused_before_anything_is_built() {
    let exif = ExportExif::of(&[]);
    for (width, height) in [(40_000, 40_000), (u32::MAX, u32::MAX)] {
        let result = DngContent::new(DngSpec {
            width,
            height,
            samples: Vec::new(),
            crop: None,
            ..spec(&exif)
        });

        assert!(
            matches!(result, Err(ExportError::Encode(EncodeError::TooLarge { .. }))),
            "{width}x{height}: {result:?}"
        );
    }
}

#[test]
fn values_out_of_range_are_refused() {
    let exif = ExportExif::of(&[]);
    let changes: [fn(&mut DngSpec<'_>); 18] = [
        |s| s.orientation = 0,
        |s| s.orientation = 9,
        |s| s.neutral = [0.0, 1.0, 1.0],
        |s| s.neutral = [1.0, -1.0, 1.0],
        |s| s.neutral = [1.0, 1.000_001, 1.0],
        |s| s.neutral = [1.0, 1.0, f64::NAN],
        |s| s.baseline_exposure = f64::NAN,
        |s| s.baseline_exposure = f64::INFINITY,
        |s| s.crop = Some((0, 0, 0, 4)),
        |s| s.crop = Some((3, 0, 6, 4)),
        |s| s.crop = Some((0, 3, 8, 4)),
        |s| s.crop = Some((u32::MAX, 0, 2, 2)),
        |s| s.preview_width = 0,
        |s| s.preview_jpeg = PREVIEW[..PREVIEW.len() - 2].to_vec(),
        |s| s.preview_jpeg = PREVIEW[2..].to_vec(),
        |s| s.camera_model = "  ".to_owned(),
        |s| s.camera_model = "a\0b".to_owned(),
        |s| s.xmp = Some(vec![b' '; 16 * 1024 * 1024 + 1]),
    ];
    for (index, change) in changes.into_iter().enumerate() {
        let mut picture = spec(&exif);
        change(&mut picture);

        let result = DngContent::new(picture);

        assert!(
            matches!(result, Err(ExportError::BadContent)),
            "change {index}: {result:?}"
        );
    }
}

#[test]
fn the_camera_tags_of_the_source_are_kept_and_its_gps_is_not() {
    let source = TiffBytes::new(true, 260)
        .header(8)
        .ifd(8, 0, &[at(0x010F, 2, 6, 200), at(0x0110, 2, 8, 210), long(0x8825, 150)])
        .ifd(150, 0, &[at(0x0002, 2, 8, 230)])
        .put(200, b"Canon\0")
        .put(210, b"EOS R50\0")
        .put(230, b"GPSHERE\0")
        .into_vec();

    let file = dng(spec(&ExportExif::of(&source)));

    let main = main_ifd(&file);
    assert_eq!(main[&271].bytes, b"Canon\0");
    assert_eq!(main[&272].bytes, b"EOS R50\0");
    assert_eq!(main[&50708].bytes, b"Synthetic linear camera\0");
    assert!(!main.contains_key(&0x8825));
    assert!(!ifd(&file, main[&34665].numbers()[0]).contains_key(&0x8825));
    assert!(!file.windows(7).any(|window| window == b"GPSHERE"));
}

#[test]
fn the_given_xmp_packet_is_in_the_first_directory() {
    let exif = ExportExif::of(&[]);
    let packet = b"<x:xmpmeta/>".to_vec();

    let file = dng(DngSpec {
        xmp: Some(packet.clone()),
        ..spec(&exif)
    });

    let main = main_ifd(&file);
    assert_eq!(main[&700].field_type, 1);
    assert_eq!(main[&700].bytes, packet);
    assert!(!main_ifd(&dng(spec(&exif))).contains_key(&700));
}

#[test]
fn the_xmp_of_the_source_texts_is_written_unless_another_is_given() {
    let mut texts = TextValues::default();
    texts.values[TextField::Title.index()] = vec!["Synthetic title".to_owned()];
    let exif = ExportExif::of(&[]).with_texts(texts).expect("fits");

    let file = dng(spec(&exif));

    let main = main_ifd(&file);
    assert_eq!(main[&700].field_type, 1);
    assert!(main[&700].bytes.windows(15).any(|window| window == b"Synthetic title"));

    let packet = b"<x:xmpmeta/>".to_vec();
    let file = dng(DngSpec {
        xmp: Some(packet.clone()),
        ..spec(&exif)
    });

    assert_eq!(main_ifd(&file)[&700].bytes, packet);
}

#[test]
fn the_picture_is_published_as_a_new_file_and_verified() {
    let disk = Arc::new(FakeFileSystem::new());
    disk.add_dir(r"C:\photos");
    let content = DngContent::new(spec(&ExportExif::of(&[]))).expect("dng");

    let written = publish_new_file(
        disk.as_ref(),
        Path::new(r"C:\photos\Merged"),
        &|_| Some("a.dng".to_owned()),
        &content,
        &CancelToken::new(),
    )
    .expect("published");

    assert_eq!(written, PathBuf::from(r"C:\photos\Merged\a.dng"));
    assert_eq!(disk.file_content(&written).as_deref(), Some(GOLDEN));
}

#[test]
fn the_32_by_24_golden_is_what_the_writer_makes() {
    let exif = ExportExif::of(&[]);
    let made = dng(sized(&exif, 32, 24));
    if std::env::var_os("PHOTOREVIEW_RS_WRITE_DNG_GOLDEN").is_some() {
        std::fs::write(
            Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/dng/linear-u16-32x24.dng"),
            &made,
        )
        .expect("write the golden");
    }
    assert_eq!(made, LARGE);
}
