//! Rust-only (no C# counterpart): camera profiles (DCP): the reader and the colour maths of the DNG specification.
//! Pure: no file access. Experimental, never compared with Adobe's converter.
//!
//! [`read_profile`] reads the bytes of a `.dcp` file. [`ProfileTransform`] prepares matrices and tables once per photo
//! and then develops white balanced camera samples: camera to ProPhoto (forward matrix, else colour matrix with a
//! Bradford adaptation to D50), hue/saturation map, exposure, look table, tone curve, linear sRGB, clipped, and the
//! curve of the app's RAW decode. Every pixel is computed on its own, so threads do not change the result.
//!
//! The colour temperature of the scene white is McCamy's approximation, iterated as the specification describes. The
//! calibration tags of a DNG file (`AnalogBalance`, `CameraCalibration`) are not applied.

use std::fmt;

use pr_core::camera_profile::{CameraProfile, HueSatMap, Matrix3};

use crate::tiff::{read_u16, read_u32, try_get_whole_value, try_read_header};

use super::raw_base::encode;

/// The largest profile file that is read.
pub const MAX_PROFILE_BYTES: usize = 16 * 1024 * 1024;

/// The most entries of one hue/saturation/value table (90 x 30 x 30).
const MAX_TABLE_ENTRIES: usize = 90 * 30 * 30;
const MAX_CURVE_POINTS: usize = 4096;
const MAX_TEXT_BYTES: usize = 4096;
/// `IIRC` / `MMCR`.
const DCP_MAGIC: u16 = 0x4352;

const ASCII: u16 = 2;
const BYTE: u16 = 1;
const SHORT: u16 = 3;
const LONG: u16 = 4;
const SRATIONAL: u16 = 10;
const FLOAT: u16 = 11;

/// Why a profile cannot be used.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProfileError {
    TooLarge,
    NotAProfile,
    /// What is wrong in the file.
    Broken(&'static str),
    /// A camera neutral that is not three positive numbers.
    InvalidNeutral,
    /// A matrix that cannot be inverted or gives no white point.
    UnusableMatrix,
}

impl fmt::Display for ProfileError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::TooLarge => f.write_str("the camera profile is too large"),
            Self::NotAProfile => f.write_str("the file is not a camera profile"),
            Self::Broken(what) => write!(f, "the camera profile is damaged: {what}"),
            Self::InvalidNeutral => f.write_str("the camera neutral is not usable"),
            Self::UnusableMatrix => f.write_str("a matrix of the camera profile is not usable"),
        }
    }
}

impl std::error::Error for ProfileError {}

// ---------------------------------------------------------------------------------------------------------- reader

#[derive(Clone, Copy)]
struct Entry {
    at: i32,
    field_type: u16,
    count: u32,
}

struct Reader<'a> {
    bytes: &'a [u8],
    little: bool,
}

