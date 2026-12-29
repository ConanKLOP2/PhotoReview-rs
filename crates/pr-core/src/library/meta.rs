//! Rust-only: the metadata of one photo as the filter and sort planner sees it. The metadata index fills these values;
//! the planner never reads a file. Every value comes from a file and is untrusted.

use std::sync::Arc;

use serde::{Deserialize, Serialize};

use crate::metadata::{TextField, TextValues};
use crate::text::ignore_case_key;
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

/// The longest texts that are kept for searching, in UTF-8 bytes: the title, the caption and all creators together.
/// A file may hold longer ones; a search does not look past these.
pub const MAX_SEARCH_TITLE_BYTES: usize = 384;
pub const MAX_SEARCH_CAPTION_BYTES: usize = 768;
pub const MAX_SEARCH_CREATOR_BYTES: usize = 256;

/// A text property that can be searched.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TextSearch {
    Title,
    Caption,
    Creator,
}

/// The searchable texts of one photo, cut to the limits above. An empty text is absent.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SearchTexts {
    #[serde(rename = "t", default, skip_serializing_if = "String::is_empty")]
    title: String,
    #[serde(rename = "c", default, skip_serializing_if = "String::is_empty")]
    caption: String,
    #[serde(rename = "a", default, skip_serializing_if = "Vec::is_empty")]
    creators: Vec<String>,
}

/// The start of `text` that fits `max` bytes.
fn clipped(text: &str, max: usize) -> &str {
    let mut end = max.min(text.len());
    while !text.is_char_boundary(end) {
        end = end.saturating_sub(1);
    }
    text.get(..end).unwrap_or_default()
}

fn clipped_names(names: &[String]) -> Vec<String> {
    let mut left = MAX_SEARCH_CREATOR_BYTES;
    let mut kept = Vec::new();
    for name in names {
        let name = clipped(name, left);
        if name.is_empty() {
            break;
        }
        left = left.saturating_sub(name.len());
        kept.push(name.to_owned());
    }
    kept
}

impl SearchTexts {
    /// Gives `field` the values a write gave it; a property that is not searched changes nothing.
    pub fn set(&mut self, field: TextField, values: &[String]) {
        let first = |max| values.first().map_or("", |value| clipped(value, max)).to_owned();
        match field {
            TextField::Title => self.title = first(MAX_SEARCH_TITLE_BYTES),
            TextField::Caption => self.caption = first(MAX_SEARCH_CAPTION_BYTES),
            TextField::Creator => self.creators = clipped_names(values),
            TextField::Copyright | TextField::UsageTerms | TextField::City | TextField::Country => {}
        }
    }

    /// Whether `part` is in the text of `field`, OrdinalIgnoreCase; for the creator, in one of the names.
    fn contains(&self, field: TextSearch, part: &str) -> bool {
        let part = ignore_case_key(part);
        let holds = |text: &str| !text.is_empty() && ignore_case_key(text).contains(&part);
        match field {
            TextSearch::Title => holds(&self.title),
            TextSearch::Caption => holds(&self.caption),
            TextSearch::Creator => self.creators.iter().any(|name| holds(name)),
        }
    }
}

/// What is known about the searchable texts of a photo whose XMP values are known.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum Texts {
    /// The photo has none.
    #[default]
    None,
    Some(Arc<SearchTexts>),
    /// The values come from an index made before it held texts: not the same as none.
    Unknown,
}

impl Texts {
    /// The searchable texts of what a document says.
    pub fn of(values: &TextValues) -> Texts {
        let mut texts = SearchTexts::default();
        for field in [TextField::Title, TextField::Caption, TextField::Creator] {
            texts.set(field, values.get(field));
        }
        texts.into()
    }

    /// The same texts for storing; `None` while unknown.
    pub(super) fn stored(&self) -> Option<SearchTexts> {
        match self {
            Texts::None => Some(SearchTexts::default()),
            Texts::Some(texts) => Some(SearchTexts::clone(texts)),
            Texts::Unknown => None,
        }
    }

    /// `None` while unknown.
    pub(super) fn contains(&self, field: TextSearch, part: &str) -> Option<bool> {
        match self {
            Texts::None => Some(false),
            Texts::Some(texts) => Some(texts.contains(field, part)),
            Texts::Unknown => None,
        }
    }
}

impl From<SearchTexts> for Texts {
    /// Cuts to the limits again: what was stored is untrusted.
    fn from(texts: SearchTexts) -> Texts {
        let texts = SearchTexts {
            title: clipped(&texts.title, MAX_SEARCH_TITLE_BYTES).to_owned(),
            caption: clipped(&texts.caption, MAX_SEARCH_CAPTION_BYTES).to_owned(),
            creators: clipped_names(&texts.creators),
        };
        if texts == SearchTexts::default() {
            Texts::None
        } else {
            Texts::Some(Arc::new(texts))
        }
    }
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
    /// Title, caption and creator.
    pub texts: Texts,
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
