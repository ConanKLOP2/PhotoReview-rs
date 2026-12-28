//! `location.rs`: the position in RAW containers, built byte by byte.

use pr_imaging::gps::LocationRead;
use pr_imaging_raw::InMemoryRawHeaderSource;
use pr_imaging_raw::location::read_raw_location;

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

use build::{Field, gps_tiff, header, ifd, saigon, u32_bytes};

const CANON_UUID: [u8; 16] = [
    0x85, 0xC0, 0xB6, 0x87, 0x82, 0x0F, 0x11, 0xE0, 0x81, 0x11, 0xF4, 0xCE, 0x46, 0x2B, 0x6A, 0x48,
];

fn read(bytes: Vec<u8>) -> LocationRead {
    read_raw_location(&mut InMemoryRawHeaderSource::new(bytes))
}

fn assert_saigon(found: LocationRead) {
    let LocationRead::Found(point) = found else {
        panic!("not found: {found:?}");
    };
    assert!((point.latitude - 10.775).abs() < 1e-9);
    assert!((point.longitude - 106.69).abs() < 1e-9);
}

fn failed(found: LocationRead) -> bool {
    matches!(found, LocationRead::Failed(_))
}

fn bx(kind: &str, payload: &[u8]) -> Vec<u8> {
    let mut out = u32::try_from(payload.len() + 8)
        .expect("small box")
        .to_be_bytes()
        .to_vec();
    out.extend_from_slice(kind.as_bytes());
    out.extend_from_slice(payload);
    out
}

/// A CR3 whose Canon box holds `inner`.
fn cr3(inner: &[u8]) -> Vec<u8> {
    let mut canon = CANON_UUID.to_vec();
    canon.extend_from_slice(inner);
    let mut out = bx("ftyp", b"crx \0\0\0\x01crx ");
    out.extend(bx("moov", &bx("uuid", &canon)));
    out
}

fn cmt4(little: bool) -> Vec<u8> {
    let mut tiff = header(little);
    tiff.extend(ifd(little, 8, &saigon(little)));
    bx("CMT4", &tiff)
}

fn jpeg() -> Vec<u8> {
    let tiff = gps_tiff(true, 64, &saigon(true));
    let mut out = vec![0xFF, 0xD8, 0xFF, 0xE1];
    out.extend_from_slice(&u16::try_from(tiff.len() + 8).expect("one segment").to_be_bytes());
    out.extend_from_slice(b"Exif\0\0");
    out.extend(tiff);
    out.extend_from_slice(&[0xFF, 0xD9]);
    out
}

#[test]
fn a_tiff_raw_is_read_wherever_the_gps_ifd_lies() {
    for little in [true, false] {
        assert_saigon(read(gps_tiff(little, 200_000, &saigon(little))));
    }
}

#[test]
fn a_cut_tiff_raw_is_failed() {
    let mut bytes = gps_tiff(true, 200_000, &saigon(true));
    bytes.truncate(150_000);
    assert!(failed(read(bytes)));
}

#[test]
fn a_cr3_is_read_from_cmt4() {
    for little in [true, false] {
        assert_saigon(read(cr3(&cmt4(little))));
    }
}

#[test]
fn a_cr3_without_cmt4_is_absent_and_without_the_canon_box_failed() {
    assert_eq!(read(cr3(&bx("CMT1", &header(true)))), LocationRead::Absent);
    assert!(failed(read(bx("ftyp", b"crx \0\0\0\x01crx "))));
    assert!(failed(read(cr3(&bx("CMT4", b"garbage!")))));
}

#[test]
fn a_raf_is_read_from_its_jpeg() {
    let jpeg = jpeg();
    let mut bytes = b"FUJIFILMCCD-RAW ".to_vec();
    bytes.resize(84, 0);
    bytes.extend_from_slice(&100u32.to_be_bytes());
    bytes.extend_from_slice(&u32::try_from(jpeg.len()).expect("small").to_be_bytes());
    bytes.resize(100, 0);
    bytes.extend(jpeg);
    assert_saigon(read(bytes));
}

/// An RW2 with no position in IFD0 and its JPEG at offset 64.
fn rw2() -> Vec<u8> {
    let jpeg = jpeg();
    let mut bytes = vec![b'I', b'I', 0x55, 0, 8, 0, 0, 0];
    let jpeg_at = 64u32;
    let entry = Field {
        tag: 0x002E,
        kind: 7,
        count: u32::try_from(jpeg.len()).expect("small"),
        // The 4 bytes stay in the entry: they are the offset of the JPEG.
        data: u32_bytes(true, jpeg_at).to_vec(),
    };
    bytes.extend(ifd(true, 8, &[entry]));
    bytes.resize(64, 0);
    bytes.extend(jpeg);
    bytes
}

#[test]
fn an_rw2_without_a_position_in_ifd0_is_read_from_its_jpeg() {
    assert_saigon(read(rw2()));
}

#[test]
fn an_rw2_cut_inside_its_jpeg_is_failed() {
    let mut bytes = rw2();
    bytes.truncate(100);
    assert!(failed(read(bytes)));
}

#[test]
fn unknown_and_empty_files_are_failed() {
    assert!(failed(read(Vec::new())));
    assert!(failed(read(b"not a raw file at all".to_vec())));
}