impl<'a> Reader<'a> {
    fn value(&self, entry: Entry, max_bytes: usize) -> Result<&'a [u8], ProfileError> {
        try_get_whole_value(
            self.bytes,
            entry.at,
            entry.field_type,
            entry.count,
            self.little,
            max_bytes,
        )
        .ok_or(ProfileError::Broken("a value is outside the file or too long"))
    }

    fn word(&self, chunk: &[u8]) -> u32 {
        let bytes = <[u8; 4]>::try_from(chunk).unwrap_or_default();
        if self.little {
            u32::from_le_bytes(bytes)
        } else {
            u32::from_be_bytes(bytes)
        }
    }

    fn text(&self, entry: Entry) -> Result<String, ProfileError> {
        if !matches!(entry.field_type, ASCII | BYTE) {
            return Err(ProfileError::Broken("a text has the wrong type"));
        }
        let value = self.value(entry, MAX_TEXT_BYTES)?;
        let end = value.iter().position(|&byte| byte == 0).unwrap_or(value.len());
        Ok(String::from_utf8_lossy(&value[..end]).trim().to_owned())
    }

    fn integer(&self, entry: Entry) -> Result<u32, ProfileError> {
        if entry.count != 1 || !matches!(entry.field_type, SHORT | LONG) {
            return Err(ProfileError::Broken("a number has the wrong type"));
        }
        let value = self.value(entry, 4)?;
        Ok(if entry.field_type == LONG {
            self.word(value)
        } else {
            u32::from(read_u16(value, 0, self.little))
        })
    }

    fn integers(&self, entry: Entry) -> Result<[u32; 3], ProfileError> {
        if entry.count != 3 || entry.field_type != LONG {
            return Err(ProfileError::Broken("the table sizes have the wrong type"));
        }
        let value = self.value(entry, 12)?;
        Ok(std::array::from_fn(|index| {
            read_u32(value, (index * 4) as i32, self.little)
        }))
    }

    fn rational(&self, chunk: &[u8]) -> Result<f64, ProfileError> {
        let (top, bottom) = chunk.split_at(chunk.len().min(4));
        // The same bits read as signed numbers.
        let signed = |word: u32| f64::from(i32::from_ne_bytes(word.to_ne_bytes()));
        let denominator = signed(self.word(bottom));
        if denominator == 0.0 {
            return Err(ProfileError::Broken("a fraction divides by zero"));
        }
        Ok(signed(self.word(top)) / denominator)
    }

    fn matrix(&self, entry: Entry) -> Result<Matrix3, ProfileError> {
        if entry.count != 9 || entry.field_type != SRATIONAL {
            return Err(ProfileError::Broken("a matrix is not 3 x 3"));
        }
        let value = self.value(entry, 72)?;
        let mut matrix = [[0.0; 3]; 3];
        for (slot, chunk) in matrix.iter_mut().flatten().zip(value.chunks_exact(8)) {
            *slot = self.rational(chunk)?;
        }
        Ok(matrix)
    }

    fn floats(&self, entry: Entry, max_count: usize) -> Result<Vec<f32>, ProfileError> {
        if entry.field_type != FLOAT {
            return Err(ProfileError::Broken("a table has the wrong type"));
        }
        let value = self.value(entry, max_count.saturating_mul(4))?;
        let floats: Vec<f32> = value
            .chunks_exact(4)
            .map(|chunk| f32::from_bits(self.word(chunk)))
            .collect();
        if floats.iter().all(|value| value.is_finite()) {
            Ok(floats)
        } else {
            Err(ProfileError::Broken("a table holds no number"))
        }
    }

    fn table(&self, dims: Entry, data: Entry, encoding: Option<Entry>) -> Result<HueSatMap, ProfileError> {
        let [hues, saturations, values] = self.integers(dims)?.map(|size| size as usize);
        let entries = hues
            .checked_mul(saturations)
            .and_then(|count| count.checked_mul(values))
            .filter(|&count| count <= MAX_TABLE_ENTRIES && hues >= 1 && saturations >= 2 && values >= 1)
            .ok_or(ProfileError::Broken("the table sizes are out of range"))?;
        let floats = self.floats(data, entries * 3)?;
        if floats.len() != entries * 3 {
            return Err(ProfileError::Broken("a table does not have its size"));
        }
        let entries: Vec<[f32; 3]> = floats.chunks_exact(3).map(|at| [at[0], at[1], at[2]]).collect();
        if entries
            .iter()
            .any(|&[_, saturation, value]| saturation < 0.0 || value < 0.0)
        {
            return Err(ProfileError::Broken("a table has a negative factor"));
        }
        let srgb_value = match encoding.map(|entry| self.integer(entry)).transpose()? {
            None | Some(0) => false,
            Some(1) => true,
            Some(_) => return Err(ProfileError::Broken("an unknown table encoding")),
        };
        Ok(HueSatMap {
            hue_divisions: hues,
            saturation_divisions: saturations,
            value_divisions: values,
            srgb_value,
            entries,
        })
    }

    fn curve(&self, entry: Entry) -> Result<Vec<[f32; 2]>, ProfileError> {
        let floats = self.floats(entry, MAX_CURVE_POINTS * 2)?;
        let points: Vec<[f32; 2]> = floats.chunks_exact(2).map(|at| [at[0], at[1]]).collect();
        let unit = 0.0..=1.0;
        let sound = floats.len() % 2 == 0
            && points.len() >= 2
            && points.first().is_some_and(|first| first[0] == 0.0)
            && points.last().is_some_and(|last| last[0] == 1.0)
            && points.windows(2).all(|pair| pair[0][0] < pair[1][0])
            && points.iter().all(|point| unit.contains(&point[1]));
        if sound {
            Ok(points)
        } else {
            Err(ProfileError::Broken("the tone curve is not a curve from 0 to 1"))
        }
    }
}

