//! Read the text properties of a document and change them by splicing bytes, like `xmp_patch.rs`. Rust-only.

use roxmltree::{NS_XML_URI, Node};

use super::jpeg_xmp::MAX_JPEG_XMP_BYTES;
use super::keywords::KeywordEdit;
use super::model::{LabelNames, Rating, XmpChange, XmpError, XmpMetadata};
use super::sidecar::TEMPLATE;
use super::text_fields::{TextEdit, TextField, TextValues};
use super::xmp_keywords::{self, Added, Container, NewProperty};
use super::xmp_patch::{Splice, apply, check_changeable, is_writable, patch, remove, replace};
use super::xmp_read::{
    self, CITY, COUNTRY, CREATOR, DESCRIPTION, Found, MAX_XMP_BYTES, METADATA_DATE, NS_RDF, Property, RIGHTS, TITLE,
    USAGE_TERMS,
};

/// The fields an exported photo keeps: a place says as much as GPS, so city and country stay behind.
pub(super) const EXPORTED: [TextField; 5] = [
    TextField::Title,
    TextField::Caption,
    TextField::Creator,
    TextField::Copyright,
    TextField::UsageTerms,
];

/// The XMP property of a field and the shape it is written in.
fn property_of(field: TextField) -> (Property, Container) {
    match field {
        TextField::Title => (TITLE, Container::Alt),
        TextField::Caption => (DESCRIPTION, Container::Alt),
        TextField::Creator => (CREATOR, Container::Seq),
        TextField::Copyright => (RIGHTS, Container::Alt),
        TextField::UsageTerms => (USAGE_TERMS, Container::Alt),
        TextField::City => (CITY, Container::Text),
        TextField::Country => (COUNTRY, Container::Text),
    }
}

/// The XMP name of a field, for a refusal.
pub(super) fn property_name(field: TextField) -> &'static str {
    property_of(field).0.name
}

/// The text properties of a document. A rating, flag or label that is refused does not hide them.
pub fn read_text(bytes: &[u8]) -> Result<TextValues, XmpError> {
    let document = xmp_read::parse(bytes)?;
    Ok(values_of(&xmp_read::descriptions(&document)?))
}

pub(super) fn values_of(descriptions: &[Node<'_, '_>]) -> TextValues {
    let mut read = TextValues::default();
    for field in TextField::ALL {
        match field_values(descriptions, field) {
            Some(values) => read.values[field.index()] = values,
            None => read.refused |= 1 << field.index(),
        }
    }
    read
}

/// `None` when the property is there in a shape that is not understood.
fn field_values(descriptions: &[Node<'_, '_>], field: TextField) -> Option<Vec<String>> {
    let (property, container) = property_of(field);
    let found = xmp_read::find(descriptions, property);
    if matches!(container, Container::Text) {
        let value = xmp_read::single_value(&found, property).ok()?;
        return Some(value.filter(|value| !value.is_empty()).into_iter().collect());
    }
    match found.as_slice() {
        [] => Some(Vec::new()),
        [Found::Element(_, element)] if matches!(container, Container::Alt) => {
            let text: String = alt(*element)?
                .chosen
                .into_iter()
                .flat_map(|item| item.children())
                .filter_map(|child| child.text())
                .collect();
            let text = text.trim();
            Some((!text.is_empty()).then(|| text.to_owned()).into_iter().collect())
        }
        [Found::Element(_, element)] => xmp_read::array_items(*element),
        _ => None,
    }
}

/// The language alternatives of a property.
#[derive(Clone, Copy)]
struct Alt<'a, 'input> {
    /// The `x-default` item, else the only one.
    chosen: Option<Node<'a, 'input>>,
    /// There are items in other languages.
    others: bool,
}

