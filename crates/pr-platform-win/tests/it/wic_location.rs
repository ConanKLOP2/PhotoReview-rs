//! The position read through the WIC metadata query reader (`wic/exif_reader.rs`).
#![cfg(windows)]

use std::sync::Arc;

use pr_core::catalog::explorer_types::Guid;
use pr_imaging::gps::LocationRead;
use pr_platform_win::wic::exif_reader::{
    CONTAINER_FORMAT_BMP, CONTAINER_FORMAT_GIF, CONTAINER_FORMAT_HEIF, CONTAINER_FORMAT_JPEG, CONTAINER_FORMAT_TIFF,
    DecoderContainer, FrameMetadata, HResult, MetadataQueryReader, PROP_VARIANT_DATA_OFFSET, PROP_VARIANT_SIZE,
    PropVariant, VT_VECTOR, VariantMemory, decode_rationals, read_frame_location,
};
use pr_platform_win::wic::interop::{
    Com, ComStream, create_decoder_from_stream, create_factory, get_frame, get_metadata_query_reader,
};
use windows::Win32::Graphics::Imaging::{
    GUID_ContainerFormatBmp, GUID_ContainerFormatGif, GUID_ContainerFormatHeif, IWICBitmapDecoder,
    IWICBitmapFrameDecode, IWICMetadataQueryReader, WICDecodeMetadataCacheOnDemand,
};
use windows::Win32::System::Com::StructuredStorage::PROPVARIANT;
use windows::core::PCWSTR;

const E_FAIL: HResult = 0x8000_4005u32 as i32;
const NOT_FOUND: HResult = 0x8898_2F40u32 as i32;
const VT_UI8: u16 = 21;

/// Elements of a rational vector at address 0x1000, eight bytes apart.
struct Elements([u64; 3]);

impl VariantMemory for Elements {
    fn utf8_z(&self, _addr: usize) -> String {
        unreachable!("no text")
    }
    fn utf16_z(&self, _addr: usize) -> String {
        unreachable!("no text")
    }
    fn u16_at(&self, _addr: usize) -> u16 {
        unreachable!("no 16-bit element")
    }
    fn u32_at(&self, _addr: usize) -> u32 {
        unreachable!("no 32-bit element")
    }
    fn u64_at(&self, addr: usize) -> u64 {
        self.0[(addr - 0x1000) / 8]
    }
}

fn vector(count: i32) -> [u8; PROP_VARIANT_SIZE] {
    let mut raw = [0u8; PROP_VARIANT_SIZE];
    raw[..2].copy_from_slice(&(VT_VECTOR | VT_UI8).to_le_bytes());
    let at = PROP_VARIANT_DATA_OFFSET;
    raw[at..at + 4].copy_from_slice(&count.to_le_bytes());
    let pointer = at + size_of::<usize>();
    raw[pointer..pointer + size_of::<usize>()].copy_from_slice(&0x1000usize.to_le_bytes());
    raw
}

#[test]
fn every_element_of_a_rational_vector_is_decoded() {
    let packed = |n: u64, d: u64| n | (d << 32);
    let memory = Elements([packed(10, 1), packed(46, 1), packed(3000, 100)]);
    assert_eq!(decode_rationals(&vector(3), &memory), [(10, 1), (46, 1), (3000, 100)]);
    for count in [-1, 0, 4] {
        assert!(decode_rationals(&vector(count), &memory).is_empty(), "count {count}");
    }
    let mut scalar = [0u8; PROP_VARIANT_SIZE];
    scalar[..2].copy_from_slice(&VT_UI8.to_le_bytes());
    scalar[PROP_VARIANT_DATA_OFFSET..PROP_VARIANT_DATA_OFFSET + 8].copy_from_slice(&packed(125, 10).to_le_bytes());
    assert_eq!(decode_rationals(&scalar, &memory), [(125, 10)]);
    assert!(decode_rationals(&[0u8; PROP_VARIANT_SIZE], &memory).is_empty());
}

