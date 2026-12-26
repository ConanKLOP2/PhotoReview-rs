//! Rust-only, no C# counterpart: the lens profile a DNG carries in `OpcodeList3` (tag 0xC74E) of its raw IFD, written
//! from the published DNG tag layout.
//!
//! The list is big-endian whatever the file is: a count, then per opcode its id, the DNG version, flags and the length of
//! its parameters. Used are `WarpRectilinear` (1) and `FixVignetteRadial` (3). Any other opcode is skipped when it is
//! marked optional and refuses the whole profile when it is not: half a correction is not applied. Every number of the
//! file is untrusted.
//!
//! This product includes DNG technology under license by Adobe.

use std::sync::Arc;

use pr_core::sync::CancelToken;
use pr_imaging::develop::{LensProfile, PROFILE_REACH, ProfileRefusal, ProfileState};
use pr_imaging::tiff::try_read_header;

use crate::readers::dng::scan_ifd_chain;
use crate::tiff_nav::{self as nav, TiffEntry};
use crate::{RawHeaderError, RawHeaderSource};

const TAG_NEW_SUB_FILE_TYPE: u16 = 0x00FE;
const TAG_IMAGE_WIDTH: u16 = 0x0100;
const TAG_IMAGE_LENGTH: u16 = 0x0101;
const TAG_PHOTOMETRIC: u16 = 0x0106;
const TAG_ACTIVE_AREA: u16 = 0xC68D;
const TAG_OPCODE_LIST_3: u16 = 0xC74E;

/// `PhotometricInterpretation` of the raw image: CFA and `LinearRaw`.
const PHOTOMETRIC_RAW: [i64; 2] = [32803, 34892];

const WARP_RECTILINEAR: u32 = 1;
const FIX_VIGNETTE_RADIAL: u32 = 3;
const OPTIONAL: u32 = 1;

/// The largest opcode list that is read.
pub const MAX_OPCODE_BYTES: u32 = 1 << 20;
/// Most opcodes of one list.
const MAX_OPCODES: u32 = 256;

/// The furthest a centre may lie from the middle, as a share of the side.
const CENTRE_TOLERANCE: f64 = 0.01;
/// The furthest a side of the decoded picture may differ from that of the active area, as a share of the latter.
const SIZE_TOLERANCE: f64 = 0.02;
/// Tangential terms up to this move no pixel that could be seen.
const TANGENTIAL_TOLERANCE: f64 = 1e-6;
/// The largest coefficient that is believed.
const WARP_LIMIT: f64 = 10.0;
const VIGNETTE_LIMIT: f64 = 100.0;
/// Steps from the middle to the far end at which a polynomial is checked.
const SAMPLES: u32 = 320;

/// The profile of the DNG in `source`, for its picture decoded to `width` x `height` pixels, in either orientation.
pub fn read_lens_profile(source: &mut dyn RawHeaderSource, width: i32, height: i32) -> ProfileState {
    match read(source, width, height) {
        Ok(state) => state,
        Err(_) => ProfileState::Refused(ProfileRefusal::Unreadable),
    }
}

fn read(source: &mut dyn RawHeaderSource, width: i32, height: i32) -> Result<ProfileState, RawHeaderError> {
    if source.length() < 16 {
        return Ok(ProfileState::None);
    }
    let Some(tiff) = try_read_header(source.read(0, 16)?) else {
        return Ok(ProfileState::None);
    };
    if tiff.magic != 42 {
        return Ok(ProfileState::None);
    }
    let little = tiff.little_endian;
    let ifds = scan_ifd_chain(source, &CancelToken::none(), little, i64::from(tiff.ifd0_offset))?;
    for offset in ifds.offsets {
        let entries = nav::read_ifd_entries(source, offset, little)?.entries;
        let secondary = nav::read_tag_value(source, &entries, TAG_NEW_SUB_FILE_TYPE, little)?.unwrap_or(0);
        let photometric = nav::read_tag_value(source, &entries, TAG_PHOTOMETRIC, little)?.unwrap_or(0);
        if secondary != 0 || !PHOTOMETRIC_RAW.contains(&photometric) {
            continue;
        }
        let Some(list) = nav::try_get_entry(&entries, TAG_OPCODE_LIST_3) else {
            return Ok(ProfileState::None);
        };
        return state_of(source, &entries, &list, little, (width, height));
    }
    Ok(ProfileState::None)
}

