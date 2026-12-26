//! Tests for the Rust-only PNG export. The chunk and publish tests use a synthetic encoder output and call no WIC; the
//! tests of the encoder itself are `#[ignore = "native: needs WIC"]`.
#![cfg(windows)]

use std::cell::Cell;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use pr_core::edit::srgb_icc::srgb_icc;
use pr_core::metadata::{TextField, TextValues, read_text};
use pr_core::sync::CancelToken;
use pr_imaging::decode_types::DecodeBox;
use pr_imaging::develop::raw_base::RgbU16;
use pr_imaging::pixels::{PixelBuffer, PixelLayout};
use pr_imaging::tiff;
use pr_platform_win::wic::cache_image::{
    PIXEL_FORMAT_24BPP_BGR, PIXEL_FORMAT_32BPP_BGRA, PIXEL_FORMAT_48BPP_BGR, PIXEL_FORMAT_48BPP_RGB, PngRows,
    bgrx32_to_png_row, decode, encode_png_rgb, png_rows, rgb16_to_png_row,
};
use pr_platform_win::wic::export::{ExportContent, ExportError, publish_export};
use pr_platform_win::wic::export_exif::ExportExif;
use pr_platform_win::wic::export_png::PngContent;
use pr_platform_win::wic::export_tiff::TiffContent;
use pr_test_support::FakeFileSystem;
use pr_test_support::raw::{TiffBytes, at, long};

const SIGNATURE: &[u8] = b"\x89PNG\r\n\x1a\n";

/// CRC-32 of PNG, from a table (the product computes it bit by bit).
fn crc(data: &[u8]) -> u32 {
    let table: Vec<u32> = (0..256u32)
        .map(|n| (0..8).fold(n, |c, _| if c & 1 == 1 { 0xEDB8_8320 ^ (c >> 1) } else { c >> 1 }))
        .collect();
    !data.iter().fold(u32::MAX, |c, &byte| {
        table[((c ^ u32::from(byte)) & 0xFF) as usize] ^ (c >> 8)
    })
}

fn chunk(kind: &[u8; 4], data: &[u8]) -> Vec<u8> {
    let mut out = (data.len() as u32).to_be_bytes().to_vec();
    out.extend_from_slice(kind);
    out.extend_from_slice(data);
    let checked = crc(&out[4..]);
    out.extend_from_slice(&checked.to_be_bytes());
    out
}

fn ihdr(width: u32, height: u32, depth: u8, colour: u8) -> Vec<u8> {
    let mut data = width.to_be_bytes().to_vec();
    data.extend_from_slice(&height.to_be_bytes());
    data.extend_from_slice(&[depth, colour, 0, 0, 0]);
    chunk(b"IHDR", &data)
}

/// The chunks as an encoder writes them; the data is not a real picture.
fn encoded(depth: u8) -> Vec<u8> {
    let mut file = SIGNATURE.to_vec();
    file.extend(ihdr(3, 2, depth, 2));
    file.extend(chunk(b"sRGB", &[0]));
    file.extend(chunk(b"gAMA", &45_455u32.to_be_bytes()));
    file.extend(chunk(b"cHRM", &[0; 32]));
    file.extend(chunk(b"pHYs", &[0; 9]));
    file.extend(chunk(b"iCCP", b"other"));
    file.extend(chunk(b"eXIf", b"other"));
    // Longer than a write block of the publisher.
    file.extend(chunk(b"IDAT", &[7; 70_000]));
    file.extend(chunk(b"IEND", &[]));
    file
}

fn bytes_of(content: &dyn ExportContent) -> Vec<u8> {
    let mut bytes = Vec::new();
    content.write_to(&mut bytes).expect("write");
    bytes
}