#[test]
fn the_containers_are_the_ones_of_wincodec() {
    for (ours, theirs) in [
        (CONTAINER_FORMAT_BMP, GUID_ContainerFormatBmp),
        (CONTAINER_FORMAT_GIF, GUID_ContainerFormatGif),
        (CONTAINER_FORMAT_HEIF, GUID_ContainerFormatHeif),
    ] {
        let mut bytes = [0u8; 16];
        bytes[..4].copy_from_slice(&theirs.data1.to_le_bytes());
        bytes[4..6].copy_from_slice(&theirs.data2.to_le_bytes());
        bytes[6..8].copy_from_slice(&theirs.data3.to_le_bytes());
        bytes[8..].copy_from_slice(&theirs.data4);
        assert_eq!(ours, Guid(bytes));
    }
}

/// Answers `/ifd` with `root` and every other query with `item`, always with an empty value.
#[derive(Clone, Copy)]
struct Answers {
    root: HResult,
    item: HResult,
}

impl MetadataQueryReader for Answers {
    fn get_metadata_by_name(&self, name: &str, _value: &mut PropVariant) -> HResult {
        if name == "/ifd" { self.root } else { self.item }
    }
}

struct Frame(Option<Answers>);

impl FrameMetadata for Frame {
    type Reader = Answers;

    fn metadata_query_reader(&self) -> Result<Answers, HResult> {
        self.0.ok_or(E_FAIL)
    }
}

struct Container(Result<Guid, HResult>);

impl DecoderContainer for Container {
    fn container_format(&self) -> Result<Guid, HResult> {
        self.0
    }
}

#[test]
fn a_missing_item_is_absent_and_a_query_error_is_failed() {
    let read =
        |container, root, item| read_frame_location(&Frame(Some(Answers { root, item })), &Container(Ok(container)));
    for container in [CONTAINER_FORMAT_TIFF, CONTAINER_FORMAT_HEIF] {
        assert_eq!(read(container, 0, NOT_FOUND), LocationRead::Absent);
        assert!(matches!(read(container, 0, E_FAIL), LocationRead::Failed(_)));
        assert!(matches!(read(container, NOT_FOUND, NOT_FOUND), LocationRead::Failed(_)));
    }
    for container in [CONTAINER_FORMAT_BMP, CONTAINER_FORMAT_GIF] {
        assert_eq!(read(container, E_FAIL, E_FAIL), LocationRead::Absent);
    }
    // A container that can hold a position and is not read must not claim there is none.
    assert!(matches!(
        read(CONTAINER_FORMAT_JPEG, 0, NOT_FOUND),
        LocationRead::Failed(_)
    ));
    let unreadable = read_frame_location(&Frame(None), &Container(Ok(CONTAINER_FORMAT_TIFF)));
    assert!(matches!(unreadable, LocationRead::Failed(_)));
    let unknown = read_frame_location(&Frame(None), &Container(Err(E_FAIL)));
    assert!(matches!(unknown, LocationRead::Failed(_)));
}

struct NativeReader(Com<IWICMetadataQueryReader>);

impl MetadataQueryReader for NativeReader {
    fn get_metadata_by_name(&self, name: &str, value: &mut PropVariant) -> HResult {
        let wide: Vec<u16> = name.encode_utf16().chain(std::iter::once(0)).collect();
        // SAFETY: `wide` is NUL-terminated and outlives the call; `value` is a live 24-byte, 8-byte aligned buffer, the
        // size and alignment of a PROPVARIANT, that the callee fills.
        let result = unsafe {
            self.0
                .GetMetadataByName(PCWSTR(wide.as_ptr()), value.as_mut_ptr().cast::<PROPVARIANT>())
        };
        match result {
            Ok(()) => 0,
            Err(error) => error.code().0,
        }
    }
}

struct NativeFrame(Com<IWICBitmapFrameDecode>);

impl FrameMetadata for NativeFrame {
    type Reader = NativeReader;

    fn metadata_query_reader(&self) -> Result<NativeReader, HResult> {
        get_metadata_query_reader(&self.0)
            .map(NativeReader)
            .map_err(|error| error.hresult())
    }
}

struct NativeDecoder(Com<IWICBitmapDecoder>);