fn state_of(
    source: &mut dyn RawHeaderSource,
    entries: &[TiffEntry],
    list: &TiffEntry,
    little: bool,
    decoded: (i32, i32),
) -> Result<ProfileState, RawHeaderError> {
    let refused = |reason| Ok(ProfileState::Refused(reason));
    // BYTE or UNDEFINED, so the count is the length.
    if !matches!(list.field_type, 1 | 7) {
        return refused(ProfileRefusal::Damaged);
    }
    // Four bytes lie in the entry itself and can only be a list of no opcodes.
    if list.count <= 4 {
        return Ok(ProfileState::None);
    }
    if list.count > MAX_OPCODE_BYTES {
        return refused(ProfileRefusal::TooLarge);
    }
    let Ok(count) = i32::try_from(list.count) else {
        return refused(ProfileRefusal::TooLarge);
    };
    let offset = i64::from(list.value_or_offset);
    if offset + i64::from(count) > source.length() {
        return refused(ProfileRefusal::Damaged);
    }
    let profile = match parse_opcode_list(source.read(offset, count)?) {
        Ok(Some(profile)) => profile,
        Ok(None) => return Ok(ProfileState::None),
        Err(reason) => return refused(reason),
    };
    let Some((across, down)) = active_size(source, entries, little)? else {
        return refused(ProfileRefusal::Damaged);
    };
    if !same_size((across, down), decoded) {
        return refused(ProfileRefusal::Size);
    }
    Ok(ProfileState::Usable(Arc::new(profile)))
}

/// Width and height of the active area, else of the whole raw image.
fn active_size(
    source: &mut dyn RawHeaderSource,
    entries: &[TiffEntry],
    little: bool,
) -> Result<Option<(i64, i64)>, RawHeaderError> {
    let width = nav::read_tag_value(source, entries, TAG_IMAGE_WIDTH, little)?.unwrap_or(0);
    let height = nav::read_tag_value(source, entries, TAG_IMAGE_LENGTH, little)?.unwrap_or(0);
    let Some(area) = nav::try_get_entry(entries, TAG_ACTIVE_AREA) else {
        return Ok((width > 0 && height > 0).then_some((width, height)));
    };
    let values = nav::read_tag_unsigned_array(source, &area, little, 4)?;
    let &[top, left, bottom, right] = values.as_slice() else {
        return Ok(None);
    };
    let inside = 0 <= top && top < bottom && bottom <= height && 0 <= left && left < right && right <= width;
    Ok(inside.then(|| (right - left, bottom - top)))
}

/// The long and the short side of both agree: LibRaw turns the picture, the profile does not care.
fn same_size((across, down): (i64, i64), (width, height): (i32, i32)) -> bool {
    let near = |active: i64, decoded: i32| (f64::from(decoded) - active as f64).abs() <= active as f64 * SIZE_TOLERANCE;
    near(across.max(down), width.max(height)) && near(across.min(down), width.min(height))
}

/// The unread rest of the bytes of a list or of an opcode.
struct Bytes<'a>(&'a [u8]);

impl<'a> Bytes<'a> {
    fn take(&mut self, length: usize) -> Result<&'a [u8], ProfileRefusal> {
        let (taken, rest) = self.0.split_at_checked(length).ok_or(ProfileRefusal::Damaged)?;
        self.0 = rest;
        Ok(taken)
    }

    fn long(&mut self) -> Result<u32, ProfileRefusal> {
        let bytes = self.take(4)?.first_chunk::<4>().ok_or(ProfileRefusal::Damaged)?;
        Ok(u32::from_be_bytes(*bytes))
    }

    /// `N` doubles, all finite.
    fn doubles<const N: usize>(&mut self) -> Result<[f64; N], ProfileRefusal> {
        let mut values = [0.0; N];
        for value in &mut values {
            let bytes = self.take(8)?.first_chunk::<8>().ok_or(ProfileRefusal::Damaged)?;
            *value = f64::from_be_bytes(*bytes);
            if !value.is_finite() {
                return Err(ProfileRefusal::Values);
            }
        }
        Ok(values)
    }
}

