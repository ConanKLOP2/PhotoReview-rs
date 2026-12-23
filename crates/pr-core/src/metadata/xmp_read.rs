//! Read XMP with `roxmltree`. Properties are matched by namespace URI, never by prefix, and only
//! on an `rdf:Description` directly under `rdf:RDF` (nested structures are other programs' data).

use roxmltree::{Attribute, Document, Node, ParsingOptions};

use super::model::{Flag, LabelNames, Rating, XmpError, XmpMetadata};

/// Larger documents are refused.
pub const MAX_XMP_BYTES: usize = 4 * 1024 * 1024;

// The parser is quadratic in the attributes of one element and in nested namespace
// declarations, so hostile input is bounded before it is parsed.
const MAX_EQUALS_SIGNS: usize = 20_000;
const MAX_NAMESPACE_DECLARATIONS: usize = 1_000;
const MAX_NODES: u32 = 200_000;

pub(super) const NS_RDF: &str = "http://www.w3.org/1999/02/22-rdf-syntax-ns#";
pub(super) const NS_XMP: &str = "http://ns.adobe.com/xap/1.0/";
pub(super) const NS_XMP_DM: &str = "http://ns.adobe.com/xmp/1.0/DynamicMedia/";

#[derive(Clone, Copy)]
pub(super) struct Property {
    pub ns: &'static str,
    pub prefix: &'static str,
    pub local: &'static str,
    pub name: &'static str,
}

macro_rules! property {
    ($id:ident, $ns:expr, $prefix:literal, $local:literal) => {
        pub(super) const $id: Property = Property {
            ns: $ns,
            prefix: $prefix,
            local: $local,
            name: concat!($prefix, ":", $local),
        };
    };
}
property!(RATING, NS_XMP, "xmp", "Rating");
property!(LABEL, NS_XMP, "xmp", "Label");
property!(METADATA_DATE, NS_XMP, "xmp", "MetadataDate");
property!(PICK, NS_XMP_DM, "xmpDM", "pick");
property!(GOOD, NS_XMP_DM, "xmpDM", "good");

/// One occurrence of a property: an attribute of a Description or a child element of it.
pub(super) enum Found<'a, 'input> {
    Attribute(Node<'a, 'input>, Attribute<'a, 'input>),
    Element(Node<'a, 'input>, Node<'a, 'input>),
}

impl<'a, 'input> Found<'a, 'input> {
    pub fn description(&self) -> Node<'a, 'input> {
        match self {
            Found::Attribute(description, _) | Found::Element(description, _) => *description,
        }
    }

    /// The value without surrounding white space; `None` for a structured value.
    pub fn value(&self) -> Option<String> {
        match self {
            Found::Attribute(_, attribute) => Some(attribute.value().trim().to_owned()),
            Found::Element(_, element) => {
                if element.children().any(|child| !child.is_text()) {
                    return None;
                }
                // `rdf:resource` and the like carry the value outside the content.
                if !element.has_children() && element.attributes().len() != 0 {
                    return None;
                }
                let text: String = element.children().filter_map(|c| c.text()).collect();
                Some(text.trim().to_owned())
            }
        }
    }
}

/// Decode and parse, applying every size and safety limit.
pub(super) fn parse(bytes: &[u8]) -> Result<Document<'_>, XmpError> {
    if bytes.len() > MAX_XMP_BYTES {
        return Err(XmpError::TooLarge);
    }
    let text = std::str::from_utf8(bytes).map_err(|_| XmpError::NotUtf8)?;
    if !declared_utf8(text) {
        return Err(XmpError::NotUtf8);
    }
    if text.matches('=').count() > MAX_EQUALS_SIGNS || text.matches("xmlns").count() > MAX_NAMESPACE_DECLARATIONS {
        return Err(XmpError::TooComplex);
    }
    let options = ParsingOptions {
        allow_dtd: false,
        nodes_limit: MAX_NODES,
        entity_resolver: None,
    };
    Document::parse_with_options(text, options).map_err(|error| match error {
        roxmltree::Error::DtdDetected => XmpError::Dtd,
        roxmltree::Error::NodesLimitReached | roxmltree::Error::AttributesLimitReached => XmpError::TooComplex,
        _ => XmpError::Malformed,
    })
}