impl DecoderContainer for NativeDecoder {
    fn container_format(&self) -> Result<Guid, HResult> {
        // SAFETY: plain COM call on a live decoder interface, no pointers passed.
        let guid = unsafe { self.0.GetContainerFormat() }.map_err(|error| error.code().0)?;
        let mut bytes = [0u8; 16];
        bytes[..4].copy_from_slice(&guid.data1.to_le_bytes());
        bytes[4..6].copy_from_slice(&guid.data2.to_le_bytes());
        bytes[6..8].copy_from_slice(&guid.data3.to_le_bytes());
        bytes[8..].copy_from_slice(&guid.data4);
        Ok(Guid(bytes))
    }
}

/// A little-endian 1x1 grayscale TIFF, with a GPS IFD (10 46' 30" N, 106 41' 24" E, 12.5 m below sea level) when `gps`.
fn tiff(gps: bool) -> Vec<u8> {
    fn entry(out: &mut Vec<u8>, tag: u16, kind: u16, count: u32, value: [u8; 4]) {
        out.extend_from_slice(&tag.to_le_bytes());
        out.extend_from_slice(&kind.to_le_bytes());
        out.extend_from_slice(&count.to_le_bytes());
        out.extend_from_slice(&value);
    }
    let entries: u32 = if gps { 10 } else { 9 };
    let pixel_at = 8 + 2 + entries * 12 + 4;
    // The GPS IFD follows the pixel; its values follow its six entries.
    let gps_at = pixel_at + 2;
    let values_at = gps_at + 2 + 6 * 12 + 4;
    let mut out = vec![b'I', b'I', 42, 0, 8, 0, 0, 0];
    out.extend_from_slice(&u16::try_from(entries).expect("entries").to_le_bytes());
    for (tag, kind, value) in [
        (256, 4, 1),
        (257, 4, 1),
        (258, 3, 8),
        (259, 3, 1),
        (262, 3, 1),
        (273, 4, pixel_at),
        (277, 3, 1),
        (278, 4, 1),
        (279, 4, 1),
    ] {
        entry(&mut out, tag, kind, 1, u32::to_le_bytes(value));
    }
    if gps {
        entry(&mut out, 0x8825, 4, 1, gps_at.to_le_bytes());
    }
    out.extend_from_slice(&0u32.to_le_bytes());
    out.extend_from_slice(&[0x80, 0]);
    if gps {
        out.extend_from_slice(&6u16.to_le_bytes());
        entry(&mut out, 1, 2, 2, *b"N\0\0\0");
        entry(&mut out, 2, 5, 3, values_at.to_le_bytes());
        entry(&mut out, 3, 2, 2, *b"E\0\0\0");
        entry(&mut out, 4, 5, 3, (values_at + 24).to_le_bytes());
        entry(&mut out, 5, 1, 1, [1, 0, 0, 0]);
        entry(&mut out, 6, 5, 1, (values_at + 48).to_le_bytes());
        out.extend_from_slice(&0u32.to_le_bytes());
        for value in [10, 1, 46, 1, 30, 1, 106, 1, 41, 1, 24, 1, 125, 10u32] {
            out.extend_from_slice(&value.to_le_bytes());
        }
    }
    out
}

fn read_native(bytes: &[u8]) -> LocationRead {
    let factory = create_factory().expect("WIC factory");
    let stream = ComStream::from_bytes(Arc::from(bytes));
    let decoder = create_decoder_from_stream(&factory, &stream.istream(), WICDecodeMetadataCacheOnDemand)
        .expect("decoder from stream");
    let frame = get_frame(&decoder, 0).expect("frame 0");
    read_frame_location(&NativeFrame(frame), &NativeDecoder(decoder))
}

#[test]
#[ignore = "native: needs WIC"]
fn wic_reads_the_position_of_a_tiff() {
    let LocationRead::Found(point) = read_native(&tiff(true)) else {
        panic!("not found: {:?}", read_native(&tiff(true)));
    };
    assert!((point.latitude - 10.775).abs() < 1e-9);
    assert!((point.longitude - 106.69).abs() < 1e-9);
    assert_eq!(point.altitude, Some(-12.5));
    assert_eq!(read_native(&tiff(false)), LocationRead::Absent);
}
