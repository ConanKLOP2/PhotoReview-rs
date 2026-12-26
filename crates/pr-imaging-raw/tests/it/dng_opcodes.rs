//! The lens profile in `OpcodeList3` of a DNG (Rust-only, no C# counterpart), on files built by hand.

use pr_imaging::develop::{LensProfile, ProfileRefusal, ProfileState};
use pr_imaging_raw::InMemoryRawHeaderSource;
use pr_imaging_raw::dng_opcodes::{MAX_OPCODE_BYTES, parse_opcode_list, read_lens_profile};

const WARP: u32 = 1;
const VIGNETTE: u32 = 3;
const GAIN_MAP: u32 = 9;

const PLANE: [f64; 6] = [1.0, -0.05, 0.01, 0.0, 0.0, 0.0];
const CENTRE: [f64; 2] = [0.5, 0.5];
const TERMS: [f64; 5] = [0.3, 0.1, 0.0, 0.0, 0.0];

/// One opcode: id, version 1.3, flags, length and the parameters.
fn opcode(id: u32, flags: u32, parameters: &[u8]) -> Vec<u8> {
    let length = u32::try_from(parameters.len()).expect("length");
    let mut bytes = Vec::new();
    for value in [id, 0x0103_0000, flags, length] {
        bytes.extend(value.to_be_bytes());
    }
    bytes.extend(parameters);
    bytes
}

fn list(opcodes: &[Vec<u8>]) -> Vec<u8> {
    let mut bytes = u32::try_from(opcodes.len()).expect("count").to_be_bytes().to_vec();
    for opcode in opcodes {
        bytes.extend(opcode);
    }
    bytes
}

fn doubles(values: &[f64]) -> Vec<u8> {
    values.iter().flat_map(|value| value.to_be_bytes()).collect()
}

fn warp(planes: &[[f64; 6]], centre: [f64; 2]) -> Vec<u8> {
    let mut bytes = u32::try_from(planes.len()).expect("planes").to_be_bytes().to_vec();
    for plane in planes {
        bytes.extend(doubles(plane));
    }
    bytes.extend(doubles(&centre));
    opcode(WARP, 0, &bytes)
}

fn vignette(terms: [f64; 5], centre: [f64; 2]) -> Vec<u8> {
    let mut bytes = doubles(&terms);
    bytes.extend(doubles(&centre));
    opcode(VIGNETTE, 0, &bytes)
}

fn usual() -> Vec<u8> {
    list(&[warp(&[PLANE], CENTRE), vignette(TERMS, CENTRE)])
}

/// What the raw IFD of [`dng`] says.
struct Raw {
    little: bool,
    size: (u32, u32),
    /// Top, left, bottom, right.
    active: Option<[u32; 4]>,
    photometric: u32,
    list: Option<Vec<u8>>,
    /// The count of the list tag, else its length.
    count: Option<u32>,
}

impl Default for Raw {
    fn default() -> Self {
        Self {
            little: true,
            size: (1000, 800),
            active: None,
            photometric: 32803,
            list: Some(usual()),
            count: None,
        }
    }
}

/// A DNG of a thumbnail IFD0 whose SubIFD is the raw image; the data of the raw tags lies at the end.
fn dng(raw: &Raw) -> Vec<u8> {
    let little = raw.little;
    let short = |value: u16| {
        if little {
            value.to_le_bytes()
        } else {
            value.to_be_bytes()
        }
    };
    let long = |value: u32| {
        if little {
            value.to_le_bytes()
        } else {
            value.to_be_bytes()
        }
    };
    let ifd = |bytes: &mut Vec<u8>, entries: &[(u16, u16, u32, u32)]| {
        bytes.extend(short(u16::try_from(entries.len()).expect("entries")));
        for &(tag, field_type, count, value) in entries {
            bytes.extend(short(tag));
            bytes.extend(short(field_type));
            bytes.extend(long(count));
            // One SHORT lies in the first two bytes of the field.
            if field_type == 3 && count == 1 {
                bytes.extend(short(u16::try_from(value).expect("short")));
                bytes.extend([0, 0]);
            } else {
                bytes.extend(long(value));
            }
        }
        bytes.extend(long(0));
    };
    let mut bytes = if little { b"II".to_vec() } else { b"MM".to_vec() };
    bytes.extend(short(42));
    bytes.extend(long(8));
    // IFD0 has two entries: the raw IFD starts after its 2 + 24 + 4 bytes.
    let raw_at = 8 + 30;
    ifd(&mut bytes, &[(0x00FE, 4, 1, 1), (0x014A, 4, 1, raw_at)]);
    let entries = 4 + u32::from(raw.active.is_some()) + u32::from(raw.list.is_some());
    let area_at = raw_at + 2 + entries * 12 + 4;
    let list_at = area_at + if raw.active.is_some() { 16 } else { 0 };
    let mut tags = vec![
        (0x00FE, 4, 1, 0),
        (0x0100, 4, 1, raw.size.0),
        (0x0101, 4, 1, raw.size.1),
        (0x0106, 3, 1, raw.photometric),
    ];
    if raw.active.is_some() {
        tags.push((0xC68D, 4, 4, area_at));
    }
    if let Some(list) = &raw.list {
        let length = u32::try_from(list.len()).expect("length");
        tags.push((0xC74E, 7, raw.count.unwrap_or(length), list_at));
    }
    ifd(&mut bytes, &tags);
    for value in raw.active.iter().flatten() {
        bytes.extend(long(*value));
    }
    bytes.extend(raw.list.iter().flatten());
    bytes
}

