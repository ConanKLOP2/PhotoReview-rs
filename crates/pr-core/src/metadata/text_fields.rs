//! The text properties of a photo (title, caption, creator, copyright, usage terms, city and country): their values,
//! one change to them and the limits of typed text. Rust-only, no C# counterpart. Pure: the XMP side is `xmp_text.rs`.

/// The longest typed values, in characters. A file may hold longer ones; they are kept and shown.
const MAX_TITLE_CHARS: usize = 256;
const MAX_CAPTION_CHARS: usize = 2000;
const MAX_CREATOR_CHARS: usize = 128;
const MAX_COPYRIGHT_CHARS: usize = 512;
const MAX_USAGE_TERMS_CHARS: usize = 1000;
const MAX_PLACE_CHARS: usize = 64;
/// The most creators of one typed entry.
const MAX_CREATORS: usize = 16;

/// One text property.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TextField {
    Title,
    Caption,
    Creator,
    Copyright,
    UsageTerms,
    City,
    Country,
}

impl TextField {
    pub const ALL: [TextField; 7] = [
        TextField::Title,
        TextField::Caption,
        TextField::Creator,
        TextField::Copyright,
        TextField::UsageTerms,
        TextField::City,
        TextField::Country,
    ];

    /// The position in [`TextField::ALL`].
    pub fn index(self) -> usize {
        self as usize
    }

    fn max_chars(self) -> usize {
        match self {
            TextField::Title => MAX_TITLE_CHARS,
            TextField::Caption => MAX_CAPTION_CHARS,
            TextField::Creator => MAX_CREATOR_CHARS,
            TextField::Copyright => MAX_COPYRIGHT_CHARS,
            TextField::UsageTerms => MAX_USAGE_TERMS_CHARS,
            TextField::City | TextField::Country => MAX_PLACE_CHARS,
        }
    }
}

/// What a document says in its text properties.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TextValues {
    /// Indexed by [`TextField::index`]. Only the creator holds more than one item; empty means absent.
    pub values: [Vec<String>; TextField::ALL.len()],
    /// One bit for each field whose shape in the document is not understood: it is shown empty and never changed.
    pub refused: u8,
}

impl TextValues {
    pub fn get(&self, field: TextField) -> &[String] {
        &self.values[field.index()]
    }

    pub fn is_refused(&self, field: TextField) -> bool {
        self.refused & (1 << field.index()) != 0
    }
}

/// One change: the new values of the listed fields, in field order, one entry a field. No values removes the property.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TextEdit {
    pub set: Vec<(TextField, Vec<String>)>,
    /// A field of `set` named here is written only while the document holds exactly these values, none meaning only
    /// while it is empty; a field not named is written whatever it holds.
    pub only_if: Vec<(TextField, Vec<String>)>,
}

impl TextEdit {
    /// The part of this change that may be made over `document`, without conditions, and whether a field was held
    /// back. A field that already holds its new values is not held back; a named field of a refused shape is.
    pub fn narrowed(&self, document: &TextValues) -> (TextEdit, bool) {
        let set: Vec<(TextField, Vec<String>)> = self
            .set
            .iter()
            .filter(|(field, wanted)| self.permits(document, *field, wanted))
            .cloned()
            .collect();
        let held_back = set.len() < self.set.len();
        let edit = TextEdit {
            set,
            only_if: Vec::new(),
        };
        (edit, held_back)
    }

    fn permits(&self, document: &TextValues, field: TextField, wanted: &[String]) -> bool {
        let mut conditions = self.only_if.iter().filter(|(named, _)| *named == field).peekable();
        if conditions.peek().is_none() {
            return true;
        }
        !document.is_refused(field)
            && (document.get(field) == wanted || conditions.all(|(_, old)| document.get(field) == old.as_slice()))
    }
}

/// Why a typed entry is refused.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TextError {
    TooLong,
    BadCharacter,
    TooMany,
}

/// The values of a typed entry, trimmed; the creator is split at `;` only, because a name may hold a comma.
pub fn parse_text(field: TextField, typed: &str) -> Result<Vec<String>, TextError> {
    let parts: Vec<&str> = match field {
        TextField::Creator => typed.split(';').collect(),
        _ => vec![typed],
    };
    let mut values = Vec::new();
    for part in parts.into_iter().map(str::trim).filter(|part| !part.is_empty()) {
        if part.chars().count() > field.max_chars() {
            return Err(TextError::TooLong);
        }
        if part
            .chars()
            .any(|c| (c.is_control() && !matches!(c, '\t' | '\n' | '\r')) || matches!(c, '\u{fffe}' | '\u{ffff}'))
        {
            return Err(TextError::BadCharacter);
        }
        values.push(part.to_owned());
    }
    if values.len() > MAX_CREATORS {
        return Err(TextError::TooMany);
    }
    Ok(values)
}