/// Type and data of every chunk; each CRC is checked and nothing may follow IEND.
fn chunks(file: &[u8]) -> Vec<([u8; 4], Vec<u8>)> {
    assert_eq!(&file[..8], SIGNATURE);
    let mut rest = &file[8..];
    let mut all = Vec::new();
    while !rest.is_empty() {
        let length = u32::from_be_bytes(rest[..4].try_into().expect("4 bytes")) as usize;
        let kind: [u8; 4] = rest[4..8].try_into().expect("4 bytes");
        let stored = u32::from_be_bytes(rest[8 + length..12 + length].try_into().expect("4 bytes"));
        assert_eq!(stored, crc(&rest[4..8 + length]), "CRC of {kind:?}");
        all.push((kind, rest[8..8 + length].to_vec()));
        rest = &rest[12 + length..];
    }
    all
}

fn data_of(file: &[u8], kind: &[u8; 4]) -> Vec<u8> {
    chunks(file)
        .into_iter()
        .find(|(found, _)| found == kind)
        .map(|(_, data)| data)
        .expect("chunk")
}

/// A zlib stream of stored blocks, with its checksum checked.
fn inflate_stored(stream: &[u8]) -> Vec<u8> {
    assert_eq!(u16::from_be_bytes([stream[0], stream[1]]) % 31, 0);
    assert_eq!(stream[0] & 0x0F, 8);
    let mut rest = &stream[2..];
    let mut out = Vec::new();
    loop {
        let last = rest[0];
        assert!(last <= 1, "a stored block");
        let length = u16::from_le_bytes([rest[1], rest[2]]);
        assert_eq!(!length, u16::from_le_bytes([rest[3], rest[4]]));
        out.extend_from_slice(&rest[5..5 + usize::from(length)]);
        rest = &rest[5 + usize::from(length)..];
        if last == 1 {
            break;
        }
    }
    let (mut low, mut high) = (1u32, 0u32);
    for &byte in &out {
        low = (low + u32::from(byte)) % 65_521;
        high = (high + low) % 65_521;
    }
    assert_eq!(rest, ((high << 16) | low).to_be_bytes());
    out
}

fn gps_source() -> Vec<u8> {
    TiffBytes::new(true, 260)
        .header(8)
        .ifd(8, 0, &[at(0x010F, 2, 6, 200), long(0x8825, 150)])
        .ifd(150, 0, &[at(0x0002, 2, 8, 230)])
        .put(200, b"Canon\0")
        .put(230, b"GPSHERE\0")
        .into_vec()
}

#[test]
fn the_export_has_its_own_profile_and_exif_and_no_colour_chunk_of_the_encoder() {
    let source = gps_source();
    for (sixteen, depth) in [(false, 8), (true, 16)] {
        let original = encoded(depth);
        let content = PngContent::from_encoded(original.clone(), sixteen, &ExportExif::of(&source)).expect("png");

        let file = bytes_of(&content);

        assert!(content.is_complete());
        assert_eq!(content.byte_len(), file.len() as u64);
        assert_eq!(content.extension(), "png");
        assert_eq!(bytes_of(&content), file, "a second writing gives the same bytes");
        let kinds: Vec<[u8; 4]> = chunks(&file).into_iter().map(|(kind, _)| kind).collect();
        assert_eq!(kinds, [*b"IHDR", *b"iCCP", *b"eXIf", *b"pHYs", *b"IDAT", *b"IEND"]);
        assert_eq!(data_of(&file, b"IDAT"), data_of(&original, b"IDAT"));
        let profile = data_of(&file, b"iCCP");
        assert_eq!(&profile[..6], b"sRGB\0\0");
        assert_eq!(inflate_stored(&profile[6..]), srgb_icc());
    }
}

#[test]
fn the_exif_chunk_is_the_block_of_an_export_without_gps() {
    let exif = ExportExif::of(&gps_source());
    let content = PngContent::from_encoded(encoded(8), false, &exif).expect("png");

    let block = data_of(&bytes_of(&content), b"eXIf");

    assert_eq!(block, exif.block(3, 2));
    let tags: Vec<u16> = (0..i32::from(tiff::read_u16(&block, 8, true)))
        .map(|index| tiff::read_u16(&block, 10 + index * 12, true))
        .collect();
    assert!(tags.contains(&0x010F), "{tags:?}");
    assert!(!tags.contains(&0x8825), "{tags:?}");
    assert!(!block.windows(7).any(|window| window == b"GPSHERE"));
}