/// The profile held by the bytes of a `.dcp` file. Unknown tags are ignored; anything wrong in a known one is an error.
pub fn read_profile(bytes: &[u8]) -> Result<CameraProfile, ProfileError> {
    if bytes.len() > MAX_PROFILE_BYTES {
        return Err(ProfileError::TooLarge);
    }
    let header = try_read_header(bytes)
        .filter(|header| header.magic == DCP_MAGIC)
        .ok_or(ProfileError::NotAProfile)?;
    let reader = Reader {
        bytes,
        little: header.little_endian,
    };
    let cut = ProfileError::Broken("the directory is outside the file");
    let start = usize::try_from(header.ifd0_offset).map_err(|_| cut)?;
    if start < 8 || start.checked_add(2).is_none_or(|end| end > bytes.len()) {
        return Err(cut);
    }
    // The file is at most 16 MiB, so every offset into it fits an `i32`.
    let start = i32::try_from(start).map_err(|_| cut)?;
    let count = i32::from(read_u16(bytes, start, reader.little));
    let end = i64::from(start) + 2 + 12 * i64::from(count);
    if !usize::try_from(end).is_ok_and(|end| end <= bytes.len()) {
        return Err(cut);
    }
    let mut tags = std::collections::HashMap::new();
    for index in 0..count {
        let at = start + 2 + 12 * index;
        let entry = Entry {
            at,
            field_type: read_u16(bytes, at + 2, reader.little),
            count: read_u32(bytes, at + 4, reader.little),
        };
        tags.insert(read_u16(bytes, at, reader.little), entry);
    }
    let tag = |number: u16| tags.get(&number).copied();
    let text = |number: u16| tag(number).map(|entry| reader.text(entry)).transpose();
    let matrix = |number: u16| tag(number).map(|entry| reader.matrix(entry)).transpose();
    let integer = |number: u16| tag(number).map(|entry| reader.integer(entry)).transpose();
    let illuminant =
        |number: u16| integer(number).map(|value| value.and_then(|value| u16::try_from(value).ok()).unwrap_or(0));
    let table = |data: u16, dims: u16, encoding: u16| {
        tag(data)
            .map(|data| -> Result<HueSatMap, ProfileError> {
                let dims = tag(dims).ok_or(ProfileError::Broken("a table has no sizes"))?;
                reader.table(dims, data, tag(encoding))
            })
            .transpose()
    };

    let color_matrix1 = matrix(50721)?.ok_or(ProfileError::Broken("there is no colour matrix"))?;
    let hue_sat_map1 = table(50938, 50937, 51107)?;
    let hue_sat_map2 = table(50939, 50937, 51107)?;
    if hue_sat_map1.is_none() && hue_sat_map2.is_some() {
        return Err(ProfileError::Broken("the first hue table is missing"));
    }
    let offset = match tag(51109) {
        None => 0.0,
        Some(entry) if entry.count == 1 && entry.field_type == SRATIONAL => reader.rational(reader.value(entry, 8)?)?,
        Some(_) => return Err(ProfileError::Broken("the exposure offset has the wrong type")),
    };
    if !(-10.0..=10.0).contains(&offset) {
        return Err(ProfileError::Broken("the exposure offset is out of range"));
    }
    Ok(CameraProfile {
        unique_camera_model: text(50708)?.unwrap_or_default(),
        name: text(50936)?.unwrap_or_default(),
        copyright: text(50942)?.unwrap_or_default(),
        embed_policy: integer(50941)?.unwrap_or(0),
        illuminant1: illuminant(50778)?,
        illuminant2: illuminant(50779)?,
        color_matrix1,
        color_matrix2: matrix(50722)?,
        forward_matrix1: matrix(50964)?,
        forward_matrix2: matrix(50965)?,
        hue_sat_map1,
        hue_sat_map2,
        look_table: table(50982, 50981, 51108)?,
        tone_curve: tag(50940)
            .map(|entry| reader.curve(entry))
            .transpose()?
            .unwrap_or_default(),
        baseline_exposure_offset: offset,
    })
}

