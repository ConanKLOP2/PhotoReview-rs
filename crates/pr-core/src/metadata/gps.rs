//! Rust-only (no C# counterpart): the position a photo's XMP names.
//!
//! [`GeoPoint`] is the one shape of a position, also for the EXIF readers (`pr_imaging::gps`). Positions are private
//! data: they never go to a log, the MCP server or the photo analysis.

use super::model::XmpError;
use super::xmp_read::{Property, descriptions, find, parse, single_value};

const NS_EXIF: &str = "http://ns.adobe.com/exif/1.0/";

const fn property(local: &'static str, name: &'static str) -> Property {
    Property {
        ns: NS_EXIF,
        prefix: "exif",
        local,
        name,
    }
}

const LATITUDE: Property = property("GPSLatitude", "exif:GPSLatitude");
const LONGITUDE: Property = property("GPSLongitude", "exif:GPSLongitude");
const ALTITUDE: Property = property("GPSAltitude", "exif:GPSAltitude");
const ALTITUDE_REF: Property = property("GPSAltitudeRef", "exif:GPSAltitudeRef");

/// A position in decimal degrees (north and east positive), with metres above sea level when known.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct GeoPoint {
    pub latitude: f64,
    pub longitude: f64,
    pub altitude: Option<f64>,
}

impl GeoPoint {
    /// `None` for a value that is out of range or not finite, and for exactly (0, 0), which devices write when they
    /// have no position.
    #[must_use]
    pub fn new(latitude: f64, longitude: f64, altitude: Option<f64>) -> Option<Self> {
        // A NaN fails both comparisons.
        let in_range = latitude.abs() <= 90.0 && longitude.abs() <= 180.0;
        let unset = latitude == 0.0 && longitude == 0.0;
        (in_range && !unset && altitude.is_none_or(f64::is_finite)).then_some(Self {
            latitude,
            longitude,
            altitude,
        })
    }
}

/// The position in an XMP packet: `exif:GPSLatitude` and `exif:GPSLongitude` as `DDD,MM.mmk` or `DDD,MM,SSk`, each an
/// attribute or an element. `Ok(None)` when the packet names none (or (0, 0)). An unusable altitude is left out.
///
/// # Errors
/// The packet is refused by the XMP parser, or names a position that cannot be read.
pub fn location_from_xmp(bytes: &[u8]) -> Result<Option<GeoPoint>, XmpError> {
    let document = parse(bytes)?;
    let descriptions = descriptions(&document)?;
    let value = |property: Property| single_value(&find(&descriptions, property), property);
    let (latitude, longitude) = match (value(LATITUDE)?, value(LONGITUDE)?) {
        (None, None) => return Ok(None),
        (Some(latitude), Some(longitude)) => (latitude, longitude),
        (None, Some(_)) => return Err(XmpError::UnsupportedValue(LATITUDE.name)),
        (Some(_), None) => return Err(XmpError::UnsupportedValue(LONGITUDE.name)),
    };
    let latitude = coordinate(&latitude, 'N', 'S').ok_or(XmpError::UnsupportedValue(LATITUDE.name))?;
    let longitude = coordinate(&longitude, 'E', 'W').ok_or(XmpError::UnsupportedValue(LONGITUDE.name))?;
    if latitude == 0.0 && longitude == 0.0 {
        return Ok(None);
    }
    let below = match value(ALTITUDE_REF).ok().flatten().as_deref() {
        None | Some("0") => Some(1.0),
        Some("1") => Some(-1.0),
        Some(_) => None,
    };
    let altitude = value(ALTITUDE)
        .ok()
        .flatten()
        .and_then(|text| rational(&text))
        .zip(below)
        .map(|(metres, sign)| sign * metres);
    GeoPoint::new(latitude, longitude, altitude)
        .map(Some)
        .ok_or(XmpError::UnsupportedValue(LATITUDE.name))
}

/// `DDD,MM.mmk` or `DDD,MM,SSk`, `k` being one of the two hemisphere letters.
fn coordinate(text: &str, positive: char, negative: char) -> Option<f64> {
    let (number, sign) = match text.strip_suffix(positive) {
        Some(number) => (number, 1.0),
        None => (text.strip_suffix(negative)?, -1.0),
    };
    let mut parts = number.split(',');
    let degrees = decimal(parts.next()?, false)?;
    let second = parts.next()?;
    let third = parts.next();
    if parts.next().is_some() {
        return None;
    }
    let (minutes, seconds) = match third {
        None => (decimal(second, true)?, 0.0),
        Some(third) => (decimal(second, false)?, decimal(third, true)?),
    };
    (minutes < 60.0 && seconds < 60.0).then(|| sign * (degrees + minutes / 60.0 + seconds / 3600.0))
}

/// Digits, with one `.` between digits when `fraction` allows it: no sign, exponent, `inf` or `nan`.
fn decimal(text: &str, fraction: bool) -> Option<f64> {
    let digits = |part: &str| !part.is_empty() && part.bytes().all(|byte| byte.is_ascii_digit());
    let valid = match text.split_once('.') {
        Some((whole, rest)) => fraction && digits(whole) && digits(rest),
        None => digits(text),
    };
    if valid { text.parse().ok() } else { None }
}

/// An XMP rational `n/d` with a non-zero `d`.
fn rational(text: &str) -> Option<f64> {
    let (numerator, denominator) = text.split_once('/')?;
    let denominator = decimal(denominator, false)?;
    if denominator == 0.0 {
        return None;
    }
    Some(decimal(numerator, false)? / denominator)
}
