//! Rating, flag, label, keyword and text values of a document.

use std::sync::Arc;

use super::keywords::KeywordEdit;
use super::text_fields::{TextEdit, TextValues};

/// A star rating, 0 (unrated) to 5. The "rejected" value -1 of other programs is never produced.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Default)]
pub struct Rating(u8);

impl Rating {
    pub const UNRATED: Rating = Rating(0);
    pub const MAX: Rating = Rating(5);

    /// `None` above five stars.
    pub fn new(stars: u8) -> Option<Self> {
        (stars <= Self::MAX.0).then_some(Self(stars))
    }

    pub fn stars(self) -> u8 {
        self.0
    }
}

/// The pick flag (`xmpDM:pick`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Flag {
    Rejected,
    Unflagged,
    Picked,
}

impl Flag {
    pub(super) fn pick_text(self) -> &'static str {
        match self {
            Flag::Rejected => "-1",
            Flag::Unflagged => "0",
            Flag::Picked => "1",
        }
    }

    pub(super) fn from_pick_text(text: &str) -> Option<Self> {
        match text {
            "-1" => Some(Flag::Rejected),
            "0" => Some(Flag::Unflagged),
            "1" => Some(Flag::Picked),
            _ => None,
        }
    }

    /// The `xmpDM:good` value that goes with this flag; `None` removes the property.
    pub(super) fn good_text(self) -> Option<&'static str> {
        match self {
            Flag::Rejected => Some("false"),
            Flag::Unflagged => None,
            Flag::Picked => Some("true"),
        }
    }
}

/// A colour label. Text that matches none of the configured names is kept as [`Label::Custom`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Label {
    Red,
    Yellow,
    Green,
    Blue,
    Custom(String),
}

/// The `xmp:Label` texts of the four colours. They must match the label set of the other program.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LabelNames {
    pub red: String,
    pub yellow: String,
    pub green: String,
    pub blue: String,
}

impl Default for LabelNames {
    fn default() -> Self {
        Self {
            red: "Red".to_owned(),
            yellow: "Yellow".to_owned(),
            green: "Green".to_owned(),
            blue: "Blue".to_owned(),
        }
    }
}

impl LabelNames {
    /// The label for a property value; empty text is no label. Matching is exact.
    pub fn label_of(&self, text: &str) -> Option<Label> {
        Some(match text {
            "" => return None,
            t if t == self.red => Label::Red,
            t if t == self.yellow => Label::Yellow,
            t if t == self.green => Label::Green,
            t if t == self.blue => Label::Blue,
            t => Label::Custom(t.to_owned()),
        })
    }

    /// The text written for a label.
    pub fn text_of<'a>(&'a self, label: &'a Label) -> &'a str {
        match label {
            Label::Red => &self.red,
            Label::Yellow => &self.yellow,
            Label::Green => &self.green,
            Label::Blue => &self.blue,
            Label::Custom(text) => text,
        }
    }
}

/// What a document says about one photo.
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct XmpMetadata {
    /// `None` when absent or outside 0..=5 (shown as unrated, kept in the file).
    pub rating: Option<Rating>,
    /// `None` when absent or unknown: that is not the same as [`Flag::Unflagged`].
    pub flag: Option<Flag>,
    pub label: Option<Label>,
    /// The `dc:subject` words, without repeats ignoring case, at most 256. Hierarchical keywords are not shown.
    pub keywords: Arc<[String]>,
    /// The document holds keywords in a shape that is not understood: `keywords` is empty.
    pub keywords_refused: bool,
    /// The text properties; `None` when no field has a value and none is refused.
    pub text: Option<Arc<TextValues>>,
}

/// One field to change.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum XmpChange {
    Rating(Rating),
    Flag(Flag),
    /// `None` removes the label.
    Label(Option<Label>),
    /// Words added or removed; the other words of the document stay.
    Keywords(KeywordEdit),
    /// New values of the listed text properties; the other ones stay.
    Text(TextEdit),
}

impl XmpChange {
    /// True when the change only removes: nothing is created for it.
    pub fn clears(&self) -> bool {
        match self {
            XmpChange::Keywords(edit) => edit.add.is_empty() && edit.add_paths.is_empty(),
            XmpChange::Text(edit) => edit.set.iter().all(|(_, values)| values.is_empty()),
            other => matches!(
                other,
                XmpChange::Rating(Rating::UNRATED) | XmpChange::Flag(Flag::Unflagged) | XmpChange::Label(None)
            ),
        }
    }
}

/// Why a document is refused. A refused document must be left untouched.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum XmpError {
    TooLarge,
    NotUtf8,
    /// A document type declaration is present.
    Dtd,
    Malformed,
    /// Far more elements, attributes or namespace declarations than real XMP has.
    TooComplex,
    /// Well-formed XML without exactly one `rdf:RDF` element where XMP puts it.
    NotXmp,
    /// No `rdf:Description` to put a new property in.
    NoDescription,
    /// The named property occurs more than once with different values.
    Contradictory(&'static str),
    /// The named property has a structured value.
    UnsupportedValue(&'static str),
    /// The new text is empty, has surrounding white space or has characters XML cannot hold.
    InvalidText,
    /// The document holds develop settings this app did not write, or that were changed since.
    ForeignSettings,
    /// The document says the photo was turned, other than the file does: masks cannot be placed in it.
    TurnedElsewhere,
}

impl std::fmt::Display for XmpError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            XmpError::TooLarge => f.write_str("XMP is larger than 4 MiB"),
            XmpError::NotUtf8 => f.write_str("XMP is not UTF-8"),
            XmpError::Dtd => f.write_str("XMP has a document type declaration"),
            XmpError::Malformed => f.write_str("XMP is not well-formed XML"),
            XmpError::TooComplex => f.write_str("XMP is too complex"),
            XmpError::NotXmp => f.write_str("file is not an XMP document"),
            XmpError::NoDescription => f.write_str("XMP has no rdf:Description"),
            XmpError::Contradictory(name) => write!(f, "XMP has contradicting {name} values"),
            XmpError::UnsupportedValue(name) => write!(f, "XMP {name} has a structured value"),
            XmpError::InvalidText => f.write_str("text cannot be written to XMP"),
            XmpError::ForeignSettings => f.write_str("XMP holds develop settings of another program"),
            XmpError::TurnedElsewhere => f.write_str("XMP holds another orientation than the photo"),
        }
    }
}

impl std::error::Error for XmpError {}