fn state(bytes: Vec<u8>, width: i32, height: i32) -> ProfileState {
    read_lens_profile(&mut InMemoryRawHeaderSource::new(bytes), width, height)
}

fn of(raw: &Raw) -> ProfileState {
    state(dng(raw), 1000, 800)
}

fn expected() -> LensProfile {
    let plane = [1.0, -0.05, 0.01, 0.0];
    LensProfile {
        warp: Some([plane; 3]),
        vignette: Some(TERMS),
        vignette_after_warp: true,
    }
}

fn refused(raw: &Raw) -> ProfileRefusal {
    match of(raw) {
        ProfileState::Refused(reason) => reason,
        other => panic!("not refused: {other:?}"),
    }
}

fn with_list(list: Vec<u8>) -> Raw {
    Raw {
        list: Some(list),
        ..Raw::default()
    }
}

#[test]
fn a_profile_is_read_from_the_raw_ifd_in_either_byte_order() {
    for little in [true, false] {
        let raw = Raw {
            little,
            ..Raw::default()
        };

        let ProfileState::Usable(profile) = of(&raw) else {
            panic!("little {little}: {:?}", of(&raw));
        };

        assert_eq!(*profile, expected(), "little {little}");
    }
}

#[test]
fn three_planes_and_the_order_of_the_corrections_are_kept() {
    let red = [1.001, -0.05, 0.01, 0.0, 0.0, 0.0];
    let blue = [0.999, -0.05, 0.01, 0.0, 0.0, 0.0];

    let profile = parse_opcode_list(&list(&[vignette(TERMS, CENTRE), warp(&[red, PLANE, blue], CENTRE)]))
        .expect("readable")
        .expect("a profile");

    let planes = profile.warp.expect("warp");
    assert_eq!(planes.map(|plane| plane[0]), [1.001, 1.0, 0.999]);
    assert!(!profile.vignette_after_warp);
}

#[test]
fn a_file_without_a_list_for_the_raw_image_has_no_profile() {
    let none = Raw {
        list: None,
        ..Raw::default()
    };
    let not_raw = Raw {
        photometric: 2,
        ..Raw::default()
    };
    let optional_only = with_list(list(&[opcode(GAIN_MAP, 1, &[0; 8])]));

    for raw in [none, not_raw, optional_only, with_list(list(&[]))] {
        assert_eq!(of(&raw), ProfileState::None);
    }
    assert_eq!(state(b"II*\0".to_vec(), 1000, 800), ProfileState::None);
    assert_eq!(state(vec![0; 64], 1000, 800), ProfileState::None);
}

#[test]
fn an_optional_opcode_is_skipped_and_a_mandatory_one_refuses_the_whole_list() {
    let skipped = list(&[
        opcode(GAIN_MAP, 3, &[1; 8]),
        warp(&[PLANE], CENTRE),
        vignette(TERMS, CENTRE),
    ]);
    assert!(matches!(of(&with_list(skipped)), ProfileState::Usable(_)));

    let needed = list(&[warp(&[PLANE], CENTRE), opcode(GAIN_MAP, 0, &[1; 8])]);
    assert_eq!(refused(&with_list(needed)), ProfileRefusal::Unsupported);
    let twice = list(&[warp(&[PLANE], CENTRE), warp(&[PLANE], CENTRE)]);
    assert_eq!(refused(&with_list(twice)), ProfileRefusal::Unsupported);
    let twice = list(&[vignette(TERMS, CENTRE), vignette(TERMS, CENTRE)]);
    assert_eq!(refused(&with_list(twice)), ProfileRefusal::Unsupported);
    let two_planes = list(&[warp(&[PLANE, PLANE], CENTRE)]);
    assert_eq!(refused(&with_list(two_planes)), ProfileRefusal::Unsupported);
}

#[test]
fn tangential_terms_and_a_centre_off_the_middle_are_refused() {
    for at in [4, 5] {
        let mut plane = PLANE;
        plane[at] = 0.001;
        let raw = with_list(list(&[warp(&[plane], CENTRE)]));
        assert_eq!(refused(&raw), ProfileRefusal::Tangential, "term {at}");
    }
    for centre in [[0.52, 0.5], [0.5, 0.48]] {
        for opcode in [warp(&[PLANE], centre), vignette(TERMS, centre)] {
            assert_eq!(refused(&with_list(list(&[opcode]))), ProfileRefusal::OffCentre);
        }
    }
    let near = list(&[warp(&[PLANE], [0.509, 0.491])]);
    assert!(matches!(of(&with_list(near)), ProfileState::Usable(_)));
}