/// False when the XML declaration names an encoding other than UTF-8 (or its ASCII subset).
fn declared_utf8(text: &str) -> bool {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let Some(declaration) = text
        .strip_prefix("<?xml ")
        .and_then(|rest| rest.split_once("?>"))
        .map(|(declaration, _)| declaration)
    else {
        return true;
    };
    let Some((_, rest)) = declaration.split_once("encoding") else {
        return true;
    };
    let encoding = rest.split(['"', '\'']).nth(1).unwrap_or_default();
    ["utf-8", "us-ascii"]
        .iter()
        .any(|accepted| encoding.eq_ignore_ascii_case(accepted))
}

/// The top-level `rdf:Description` elements of the single `rdf:RDF`.
pub(super) fn descriptions<'a, 'input>(document: &'a Document<'input>) -> Result<Vec<Node<'a, 'input>>, XmpError> {
    let is_rdf = |node: &Node<'_, '_>| node.is_element() && node.has_tag_name((NS_RDF, "RDF"));
    let root = document.root_element();
    let mut found = std::iter::once(root).chain(root.children()).filter(is_rdf);
    let (Some(rdf), None) = (found.next(), found.next()) else {
        return Err(XmpError::NotXmp);
    };
    Ok(rdf
        .children()
        .filter(|node| node.is_element() && node.has_tag_name((NS_RDF, "Description")))
        .collect())
}

pub(super) fn find<'a, 'input>(descriptions: &[Node<'a, 'input>], property: Property) -> Vec<Found<'a, 'input>> {
    let mut found = Vec::new();
    for &description in descriptions {
        for attribute in description.attributes() {
            if attribute.namespace() == Some(property.ns) && attribute.name() == property.local {
                found.push(Found::Attribute(description, attribute));
            }
        }
        for child in description.children() {
            if child.is_element() && child.has_tag_name((property.ns, property.local)) {
                found.push(Found::Element(description, child));
            }
        }
    }
    found
}

/// The one value of a property, if any; different values are refused.
pub(super) fn single_value(found: &[Found<'_, '_>], property: Property) -> Result<Option<String>, XmpError> {
    let mut single: Option<String> = None;
    for occurrence in found {
        let value = occurrence.value().ok_or(XmpError::UnsupportedValue(property.name))?;
        if single.as_ref().is_some_and(|first| *first != value) {
            return Err(XmpError::Contradictory(property.name));
        }
        single = Some(value);
    }
    Ok(single)
}

pub(super) fn metadata(descriptions: &[Node<'_, '_>], names: &LabelNames) -> Result<XmpMetadata, XmpError> {
    let value = |property| single_value(&find(descriptions, property), property);
    Ok(XmpMetadata {
        rating: value(RATING)?.and_then(|text| match text.as_bytes() {
            [digit @ b'0'..=b'5'] => Rating::new(digit - b'0'),
            _ => None,
        }),
        flag: value(PICK)?.and_then(|text| Flag::from_pick_text(&text)),
        label: value(LABEL)?.and_then(|text| names.label_of(&text)),
    })
}

/// The text of one property as the document has it, `None` when absent.
pub(super) fn text_value(bytes: &[u8], property: Property) -> Result<Option<String>, XmpError> {
    let document = parse(bytes)?;
    single_value(&find(&descriptions(&document)?, property), property)
}

/// Read rating, flag and label. `xmpDM:good` is ignored.
pub fn read(bytes: &[u8], names: &LabelNames) -> Result<XmpMetadata, XmpError> {
    let document = parse(bytes)?;
    metadata(&descriptions(&document)?, names)
}
