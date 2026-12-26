//! Change one XMP field by splicing bytes; everything outside the spliced ranges is copied as is. Keyword changes are
//! built by `xmp_keywords.rs`.

use std::ops::Range;

use roxmltree::Node;

use super::model::{LabelNames, XmpChange, XmpError};
use super::xmp_keywords;
use super::xmp_read::{self, Found, GOOD, LABEL, MAX_XMP_BYTES, METADATA_DATE, PICK, Property, RATING};
use super::xmp_text::patch_text;

/// `(range of the original to drop, text to put there)`.
pub(super) type Splice = (Range<usize>, String);

/// Apply `change` to the document in `bytes`.
///
/// Returns `None` when the document already says so. Otherwise only the changed properties and
/// an already present `xmp:MetadataDate` (set to `metadata_date`) differ from the input.
pub fn patch(
    bytes: &[u8],
    change: &XmpChange,
    names: &LabelNames,
    metadata_date: &str,
) -> Result<Option<Vec<u8>>, XmpError> {
    let document = xmp_read::parse(bytes)?;
    let descriptions = xmp_read::descriptions(&document)?;
    check_changeable(&descriptions, names, metadata_date)?;

    let text = document.input_text();
    let (mut splices, keywords) = match change {
        // Its own splicing and its own check of the result.
        XmpChange::Text(edit) => return patch_text(bytes, edit, metadata_date),
        XmpChange::Keywords(edit) => match xmp_keywords::splices(text, &descriptions, edit)? {
            Some((splices, target)) => (splices, Some(target)),
            None => return Ok(None),
        },
        XmpChange::Rating(rating) => {
            let targets = [(RATING, Some(rating.stars().to_string()))];
            (set_fields(text, &descriptions, targets)?, None)
        }
        XmpChange::Flag(flag) => {
            let targets = [
                (PICK, Some(flag.pick_text().to_owned())),
                (GOOD, flag.good_text().map(str::to_owned)),
            ];
            (set_fields(text, &descriptions, targets)?, None)
        }
        XmpChange::Label(label) => {
            let value = label.as_ref().map(|label| names.text_of(label));
            if value.is_some_and(|value| !is_writable(value)) {
                return Err(XmpError::InvalidText);
            }
            let targets = [(LABEL, value.map(str::to_owned))];
            (set_fields(text, &descriptions, targets)?, None)
        }
    };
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
    // Never hand out a document this module would refuse to read.
    xmp_read::read(patched.as_bytes(), names)?;
    // A keyword change is spliced from several pieces: the result must list exactly what was meant.
    if let Some(target) = keywords {
        let written = xmp_read::parse(patched.as_bytes())?;
        if xmp_read::keyword_lists(&xmp_read::descriptions(&written)?)? != target {
            return Err(XmpError::InvalidText);
        }
    }
    Ok(Some(patched.into_bytes()))
}

/// Whether a document may be changed at all, whatever the change is.
pub(super) fn check_changeable(
    descriptions: &[Node<'_, '_>],
    names: &LabelNames,
    metadata_date: &str,
) -> Result<(), XmpError> {
    // Refuse a contradicting or structured document whichever field is changed.
    xmp_read::metadata(descriptions, names)?;
    // `read` ignores these two, but a change overwrites them.
    for property in [GOOD, METADATA_DATE] {
        if xmp_read::find(descriptions, property)
            .iter()
            .any(|found| found.value().is_none())
        {
            return Err(XmpError::UnsupportedValue(property.name));
        }
    }
    if !is_writable(metadata_date) {
        return Err(XmpError::InvalidText);
    }
    Ok(())
}

/// The splices that give each property its value, `None` removing it.
fn set_fields<const N: usize>(
    text: &str,
    descriptions: &[Node<'_, '_>],
    targets: [(Property, Option<String>); N],
) -> Result<Vec<Splice>, XmpError> {
    let mut splices: Vec<Splice> = Vec::new();
    let mut missing: Vec<(Property, String)> = Vec::new();
    for (property, value) in targets {
        let found = xmp_read::find(descriptions, property);
        match value {
            None => splices.extend(found.iter().map(|found| remove(text, found))),
            Some(value) if found.is_empty() => missing.push((property, value)),
            Some(value) => splices.extend(
                found
                    .iter()
                    .filter(|found| !same_value(property, found.value().as_deref(), &value))
                    .map(|found| replace(text, found, &value)),
            ),
        }
    }
    if !missing.is_empty() {
        let description = home(descriptions, &missing)?;
        splices.push(insert(text, description, &missing));
    }
    Ok(splices)
}

fn same_value(property: Property, current: Option<&str>, new: &str) -> bool {
    match current {
        // XMP writes booleans as `True`; rewriting only the letter case would be churn.
        Some(current) if property.name == GOOD.name => current.eq_ignore_ascii_case(new),
        current => current == Some(new),
    }
}

/// Reading trims white space, so text with surrounding white space would never compare equal.
pub(super) fn is_writable(text: &str) -> bool {
    !text.is_empty()
        && text.trim() == text
        && text
            .chars()
            .all(|c| matches!(c, '\t' | '\n' | '\r') || (c >= ' ' && !matches!(c, '\u{fffe}' | '\u{ffff}')))
}

pub(super) fn escape(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for c in value.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            '\t' => out.push_str("&#x9;"),
            '\n' => out.push_str("&#xA;"),
            '\r' => out.push_str("&#xD;"),
            c => out.push(c),
        }
    }
    out
}

