//! XMP inside JPEG bytes (`pr_core::metadata::patch_jpeg`). Rust-only, no C# test to mirror.
//! All files are synthetic: the segment structure is real, the image data is not decodable.

use pr_core::metadata::{
    Flag, JpegXmpError, Label, LabelNames, MAX_JPEG_XMP_BYTES, Rating, XmpChange, XmpError, patch, patch_jpeg, read,
    verify_jpeg_patch,
};

const DATE: &str = "2030-01-02T03:04:05+07:00";
const HEADER: &[u8] = b"http://ns.adobe.com/xap/1.0/\0";

const RDF: &str = "xmlns:rdf=\"http://www.w3.org/1999/02/22-rdf-syntax-ns#\"";
const XMP: &str = "xmlns:xmp=\"http://ns.adobe.com/xap/1.0/\"";
const DM: &str = "xmlns:xmpDM=\"http://ns.adobe.com/xmp/1.0/DynamicMedia/\"";
const WRITABLE: &str = "\"w\"";

fn wrap(body: &str) -> String {
    format!("<x:xmpmeta xmlns:x=\"adobe:ns:meta/\"><rdf:RDF {RDF}>{body}</rdf:RDF></x:xmpmeta>")
}

fn document(attributes: &str) -> String {
    wrap(&format!("<rdf:Description {XMP} {DM} {attributes}/>"))
}

/// A packet with `padding` spaces before its trailer.
fn packet(attributes: &str, padding: usize, end: &str) -> String {
    format!(
        "<?xpacket begin=\"\u{feff}\" id=\"W5M0MpCehiHzreSzNTczkc9d\"?>{}{}<?xpacket end={end}?>",
        document(attributes),
        " ".repeat(padding)
    )
}

/// A writable packet of exactly `length` bytes.
fn packet_of(length: usize) -> String {
    let empty = packet("xmp:Rating=\"2\"", 0, WRITABLE).len();
    let packet = packet("xmp:Rating=\"2\"", length - empty, WRITABLE);
    assert_eq!(packet.len(), length);
    packet
}

fn segment(code: u8, payload: &[u8]) -> Vec<u8> {
    let length = u16::try_from(payload.len() + 2).unwrap();
    [&[0xFF, code][..], &length.to_be_bytes(), payload].concat()
}

fn xmp(packet: &[u8]) -> Vec<u8> {
    segment(0xE1, &[HEADER, packet].concat())
}

fn app0() -> Vec<u8> {
    segment(0xE0, b"JFIF\0\x01\x02\0\0\x01\0\x01\0\0")
}

fn exif() -> Vec<u8> {
    segment(0xE1, b"Exif\0\0MM\0*\0\0\0\x08\0\0")
}

fn mpf() -> Vec<u8> {
    segment(0xE2, b"MPF\0MM\0*\0\0\0\x08\0\0")
}

fn dqt() -> Vec<u8> {
    segment(0xDB, &[0; 65])
}

fn frame(code: u8) -> Vec<u8> {
    segment(code, &[8, 0, 8, 0, 8, 1, 1, 0x11, 0])
}

fn dht() -> Vec<u8> {
    segment(0xC4, &[0; 19])
}

/// A scan header and data with a stuffed byte and a restart marker.
fn scan() -> Vec<u8> {
    let mut bytes = segment(0xDA, &[1, 1, 0, 0, 63, 0]);
    bytes.extend_from_slice(&[0x12, 0xFF, 0x00, 0x34, 0xFF, 0xD0, 0x56]);
    bytes
}

/// Everything from the tables to the end of the image.
fn image() -> Vec<u8> {
    [dqt(), frame(0xC0), dht(), scan(), vec![0xFF, 0xD9]].concat()
}

fn jpeg(segments: &[Vec<u8>], trailer: &[u8]) -> Vec<u8> {
    [&[0xFF, 0xD8][..], &segments.concat(), &image(), trailer].concat()
}

fn names() -> LabelNames {
    LabelNames::default()
}

fn stars(n: u8) -> XmpChange {
    XmpChange::Rating(Rating::new(n).unwrap())
}