// ----------------------------------------------------------------------------------------------------------- maths

/// XYZ D50 to linear ProPhoto.
const XYZ_TO_PROPHOTO: Matrix3 = [
    [1.345_943_3, -0.255_607_5, -0.051_111_8],
    [-0.544_598_9, 1.508_167_3, 0.020_535_1],
    [0.0, 0.0, 1.211_812_8],
];
/// XYZ D65 to linear sRGB.
const XYZ_TO_SRGB: Matrix3 = [
    [3.240_454_2, -1.537_138_5, -0.498_531_4],
    [-0.969_266_0, 1.876_010_8, 0.041_556_0],
    [0.055_643_4, -0.204_025_9, 1.057_225_2],
];
const BRADFORD: Matrix3 = [
    [0.8951, 0.2664, -0.1614],
    [-0.7502, 1.7135, 0.0367],
    [0.0389, -0.0685, 1.0296],
];
const ONE: [f64; 3] = [1.0; 3];

fn apply(matrix: &Matrix3, vector: [f64; 3]) -> [f64; 3] {
    matrix.map(|row| row[0] * vector[0] + row[1] * vector[1] + row[2] * vector[2])
}

fn product(left: &Matrix3, right: &Matrix3) -> Matrix3 {
    std::array::from_fn(|row| std::array::from_fn(|column| (0..3).map(|k| left[row][k] * right[k][column]).sum()))
}

fn diagonal(values: [f64; 3]) -> Matrix3 {
    std::array::from_fn(|row| std::array::from_fn(|column| if row == column { values[row] } else { 0.0 }))
}

fn inverse(m: &Matrix3) -> Result<Matrix3, ProfileError> {
    let cofactor = |row: usize, column: usize| {
        let (a, b) = ((row + 1) % 3, (row + 2) % 3);
        let (c, d) = ((column + 1) % 3, (column + 2) % 3);
        m[a][c] * m[b][d] - m[a][d] * m[b][c]
    };
    let determinant: f64 = (0..3).map(|column| m[0][column] * cofactor(0, column)).sum();
    if !determinant.is_finite() || determinant.abs() < 1e-10 {
        return Err(ProfileError::UnusableMatrix);
    }
    Ok(std::array::from_fn(|row| {
        std::array::from_fn(|column| cofactor(column, row) / determinant)
    }))
}

/// The Bradford adaptation from the white `from` to the white `to`, both in XYZ.
fn adaptation(from: [f64; 3], to: [f64; 3]) -> Result<Matrix3, ProfileError> {
    let (from, to) = (apply(&BRADFORD, from), apply(&BRADFORD, to));
    if from.iter().any(|&cone| cone <= 0.0) {
        return Err(ProfileError::UnusableMatrix);
    }
    let gains = diagonal(std::array::from_fn(|cone| to[cone] / from[cone]));
    Ok(product(&inverse(&BRADFORD)?, &product(&gains, &BRADFORD)))
}

/// The colour temperature of an EXIF light source code, as the DNG SDK takes it; `None` when unknown.
fn illuminant_kelvin(code: u16) -> Option<f64> {
    Some(match code {
        3 | 17 => 2850.0,
        24 => 3200.0,
        23 => 5000.0,
        1 | 4 | 9 | 18 | 20 => 5500.0,
        10 | 19 | 21 => 6500.0,
        11 | 22 => 7500.0,
        12 => 6400.0,
        13 => 5050.0,
        2 | 14 => 4150.0,
        15 => 3525.0,
        16 => 2925.0,
        _ => return None,
    })
}

/// The share of the first illuminant at `kelvin`, interpolating in `1 / T`.
fn first_weight(profile: &CameraProfile, kelvin: f64) -> f64 {
    match (
        illuminant_kelvin(profile.illuminant1),
        illuminant_kelvin(profile.illuminant2),
    ) {
        (Some(first), Some(second)) if first != second => {
            ((1.0 / kelvin - 1.0 / second) / (1.0 / first - 1.0 / second)).clamp(0.0, 1.0)
        }
        _ => 1.0,
    }
}