#[test]
fn the_texts_are_an_itxt_chunk_before_the_picture() {
    let mut texts = TextValues::default();
    texts.values[TextField::Copyright.index()] = vec!["\u{a9} Ann".to_owned()];
    let exif = ExportExif::of(&gps_source()).with_texts(texts.clone()).expect("fits");

    let file = bytes_of(&PngContent::from_encoded(encoded(8), false, &exif).expect("png"));

    let kinds: Vec<[u8; 4]> = chunks(&file).into_iter().map(|(kind, _)| kind).collect();
    assert_eq!(
        kinds,
        [*b"IHDR", *b"iCCP", *b"eXIf", *b"iTXt", *b"pHYs", *b"IDAT", *b"IEND"]
    );
    let data = data_of(&file, b"iTXt");
    let packet = data
        .strip_prefix(b"XML:com.adobe.xmp\0\0\0\0\0")
        .expect("keyword, uncompressed, no language");
    assert_eq!(read_text(packet), Ok(texts));
}

#[test]
fn an_encoder_output_that_is_not_the_whole_rgb_png_asked_for_is_refused() {
    let whole = encoded(8);
    let with_header = |width, height, depth, colour| {
        let mut file = SIGNATURE.to_vec();
        file.extend(ihdr(width, height, depth, colour));
        file.extend(chunk(b"IEND", &[]));
        file
    };
    let mut after_end = whole.clone();
    after_end.push(0);
    let mut long_chunk = whole.clone();
    long_chunk[33..37].copy_from_slice(&u32::MAX.to_be_bytes());
    let mut no_signature = whole.clone();
    no_signature[0] = 0;
    for (name, file) in [
        ("empty", Vec::new()),
        ("cut header", whole[..32].to_vec()),
        ("no end", whole[..whole.len() - 12].to_vec()),
        ("cut end", whole[..whole.len() - 1].to_vec()),
        ("after the end", after_end),
        ("chunk past the file", long_chunk),
        ("no signature", no_signature),
        ("alpha", with_header(3, 2, 8, 6)),
        ("other depth", with_header(3, 2, 16, 2)),
        ("no width", with_header(0, 2, 8, 2)),
    ] {
        let result = PngContent::from_encoded(file, false, &ExportExif::of(&[]));

        assert!(matches!(result, Err(ExportError::BadContent)), "{name}: {result:?}");
    }
    assert!(PngContent::from_encoded(with_header(3, 2, 8, 2), false, &ExportExif::of(&[])).is_ok());
    // An 8-bit file is never taken for a 16-bit export.
    assert!(PngContent::from_encoded(whole, true, &ExportExif::of(&[])).is_err());
}

#[test]
fn a_png_is_published_as_png_and_an_existing_one_is_kept() {
    let disk = Arc::new(FakeFileSystem::new());
    disk.add_file(r"C:\photos\a.cr3", b"original");
    disk.add_file(r"C:\photos\Export\a.png", b"keep");
    let content = PngContent::from_encoded(encoded(8), false, &ExportExif::of(&[])).expect("png");

    let written = publish_export(
        disk.as_ref(),
        Path::new(r"C:\photos\a.cr3"),
        &content,
        &CancelToken::new(),
    )
    .expect("published");

    assert_eq!(written, PathBuf::from(r"C:\photos\Export\a (2).png"));
    assert_eq!(disk.file_content(&written), Some(bytes_of(&content)));
    assert_eq!(
        disk.file_content(r"C:\photos\Export\a.png").as_deref(),
        Some(&b"keep"[..])
    );
}

#[test]
fn only_the_asked_depth_without_alpha_is_written() {
    assert_eq!(png_rows(false, &PIXEL_FORMAT_24BPP_BGR), Some(PngRows::Bgr24));
    assert_eq!(png_rows(true, &PIXEL_FORMAT_48BPP_RGB), Some(PngRows::Rgb48));
    assert_eq!(png_rows(true, &PIXEL_FORMAT_48BPP_BGR), Some(PngRows::Bgr48));
    for (sixteen, format) in [
        (true, PIXEL_FORMAT_24BPP_BGR),
        (false, PIXEL_FORMAT_48BPP_RGB),
        (false, PIXEL_FORMAT_32BPP_BGRA),
        (true, PIXEL_FORMAT_32BPP_BGRA),
    ] {
        assert_eq!(png_rows(sixteen, &format), None, "{sixteen} {format:?}");
    }
}