fn picked() -> XmpChange {
    XmpChange::Flag(Flag::Picked)
}

fn apply(jpeg: &[u8], change: &XmpChange) -> Result<Option<Vec<u8>>, JpegXmpError> {
    patch_jpeg(jpeg, change, &names(), DATE)
}

fn written(jpeg: &[u8], change: &XmpChange) -> Vec<u8> {
    apply(jpeg, change).unwrap().unwrap()
}

/// What the sidecar patcher makes of a packet.
fn patched(packet: &str, change: &XmpChange) -> Vec<u8> {
    patch(packet.as_bytes(), change, &names(), DATE).unwrap().unwrap()
}

/// The packet of the first XMP segment.
fn packet_in(jpeg: &[u8]) -> &[u8] {
    let at = jpeg.windows(HEADER.len()).position(|w| w == HEADER).unwrap();
    let length = usize::from(u16::from_be_bytes([jpeg[at - 2], jpeg[at - 1]]));
    &jpeg[at + HEADER.len()..at - 2 + length]
}

#[test]
fn patch_jpeg_existing_xmp_changes_only_that_segment() {
    let old = document("xmp:Rating=\"2\"");
    let icc = segment(0xE2, b"ICC_PROFILE\0\x01\x01abc");
    let app13 = segment(0xED, b"Photoshop 3.0\0");
    let build = |packet: &[u8]| jpeg(&[app0(), exif(), xmp(packet), icc.clone(), app13.clone()], b"trailer");

    let out = written(&build(old.as_bytes()), &stars(4));

    assert_eq!(out, build(&patched(&old, &stars(4))));
    assert_eq!(read(packet_in(&out), &names()).unwrap().rating, Rating::new(4));
}

#[test]
fn patch_jpeg_padding_keeps_segment_and_file_length() {
    let old = packet("xmp:Rating=\"2\" xmp:Label=\"Green\"", 100, WRITABLE);
    let input = jpeg(&[app0(), xmp(old.as_bytes())], b"");

    for change in [picked(), XmpChange::Label(None)] {
        let out = written(&input, &change);
        assert_eq!(out.len(), input.len(), "{change:?}");
        assert_eq!(packet_in(&out).len(), old.len(), "{change:?}");
        let metadata = read(packet_in(&out), &names()).unwrap();
        assert_eq!(metadata.rating, Rating::new(2));
        assert_eq!(metadata.label.is_none(), change == XmpChange::Label(None));
        assert_eq!(metadata.flag == Some(Flag::Picked), change == picked());
    }
}

#[test]
fn patch_jpeg_without_padding_or_read_only_trailer_grows() {
    for old in [document("xmp:Rating=\"2\""), packet("xmp:Rating=\"2\"", 100, "\"r\"")] {
        let input = jpeg(&[xmp(old.as_bytes())], b"");

        let out = written(&input, &picked());

        assert!(out.len() > input.len());
        assert_eq!(out, jpeg(&[xmp(&patched(&old, &picked()))], b""));
    }
}

#[test]
fn patch_jpeg_trailer_text_inside_the_document_is_not_padding() {
    let spaces = " ".repeat(100);
    let with_source = |source: &str| {
        wrap(&format!(
            "<rdf:Description {XMP} {DM} xmlns:dc=\"http://purl.org/dc/elements/1.1/\" xmp:Label=\"Green\">\
             <dc:source>{source}</dc:source></rdf:Description>"
        ))
    };
    let cases = [
        with_source(&format!("<![CDATA[x{spaces}<?xpacket end=\"w\" y]]>")),
        with_source(&format!("<![CDATA[x{spaces}<?xpacket end=\"w\"?> y]]>")),
        with_source(&format!("<!--{spaces}<?xpacket end='w'?> -->")),
        // Inside another processing instruction that ends the packet.
        format!("{}<?note{spaces}<?xpacket end=\"w\"?>", with_source("x")),
    ];
    for old in cases {
        let input = jpeg(&[xmp(old.as_bytes())], b"");
        // One change shortens the packet, the other lengthens it.
        for change in [XmpChange::Label(None), picked()] {
            let out = written(&input, &change);
            assert_eq!(out, jpeg(&[xmp(&patched(&old, &change))], b""), "{change:?}: {old}");
        }
    }
}