#[test]
fn a_number_that_cannot_be_right_is_refused() {
    for bad in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY, 1e300, -1e300] {
        for at in 0..4 {
            let mut plane = PLANE;
            plane[at] = bad;
            let raw = with_list(list(&[warp(&[plane], CENTRE)]));
            assert_eq!(refused(&raw), ProfileRefusal::Values, "k{at} = {bad}");
        }
        for at in 0..5 {
            let mut terms = TERMS;
            terms[at] = bad;
            let raw = with_list(list(&[vignette(terms, CENTRE)]));
            assert_eq!(refused(&raw), ProfileRefusal::Values, "vignette k{at} = {bad}");
        }
    }
    let nan_centre = list(&[warp(&[PLANE], [f64::NAN, 0.5])]);
    assert_eq!(refused(&with_list(nan_centre)), ProfileRefusal::Values);
    // Plausible numbers that fold the picture, or light it beyond reason.
    let folds = list(&[warp(&[[1.0, -0.9, 0.0, 0.0, 0.0, 0.0]], CENTRE)]);
    assert_eq!(refused(&with_list(folds)), ProfileRefusal::Values);
    let bright = list(&[vignette([50.0, 0.0, 0.0, 0.0, 0.0], CENTRE)]);
    assert_eq!(refused(&with_list(bright)), ProfileRefusal::Values);
}

#[test]
fn a_list_cut_anywhere_is_damaged() {
    let whole = usual();
    for length in 0..whole.len() {
        assert_eq!(
            parse_opcode_list(&whole[..length]),
            Err(ProfileRefusal::Damaged),
            "length {length}"
        );
    }
    assert_eq!(parse_opcode_list(&whole), Ok(Some(expected())));
}

#[test]
fn a_file_cut_anywhere_gives_no_profile_and_no_failure() {
    let whole = dng(&Raw::default());
    for length in 0..whole.len() {
        let found = state(whole[..length].to_vec(), 1000, 800);
        assert!(found.usable().is_none(), "length {length}: {found:?}");
    }
}

#[test]
fn sizes_beyond_the_data_or_the_limit_are_refused() {
    let large = Raw {
        count: Some(MAX_OPCODE_BYTES + 1),
        ..Raw::default()
    };
    assert_eq!(refused(&large), ProfileRefusal::TooLarge);
    for count in [5, MAX_OPCODE_BYTES] {
        let raw = Raw {
            count: Some(count),
            ..Raw::default()
        };
        assert_eq!(refused(&raw), ProfileRefusal::Damaged, "count {count}");
    }
    let mut endless = usual();
    endless[..4].copy_from_slice(&u32::MAX.to_be_bytes());
    assert_eq!(refused(&with_list(endless)), ProfileRefusal::Damaged);
    let mut long = usual();
    // The parameter length of the first opcode.
    long[16..20].copy_from_slice(&u32::MAX.to_be_bytes());
    assert_eq!(refused(&with_list(long)), ProfileRefusal::Damaged);
}

#[test]
fn the_decoded_picture_must_be_the_active_area_in_either_orientation() {
    let raw = Raw {
        size: (1040, 820),
        active: Some([10, 20, 810, 1020]),
        ..Raw::default()
    };
    let usable = |width, height| state(dng(&raw), width, height).usable().is_some();

    assert!(usable(1000, 800));
    assert!(usable(800, 1000));
    // Two per cent off, then more.
    assert!(usable(980, 784));
    assert!(!usable(979, 784));
    assert!(!usable(1000, 817));
    assert_eq!(state(dng(&raw), 500, 400), ProfileState::Refused(ProfileRefusal::Size));
    for active in [[0, 0, 821, 1000], [0, 0, 800, 1041], [800, 0, 800, 1000]] {
        let raw = Raw {
            size: (1040, 820),
            active: Some(active),
            ..Raw::default()
        };
        assert_eq!(refused(&raw), ProfileRefusal::Damaged, "{active:?}");
    }
}

#[test]
fn changed_bytes_never_give_a_number_that_is_not_one() {
    let whole = dng(&Raw {
        active: Some([0, 0, 800, 1000]),
        ..Raw::default()
    });
    // A fixed xorshift, so every run changes the same bytes.
    let mut seed = 0x9E37_79B9_7F4A_7C15_u64;
    let mut next = || {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        seed
    };
    for _ in 0..3000 {
        let mut bytes = whole.clone();
        for _ in 0..3 {
            let at = usize::try_from(next() % bytes.len() as u64).expect("place");
            bytes[at] = next().to_le_bytes()[0];
        }
        if let ProfileState::Usable(profile) = state(bytes, 1000, 800) {
            let warp = profile.warp.iter().flatten().flatten();
            assert!(
                warp.chain(profile.vignette.iter().flatten())
                    .all(|value| value.is_finite())
            );
        }
    }
}