fn alt<'a, 'input>(element: Node<'a, 'input>) -> Option<Alt<'a, 'input>> {
    if !xmp_read::is_plain(element) {
        return None;
    }
    let mut children = element.children().filter(|child| !xmp_read::is_blank(*child));
    let Some(array) = children.next() else {
        return Some(Alt {
            chosen: None,
            others: false,
        });
    };
    if children.next().is_some() || !array.has_tag_name((NS_RDF, "Alt")) || !xmp_read::is_plain(array) {
        return None;
    }
    let items: Vec<Node<'a, 'input>> = array.children().filter(|child| !xmp_read::is_blank(*child)).collect();
    let understood = |item: &Node<'_, '_>| {
        item.has_tag_name((NS_RDF, "li")) && xmp_read::is_plain(*item) && item.children().all(|child| child.is_text())
    };
    if !items.iter().all(understood) {
        return None;
    }
    let mut defaults = items.iter().filter(|item| {
        item.attribute((NS_XML_URI, "lang"))
            .is_some_and(|language| language.eq_ignore_ascii_case("x-default"))
    });
    let chosen = match (defaults.next(), defaults.next()) {
        (Some(item), None) => Some(*item),
        (None, _) if items.len() <= 1 => items.first().copied(),
        _ => return None,
    };
    Some(Alt {
        chosen,
        others: items.len() > 1,
    })
}

/// Give the listed text properties their values.
///
/// Returns `None` when the document already says so. Otherwise only the differing properties and an already present
/// `xmp:MetadataDate` (set to `metadata_date`) differ from the input. A title, caption, copyright or usage terms keep
/// their other languages; one that has them cannot be removed.
pub fn patch_text(bytes: &[u8], edit: &TextEdit, metadata_date: &str) -> Result<Option<Vec<u8>>, XmpError> {
    let document = xmp_read::parse(bytes)?;
    let descriptions = xmp_read::descriptions(&document)?;
    // Label names only decide which colour a text means, which does not matter here.
    let names = LabelNames::default();
    check_changeable(&descriptions, &names, metadata_date)?;

    let mut wanted: [Option<&[String]>; TextField::ALL.len()] = [None; TextField::ALL.len()];
    for (field, values) in &edit.set {
        wanted[field.index()] = Some(values.as_slice());
    }
    let before = values_of(&descriptions);
    let mut expected = before.clone();

    let text = document.input_text();
    let mut splices: Vec<Splice> = Vec::new();
    let mut new_properties: Vec<Added<'_, '_, '_>> = Vec::new();
    for field in TextField::ALL {
        let Some(target) = wanted[field.index()] else {
            continue;
        };
        let (property, container) = property_of(field);
        if before.is_refused(field) {
            return Err(XmpError::UnsupportedValue(property.name));
        }
        if before.get(field) == target {
            continue;
        }
        let too_many = target.len() > 1 && !matches!(container, Container::Seq);
        if too_many || !target.iter().all(|value| is_writable(value)) {
            return Err(XmpError::InvalidText);
        }
        expected.values[field.index()] = target.to_vec();

        let found = xmp_read::find(&descriptions, property);
        let new = NewProperty {
            property,
            container,
            entries: target,
        };
        match (container, found.as_slice()) {
            (_, []) => {
                let home = xmp_keywords::home_for(&descriptions, property)?;
                xmp_keywords::add_to(&mut new_properties, home, new);
            }
            (Container::Text, occurrences) => match target.first() {
                None => splices.extend(occurrences.iter().map(|found| remove(text, found))),
                Some(value) => splices.extend(
                    occurrences
                        .iter()
                        .filter(|found| found.value().as_deref() != Some(value.as_str()))
                        .map(|found| replace(text, found, value)),
                ),
            },
            (_, [occurrence @ Found::Element(description, element)]) => {
                let languages = if matches!(container, Container::Alt) {
                    alt(*element)
                } else {
                    None
                };
                match target.first() {
                    None if languages.is_some_and(|languages| languages.others) => {
                        return Err(XmpError::UnsupportedValue(property.name));
                    }
                    None => splices.push(remove(text, occurrence)),
                    Some(value) => match languages.and_then(|languages| languages.chosen) {
                        Some(item) => splices.push(replace(text, &Found::Element(*description, item), value)),
                        None => {
                            let range = element.range();
                            let indent = xmp_keywords::indent_of(text, range.start);
                            let element = xmp_keywords::new_element(text, *description, &new, indent);
                            splices.push((range, element));
                        }
                    },
                }
            }
            // `field_values` refuses every other shape.
            _ => return Err(XmpError::UnsupportedValue(property.name)),
        }
    }
    // One splice for each Description: two that replace the same `/>` would overlap.
    for (description, properties) in new_properties {
        splices.push(xmp_keywords::append(text, description, &properties));
    }
    if splices.is_empty() {
        return Ok(None);
    }
    for found in xmp_read::find(&descriptions, METADATA_DATE) {
        if found.value().as_deref() != Some(metadata_date) {
            splices.push(replace(text, &found, metadata_date));
        }
    }

    let patched = apply(text, splices);
    if patched.len() > MAX_XMP_BYTES {
        return Err(XmpError::TooLarge);
    }
    verify(&patched, &descriptions, &expected, &names)?;
    Ok(Some(patched.into_bytes()))
}