#[test]
fn patch_jpeg_white_space_after_the_trailer_keeps_it_writable() {
    let old = format!("{}\r\n \t", packet("xmp:Rating=\"2\"", 100, "'w'"));
    let input = jpeg(&[xmp(old.as_bytes())], b"");

    assert_eq!(written(&input, &picked()).len(), input.len());
}

#[test]
fn patch_jpeg_padding_exactly_used_and_one_byte_short() {
    let bare = packet("xmp:Rating=\"2\"", 0, WRITABLE);
    let growth = patched(&bare, &picked()).len() - bare.len();

    let enough = jpeg(&[xmp(packet("xmp:Rating=\"2\"", growth, WRITABLE).as_bytes())], b"");
    let out = written(&enough, &picked());
    assert_eq!(out.len(), enough.len());
    assert!(packet_in(&out).ends_with(b"</x:xmpmeta><?xpacket end=\"w\"?>"));

    let short = packet("xmp:Rating=\"2\"", growth - 1, WRITABLE);
    let out = written(&jpeg(&[xmp(short.as_bytes())], b""), &picked());
    assert_eq!(out, jpeg(&[xmp(&patched(&short, &picked()))], b""));
}

#[test]
fn patch_jpeg_no_xmp_inserts_after_app0_and_exif() {
    let cases = [
        (vec![app0(), exif()], 2 + app0().len() + exif().len()),
        (vec![], 2),
        // Exif after a table is not a leading segment.
        (vec![app0(), dqt(), exif()], 2 + app0().len()),
    ];
    for (segments, at) in cases {
        let input = jpeg(&segments, b"trailer");

        let out = written(&input, &stars(3));

        assert_eq!(out[..at], input[..at]);
        assert_eq!(out[at..at + 2], [0xFF, 0xE1]);
        assert!(out.ends_with(&input[at..]));
        let added = out.len() - input.len();
        assert_eq!(added, 4 + HEADER.len() + packet_in(&out).len());
        assert_eq!(read(packet_in(&out), &names()).unwrap().rating, Rating::new(3));

        // The new packet has padding, so the next change moves nothing.
        let again = written(&out, &XmpChange::Label(Some(Label::Red)));
        assert_eq!(again.len(), out.len());
        assert_eq!(read(packet_in(&again), &names()).unwrap().label, Some(Label::Red));
    }
}

#[test]
fn patch_jpeg_same_value_is_none() {
    let input = jpeg(&[xmp(document("xmp:Rating=\"2\"").as_bytes())], b"");
    assert_eq!(apply(&input, &stars(2)), Ok(None));

    let out = written(&jpeg(&[app0()], b""), &picked());
    assert_eq!(apply(&out, &picked()), Ok(None));
}

#[test]
fn patch_jpeg_clearing_without_xmp_is_none() {
    let input = jpeg(&[app0(), exif()], b"");
    for change in [stars(0), XmpChange::Flag(Flag::Unflagged), XmpChange::Label(None)] {
        assert_eq!(apply(&input, &change), Ok(None), "{change:?}");
    }
}

#[test]
fn patch_jpeg_keeps_fill_bytes_progressive_scans_and_data_after_eoi() {
    let old = document("xmp:Rating=\"2\"");
    let second = jpeg(&[xmp(old.as_bytes())], b"");
    let build = |packet: &[u8]| {
        [
            vec![0xFF, 0xD8],
            app0(),
            vec![0xFF, 0xFF],
            xmp(packet),
            dqt(),
            frame(0xC2),
            dht(),
            scan(),
            vec![0xFF, 0xFF],
            dht(),
            scan(),
            vec![0xFF, 0xFF, 0xD9],
            second.clone(),
        ]
        .concat()
    };

    let out = written(&build(old.as_bytes()), &stars(5));

    assert_eq!(out, build(&patched(&old, &stars(5))));
}

