//! Rust-only: `pr_imaging::metadata_reader` (header-only EXIF). No C# twin.

use std::fs;
use std::io::{self, Cursor, Read};

use pr_core::abstractions::{PhysicalSourceReader, SourceReadPriority};
use pr_imaging::exif_parser::{self, ExifScan};
use pr_imaging::metadata_reader::{
    ExifRead, ExifReader, JPEG_HEADER_CHUNK, JPEG_HEADER_LIMIT, JpegHeaderExifReader, exif_from_jpeg_bytes,
    read_jpeg_header,
};
use pr_test_support::TempRoot;
use pr_test_support::raw::{camera_exif_tiff, create_minimal_jpeg, jpeg_with_exif};
use std::sync::Arc;

/// Counts the bytes handed out, at most `step` per call.
struct Counting {
    inner: Cursor<Vec<u8>>,
    step: usize,
    total: usize,
}

impl Counting {
    fn new(bytes: Vec<u8>) -> Self {
        Self {
            inner: Cursor::new(bytes),
            step: usize::MAX,
            total: 0,
        }
    }
}

impl Read for Counting {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let len = buf.len().min(self.step);
        let read = self.inner.read(&mut buf[..len])?;
        self.total += read;
        Ok(read)
    }
}

fn camera_jpeg() -> Vec<u8> {
    jpeg_with_exif(&create_minimal_jpeg(64, 48), &camera_exif_tiff())
}

/// `segments` full-size APP2 segments before the Exif APP1, then `tail` bytes of image data.
fn padded_jpeg(segments: usize, tail: usize) -> Vec<u8> {
    let jpeg = camera_jpeg();
    let mut out = vec![0xFF, 0xD8];
    for _ in 0..segments {
        out.extend_from_slice(&[0xFF, 0xE2, 0xFF, 0xFF]);
        out.resize(out.len() + 0xFFFD, 0);
    }
    out.extend_from_slice(&jpeg[2..]);
    out.resize(out.len() + tail, 0x55);
    out
}

#[test]
fn camera_fields_are_the_values_of_the_decode_parser() {
    let jpeg = camera_jpeg();
    let ExifRead::Found(summary) = exif_from_jpeg_bytes(&jpeg) else {
        panic!("expected EXIF");
    };
    assert_eq!(Some(&summary), exif_parser::try_parse_jpeg(&jpeg).as_ref());
    assert_eq!(summary.camera_make.as_deref(), Some("TestMake"));
    assert_eq!(summary.camera_model.as_deref(), Some("TestModel"));
    assert_eq!(summary.lens_model.as_deref(), Some("TestLens 50mm"));
    assert_eq!(summary.iso, Some(400));
    assert!(summary.date_taken.is_some());
}

#[test]
fn a_large_file_costs_one_chunk() {
    let mut stream = Counting::new(padded_jpeg(0, 2 * JPEG_HEADER_LIMIT));
    assert!(matches!(read_jpeg_header(&mut stream), ExifRead::Found(_)));
    assert_eq!(stream.total, JPEG_HEADER_CHUNK);
}

#[test]
fn exif_behind_the_first_chunk_is_found_with_short_reads() {
    let mut stream = Counting::new(padded_jpeg(2, 2 * JPEG_HEADER_LIMIT));
    stream.step = 1000;
    assert!(matches!(read_jpeg_header(&mut stream), ExifRead::Found(_)));
    assert!(stream.total > JPEG_HEADER_CHUNK && stream.total <= JPEG_HEADER_LIMIT);
}

#[test]
fn exif_behind_the_bound_is_failed_and_never_read_past_it() {
    let mut stream = Counting::new(padded_jpeg(5, 0));
    assert_eq!(read_jpeg_header(&mut stream), ExifRead::Failed);
    assert_eq!(stream.total, JPEG_HEADER_LIMIT);
}

#[test]
fn a_jpeg_without_exif_is_absent() {
    let mut stream = Counting::new(create_minimal_jpeg(64, 48));
    assert_eq!(read_jpeg_header(&mut stream), ExifRead::Absent);
}

#[test]
fn an_unusable_exif_block_is_absent() {
    let jpeg = jpeg_with_exif(&create_minimal_jpeg(64, 48), b"garbage!garbage!");
    assert_eq!(exif_from_jpeg_bytes(&jpeg), ExifRead::Absent);
}

#[test]
fn a_bad_header_is_failed() {
    let not_jpeg = b"II*\0not a jpeg at all".as_slice();
    let no_marker = [0xFF, 0xD8, 0x00, 0x01, 0x02, 0x03].as_slice();
    let stuffed = [0xFF, 0xD8, 0xFF, 0x00, 0x00, 0x04].as_slice();
    let short_length = [0xFF, 0xD8, 0xFF, 0xE0, 0x00, 0x01, 0x00].as_slice();
    for bytes in [&[][..], not_jpeg, no_marker, stuffed, short_length] {
        assert_eq!(exif_from_jpeg_bytes(bytes), ExifRead::Failed, "{bytes:?}");
        assert_eq!(exif_parser::find_exif_tiff_block(bytes), b"");
    }
    for bytes in [not_jpeg, no_marker, stuffed, short_length] {
        assert_eq!(exif_parser::scan_exif(bytes), ExifScan::Corrupt, "{bytes:?}");
    }
}

#[test]
fn a_cut_file_is_failed_until_the_exif_block_is_whole() {
    let jpeg = camera_jpeg();
    let block_end = 2 + 4 + 6 + camera_exif_tiff().len();
    for cut in 0..jpeg.len() {
        let read = exif_from_jpeg_bytes(&jpeg[..cut]);
        if cut < block_end {
            assert_eq!(read, ExifRead::Failed, "cut at {cut}");
        } else {
            assert!(matches!(read, ExifRead::Found(_)), "cut at {cut}");
        }
    }
}

#[test]
fn the_file_reader_reads_a_file_and_fails_on_a_missing_one() {
    let root = TempRoot::new("metadata-reader");
    let path = root.join("photo.jpg");
    fs::write(&path, camera_jpeg()).expect("write fixture");
    let reader = JpegHeaderExifReader::new(Arc::new(PhysicalSourceReader));
    let found = reader.read_exif(&path.to_string_lossy(), SourceReadPriority::Preload);
    assert_eq!(found, exif_from_jpeg_bytes(&camera_jpeg()));
    assert!(found.summary().is_some());
    let missing = root.join("missing.jpg");
    assert_eq!(
        reader.read_exif(&missing.to_string_lossy(), SourceReadPriority::Preload),
        ExifRead::Failed
    );
}