fn mix(first: &Matrix3, second: Option<&Matrix3>, weight: f64) -> Matrix3 {
    second.map_or(*first, |second| {
        std::array::from_fn(|row| {
            std::array::from_fn(|column| weight * first[row][column] + (1.0 - weight) * second[row][column])
        })
    })
}

/// McCamy's correlated colour temperature of the chromaticity `(x, y)`.
fn kelvin_of(x: f64, y: f64) -> f64 {
    let n = (x - 0.3320) / (0.1858 - y);
    let kelvin = ((449.0 * n + 3525.0) * n + 6823.3) * n + 5520.33;
    if kelvin.is_finite() {
        kelvin.clamp(1000.0, 50_000.0)
    } else {
        5000.0
    }
}

/// The colour temperature of the scene white seen by the camera as `neutral`: the colour matrix depends on the
/// temperature, so it is found by iteration from D50.
fn scene_kelvin(profile: &CameraProfile, neutral: [f64; 3]) -> Result<f64, ProfileError> {
    let (mut x, mut y) = (0.3457, 0.3585);
    for pass in 0..30 {
        let weight = first_weight(profile, kelvin_of(x, y));
        let matrix = mix(&profile.color_matrix1, profile.color_matrix2.as_ref(), weight);
        let xyz = apply(&inverse(&matrix)?, neutral);
        let sum: f64 = xyz.iter().sum();
        if !sum.is_finite() || sum <= 0.0 {
            return Err(ProfileError::UnusableMatrix);
        }
        let (next_x, next_y) = (xyz[0] / sum, xyz[1] / sum);
        let settled = (next_x - x).abs() + (next_y - y).abs() < 1e-7;
        // It may swing between two points: take the middle.
        (x, y) = if pass == 29 && !settled {
            ((x + next_x) / 2.0, (y + next_y) / 2.0)
        } else {
            (next_x, next_y)
        };
        if settled {
            break;
        }
    }
    Ok(kelvin_of(x, y))
}

/// White balanced camera to linear ProPhoto.
fn camera_to_prophoto(profile: &CameraProfile, neutral: [f64; 3], weight: f64) -> Result<Matrix3, ProfileError> {
    let d50 = apply(&inverse(&XYZ_TO_PROPHOTO)?, ONE);
    let forward = match (&profile.forward_matrix1, &profile.forward_matrix2) {
        (Some(first), second) => Some(mix(first, second.as_ref(), weight)),
        (None, second) => *second,
    };
    let to_xyz_d50 = match forward {
        Some(forward) => {
            // White must land exactly on D50.
            let white = apply(&forward, ONE);
            if white.iter().any(|&part| part <= 0.0) {
                return Err(ProfileError::UnusableMatrix);
            }
            product(&diagonal(std::array::from_fn(|i| d50[i] / white[i])), &forward)
        }
        None => {
            let color = mix(&profile.color_matrix1, profile.color_matrix2.as_ref(), weight);
            let from_camera = inverse(&color)?;
            let white = apply(&from_camera, neutral);
            let luminance = white[1];
            if !luminance.is_finite() || luminance <= 0.0 {
                return Err(ProfileError::UnusableMatrix);
            }
            let white = white.map(|part| part / luminance);
            // Back from balanced to camera values, at a luminance of 1 for white.
            let unbalanced = product(&from_camera, &diagonal(neutral.map(|part| part / luminance)));
            product(&adaptation(white, d50)?, &unbalanced)
        }
    };
    Ok(product(&XYZ_TO_PROPHOTO, &to_xyz_d50))
}

fn prophoto_to_srgb() -> Result<Matrix3, ProfileError> {
    let from_prophoto = inverse(&XYZ_TO_PROPHOTO)?;
    let d50 = apply(&from_prophoto, ONE);
    let d65 = apply(&inverse(&XYZ_TO_SRGB)?, ONE);
    Ok(product(&XYZ_TO_SRGB, &product(&adaptation(d50, d65)?, &from_prophoto)))
}