#[test]
fn patch_jpeg_mpf_same_length_is_written() {
    let old = packet("xmp:Rating=\"2\"", 40, WRITABLE);
    let secondary = jpeg(&[app0()], b"");
    let build = |packet: &[u8]| jpeg(&[xmp(packet), mpf()], &secondary);
    let input = build(old.as_bytes());

    let out = written(&input, &stars(5));

    assert_eq!(out.len(), input.len());
    assert_eq!(out, build(&patched(&old, &stars(5))));
}

#[test]
fn patch_jpeg_mpf_that_would_change_length_is_refused() {
    let without_xmp = jpeg(&[app0(), mpf()], b"");
    assert_eq!(apply(&without_xmp, &stars(3)), Err(JpegXmpError::MultiPicture));

    let without_padding = jpeg(&[xmp(document("xmp:Rating=\"2\"").as_bytes()), mpf()], b"");
    assert_eq!(apply(&without_padding, &picked()), Err(JpegXmpError::MultiPicture));
}

#[test]
fn patch_jpeg_other_files_are_not_jpeg() {
    for input in [&b""[..], &[0xFF], b"\x89PNG\r\n\x1a\n"] {
        assert_eq!(apply(input, &stars(3)), Err(JpegXmpError::NotJpeg));
    }
}

#[test]
fn patch_jpeg_every_truncation_is_refused() {
    let full = jpeg(&[app0(), xmp(document("xmp:Rating=\"2\"").as_bytes())], b"");
    assert!(apply(&full, &stars(3)).is_ok());
    for length in 0..full.len() {
        assert!(apply(&full[..length], &stars(3)).is_err(), "prefix of {length} bytes");
    }
}

#[test]
fn patch_jpeg_broken_structure_is_damaged() {
    let after_soi = |bytes: &[u8]| [&[0xFF, 0xD8][..], bytes, &image()].concat();
    let cases = [
        ("length 0", after_soi(&[0xFF, 0xE0, 0, 0])),
        ("length 1", after_soi(&[0xFF, 0xE0, 0, 1])),
        ("length past the end", vec![0xFF, 0xD8, 0xFF, 0xE0, 0xFF, 0xFF, 0]),
        ("no marker", after_soi(&[0])),
        ("restart before the scan", after_soi(&[0xFF, 0xD0])),
        ("second start of image", after_soi(&[0xFF, 0xD8])),
        ("stuffed byte as a marker", after_soi(&[0xFF, 0x00])),
        ("end without a scan", vec![0xFF, 0xD8, 0xFF, 0xD9]),
        (
            "scan without a frame",
            [vec![0xFF, 0xD8], scan(), vec![0xFF, 0xD9]].concat(),
        ),
        (
            "XMP after the scan",
            [
                vec![0xFF, 0xD8],
                frame(0xC0),
                scan(),
                xmp(document("xmp:Rating=\"2\"").as_bytes()),
                vec![0xFF, 0xD9],
            ]
            .concat(),
        ),
    ];
    for (case, input) in cases {
        assert_eq!(apply(&input, &stars(3)), Err(JpegXmpError::Damaged), "{case}");
    }
}

#[test]
fn patch_jpeg_extended_xmp_is_refused() {
    let extension = segment(0xE1, b"http://ns.adobe.com/xmp/extension/\0part");
    assert_eq!(
        apply(&jpeg(&[extension], b""), &stars(3)),
        Err(JpegXmpError::ExtendedXmp)
    );

    let announced = document("xmlns:xmpNote=\"http://ns.adobe.com/xmp/note/\" xmpNote:HasExtendedXMP=\"AB\"");
    let input = jpeg(&[xmp(announced.as_bytes())], b"");
    assert_eq!(apply(&input, &stars(3)), Err(JpegXmpError::ExtendedXmp));
}

#[test]
fn patch_jpeg_several_xmp_segments_are_refused() {
    let one = xmp(document("xmp:Rating=\"2\"").as_bytes());
    let input = jpeg(&[one.clone(), one], b"");
    assert_eq!(apply(&input, &stars(3)), Err(JpegXmpError::SeveralXmp));
}

