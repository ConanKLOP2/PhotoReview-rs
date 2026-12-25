//! Rust-only: the metadata of one photo as the filter and sort planner sees it. The metadata index fills these values;
//! the planner never reads a file. Every value comes from a file and is untrusted.

use std::sync::Arc;

use crate::time::{DateTimeUtc, TICKS_PER_SECOND};

const TICKS_PER_DAY: i64 = 86_400 * TICKS_PER_SECOND;

/// A value that is read lazily. `Pending` means "not read yet": it is never the same as "no match" or "missing".
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum Loaded<T> {
    #[default]
    Pending,
    Ready(T),
}

impl<T> Loaded<T> {
    pub fn ready(&self) -> Option<&T> {
        match self {
            Loaded::Pending => None,
            Loaded::Ready(value) => Some(value),
        }
    }
}

/// The EXIF fields the library can filter and sort on. A field that is absent is `None`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ExifMeta {
    /// Camera display text (make and model already joined by the caller).
    pub camera: Option<String>,
    pub lens: Option<String>,
    pub iso: Option<i32>,
    /// Camera wall-clock time: never converted to or from UTC.
    pub captured: Option<DateTimeUtc>,
}

/// Star rating 0..=5; 0 means unrated.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Stars(u8);

impl Stars {
    pub const UNRATED: Stars = Stars(0);
    pub const MAX: Stars = Stars(5);

    /// Any value outside 0..=5 (Bridge's -1 included) is shown as unrated.
    pub fn from_value(value: i64) -> Stars {
        match u8::try_from(value) {
            Ok(stars) if stars <= Self::MAX.0 => Stars(stars),
            _ => Stars::UNRATED,
        }
    }

    pub fn value(self) -> u8 {
        self.0
    }
}

/// The pick flag. An absent property (`Unknown`) is kept apart from an explicit "no flag" (`Unflagged`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum FlagValue {
    Pick,
    Reject,
    Unflagged,
    #[default]
    Unknown,
}

impl FlagValue {
    /// Every value, in the order facet counts use.
    pub const ALL: [FlagValue; 4] = [
        FlagValue::Pick,
        FlagValue::Reject,
        FlagValue::Unflagged,
        FlagValue::Unknown,
    ];
}

/// The XMP values of one photo; the default is "nothing set".
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct XmpMeta {
    pub rating: Stars,
    pub flag: FlagValue,
    /// Label text (a configured name or a custom one); `None` = no label.
    pub label: Option<String>,
    /// No two are equal ignoring case.
    pub keywords: Arc<[String]>,
}

/// Metadata of one photo. `exif` is `Ready(None)` when the file has no usable EXIF or reading it failed.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PhotoMeta {
    pub exif: Loaded<Option<ExifMeta>>,
    pub xmp: Loaded<XmpMeta>,
}

/// A calendar day of camera wall-clock time (days since 0001-01-01).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct CaptureDay(i64);

impl CaptureDay {
    pub fn of(captured: DateTimeUtc) -> CaptureDay {
        CaptureDay(captured.ticks().div_euclid(TICKS_PER_DAY))
    }

    /// `(year, month, day)`.
    pub fn date(self) -> (i64, u32, u32) {
        // A `CaptureDay` is only built from a valid `DateTimeUtc`, so its midnight is in range.
        DateTimeUtc::from_ticks(self.0.saturating_mul(TICKS_PER_DAY))
            .unwrap_or(DateTimeUtc::MIN)
            .date()
    }
}