fn single(matrix: &Matrix3) -> [[f32; 3]; 3] {
    matrix.map(|row| row.map(|value| value as f32))
}

fn transform(matrix: &[[f32; 3]; 3], rgb: [f32; 3]) -> [f32; 3] {
    matrix.map(|row| row[0] * rgb[0] + row[1] * rgb[1] + row[2] * rgb[2])
}

fn srgb_encode(linear: f32) -> f32 {
    if linear <= 0.003_130_8 {
        12.92 * linear
    } else {
        1.055 * linear.powf(1.0 / 2.4) - 0.055
    }
}

fn srgb_decode(encoded: f32) -> f32 {
    if encoded <= 0.040_45 {
        encoded / 12.92
    } else {
        ((encoded + 0.055) / 1.055).powf(2.4)
    }
}

/// Hue in sixths of a turn, `0..6`, saturation and value of a colour without negative parts.
fn hsv([red, green, blue]: [f32; 3]) -> (f32, f32, f32) {
    let value = red.max(green).max(blue);
    let spread = value - red.min(green).min(blue);
    if spread <= 0.0 {
        return (0.0, 0.0, value);
    }
    let hue = if red >= value {
        ((green - blue) / spread).rem_euclid(6.0)
    } else if green >= value {
        2.0 + (blue - red) / spread
    } else {
        4.0 + (red - green) / spread
    };
    (hue, spread / value, value)
}

fn rgb_of(hue: f32, saturation: f32, value: f32) -> [f32; 3] {
    // `rem_euclid` may round up to 6.
    let sector = (hue as usize).min(5);
    let part = hue - sector as f32;
    let low = value * (1.0 - saturation);
    let falling = value * (1.0 - saturation * part);
    let rising = value * (1.0 - saturation * (1.0 - part));
    match sector {
        0 => [value, rising, low],
        1 => [falling, value, low],
        2 => [low, value, rising],
        3 => [low, falling, value],
        4 => [rising, low, value],
        _ => [value, low, falling],
    }
}

/// The two neighbouring indices of `position` on an axis of `count` points and the share of the second.
fn neighbours(position: f32, count: usize) -> (usize, usize, f32) {
    if count < 2 {
        return (0, 0, 0.0);
    }
    let first = (position as usize).min(count - 2);
    (first, first + 1, (position - first as f32).clamp(0.0, 1.0))
}

fn lerp(from: f32, to: f32, share: f32) -> f32 {
    from + (to - from) * share
}

/// `map` applied to a ProPhoto colour.
fn mapped(map: &HueSatMap, rgb: [f32; 3]) -> [f32; 3] {
    let (hue, saturation, value) = hsv(rgb.map(|part| part.max(0.0)));
    if value <= 0.0 {
        return [0.0; 3];
    }
    let (hues, saturations, values) = (map.hue_divisions, map.saturation_divisions, map.value_divisions);
    let in_srgb = map.srgb_value && values > 1;
    let coded = if in_srgb { srgb_encode(value) } else { value };
    // The hue axis is a circle: after its last point comes the first one.
    let turn = hue * hues as f32 / 6.0;
    let h0 = (turn as usize).min(hues.saturating_sub(1));
    let h1 = if h0 + 1 >= hues { 0 } else { h0 + 1 };
    let h = (turn - h0 as f32).clamp(0.0, 1.0);
    let (s0, s1, s) = neighbours(saturation * saturations.saturating_sub(1) as f32, saturations);
    let (v0, v1, v) = neighbours(coded.min(1.0) * values.saturating_sub(1) as f32, values);
    let at = |value: usize, hue: usize, saturation: usize| {
        map.entries
            .get((value * hues + hue) * saturations + saturation)
            .copied()
            .unwrap_or([0.0, 1.0, 1.0])
    };
    let change: [f32; 3] = std::array::from_fn(|i| {
        let plane = |value: usize| {
            lerp(
                lerp(at(value, h0, s0)[i], at(value, h0, s1)[i], s),
                lerp(at(value, h1, s0)[i], at(value, h1, s1)[i], s),
                h,
            )
        };
        lerp(plane(v0), plane(v1), v)
    });
    let hue = (hue + change[0] / 60.0).rem_euclid(6.0);
    let saturation = (saturation * change[1]).min(1.0);
    let coded = coded * change[2];
    let value = if in_srgb { srgb_decode(coded) } else { coded };
    rgb_of(hue, saturation, value)
}