#[test]
fn patch_jpeg_jumbf_in_app11_is_signed() {
    let jumbf = segment(0xEB, b"JP\0\x01\0\0\0\x01jumb");
    let packet = xmp(document("xmp:Rating=\"2\"").as_bytes());
    for segments in [[jumbf.clone(), packet.clone()], [packet.clone(), jumbf]] {
        let input = jpeg(&segments, b"");
        assert_eq!(apply(&input, &stars(3)), Err(JpegXmpError::Signed));
        // Also for a change that would do nothing.
        assert_eq!(apply(&input, &stars(2)), Err(JpegXmpError::Signed));
        assert_eq!(apply(&input, &stars(0)), Err(JpegXmpError::Signed));
    }

    let other = jpeg(&[segment(0xEB, b"other"), packet], b"");
    assert!(apply(&other, &stars(3)).unwrap().is_some());
}

#[test]
fn patch_jpeg_link_to_an_outside_manifest_is_signed() {
    let terms = "xmlns:t=\"http://purl.org/dc/terms/\"";
    let linked = [
        format!("<rdf:Description {XMP} {terms} xmp:Rating=\"2\" t:provenance=\"https://example.test/m\"/>"),
        format!("<rdf:Description {XMP} {terms}><t:provenance>https://example.test/m</t:provenance></rdf:Description>"),
    ];
    for body in linked {
        let input = jpeg(&[xmp(wrap(&body).as_bytes())], b"");
        // Also for a change that would do nothing.
        for change in [stars(3), stars(2), stars(0)] {
            assert_eq!(apply(&input, &change), Err(JpegXmpError::Signed), "{change:?}: {body}");
        }
    }

    let other = format!("<rdf:Description {XMP} {terms} xmlns:o=\"urn:other\" t:title=\"a\" o:provenance=\"b\"/>");
    let input = jpeg(&[xmp(wrap(&other).as_bytes())], b"");
    assert!(apply(&input, &stars(3)).unwrap().is_some());
}

#[test]
fn patch_jpeg_segment_size_limit() {
    let build = |packet: &str| jpeg(&[xmp(packet.as_bytes())], b"");

    let largest = build(&packet_of(MAX_JPEG_XMP_BYTES));
    assert_eq!(written(&largest, &picked()).len(), largest.len());

    let too_large = build(&packet_of(MAX_JPEG_XMP_BYTES + 1));
    assert_eq!(apply(&too_large, &stars(3)), Err(JpegXmpError::SegmentTooLarge));

    // No trailer, so no padding to use.
    let mut full = document("xmp:Rating=\"2\"");
    full.push_str(&" ".repeat(MAX_JPEG_XMP_BYTES - full.len()));
    assert_eq!(apply(&build(&full), &picked()), Err(JpegXmpError::SegmentTooLarge));

    let long = XmpChange::Label(Some(Label::Custom("a".repeat(MAX_JPEG_XMP_BYTES))));
    assert_eq!(apply(&jpeg(&[], b""), &long), Err(JpegXmpError::SegmentTooLarge));
}

#[test]
fn patch_jpeg_refused_packet_is_reported() {
    let contradicting = wrap(&format!(
        "<rdf:Description {XMP} xmp:Rating=\"1\"/><rdf:Description {XMP} xmp:Rating=\"2\"/>"
    ));
    let cases: [(&[u8], XmpError); 3] = [
        (b"<!DOCTYPE x><x/>", XmpError::Dtd),
        (&[0xFF, 0xFE, 0], XmpError::NotUtf8),
        (contradicting.as_bytes(), XmpError::Contradictory("xmp:Rating")),
    ];
    for (packet, error) in cases {
        let input = jpeg(&[xmp(packet)], b"");
        assert_eq!(apply(&input, &stars(3)), Err(JpegXmpError::Xmp(error)));
    }

    let padded = XmpChange::Label(Some(Label::Custom(" x ".to_owned())));
    assert_eq!(
        apply(&jpeg(&[], b""), &padded),
        Err(JpegXmpError::Xmp(XmpError::InvalidText))
    );
}

