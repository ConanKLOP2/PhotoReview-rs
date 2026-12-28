//! Reading ICC profiles. A profile file is untrusted: its size and structure are checked before Little CMS sees it.

use std::fs::File;
use std::io::{self, Read};
use std::path::{Path, PathBuf};

use lcms2::{Flags, Intent, PixelFormat, Profile, Transform};

use crate::ColourError;

/// A larger file is not read.
pub const MAX_PROFILE_BYTES: u64 = 32 * 1024 * 1024;

/// The header and the tag count.
const HEADER_BYTES: usize = 132;
const TAG_ENTRY_BYTES: usize = 12;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProfileClass {
    Display,
    Output,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ColourSpace {
    Rgb,
    Cmyk,
    Grey,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProfileInfo {
    pub path: PathBuf,
    /// The description in the profile, or the file name when it has none.
    pub name: String,
    pub class: ProfileClass,
    pub space: ColourSpace,
}

/// The profile files of a folder.
#[derive(Debug, Default)]
pub struct ProfileList {
    pub profiles: Vec<ProfileInfo>,
    /// The `.icc` and `.icm` files that cannot be used, each with the reason.
    pub rejected: Vec<(PathBuf, ColourError)>,
}

/// A profile that passed the checks.
pub(crate) struct Opened {
    pub(crate) profile: Profile,
    pub(crate) class: ProfileClass,
    pub(crate) space: ColourSpace,
}

fn number(data: &[u8], at: usize) -> Option<usize> {
    let bytes: [u8; 4] = data.get(at..at.checked_add(4)?)?.try_into().ok()?;
    usize::try_from(u32::from_be_bytes(bytes)).ok()
}

/// Little CMS opens a cut file and silently drops the tags that are missing, so the sizes are checked here.
fn is_whole(data: &[u8]) -> bool {
    let check = || {
        let declared = number(data, 0)?;
        if declared < HEADER_BYTES || declared > data.len() || data.get(36..40)? != b"acsp" {
            return None;
        }
        let count = number(data, HEADER_BYTES - 4)?;
        let table_end = count.checked_mul(TAG_ENTRY_BYTES)?.checked_add(HEADER_BYTES)?;
        if table_end > declared {
            return None;
        }
        for entry in 0..count {
            let at = HEADER_BYTES + entry * TAG_ENTRY_BYTES;
            let end = number(data, at + 4)?.checked_add(number(data, at + 8)?)?;
            if end > declared {
                return None;
            }
        }
        Some(())
    };
    check().is_some()
}

/// The description tag of a profile that passed [`is_whole`]. Read here and not with `Profile::info`, which panics
/// on a UTF-16 surrogate where `wchar_t` has 16 bits.
fn description(data: &[u8]) -> Option<String> {
    let count = number(data, HEADER_BYTES - 4)?;
    let entry = (0..count)
        .map(|entry| HEADER_BYTES + entry * TAG_ENTRY_BYTES)
        .find(|&at| data.get(at..at + 4) == Some(b"desc".as_slice()))?;
    let start = number(data, entry + 4)?;
    let tag = data.get(start..start.checked_add(number(data, entry + 8)?)?)?;
    let text = match tag.get(..4)? {
        // Localised UTF-16: the first record.
        b"mluc" if number(tag, 8)? > 0 => {
            let length = number(tag, 20)?;
            let at = number(tag, 24)?;
            let units: Vec<u16> = tag
                .get(at..at.checked_add(length)?)?
                .chunks_exact(2)
                .map(|unit| u16::from_be_bytes([unit[0], unit[1]]))
                .collect();
            String::from_utf16_lossy(&units)
        }
        // The older text description: its ASCII part.
        b"desc" => {
            let length = number(tag, 8)?;
            String::from_utf8_lossy(tag.get(12..length.checked_add(12)?)?).into_owned()
        }
        _ => return None,
    };
    let text = text.split('\0').next().unwrap_or_default();
    (!text.trim().is_empty()).then(|| text.to_owned())
}

/// Whether pictures can be converted into `profile`: what a monitor and a proof target both need.
fn accepts_output(profile: &Profile, space: ColourSpace) -> bool {
    let srgb = Profile::new_srgb();
    let intent = Intent::RelativeColorimetric;
    let flags = Flags::NO_OPTIMIZE;
    match space {
        ColourSpace::Rgb => Transform::<[u8; 3], [u8; 3]>::new_flags(
            &srgb,
            PixelFormat::RGB_8,
            profile,
            PixelFormat::RGB_8,
            intent,
            flags,
        )
        .is_ok(),
        ColourSpace::Cmyk => Transform::<[u8; 3], [u16; 4]>::new_flags(
            &srgb,
            PixelFormat::RGB_8,
            profile,
            PixelFormat::CMYK_16,
            intent,
            flags,
        )
        .is_ok(),
        ColourSpace::Grey => Transform::<[u8; 3], u16>::new_flags(
            &srgb,
            PixelFormat::RGB_8,
            profile,
            PixelFormat::GRAY_16,
            intent,
            flags,
        )
        .is_ok(),
    }
}

pub(crate) fn open(data: &[u8]) -> Result<Opened, ColourError> {
    if data.len() as u64 > MAX_PROFILE_BYTES {
        return Err(ColourError::TooLarge);
    }
    if !is_whole(data) {
        return Err(ColourError::Damaged);
    }
    // From the header bytes: `Profile::device_class` and `color_space` turn whatever the file holds into a Rust
    // enum, which is undefined behaviour for a value that is not one of its variants.
    let class = match data.get(12..16) {
        Some(b"mntr") => ProfileClass::Display,
        Some(b"prtr") => ProfileClass::Output,
        _ => return Err(ColourError::WrongClass),
    };
    let space = match data.get(16..20) {
        Some(b"RGB ") => ColourSpace::Rgb,
        Some(b"CMYK") => ColourSpace::Cmyk,
        Some(b"GRAY") => ColourSpace::Grey,
        _ => return Err(ColourError::WrongSpace),
    };
    let profile = Profile::new_icc(data).map_err(|_| ColourError::Damaged)?;
    if !accepts_output(&profile, space) {
        return Err(ColourError::Damaged);
    }
    Ok(Opened { profile, class, space })
}

/// The bytes of the profile file at `path`, at most [`MAX_PROFILE_BYTES`] of them.
pub fn read(path: &Path) -> Result<Vec<u8>, ColourError> {
    let file = File::open(path).map_err(ColourError::Unreadable)?;
    let mut data = Vec::new();
    // One byte over the limit tells a too large file, also one that grows while it is read.
    file.take(MAX_PROFILE_BYTES + 1)
        .read_to_end(&mut data)
        .map_err(ColourError::Unreadable)?;
    if data.len() as u64 > MAX_PROFILE_BYTES {
        return Err(ColourError::TooLarge);
    }
    Ok(data)
}

/// What the profile file at `path` is.
pub fn inspect(path: &Path) -> Result<ProfileInfo, ColourError> {
    let data = read(path)?;
    let opened = open(&data)?;
    let name =
        description(&data).unwrap_or_else(|| path.file_stem().unwrap_or_default().to_string_lossy().into_owned());
    Ok(ProfileInfo {
        path: path.to_path_buf(),
        name,
        class: opened.class,
        space: opened.space,
    })
}

/// The display and output profiles among the `.icc` and `.icm` files of `folder`, in path order.
///
/// # Errors
/// When the folder itself cannot be listed. A file that cannot be used is in [`ProfileList::rejected`].
pub fn list(folder: &Path) -> io::Result<ProfileList> {
    let mut paths = Vec::new();
    for entry in std::fs::read_dir(folder)? {
        let path = entry?.path();
        let is_profile = path
            .extension()
            .is_some_and(|extension| extension.eq_ignore_ascii_case("icc") || extension.eq_ignore_ascii_case("icm"));
        if is_profile && path.is_file() {
            paths.push(path);
        }
    }
    paths.sort();
    let mut list = ProfileList::default();
    for path in paths {
        match inspect(&path) {
            Ok(info) => list.profiles.push(info),
            Err(error) => list.rejected.push((path, error)),
        }
    }
    Ok(list)
}