/// The two tables of the illuminants mixed, or the one there is.
fn mixed_map(first: Option<&HueSatMap>, second: Option<&HueSatMap>, weight: f64) -> Option<HueSatMap> {
    let first = first?;
    let mut map = first.clone();
    if let Some(second) = second.filter(|second| second.entries.len() == first.entries.len()) {
        let share = weight as f32;
        for (entry, other) in map.entries.iter_mut().zip(&second.entries) {
            *entry = std::array::from_fn(|i| lerp(other[i], entry[i], share));
        }
    }
    Some(map)
}

const CURVE_STEPS: usize = 4096;

/// The natural cubic spline through `points`, sampled at `0..=CURVE_STEPS` steps of the input.
fn sampled_curve(points: &[[f32; 2]]) -> Vec<f32> {
    let points: Vec<(f64, f64)> = points.iter().map(|&[x, y]| (f64::from(x), f64::from(y))).collect();
    let count = points.len();
    // The second derivatives: a tridiagonal system, zero at both ends.
    let mut bend = vec![0.0f64; count];
    let mut upper = vec![0.0f64; count];
    for i in 1..count.saturating_sub(1) {
        let ((x0, y0), (x1, y1), (x2, y2)) = (points[i - 1], points[i], points[i + 1]);
        let (left, right) = (x1 - x0, x2 - x1);
        let pivot = 2.0 * (left + right) - left * upper[i - 1];
        upper[i] = right / pivot;
        bend[i] = (6.0 * ((y2 - y1) / right - (y1 - y0) / left) - left * bend[i - 1]) / pivot;
    }
    for i in (1..count.saturating_sub(1)).rev() {
        bend[i] -= upper[i] * bend[i + 1];
    }
    let mut segment = 0;
    (0..=CURVE_STEPS)
        .map(|step| {
            let x = step as f64 / CURVE_STEPS as f64;
            while segment + 2 < count && x > points[segment + 1].0 {
                segment += 1;
            }
            let ((x0, y0), (x1, y1)) = (points[segment], points[segment + 1]);
            let width = x1 - x0;
            let (a, b) = ((x1 - x) / width, (x - x0) / width);
            let y = a * y0
                + b * y1
                + ((a * a * a - a) * bend[segment] + (b * b * b - b) * bend[segment + 1]) * width * width / 6.0;
            y.clamp(0.0, 1.0) as f32
        })
        .collect()
}

/// The entry of a table of evenly spread points at `position` in `0..=1`, interpolated.
fn sample(table: &[f32], position: f32) -> f32 {
    let steps = table.len().saturating_sub(1);
    let (first, second, share) = neighbours(position.clamp(0.0, 1.0) * steps as f32, table.len());
    lerp(
        table.get(first).copied().unwrap_or(0.0),
        table.get(second).copied().unwrap_or(0.0),
        share,
    )
}

/// The curve applied to the largest and the smallest channel, the middle one keeping its place between them, so that
/// the hue stays.
fn toned(table: &[f32], rgb: [f32; 3]) -> [f32; 3] {
    let rgb = rgb.map(|part| part.clamp(0.0, 1.0));
    let high = rgb[0].max(rgb[1]).max(rgb[2]);
    let low = rgb[0].min(rgb[1]).min(rgb[2]);
    let (new_high, new_low) = (sample(table, high), sample(table, low));
    if high <= low {
        return [new_high; 3];
    }
    rgb.map(|part| new_low + (new_high - new_low) * (part - low) / (high - low))
}