/// The corrections of an opcode list; `None` when it asks for nothing that has to be done.
///
/// # Errors
/// Why the list is not used.
pub fn parse_opcode_list(list: &[u8]) -> Result<Option<LensProfile>, ProfileRefusal> {
    let mut rest = Bytes(list);
    let count = rest.long()?;
    if count > MAX_OPCODES {
        return Err(ProfileRefusal::Damaged);
    }
    let mut profile = LensProfile {
        warp: None,
        vignette: None,
        vignette_after_warp: false,
    };
    for _ in 0..count {
        let id = rest.long()?;
        // The DNG version that introduced the opcode: the two used here are the first ones.
        rest.long()?;
        let flags = rest.long()?;
        let length = usize::try_from(rest.long()?).map_err(|_| ProfileRefusal::Damaged)?;
        let parameters = Bytes(rest.take(length)?);
        match id {
            WARP_RECTILINEAR if profile.warp.is_none() => profile.warp = Some(warp(parameters)?),
            FIX_VIGNETTE_RADIAL if profile.vignette.is_none() => {
                profile.vignette = Some(vignette(parameters)?);
                profile.vignette_after_warp = profile.warp.is_some();
            }
            // A second one of either is not composed.
            WARP_RECTILINEAR | FIX_VIGNETTE_RADIAL => return Err(ProfileRefusal::Unsupported),
            _ if flags & OPTIONAL != 0 => {}
            _ => return Err(ProfileRefusal::Unsupported),
        }
    }
    Ok((profile.warp.is_some() || profile.vignette.is_some()).then_some(profile))
}

fn centred(centre: [f64; 2]) -> Result<(), ProfileRefusal> {
    if centre.iter().all(|value| (value - 0.5).abs() <= CENTRE_TOLERANCE) {
        Ok(())
    } else {
        Err(ProfileRefusal::OffCentre)
    }
}

/// `WarpRectilinear`: the number of planes, per plane four radial and two tangential terms, and the centre.
fn warp(mut bytes: Bytes<'_>) -> Result<[[f64; 4]; 3], ProfileRefusal> {
    let count = bytes.long()?;
    if count != 1 && count != 3 {
        return Err(ProfileRefusal::Unsupported);
    }
    let mut planes = [[0.0; 4]; 3];
    for plane in planes.iter_mut().take(if count == 1 { 1 } else { 3 }) {
        let [k0, k1, k2, k3, t0, t1] = bytes.doubles::<6>()?;
        if t0.abs() > TANGENTIAL_TOLERANCE || t1.abs() > TANGENTIAL_TOLERANCE {
            return Err(ProfileRefusal::Tangential);
        }
        *plane = [k0, k1, k2, k3];
        check_warp(plane)?;
    }
    if count == 1 {
        planes = [planes[0]; 3];
    }
    centred(bytes.doubles::<2>()?)?;
    if !bytes.0.is_empty() {
        return Err(ProfileRefusal::Damaged);
    }
    Ok(planes)
}

/// Inside the picture a radius changes by a quarter at most, and no radius turns back as far as it is followed.
fn check_warp(plane: &[f64; 4]) -> Result<(), ProfileRefusal> {
    if plane.iter().any(|value| value.abs() > WARP_LIMIT) {
        return Err(ProfileRefusal::Values);
    }
    let [k0, k1, k2, k3] = *plane;
    for sample in 0..=SAMPLES {
        let radius = f64::from(sample) / f64::from(SAMPLES) * PROFILE_REACH;
        let square = radius * radius;
        let factor = k0 + square * (k1 + square * (k2 + square * k3));
        let slope = k0 + square * (3.0 * k1 + square * (5.0 * k2 + square * 7.0 * k3));
        if slope <= 0.1 || (radius <= 1.0 && !(0.8..=1.25).contains(&factor)) {
            return Err(ProfileRefusal::Values);
        }
    }
    Ok(())
}

/// `FixVignetteRadial`: five terms and the centre.
fn vignette(mut bytes: Bytes<'_>) -> Result<[f64; 5], ProfileRefusal> {
    let terms = bytes.doubles::<5>()?;
    let centre = bytes.doubles::<2>()?;
    if !bytes.0.is_empty() {
        return Err(ProfileRefusal::Damaged);
    }
    if terms.iter().any(|value| value.abs() > VIGNETTE_LIMIT) {
        return Err(ProfileRefusal::Values);
    }
    centred(centre)?;
    let [k0, k1, k2, k3, k4] = terms;
    for sample in 0..=SAMPLES {
        let radius = f64::from(sample) / f64::from(SAMPLES);
        let square = radius * radius;
        let gain = 1.0 + square * (k0 + square * (k1 + square * (k2 + square * (k3 + square * k4))));
        if !(0.25..=8.0).contains(&gain) {
            return Err(ProfileRefusal::Values);
        }
    }
    Ok(terms)
}
