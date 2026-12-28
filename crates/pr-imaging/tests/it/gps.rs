//! `gps.rs`: the position in EXIF data, built byte by byte.

use std::io::Cursor;
use std::sync::Arc;

use pr_core::abstractions::SourceReadPriority;
use pr_core::metadata::gps::GeoPoint;
use pr_imaging::gps::{
    LocationRead, LocationReader, LocationReaders, from_gps_ifd, from_jpeg_bytes, from_tiff, read_jpeg, read_location,
};

mod build {
    /// One IFD field: tag, type, count and the value bytes in the file's byte order.
    pub struct Field {
        pub tag: u16,
        pub kind: u16,
        pub count: u32,
        pub data: Vec<u8>,
    }

    pub fn u16_bytes(little: bool, value: u16) -> [u8; 2] {
        if little {
            value.to_le_bytes()
        } else {
            value.to_be_bytes()
        }
    }

    pub fn u32_bytes(little: bool, value: u32) -> [u8; 4] {
        if little {
            value.to_le_bytes()
        } else {
            value.to_be_bytes()
        }
    }

    pub fn ascii(tag: u16, text: &str) -> Field {
        let mut data = text.as_bytes().to_vec();
        data.push(0);
        Field {
            tag,
            kind: 2,
            count: u32::try_from(data.len()).expect("short text"),
            data,
        }
    }

    pub fn rationals(little: bool, tag: u16, values: &[(u32, u32)]) -> Field {
        let data = values
            .iter()
            .flat_map(|&(n, d)| [u32_bytes(little, n), u32_bytes(little, d)].concat())
            .collect();
        Field {
            tag,
            kind: 5,
            count: u32::try_from(values.len()).expect("few values"),
            data,
        }
    }

    /// An IFD that starts at `at`, its long values right behind it.
    pub fn ifd(little: bool, at: usize, fields: &[Field]) -> Vec<u8> {
        let mut entries = u16_bytes(little, u16::try_from(fields.len()).expect("few fields")).to_vec();
        let values_at = at + 2 + fields.len() * 12 + 4;
        let mut values = Vec::new();
        for field in fields {
            entries.extend_from_slice(&u16_bytes(little, field.tag));
            entries.extend_from_slice(&u16_bytes(little, field.kind));
            entries.extend_from_slice(&u32_bytes(little, field.count));
            if field.data.len() <= 4 {
                let mut inline = field.data.clone();
                inline.resize(4, 0);
                entries.extend(inline);
            } else {
                let offset = u32::try_from(values_at + values.len()).expect("small file");
                entries.extend_from_slice(&u32_bytes(little, offset));
                values.extend_from_slice(&field.data);
            }
        }
        entries.extend_from_slice(&[0; 4]);
        entries.extend(values);
        entries
    }

    pub fn header(little: bool) -> Vec<u8> {
        let mut out = if little { b"II".to_vec() } else { b"MM".to_vec() };
        out.extend_from_slice(&u16_bytes(little, 42));
        out.extend_from_slice(&u32_bytes(little, 8));
        out
    }

    /// A TIFF whose IFD0 points at a GPS IFD at `gps_at`.
    pub fn gps_tiff(little: bool, gps_at: usize, fields: &[Field]) -> Vec<u8> {
        let pointer = Field {
            tag: 0x8825,
            kind: 4,
            count: 1,
            data: u32_bytes(little, u32::try_from(gps_at).expect("small file")).to_vec(),
        };
        let mut out = header(little);
        out.extend(ifd(little, 8, &[pointer]));
        out.resize(gps_at, 0);
        out.extend(ifd(little, gps_at, fields));
        out
    }

    /// 10 46' 30" N, 106 41' 24" E, 12.5 m below sea level.
    pub fn saigon(little: bool) -> Vec<Field> {
        vec![
            ascii(1, "N"),
            rationals(little, 2, &[(10, 1), (46, 1), (30, 1)]),
            ascii(3, "E"),
            rationals(little, 4, &[(106, 1), (41, 1), (2400, 100)]),
            Field {
                tag: 5,
                kind: 1,
                count: 1,
                data: vec![1],
            },
            rationals(little, 6, &[(125, 10)]),
        ]
    }
}