/// Byte position of the `>` that ends the start tag beginning at `start`.
pub(super) fn start_tag_end(text: &str, start: usize) -> usize {
    let mut quote = None;
    for (offset, byte) in text.bytes().enumerate().skip(start) {
        match (quote, byte) {
            (Some(open), _) if byte == open => quote = None,
            (Some(_), _) => {}
            (None, b'"' | b'\'') => quote = Some(byte),
            (None, b'>') => return offset,
            (None, _) => {}
        }
    }
    // Unreachable for a parsed document.
    text.len()
}

/// The start of the white space that ends at `end`.
pub(super) fn before_space(text: &str, end: usize) -> usize {
    text[..end].trim_end_matches([' ', '\t', '\r', '\n']).len()
}

pub(super) fn remove(text: &str, found: &Found<'_, '_>) -> Splice {
    let range = match found {
        Found::Attribute(_, attribute) => attribute.range(),
        Found::Element(_, element) => element.range(),
    };
    (before_space(text, range.start)..range.end, String::new())
}

pub(super) fn replace(text: &str, found: &Found<'_, '_>, value: &str) -> Splice {
    let value = escape(value);
    match found {
        Found::Attribute(_, attribute) => (attribute.range_value(), value),
        Found::Element(_, element) => {
            let range = element.range();
            let open_end = start_tag_end(text, range.start);
            if text[..open_end].ends_with('/') {
                let name = text[range.start + 1..open_end]
                    .split([' ', '\t', '\r', '\n', '/'])
                    .next()
                    .unwrap_or_default();
                (open_end - 1..open_end + 1, format!(">{value}</{name}>"))
            } else {
                let close = text[..range.end].rfind("</").unwrap_or(range.end);
                (open_end + 1..close, value)
            }
        }
    }
}

/// The Description that takes new properties: one that already holds a related property, else
/// one that declares their namespace, else the first.
fn home<'a, 'input>(
    descriptions: &[Node<'a, 'input>],
    missing: &[(Property, String)],
) -> Result<Node<'a, 'input>, XmpError> {
    let namespace = missing[0].0.ns;
    [RATING, LABEL, METADATA_DATE, PICK, GOOD]
        .into_iter()
        .filter(|property| property.ns == namespace)
        .find_map(|property| xmp_read::find(descriptions, property).first().map(Found::description))
        .or_else(|| {
            descriptions
                .iter()
                .copied()
                .find(|d| prefix_of(*d, namespace).is_some())
        })
        .or_else(|| descriptions.first().copied())
        .ok_or(XmpError::NoDescription)
}

pub(super) fn prefix_of<'input>(node: Node<'_, 'input>, namespace: &str) -> Option<&'input str> {
    node.namespaces()
        .filter(|ns| ns.uri() == namespace)
        .find_map(|ns| ns.name())
}

/// Add attributes at the end of the start tag, laid out like the attributes already there.
fn insert(text: &str, description: Node<'_, '_>, missing: &[(Property, String)]) -> Splice {
    let start = description.range().start;
    let mut end = start_tag_end(text, start);
    if text[..end].ends_with('/') {
        end -= 1;
    }
    let at = before_space(text, end);
    let separator = separator(&text[start..at]);

    let mut added = String::new();
    let mut declared: Option<(&str, String)> = None;
    for (property, value) in missing {
        let prefix = match (prefix_of(description, property.ns), &declared) {
            (Some(prefix), _) => prefix.to_owned(),
            (None, Some((ns, prefix))) if *ns == property.ns => prefix.clone(),
            (None, _) => {
                let prefix = free_prefix(description, property.prefix);
                added.push_str(&format!("{separator}xmlns:{prefix}=\"{}\"", property.ns));
                declared = Some((property.ns, prefix.clone()));
                prefix
            }
        };
        added.push_str(&format!("{separator}{prefix}:{}=\"{}\"", property.local, escape(value)));
    }
    (at..at, added)
}

/// The line break and indent before the last attribute that starts a line, or one space.
fn separator(tag: &str) -> &str {
    let mut quote = None;
    let mut line_break = None;
    let mut separator = " ";
    for (offset, byte) in tag.bytes().enumerate() {
        match (quote, byte) {
            (Some(open), _) if byte == open => quote = None,
            (Some(_), _) => {}
            (None, b'"' | b'\'') => quote = Some(byte),
            (None, b'\r' | b'\n') => {
                line_break.get_or_insert(offset);
            }
            (None, b' ' | b'\t') => {}
            (None, _) => {
                if let Some(from) = line_break.take() {
                    // Keep one line break, not the blank lines before it.
                    let run = &tag[from..offset];
                    let last = run.rfind('\n').unwrap_or(0);
                    let last = if run[..last].ends_with('\r') { last - 1 } else { last };
                    separator = &run[last..];
                }
            }
        }
    }
    separator
}

pub(super) fn free_prefix(node: Node<'_, '_>, wanted: &str) -> String {
    let taken = |prefix: &str| node.namespaces().any(|ns| ns.name() == Some(prefix));
    let mut prefix = wanted.to_owned();
    let mut number = 1u32;
    while taken(&prefix) {
        prefix = format!("{wanted}{number}");
        number = number.saturating_add(1);
    }
    prefix
}

/// Splices never overlap: each belongs to its own attribute, element or insert position.
pub(super) fn apply(text: &str, mut splices: Vec<Splice>) -> String {
    splices.sort_by_key(|(range, _)| (range.start, range.end));
    let mut out = String::with_capacity(text.len() + 128);
    let mut copied = 0;
    for (range, replacement) in splices {
        out.push_str(&text[copied..range.start]);
        out.push_str(&replacement);
        copied = range.end;
    }
    out.push_str(&text[copied..]);
    out
}