fn put16(bytes: &mut [u8], at: usize, value: u16, little: bool) {
    let value = if little {
        value.to_le_bytes()
    } else {
        value.to_be_bytes()
    };
    bytes[at..at + 2].copy_from_slice(&value);
}

fn put32(bytes: &mut [u8], at: usize, value: u32, little: bool) {
    let value = if little {
        value.to_le_bytes()
    } else {
        value.to_be_bytes()
    };
    bytes[at..at + 4].copy_from_slice(&value);
}

fn get32(bytes: &[u8], at: usize, little: bool) -> u32 {
    let value: [u8; 4] = bytes[at..at + 4].try_into().unwrap();
    if little {
        u32::from_le_bytes(value)
    } else {
        u32::from_be_bytes(value)
    }
}

/// An MPF segment of two pictures. From the byte order field: the IFD at 8, its version, count and entry-table tags
/// at 10, 22 and 34, and the two 16-byte picture entries at 50 and 66.
fn mpf_of(little: bool, first_size: u32, second_size: u32, second_offset: u32) -> Vec<u8> {
    let mut index = vec![0; 82];
    index[..4].copy_from_slice(if little { b"II*\0" } else { b"MM\0*" });
    put32(&mut index, 4, 8, little);
    put16(&mut index, 8, 3, little);
    for (at, tag, kind, count, value) in [(10, 0xB000, 7, 4, 0), (22, 0xB001, 4, 1, 2), (34, 0xB002, 7, 32, 50)] {
        put16(&mut index, at, tag, little);
        put16(&mut index, at + 2, kind, little);
        put32(&mut index, at + 4, count, little);
        put32(&mut index, at + 8, value, little);
    }
    put32(&mut index, 54, first_size, little);
    put32(&mut index, 70, second_size, little);
    put32(&mut index, 74, second_offset, little);
    segment(0xE2, &[&b"MPF\0"[..], &index].concat())
}

fn second_picture() -> Vec<u8> {
    jpeg(&[app0()], b"")
}

/// A first picture with the segments `before` and `after` its index, `gap` bytes of padding and a second picture.
fn two_pictures(little: bool, before: &[Vec<u8>], after: &[Vec<u8>], gap: usize) -> Vec<u8> {
    let (before, after) = (before.concat(), after.concat());
    let second = second_picture();
    let first = 2 + before.len() + mpf_of(little, 0, 0, 0).len() + after.len() + image().len() + gap;
    let base = 2 + before.len() + 8;
    let number = |value: usize| u32::try_from(value).unwrap();
    let index = mpf_of(little, number(first), number(second.len()), number(first - base));
    [vec![0xFF, 0xD8], before, index, after, image(), vec![0; gap], second].concat()
}

/// Where the byte order field of the index is.
fn mpf_base(jpeg: &[u8]) -> usize {
    jpeg.windows(4).position(|w| w == b"MPF\0").unwrap() + 4
}

/// The index of `out` still finds both pictures and differs from that of `input` only in the first size.
fn check_index(input: &[u8], out: &[u8], little: bool) {
    let (old, new) = (mpf_base(input), mpf_base(out));
    let grown = i64::try_from(out.len()).unwrap() - i64::try_from(input.len()).unwrap();
    assert_ne!(grown, 0);
    assert_eq!(
        i64::from(get32(out, new + 54, little)),
        i64::from(get32(input, old + 54, little)) + grown
    );
    assert_eq!(out[new..new + 54], input[old..old + 54]);
    assert_eq!(out[new + 58..new + 82], input[old + 58..old + 82]);
    let second = new + usize::try_from(get32(out, new + 74, little)).unwrap();
    assert_eq!(out[second..], second_picture()[..]);
    assert_eq!(verify_jpeg_patch(input, out), Ok(()));
}

