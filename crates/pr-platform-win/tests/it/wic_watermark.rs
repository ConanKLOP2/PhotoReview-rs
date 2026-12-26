//! Rust-only (Lightroom E5): `WicWatermarkRaster` over an in-memory file system, with the real WIC, DirectWrite and
//! software Direct2D. Nothing is shown and no file of the machine is touched.
#![cfg(windows)]

use std::sync::Arc;

use pr_core::edit::export_settings::{Watermark, WatermarkAnchor, WatermarkSource};
use pr_imaging::pixel_memory::PixelBufferImageCodec;
use pr_imaging::pixels::{PixelBuffer, PixelLayout};
use pr_imaging::watermark::WatermarkRaster;
use pr_platform_win::physical_memory::WindowsPhysicalMemory;
use pr_platform_win::wic::decoder::WicDirectDecoder;
use pr_platform_win::wic::interop::outstanding_on_this_thread;
use pr_platform_win::wic::watermark::{MAX_PICTURE_BYTES, WicWatermarkRaster};
use pr_test_support::FakeFileSystem;

const PICTURE: &str = r"C:\logos\me.bmp";

fn raster(disk: &Arc<FakeFileSystem>) -> WicWatermarkRaster {
    let decoder = WicDirectDecoder::new(PixelBufferImageCodec::shared(), None, Arc::new(WindowsPhysicalMemory));
    WicWatermarkRaster::new(disk.clone(), Arc::new(decoder))
}

fn text(text: &str, shadow: bool) -> Watermark {
    Watermark {
        source: WatermarkSource::Text {
            text: text.to_owned(),
            white: true,
            shadow,
        },
        anchor: WatermarkAnchor::BottomRight,
        size: 10,
        opacity: 100,
        margin: 3,
    }
}

fn picture() -> Watermark {
    Watermark {
        source: WatermarkSource::Image {
            path: PICTURE.to_owned(),
        },
        anchor: WatermarkAnchor::BottomRight,
        size: 20,
        opacity: 100,
        margin: 3,
    }
}

/// An uncompressed 24-bit bitmap of 2 x 1 white pixels.
fn bitmap() -> Vec<u8> {
    let mut bytes = b"BM".to_vec();
    for value in [62_u32, 0, 54, 40, 2, 1] {
        bytes.extend_from_slice(&value.to_le_bytes());
    }
    bytes.extend_from_slice(&1_u16.to_le_bytes());
    bytes.extend_from_slice(&24_u16.to_le_bytes());
    for value in [0_u32, 8, 2835, 2835, 0, 0] {
        bytes.extend_from_slice(&value.to_le_bytes());
    }
    bytes.extend_from_slice(&[255, 255, 255, 255, 255, 255, 0, 0]);
    bytes
}

fn alphas(overlay: &PixelBuffer) -> Vec<u8> {
    let bytes = overlay.bytes().expect("bytes");
    bytes.chunks_exact(4).map(|pixel| pixel[3]).collect()
}

#[test]
fn a_text_gives_premultiplied_alpha_and_leaves_no_com_object() {
    let disk = Arc::new(FakeFileSystem::new());
    let before = outstanding_on_this_thread();

    let overlay = raster(&disk)
        .raster(&text("Ảnh của tôi", true), 600, 400)
        .expect("a text");

    assert_eq!(outstanding_on_this_thread(), before);
    assert_eq!(overlay.layout(), PixelLayout::Pbgra32);
    let alphas = alphas(&overlay);
    assert!(alphas.iter().any(|&alpha| alpha > 0));
    assert!(alphas.contains(&0));
    assert!(
        overlay
            .bytes()
            .expect("bytes")
            .chunks_exact(4)
            .all(|pixel| pixel[..3].iter().all(|&colour| colour <= pixel[3]))
    );
}

#[test]
fn a_long_text_is_made_smaller_until_it_fits_between_the_margins() {
    let disk = Arc::new(FakeFileSystem::new());
    let long = "W".repeat(200);

    let overlay = raster(&disk).raster(&text(&long, false), 600, 400).expect("a text");

    // 600 less two margins of 12, give or take the rounding of the glyph advances.
    assert!(overlay.width() <= 580, "{}", overlay.width());
    assert!(overlay.height() < 40, "{}", overlay.height());
}

#[test]
fn a_picture_is_decoded_resized_and_opaque() {
    let disk = Arc::new(FakeFileSystem::new());
    disk.add_file(PICTURE, &bitmap());
    let before = outstanding_on_this_thread();

    let overlay = raster(&disk).raster(&picture(), 100, 100).expect("a picture");

    assert_eq!(outstanding_on_this_thread(), before);
    assert_eq!((overlay.width(), overlay.height()), (20, 10));
    assert_eq!(overlay.layout(), PixelLayout::Pbgra32);
    assert!(alphas(&overlay).iter().all(|&alpha| alpha == 255));
}

#[test]
fn a_missing_a_too_large_and_an_unreadable_picture_are_refused() {
    let disk = Arc::new(FakeFileSystem::new());
    let raster = raster(&disk);
    let refused = || raster.raster(&picture(), 100, 100).expect_err("refused");

    assert!(refused().contains("cannot be read"));
    disk.add_file(PICTURE, &vec![0; usize::try_from(MAX_PICTURE_BYTES).expect("size") + 1]);
    assert!(refused().contains("larger than 20 MiB"));
    disk.add_file(PICTURE, b"not a picture");
    assert!(refused().contains("cannot be read"));
}