use build::{Field, ascii, gps_tiff, header, ifd, rationals, saigon, u32_bytes};

fn read(bytes: &[u8]) -> LocationRead {
    let mut source = bytes;
    from_tiff(&mut source)
}

fn assert_saigon(found: LocationRead) {
    let LocationRead::Found(point) = found else {
        panic!("not found: {found:?}");
    };
    assert!((point.latitude - 10.775).abs() < 1e-9);
    assert!((point.longitude - 106.69).abs() < 1e-9);
    assert_eq!(point.altitude, Some(-12.5));
}

fn failed(found: LocationRead) -> bool {
    matches!(found, LocationRead::Failed(_))
}

/// [`saigon`] with the field of `tag` replaced (or removed).
fn with(tag: u16, field: Option<Field>) -> Vec<u8> {
    let mut fields = saigon(true);
    fields.retain(|f| f.tag != tag);
    fields.extend(field);
    gps_tiff(true, 64, &fields)
}

fn jpeg(tiff: &[u8]) -> Vec<u8> {
    let mut out = vec![0xFF, 0xD8, 0xFF, 0xE1];
    out.extend_from_slice(&u16::try_from(tiff.len() + 8).expect("one segment").to_be_bytes());
    out.extend_from_slice(b"Exif\0\0");
    out.extend_from_slice(tiff);
    out.extend_from_slice(&[0xFF, 0xD9]);
    out
}

#[test]
fn both_byte_orders_are_read() {
    for little in [true, false] {
        assert_saigon(read(&gps_tiff(little, 64, &saigon(little))));
    }
}

#[test]
fn a_gps_ifd_far_from_the_header_is_read() {
    assert_saigon(read(&gps_tiff(true, 200_000, &saigon(true))));
}

#[test]
fn an_ifd0_that_is_the_gps_ifd_is_read() {
    for little in [true, false] {
        let mut bytes = header(little);
        bytes.extend(ifd(little, 8, &saigon(little)));
        let mut source = bytes.as_slice();
        assert_saigon(from_gps_ifd(&mut source));
    }
}

#[test]
fn no_pointer_and_no_coordinates_are_absent() {
    let mut bytes = header(true);
    bytes.extend(ifd(true, 8, &[ascii(0x010F, "Maker")]));
    assert_eq!(read(&bytes), LocationRead::Absent);
    assert_eq!(read(&gps_tiff(true, 64, &[ascii(1, "N")])), LocationRead::Absent);
}

#[test]
fn zero_zero_is_absent() {
    let zero = [(0, 1), (0, 1), (0, 1)];
    let fields = [
        ascii(1, "N"),
        rationals(true, 2, &zero),
        ascii(3, "E"),
        rationals(true, 4, &zero),
    ];
    assert_eq!(read(&gps_tiff(true, 64, &fields)), LocationRead::Absent);
}

#[test]
fn a_cut_file_is_failed_not_absent() {
    let whole = gps_tiff(true, 64, &saigon(true));
    // In the header, in IFD0, before the GPS IFD, inside it and inside its values.
    for length in [4, 12, 40, 70, whole.len() - 1] {
        assert!(failed(read(&whole[..length])), "length {length}");
    }
}

#[test]
fn bad_values_are_failed() {
    assert!(failed(read(&with(1, Some(ascii(1, "E"))))));
    assert!(failed(read(&with(3, None))));
    assert!(failed(read(&with(4, None))));
    let zero_denominator = rationals(true, 2, &[(10, 1), (46, 0), (30, 1)]);
    assert!(failed(read(&with(2, Some(zero_denominator)))));
    let two_values = rationals(true, 2, &[(10, 1), (46, 1)]);
    assert!(failed(read(&with(2, Some(two_values)))));
    let too_far_north = rationals(true, 2, &[(91, 1), (0, 1), (0, 1)]);
    assert!(failed(read(&with(2, Some(too_far_north)))));
}

#[test]
fn a_bad_altitude_is_left_out() {
    let found = read(&with(6, Some(rationals(true, 6, &[(125, 0)]))));
    assert!(matches!(found, LocationRead::Found(p) if p.altitude.is_none()));
}