#[test]
fn a_row_holds_each_level_in_the_channel_order_asked_for() {
    let source = [1, 2, 3, 4, 5, 6, 7, 8];
    for (rows, expected) in [
        (PngRows::Bgr24, &[1, 2, 3, 5, 6, 7][..]),
        (PngRows::Rgb48, &[3, 3, 2, 2, 1, 1, 7, 7, 6, 6, 5, 5][..]),
        (PngRows::Bgr48, &[1, 1, 2, 2, 3, 3, 5, 5, 6, 6, 7, 7][..]),
    ] {
        let mut row = vec![0; expected.len()];
        bgrx32_to_png_row(rows, &source, &mut row).expect("fits");
        assert_eq!(row, expected, "{rows:?}");
        let short = expected.len() - 1;
        assert!(bgrx32_to_png_row(rows, &source, &mut row[..short]).is_err(), "{rows:?}");
    }
}

/// Pixels whose channels differ from each other and from pixel to pixel.
fn gradient(width: i32, height: i32, layout: PixelLayout) -> Arc<PixelBuffer> {
    let mut pixels = PixelBuffer::allocate(width, height, layout).expect("allocate");
    for (index, byte) in pixels.bytes_mut().expect("bytes").iter_mut().enumerate() {
        *byte = (index % 251) as u8;
    }
    Arc::new(pixels)
}

fn colours(pixels: &PixelBuffer) -> Vec<u8> {
    let bytes = pixels.bytes().expect("bytes");
    bytes.chunks_exact(4).flat_map(|pixel| pixel[..3].to_vec()).collect()
}

fn decoded_colours(file: &[u8], width: i32, height: i32) -> Vec<u8> {
    let (decoded, _) = decode(file, Some(PixelLayout::Bgr32), DecodeBox::UNBOUNDED, width, height).expect("decode");
    colours(&decoded)
}

fn png_of(pixels: &Arc<PixelBuffer>, sixteen: bool) -> Vec<u8> {
    let content = PngContent::new(
        Arc::clone(pixels),
        sixteen,
        &ExportExif::of(&gps_source()),
        &CancelToken::new(),
    )
    .expect("png");
    assert!(content.is_complete());
    bytes_of(&content)
}

#[test]
#[ignore = "native: needs WIC"]
fn a_png_decodes_to_the_same_pixels_in_8_and_16_bits() {
    // The last size takes several bands.
    for (width, height) in [(1, 1), (3, 5), (301, 97), (65, 1500)] {
        let pixels = gradient(width, height, PixelLayout::Bgr32);
        for sixteen in [false, true] {
            let file = png_of(&pixels, sixteen);

            let header = data_of(&file, b"IHDR");
            assert_eq!(header[8..10], [if sixteen { 16 } else { 8 }, 2], "depth and RGB");
            let kinds: Vec<[u8; 4]> = chunks(&file).into_iter().map(|(kind, _)| kind).collect();
            assert!(
                !kinds.iter().any(|kind| [b"sRGB", b"gAMA", b"cHRM"].contains(&kind)),
                "{kinds:?}"
            );
            assert_eq!(
                decoded_colours(&file, width, height),
                colours(&pixels),
                "{width}x{height} {sixteen}"
            );
        }
    }
}

#[test]
#[ignore = "native: needs WIC"]
fn a_half_transparent_picture_has_the_same_colours_in_png_and_tiff() {
    let mut pixels = PixelBuffer::allocate(2, 1, PixelLayout::Pbgra32).expect("allocate");
    pixels
        .bytes_mut()
        .expect("bytes")
        .copy_from_slice(&[10, 20, 30, 128, 40, 50, 60, 0]);
    let pixels = Arc::new(pixels);
    let tiff = TiffContent::new(Arc::clone(&pixels), false, &ExportExif::of(&[])).expect("tiff");

    for file in [png_of(&pixels, false), png_of(&pixels, true), bytes_of(&tiff)] {
        assert_eq!(decoded_colours(&file, 2, 1), [10, 20, 30, 40, 50, 60]);
    }
}