#[test]
fn patch_jpeg_mpf_change_of_length_updates_only_the_first_size() {
    let bare = xmp(document("xmp:Rating=\"2\" xmp:Label=\"Green\"").as_bytes());
    for little in [false, true] {
        for gap in [0, 7] {
            // Grows, shrinks, and is inserted.
            for (before, change) in [
                (vec![app0(), bare.clone()], picked()),
                (vec![app0(), bare.clone()], XmpChange::Label(None)),
                (vec![app0(), exif()], stars(3)),
            ] {
                let input = two_pictures(little, &before, &[], gap);
                let out = written(&input, &change);
                check_index(&input, &out, little);
            }
        }
    }
}

#[test]
fn patch_jpeg_mpf_that_cannot_be_proven_right_is_refused() {
    let bare = xmp(document("xmp:Rating=\"2\"").as_bytes());
    let good = two_pictures(false, std::slice::from_ref(&bare), &[], 0);
    assert!(apply(&good, &picked()).unwrap().is_some());

    let base = mpf_base(&good);
    let first = get32(&good, base + 54, false);
    let offset = get32(&good, base + 74, false);
    for (case, at, value) in [
        ("byte order", base, 0x5858_002A),
        ("IFD outside the segment", base + 4, 0xFFFF_FFF0),
        ("IFD inside the header", base + 4, 4),
        ("no picture count", base + 22, 0xB004_0004),
        ("no entry table", base + 34, 0xB004_0007),
        ("table of another length", base + 38, 31),
        ("no pictures", base + 30, 0),
        ("more pictures than entries", base + 30, 3),
        ("table outside the segment", base + 42, 80),
        ("first picture elsewhere", base + 58, 1),
        ("second picture at offset 0", base + 74, 0),
        ("second picture past the end", base + 70, 0x00FF_FFFF),
        ("second picture without a start marker", base + 74, offset + 1),
        ("first size short of its end", base + 54, first - 1),
        ("first size into the second picture", base + 54, first + 1),
    ] {
        let mut input = good.clone();
        put32(&mut input, at, value, false);
        assert_eq!(apply(&input, &picked()), Err(JpegXmpError::MultiPicture), "{case}");
    }

    let cases = [
        (
            "XMP behind the index",
            two_pictures(false, &[], std::slice::from_ref(&bare), 0),
        ),
        (
            "two indexes",
            two_pictures(false, std::slice::from_ref(&bare), &[mpf()], 0),
        ),
        (
            "index behind the image data",
            [vec![0xFF, 0xD8], frame(0xC0), scan(), mpf(), vec![0xFF, 0xD9]].concat(),
        ),
    ];
    for (case, input) in cases {
        assert_eq!(apply(&input, &picked()), Err(JpegXmpError::MultiPicture), "{case}");
    }
}

#[test]
fn verify_jpeg_patch_refuses_any_other_difference() {
    let bare = xmp(document("xmp:Rating=\"2\"").as_bytes());
    let input = two_pictures(false, &[app0(), bare], &[], 0);
    let out = written(&input, &picked());
    assert_eq!(verify_jpeg_patch(&input, &out), Ok(()));

    let base = mpf_base(&out);
    let scan_data = out.len() - second_picture().len() - 3;
    for (case, at) in [
        ("before the XMP", 8),
        ("first size", base + 57),
        ("second offset", base + 77),
        ("scan data", scan_data),
        ("second picture", out.len() - 3),
    ] {
        let mut wrong = out.clone();
        wrong[at] ^= 1;
        assert_eq!(
            verify_jpeg_patch(&input, &wrong),
            Err(JpegXmpError::Unverified),
            "{case}"
        );
    }

    // Without a change of length the first size has to stay too.
    let mut same_length = input.clone();
    let at = mpf_base(&input) + 57;
    same_length[at] ^= 1;
    assert_eq!(verify_jpeg_patch(&input, &same_length), Err(JpegXmpError::Unverified));

    let plain = jpeg(&[app0()], b"");
    assert_eq!(verify_jpeg_patch(&plain, &plain), Err(JpegXmpError::Unverified));
}

