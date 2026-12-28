//! Rust-only: the container of an HDR JPEG. The pictures are synthetic marker sequences; nothing decodes them.
#![cfg(windows)]

use pr_core::metadata::{TextField, TextValues};
use pr_platform_win::wic::export::{ExportContent, ExportError};
use pr_platform_win::wic::export_exif::ExportExif;
use pr_platform_win::wic::export_gainmap::{GainMapContent, assemble};

const XMP_HEADER: &[u8] = b"http://ns.adobe.com/xap/1.0/\0";
const ITEM: &str = "http://ns.google.com/photos/1.0/container/item/";
const HDRGM: &str = "http://ns.adobe.com/hdr-gain-map/1.0/";

fn segment(marker: u8, payload: &[u8]) -> Vec<u8> {
    let mut out = vec![0xFF, marker];
    out.extend_from_slice(&u16::try_from(payload.len() + 2).expect("short").to_be_bytes());
    out.extend_from_slice(payload);
    out
}

/// SOI, APP0, the segments `extra`, a table, a scan of the byte `fill`, EOI.
fn jpeg(extra: &[u8], fill: u8) -> Vec<u8> {
    let mut out = vec![0xFF, 0xD8];
    out.extend(segment(0xE0, b"JFIF\0\x01\x01\0\0\x01\0\x01\0\0"));
    out.extend_from_slice(extra);
    out.extend(segment(0xDB, &[0; 65]));
    out.extend(segment(0xDA, &[1, 1, 0, 0, 63, 0]));
    out.extend_from_slice(&[fill; 100]);
    out.extend_from_slice(&[0xFF, 0xD9]);
    out
}

fn find(bytes: &[u8], wanted: &[u8]) -> Vec<usize> {
    (0..bytes.len()).filter(|&at| bytes[at..].starts_with(wanted)).collect()
}

/// The XMP packets of the file, in order.
fn packets(file: &[u8]) -> Vec<&str> {
    find(file, XMP_HEADER)
        .into_iter()
        .map(|at| {
            let length = usize::from(u16::from_be_bytes([file[at - 2], file[at - 1]]));
            std::str::from_utf8(&file[at + XMP_HEADER.len()..at - 2 + length]).expect("UTF-8")
        })
        .collect()
}

fn long(bytes: &[u8], at: usize) -> usize {
    u32::from_be_bytes(bytes[at..at + 4].try_into().expect("four bytes")) as usize
}

/// Both pictures are found through the MPF index and through `Item:Length`, and both ways agree.
fn check_both_pictures(file: &[u8]) {
    let mpf = find(file, b"MPF\0");
    assert_eq!(mpf.len(), 1);
    let endian = mpf[0] + 4;
    assert_eq!(&file[endian..endian + 8], b"MM\0*\0\0\0\x08");
    assert_eq!(long(file, endian + 30), 2, "number of images");
    let entries = endian + long(file, endian + 42);
    assert_eq!(long(file, entries), 0x0003_0000);
    let primary_size = long(file, entries + 4);
    assert_eq!(long(file, entries + 8), 0);
    let gain_size = long(file, entries + 20);
    let gain_start = endian + long(file, entries + 24);
    assert_eq!(gain_start, primary_size);
    assert_eq!(primary_size + gain_size, file.len());
    for picture in [&file[..primary_size], &file[gain_start..]] {
        assert!(picture.starts_with(&[0xFF, 0xD8]) && picture.ends_with(&[0xFF, 0xD9]));
    }

    let found = packets(file);
    assert_eq!(found.len(), 2);
    let primary = roxmltree::Document::parse(found[0]).expect("the primary XMP");
    let lengths: Vec<&str> = primary
        .descendants()
        .filter_map(|node| node.attribute((ITEM, "Length")))
        .collect();
    assert_eq!(lengths, [gain_size.to_string()]);
    assert!(
        primary
            .descendants()
            .any(|node| node.attribute((HDRGM, "Version")) == Some("1.0"))
    );
    let gain = roxmltree::Document::parse(found[1]).expect("the gain map XMP");
    let value = |name: &str| {
        gain.descendants()
            .find_map(|node| node.attribute((HDRGM, name)))
            .expect("a value")
    };
    assert_eq!(value("GainMapMin"), "0");
    assert_eq!(value("GainMapMax"), "2.5");
    assert_eq!(value("HDRCapacityMax"), "2.5");
    assert_eq!(value("BaseRenditionIsHDR"), "False");
    assert_eq!(find(file, b"ICC_PROFILE\0").len(), 1);
}

#[test]
fn both_pictures_are_found_without_texts() {
    let primary = jpeg(&[], 1);
    let file = assemble(&primary, &jpeg(&[], 2), 2.5).expect("a file");
    check_both_pictures(&file);

    let content = GainMapContent::new(&primary, &jpeg(&[], 2), 2.5).expect("content");
    assert!(content.is_complete());
    assert_eq!(content.extension(), "jpg");
    let mut written = Vec::new();
    content.write_to(&mut written).expect("written");
    assert_eq!(written, file);
    assert_eq!(content.byte_len(), file.len() as u64);
}

#[test]
fn the_texts_stay_in_the_one_packet_of_the_primary_picture() {
    let mut texts = TextValues::default();
    texts.values[TextField::Title.index()] = vec!["A <title>".to_owned()];
    let exif = ExportExif::of(&[]).with_texts(texts).expect("texts");
    let primary = exif.insert_into(&jpeg(&[], 1), 8, 6).expect("a primary picture");
    let file = assemble(&primary, &jpeg(&[], 2), 2.5).expect("a file");
    check_both_pictures(&file);
    let packet = roxmltree::Document::parse(packets(&file)[0]).expect("XMP");
    assert!(packet.descendants().any(|node| node.text() == Some("A <title>")));
    // Exif stays in front of the XMP.
    assert!(find(&file, b"Exif\0\0")[0] < find(&file, XMP_HEADER)[0]);
}

#[test]
fn a_packet_that_no_longer_fits_one_segment_is_refused() {
    let mut payload = XMP_HEADER.to_vec();
    payload.extend_from_slice(
        b"<x:xmpmeta xmlns:x=\"adobe:ns:meta/\"><rdf:RDF xmlns:rdf=\"http://www.w3.org/1999/02/22-rdf-syntax-ns#\">",
    );
    payload.resize(65_300, b' ');
    payload.extend_from_slice(b"</rdf:RDF></x:xmpmeta>");
    let primary = jpeg(&segment(0xE1, &payload), 1);
    assert!(matches!(
        assemble(&primary, &jpeg(&[], 2), 2.5),
        Err(ExportError::BadContent)
    ));
}

#[test]
fn damaged_pictures_and_a_map_without_gain_are_refused() {
    let good = jpeg(&[], 1);
    let cut = &good[..good.len() - 2];
    let refused =
        |primary: &[u8], gain: &[u8], max: f32| matches!(assemble(primary, gain, max), Err(ExportError::BadContent));
    assert!(refused(cut, &good, 1.0));
    assert!(refused(&good, cut, 1.0));
    assert!(refused(&good, &good, 0.0));
    assert!(refused(&good, &good, f32::NAN));
    // Already a file of several pictures.
    let file = assemble(&good, &good, 1.0).expect("a file");
    assert!(refused(&file, &good, 1.0));
}