#[test]
#[ignore = "native: needs WIC"]
fn a_cancel_is_seen_between_bands() {
    // Several bands in both depths.
    let pixels = gradient(64, 3000, PixelLayout::Bgr32);
    for sixteen in [false, true] {
        let asked = Cell::new(0);

        let result = encode_png_rgb(&pixels, sixteen, &|| {
            asked.set(asked.get() + 1);
            asked.get() == 2
        })
        .expect("no failure");

        assert!(result.is_none(), "{sixteen}");
        assert_eq!(asked.get(), 2, "{sixteen}");
    }
    let cancel = CancelToken::new();
    cancel.cancel();

    let result = PngContent::new(pixels, false, &ExportExif::of(&[]), &cancel);

    assert!(matches!(result, Err(ExportError::Canceled)), "{result:?}");
}

/// A picture whose samples are all different in their low bytes: 200 x 300, more than one band of the TIFF writer.
fn deep_gradient() -> Vec<u16> {
    (0..200 * 300 * 3).map(|index| (index % 65_521) as u16).collect()
}

#[test]
fn a_deep_tiff_ends_with_every_sample_little_endian() {
    let samples = deep_gradient();
    let picture = RgbU16::new(200, 300, samples.clone()).expect("picture");

    let content = TiffContent::deep(picture, &ExportExif::of(&[])).expect("tiff");
    let file = bytes_of(&content);

    assert!(content.is_complete());
    assert_eq!(content.byte_len(), file.len() as u64);
    let strips: Vec<u8> = samples.iter().flat_map(|sample| sample.to_le_bytes()).collect();
    assert_eq!(file[file.len() - strips.len()..], strips[..]);
}

#[test]
fn a_deep_row_holds_each_sample_in_the_channel_order_asked_for() {
    let source = [0x0102, 0x0304, 0x0506, 0x0708, 0x090A, 0x0B0C];
    for (rows, expected) in [
        (PngRows::Rgb48, source),
        (PngRows::Bgr48, [0x0506, 0x0304, 0x0102, 0x0B0C, 0x090A, 0x0708]),
    ] {
        let mut row = [0; 12];
        rgb16_to_png_row(rows, &source, &mut row).expect("fits");
        let expected: Vec<u8> = expected.iter().flat_map(|sample: &u16| sample.to_ne_bytes()).collect();
        assert_eq!(row[..], expected[..], "{rows:?}");
        assert_eq!(rgb16_to_png_row(rows, &source, &mut row[..11]), None, "{rows:?}");
    }
    assert_eq!(rgb16_to_png_row(PngRows::Bgr24, &source, &mut [0; 12]), None);
}

#[test]
#[ignore = "native: needs WIC"]
fn a_deep_png_keeps_the_low_bytes_of_its_samples() {
    let samples = deep_gradient();
    let flattened: Vec<u16> = samples.iter().map(|&sample| (sample >> 8) * 257).collect();
    let png = |samples: &[u16]| {
        let picture = RgbU16::new(200, 300, samples.to_vec()).expect("picture");
        let content = PngContent::deep(picture, &ExportExif::of(&[]), &CancelToken::new()).expect("png");
        assert!(content.is_complete());
        bytes_of(&content)
    };

    let file = png(&samples);

    assert_eq!(data_of(&file, b"IHDR")[8..10], [16, 2], "depth and RGB");
    assert_ne!(data_of(&file, b"IDAT"), data_of(&png(&flattened), b"IDAT"));
    // Red, green and blue of the file, as WIC gives them in 8 bits (blue, green, red).
    let decoded = decoded_colours(&file, 200, 300);
    for (from, to) in samples.chunks_exact(3).zip(decoded.chunks_exact(3)) {
        for (&sample, &level) in from.iter().zip(to.iter().rev()) {
            assert!(u16::from(level).abs_diff(sample / 257) <= 1, "{sample} {level}");
        }
    }
}