/// An Exif segment: IFD0 points to the Exif directory, whose only entry is `tag` with 8 bytes at `at` (both offsets
/// count from the TIFF header). The block is 52 bytes long.
fn exif_with(tag: u16, at: u32) -> Vec<u8> {
    let mut tiff = vec![0; 52];
    tiff[..4].copy_from_slice(b"II*\0");
    put32(&mut tiff, 4, 8, true);
    // IFD0: one entry, the pointer to the Exif directory, and no next directory.
    put16(&mut tiff, 8, 1, true);
    put16(&mut tiff, 10, 0x8769, true);
    put16(&mut tiff, 12, 4, true);
    put32(&mut tiff, 14, 1, true);
    put32(&mut tiff, 18, 26, true);
    put16(&mut tiff, 26, 1, true);
    put16(&mut tiff, 28, tag, true);
    put16(&mut tiff, 30, 7, true);
    put32(&mut tiff, 32, 8, true);
    put32(&mut tiff, 36, at, true);
    segment(0xE1, &[&b"Exif\0\0"[..], &tiff].concat())
}

#[test]
fn patch_jpeg_camera_data_that_may_point_behind_the_image_is_refused() {
    let padded = xmp(packet("xmp:Rating=\"2\"", 100, WRITABLE).as_bytes());
    let cases = [
        ("maker note", exif_with(0x927C, 44)),
        ("DNG private data", exif_with(0xC634, 44)),
        // As Sony's preview pointer: the offset counts from the TIFF header and lies behind the segment.
        ("value outside the block", exif_with(0x9286, 4000)),
        ("not understood", segment(0xE1, b"Exif\0\0XX*\0\0\0\0\x08\0\0")),
    ];
    for (case, exif) in cases {
        let input = jpeg(std::slice::from_ref(&exif), b"preview");
        assert_eq!(apply(&input, &stars(3)), Err(JpegXmpError::MakerNote), "{case}");
        // Nothing moves behind the image, or nothing follows it: written.
        let same_length = jpeg(&[exif.clone(), padded.clone()], b"preview");
        assert_eq!(written(&same_length, &stars(3)).len(), same_length.len(), "{case}");
        assert!(apply(&jpeg(&[exif], b""), &stars(3)).unwrap().is_some(), "{case}");
    }

    let inside = jpeg(&[exif_with(0x9286, 44)], b"preview");
    let out = written(&inside, &stars(3));
    assert_eq!(verify_jpeg_patch(&inside, &out), Ok(()));

    // The check of the result refuses it on its own too.
    let marked = jpeg(&[exif_with(0x927C, 44)], b"preview");
    let at = 2 + exif_with(0x927C, 44).len();
    let added = &out[2 + exif_with(0x9286, 44).len()..out.len() - (inside.len() - 2 - exif_with(0x9286, 44).len())];
    let grown = [&marked[..at], added, &marked[at..]].concat();
    assert_eq!(verify_jpeg_patch(&marked, &grown), Err(JpegXmpError::Unverified));
}

#[test]
fn patch_jpeg_exif_naming_the_same_long_table_again_and_again_is_refused() {
    // Entries may share one table, so a 64 KiB block can name far more values than it holds.
    const COUNT: u16 = 16_000;
    let mut tiff = b"MM\0*\0\0\0\x08".to_vec();
    let tags = [0x0111_u16, 0x0117, 0x0111, 0x0117, 0x0111, 0x0117];
    let entries = u16::try_from(tags.len()).unwrap();
    let data = 8 + 2 + u32::from(entries) * 12 + 4;
    tiff.extend_from_slice(&entries.to_be_bytes());
    for tag in tags {
        tiff.extend_from_slice(&tag.to_be_bytes());
        tiff.extend_from_slice(&3_u16.to_be_bytes());
        tiff.extend_from_slice(&u32::from(COUNT).to_be_bytes());
        tiff.extend_from_slice(&data.to_be_bytes());
    }
    tiff.extend_from_slice(&[0; 4]);
    tiff.resize(tiff.len() + usize::from(COUNT) * 2, 0);
    let exif = segment(0xE1, &[b"Exif\0\0".as_slice(), &tiff].concat());
    let file = jpeg(&[exif], b"data behind the image");

    assert_eq!(apply(&file, &stars(3)), Err(JpegXmpError::MakerNote));
}
