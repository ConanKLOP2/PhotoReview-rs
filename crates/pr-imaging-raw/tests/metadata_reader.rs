//! Rust-only: `RawDecoder` as `pr_imaging::metadata_reader::ExifReader`. Synthetic containers only.

use std::fs;
use std::sync::Arc;

use pr_core::abstractions::SourceReadPriority;
use pr_imaging::decode_types::{
    DecodeRequest, DecodedImage, DecodedImageOptions, DecodedImageView, ImageInfo, PlatformImage,
};
use pr_imaging::decoder_traits::{DecodeError, ImageDecoder};
use pr_imaging::metadata_reader::{ExifRead, ExifReader, exif_from_jpeg_bytes};
use pr_imaging_raw::decoder::RawDecoder;
use pr_test_support::TempRoot;
use pr_test_support::raw::{build_raf, build_tiff, camera_exif_tiff, create_minimal_jpeg, jpeg_with_exif};

/// The inner decoder of a preview: reports the EXIF of the preview bytes it was given, as the real decoders do.
struct PreviewExif;

impl ImageDecoder for PreviewExif {
    fn decode(&self, request: &DecodeRequest) -> Result<Arc<dyn DecodedImageView>, DecodeError> {
        let bytes = request.bytes.as_ref().expect("preview bytes");
        let options = DecodedImageOptions {
            exif: exif_from_jpeg_bytes(bytes).summary().cloned(),
            ..DecodedImageOptions::default()
        };
        let image = DecodedImage::new(PlatformImage::Opaque(Arc::new(())), 64, 48, 0, options).expect("image");
        Ok(Arc::new(image))
    }

    fn read_info(&self, _: &str) -> Result<ImageInfo, DecodeError> {
        unreachable!("not used by these tests")
    }
}

fn camera_preview() -> Vec<u8> {
    jpeg_with_exif(&create_minimal_jpeg(640, 480), &camera_exif_tiff())
}

fn read(root: &TempRoot, name: &str, bytes: &[u8]) -> (ExifRead, String) {
    let path = root.join(name);
    fs::write(&path, bytes).expect("write fixture");
    let path = path.to_string_lossy().into_owned();
    let read = RawDecoder::new(Arc::new(PreviewExif)).read_exif(&path, SourceReadPriority::Preload);
    (read, path)
}

/// The EXIF a decode reports, from a fresh decoder so nothing is shared with the header read.
fn decoded_exif(path: &str) -> Option<pr_imaging::exif_summary::ExifSummary> {
    let decoder = RawDecoder::new(Arc::new(PreviewExif));
    let image = decoder.decode(&DecodeRequest::new(path, 0)).expect("decode");
    image.exif().cloned()
}

#[test]
fn container_exif_matches_the_decode() {
    let root = TempRoot::new("raw-exif-raf");
    let (read, path) = read(&root, "a.raf", &build_raf(Some(&camera_preview())));
    assert_eq!(read.summary().and_then(|s| s.iso), Some(400));
    assert_eq!(read.summary().cloned(), decoded_exif(&path));
}

#[test]
fn exif_only_in_the_preview_matches_the_decode() {
    let root = TempRoot::new("raw-exif-preview");
    let (read, path) = read(&root, "a.dng", &build_tiff(true, Some(&camera_preview()), 1, 42));
    assert_eq!(
        read.summary().and_then(|s| s.camera_model.as_deref()),
        Some("TestModel")
    );
    assert_eq!(read.summary().cloned(), decoded_exif(&path));
}

#[test]
fn a_raw_without_exif_is_absent() {
    let root = TempRoot::new("raw-exif-none");
    let (dng, _) = read(&root, "a.dng", &build_tiff(true, None, 1, 42));
    let (raf, _) = read(&root, "a.raf", &build_raf(None));
    assert_eq!((dng, raf), (ExifRead::Absent, ExifRead::Absent));
}

#[test]
fn a_broken_missing_or_unknown_file_is_failed() {
    let root = TempRoot::new("raw-exif-bad");
    let raf = build_raf(Some(&camera_preview()));
    assert_eq!(read(&root, "short.raf", &raf[..40]).0, ExifRead::Failed);
    assert_eq!(read(&root, "junk.dng", b"not a raw file").0, ExifRead::Failed);
    let decoder = RawDecoder::new(Arc::new(PreviewExif));
    let missing = root.join("missing.raf");
    assert_eq!(
        decoder.read_exif(&missing.to_string_lossy(), SourceReadPriority::Preload),
        ExifRead::Failed
    );
}

#[test]
fn a_cut_raw_never_panics_and_never_invents_exif() {
    let root = TempRoot::new("raw-exif-cut");
    let raf = build_raf(Some(&camera_preview()));
    let whole = read(&root, "whole.raf", &raf).0;
    for cut in (0..raf.len()).step_by(7) {
        let (part, _) = read(&root, "cut.raf", &raf[..cut]);
        if let Some(summary) = part.summary() {
            // A cut behind the EXIF block keeps every value.
            assert_eq!(Some(summary), whole.summary(), "cut at {cut}");
        }
    }
}