#[test]
fn a_pointer_back_to_ifd0_ends() {
    let pointer = Field {
        tag: 0x8825,
        kind: 4,
        count: 1,
        data: u32_bytes(true, 8).to_vec(),
    };
    let mut bytes = header(true);
    bytes.extend(ifd(true, 8, &[pointer]));
    assert_eq!(read(&bytes), LocationRead::Absent);
}

#[test]
fn a_jpeg_is_read_from_its_exif_segment() {
    let bytes = jpeg(&gps_tiff(false, 64, &saigon(false)));
    assert_saigon(from_jpeg_bytes(&bytes));
    assert_saigon(read_jpeg(&mut Cursor::new(&bytes)));
    assert_eq!(from_jpeg_bytes(&[0xFF, 0xD8, 0xFF, 0xD9, 0, 0]), LocationRead::Absent);
    assert!(failed(from_jpeg_bytes(&bytes[..20])));
    // The GPS IFD outside the segment is never "no position".
    let mut cut = gps_tiff(true, 64, &saigon(true));
    cut.truncate(60);
    assert!(failed(from_jpeg_bytes(&jpeg(&cut))));
}

#[test]
fn damaged_bytes_never_panic() {
    let seeds = [gps_tiff(true, 64, &saigon(true)), gps_tiff(false, 64, &saigon(false))];
    let mut state = 0x2545_F491_4F6C_DD1D_u64;
    let mut next = move || {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        usize::try_from(state >> 33).expect("31 bits")
    };
    for round in 0..4000 {
        let mut bytes = seeds[round % 2].clone();
        for _ in 0..=next() % 6 {
            let at = next() % bytes.len();
            bytes[at] = u8::try_from(next() % 256).expect("one byte");
        }
        bytes.truncate(next() % (bytes.len() + 1));
        let _ = read(&bytes);
        let mut source = bytes.as_slice();
        let _ = from_gps_ifd(&mut source);
        let _ = from_jpeg_bytes(&jpeg(&bytes));
        let _ = from_jpeg_bytes(&bytes);
    }
}

struct Fixed(LocationRead);

impl LocationReader for Fixed {
    fn read_location(&self, _path: &str, _priority: SourceReadPriority) -> LocationRead {
        self.0
    }
}

fn sidecar(latitude: &str, longitude: &str) -> String {
    format!(
        "<x:xmpmeta xmlns:x=\"adobe:ns:meta/\"><rdf:RDF xmlns:rdf=\"http://www.w3.org/1999/02/22-rdf-syntax-ns#\">\
         <rdf:Description xmlns:exif=\"http://ns.adobe.com/exif/1.0/\" exif:GPSLatitude=\"{latitude}\" \
         exif:GPSLongitude=\"{longitude}\"/></rdf:RDF></x:xmpmeta>"
    )
}

#[test]
fn the_sidecar_wins_then_the_file() {
    let in_file = LocationRead::Found(GeoPoint::new(1.0, 2.0, None).expect("valid"));
    let file = Fixed(in_file);
    let ask = |text: Option<&str>| read_location(&file, "a.jpg", text, SourceReadPriority::Viewer);
    let LocationRead::Found(point) = ask(Some(&sidecar("10,46.5N", "106,41.4W"))) else {
        panic!("the sidecar names a position");
    };
    assert!((point.latitude - 10.775).abs() < 1e-9);
    assert!((point.longitude + 106.69).abs() < 1e-9);
    assert_eq!(ask(None), in_file);
    assert_eq!(ask(Some(&sidecar("0,0N", "0,0E"))), in_file);
    assert!(failed(ask(Some("not xml"))));
    assert!(failed(ask(Some(&sidecar("10N", "106,41E")))));
}

#[test]
fn the_reader_is_chosen_by_extension() {
    let readers = LocationReaders {
        jpeg: Arc::new(Fixed(LocationRead::Failed("jpeg"))),
        raw: Arc::new(Fixed(LocationRead::Failed("raw"))),
        other: Arc::new(Fixed(LocationRead::Failed("other"))),
    };
    for (path, reader) in [
        ("a.JPG", "jpeg"),
        ("a.cr3", "raw"),
        ("a.dng", "raw"),
        ("a.heic", "other"),
    ] {
        let found = readers.read_location(path, SourceReadPriority::Viewer);
        assert_eq!(found, LocationRead::Failed(reader), "{path}");
    }
}