/// The XMP packet of an exported photo: a new document with the title, caption, creator, copyright and usage terms of
/// `texts`, nothing else. `None` when all are empty, [`XmpError::TooLarge`] when it does not fit one JPEG segment.
pub fn export_packet(texts: &TextValues) -> Result<Option<Vec<u8>>, XmpError> {
    export_packet_with(texts, &XmpMetadata::default())
}

/// [`export_packet`] with the rating (one to five stars), the label text and the keywords (`dc:subject`) of `marks`.
/// The pick flag, hierarchical keywords and the other values of `marks` are never written; neither is a label or a
/// keyword that XML cannot hold as it is.
pub fn export_packet_with(texts: &TextValues, marks: &XmpMetadata) -> Result<Option<Vec<u8>>, XmpError> {
    // The label was read with these names, so it is written as the text the source had.
    let names = LabelNames::default();
    let set: Vec<(TextField, Vec<String>)> = EXPORTED
        .into_iter()
        .filter(|field| !texts.get(*field).is_empty())
        .map(|field| (field, texts.get(field).to_vec()))
        .collect();
    let rating = marks.rating.filter(|rating| *rating != Rating::UNRATED);
    let label = marks.label.as_ref().filter(|label| is_writable(names.text_of(label)));
    let words: Vec<String> = marks
        .keywords
        .iter()
        .filter(|word| is_writable(word))
        .cloned()
        .collect();
    let changes = [
        rating.map(XmpChange::Rating),
        label.map(|label| XmpChange::Label(Some(label.clone()))),
        (!words.is_empty()).then(|| XmpChange::Keywords(KeywordEdit::adding(words))),
    ];
    if set.is_empty() && changes.iter().all(Option::is_none) {
        return Ok(None);
    }
    // A new file has no time of a change to tell, so the date of the template goes, and the one given below is only
    // there to be valid.
    const NO_TIME: &str = "1970-01-01T00:00:00Z";
    let mut packet = TEMPLATE
        .replace("\r\n    xmp:MetadataDate=\"1970-01-01T00:00:00Z\"", "")
        .into_bytes();
    if !set.is_empty() {
        let edit = TextEdit {
            set,
            only_if: Vec::new(),
        };
        if let Some(patched) = patch_text(&packet, &edit, NO_TIME)? {
            packet = patched;
        }
    }
    for change in changes.into_iter().flatten() {
        if let Some(patched) = patch(&packet, &change, &names, NO_TIME)? {
            packet = patched;
        }
    }
    if packet.len() > MAX_JPEG_XMP_BYTES {
        return Err(XmpError::TooLarge);
    }
    Ok(Some(packet))
}

/// The result must list exactly what was meant, and everything else must read as before.
fn verify(patched: &str, before: &[Node<'_, '_>], expected: &TextValues, names: &LabelNames) -> Result<(), XmpError> {
    let document = xmp_read::parse(patched.as_bytes())?;
    let after = xmp_read::descriptions(&document)?;
    if values_of(&after) != *expected
        || xmp_read::metadata(&after, names)? != xmp_read::metadata(before, names)?
        || xmp_read::keyword_lists(&after) != xmp_read::keyword_lists(before)
    {
        return Err(XmpError::InvalidText);
    }
    Ok(())
}