/// A profile prepared for one photo. Its input is white balanced camera RGB: not the sRGB samples that the decode of
/// [`crate::raw_linear::LinearImage`] gives, whose camera matrix is applied already.
pub struct ProfileTransform {
    kelvin: f64,
    to_prophoto: [[f32; 3]; 3],
    to_srgb: [[f32; 3]; 3],
    hue_sat: Option<HueSatMap>,
    exposure: f32,
    look: Option<HueSatMap>,
    curve: Option<Vec<f32>>,
    /// The curve of the RAW decode, indexed by the square root of the linear value.
    encoding: Vec<f32>,
}

impl fmt::Debug for ProfileTransform {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "ProfileTransform({:.0} K)", self.kelvin)
    }
}

impl ProfileTransform {
    /// For a photo whose camera neutral (the camera's response to the scene white, the inverse of the white balance
    /// multipliers) is `neutral`, red, green, blue, at any scale. `exposure` is in stops, on top of the profile's own
    /// offset.
    pub fn new(profile: &CameraProfile, neutral: [f64; 3], exposure: f64) -> Result<Self, ProfileError> {
        let largest = neutral.into_iter().fold(0.0, f64::max);
        if neutral.iter().any(|&part| !part.is_finite() || part <= 0.0) {
            return Err(ProfileError::InvalidNeutral);
        }
        let neutral = neutral.map(|part| part / largest);
        let kelvin = scene_kelvin(profile, neutral)?;
        let weight = first_weight(profile, kelvin);
        let stops = if exposure.is_finite() { exposure } else { 0.0 };
        let stops = (stops + profile.baseline_exposure_offset).clamp(-16.0, 16.0);
        let last = (CURVE_STEPS - 1) as f64;
        Ok(Self {
            kelvin,
            to_prophoto: single(&camera_to_prophoto(profile, neutral, weight)?),
            to_srgb: single(&prophoto_to_srgb()?),
            hue_sat: mixed_map(profile.hue_sat_map1.as_ref(), profile.hue_sat_map2.as_ref(), weight),
            exposure: stops.exp2() as f32,
            look: profile.look_table.clone(),
            curve: (profile.tone_curve.len() >= 2).then(|| sampled_curve(&profile.tone_curve)),
            encoding: (0..CURVE_STEPS)
                .map(|step| {
                    let root = step as f64 / last;
                    encode(root * root).clamp(0.0, 1.0) as f32
                })
                .collect(),
        })
    }

    /// The colour temperature found for the scene white, in kelvin.
    pub fn temperature(&self) -> f64 {
        self.kelvin
    }

    /// Linear sRGB in `0..=1` of a white balanced camera colour in linear light (1 = white).
    pub fn linear_srgb(&self, camera: [f32; 3]) -> [f32; 3] {
        let mut rgb = transform(&self.to_prophoto, camera);
        if let Some(map) = &self.hue_sat {
            rgb = mapped(map, rgb);
        }
        rgb = rgb.map(|part| part * self.exposure);
        if let Some(map) = &self.look {
            rgb = mapped(map, rgb);
        }
        if let Some(curve) = &self.curve {
            rgb = toned(curve, rgb);
        }
        transform(&self.to_srgb, rgb).map(|part| part.clamp(0.0, 1.0))
    }

    /// The encoded red, green and blue, `0..=1`, of the camera samples; `scale` is that of
    /// [`crate::raw_linear::LinearImage`]. Both bases are made from this.
    fn encoded(&self, samples: [u16; 3], scale: f32) -> [f32; 3] {
        let camera = samples.map(|sample| f32::from(sample) / f32::from(u16::MAX) * scale);
        self.linear_srgb(camera)
            .map(|linear| sample(&self.encoding, linear.sqrt()))
    }

    /// The `Bgr32` pixel of the 8-bit base.
    pub fn bgrx(&self, samples: [u16; 3], scale: f32) -> [u8; 4] {
        // The values are in 0..=1, so the conversions cannot truncate.
        let [red, green, blue] = self.encoded(samples, scale).map(|value| (value * 255.0).round() as u8);
        [blue, green, red, u8::MAX]
    }

    /// The red, green and blue of the 16-bit base.
    pub fn rgb16(&self, samples: [u16; 3], scale: f32) -> [u16; 3] {
        // The values are in 0..=1, so the conversion cannot truncate.
        self.encoded(samples, scale)
            .map(|value| (value * 65_535.0).round() as u16)
    }
}
