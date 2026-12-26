//! Splice a keyword change into a document: only the `rdf:li` items that change, or one new property element.
//! Rust-only, no C# counterpart.

use std::collections::HashSet;

use roxmltree::Node;

use super::keywords::{KeywordEdit, KeywordLists};
use super::model::XmpError;
use super::xmp_patch::{Splice, before_space, escape, free_prefix, is_writable, prefix_of, remove, start_tag_end};
use super::xmp_read::{self, Found, HIERARCHY, NS_RDF, Property, SUBJECT};

/// The shape of a new property element.
#[derive(Clone, Copy)]
pub(super) enum Container {
    Bag,
    Seq,
    /// Language alternatives: the one item is the `x-default`.
    Alt,
    /// The value is the content of the element itself.
    Text,
}

/// A property element to write.
#[derive(Clone, Copy)]
pub(super) struct NewProperty<'w> {
    pub property: Property,
    pub container: Container,
    pub entries: &'w [String],
}

/// The properties that one Description lacks.
pub(super) type Added<'a, 'input, 'w> = (Node<'a, 'input>, Vec<NewProperty<'w>>);

/// The Description that takes a new property element: one that declares its namespace, else the first.
pub(super) fn home_for<'a, 'input>(
    descriptions: &[Node<'a, 'input>],
    property: Property,
) -> Result<Node<'a, 'input>, XmpError> {
    descriptions
        .iter()
        .copied()
        .find(|d| prefix_of(*d, property.ns).is_some())
        .or_else(|| descriptions.first().copied())
        .ok_or(XmpError::NoDescription)
}

pub(super) fn add_to<'a, 'input, 'w>(
    added: &mut Vec<Added<'a, 'input, 'w>>,
    description: Node<'a, 'input>,
    property: NewProperty<'w>,
) {
    match added.iter_mut().find(|(home, _)| *home == description) {
        Some((_, properties)) => properties.push(property),
        None => added.push((description, vec![property])),
    }
}

/// The splices that make the document show `edit`, and the lists it must then have; `None` when nothing changes.
pub(super) fn splices(
    text: &str,
    descriptions: &[Node<'_, '_>],
    edit: &KeywordEdit,
) -> Result<Option<(Vec<Splice>, KeywordLists)>, XmpError> {
    let lists = xmp_read::keyword_lists(descriptions)?;
    if !edit.add.iter().chain(&edit.add_paths).all(|entry| is_writable(entry)) {
        return Err(XmpError::InvalidText);
    }
    let done = edit.resolved(&lists);
    if done.is_nothing() {
        return Ok(None);
    }
    let target = done.applied(&lists);

    let mut splices = Vec::new();
    let mut new_properties: Vec<Added<'_, '_, '_>> = Vec::new();
    for (property, removed, added, left) in [
        (SUBJECT, &done.remove, &done.add, &target.words),
        (HIERARCHY, &done.remove_paths, &done.add_paths, &target.paths),
    ] {
        if removed.is_empty() && added.is_empty() {
            continue;
        }
        match xmp_read::find(descriptions, property).first() {
            Some(found) if left.is_empty() => splices.push(remove(text, found)),
            Some(Found::Element(description, element)) => {
                let items: Vec<Node<'_, '_>> = element
                    .children()
                    .find(Node::is_element)
                    .into_iter()
                    .flat_map(|array| array.children().filter(Node::is_element))
                    .collect();
                match (items.first(), items.last()) {
                    (Some(first), Some(last)) => {
                        let removed: HashSet<&str> = removed.iter().map(String::as_str).collect();
                        for item in &items {
                            let content: String = item.children().filter_map(|child| child.text()).collect();
                            if removed.contains(content.trim()) {
                                let range = item.range();
                                splices.push((before_space(text, range.start)..range.end, String::new()));
                            }
                        }
                        if !added.is_empty() {
                            let start = first.range().start;
                            let separator = &text[before_space(text, start)..start];
                            let name = tag_name(text, *last);
                            let new: String = added
                                .iter()
                                .map(|word| format!("{separator}<{name}>{}</{name}>", escape(word)))
                                .collect();
                            let end = last.range().end;
                            splices.push((end..end, new));
                        }
                    }
                    _ => {
                        let range = element.range();
                        let indent = indent_of(text, range.start);
                        let entries = NewProperty {
                            property,
                            container: Container::Bag,
                            entries: added,
                        };
                        let new = new_element(text, *description, &entries, indent);
                        splices.push((range, new));
                    }
                }
            }
            // `keyword_lists` refuses an attribute.
            Some(Found::Attribute(..)) => return Err(XmpError::UnsupportedValue(property.name)),
            None => {
                let entries = NewProperty {
                    property,
                    container: Container::Bag,
                    entries: added,
                };
                add_to(&mut new_properties, home_for(descriptions, property)?, entries);
            }
        }
    }
    // One splice for each Description: two that replace the same `/>` would overlap.
    for (description, properties) in new_properties {
        splices.push(append(text, description, &properties));
    }
    Ok(Some((splices, target)))
}

/// Put new property elements at the end of `description`, one level deeper than its closing tag.
pub(super) fn append(text: &str, description: Node<'_, '_>, properties: &[NewProperty<'_>]) -> Splice {
    let range = description.range();
    let open_end = start_tag_end(text, range.start);
    let self_closing = text[..open_end].ends_with('/');
    let close = if self_closing {
        range.start
    } else {
        text[..range.end].rfind("</").unwrap_or(range.end)
    };
    let closing_indent = indent_of(text, close);
    let indent = format!("{closing_indent} ");
    let line = line_break(text);
    let mut new = String::new();
    for property in properties {
        new.push_str(line);
        new.push_str(&indent);
        new.push_str(&new_element(text, description, property, &indent));
    }
    if self_closing {
        let name = tag_name(text, description);
        (
            open_end - 1..open_end + 1,
            format!(">{new}{line}{closing_indent}</{name}>"),
        )
    } else {
        let at = before_space(text, close);
        (at..at, new)
    }
}

/// A property element, starting at `<`; the lines after the first start with `indent`.
pub(super) fn new_element(text: &str, description: Node<'_, '_>, new: &NewProperty<'_>, indent: &str) -> String {
    let NewProperty {
        property,
        container,
        entries,
    } = *new;
    let line = line_break(text);
    let rdf = prefix_of(description, NS_RDF).map_or_else(String::new, |prefix| format!("{prefix}:"));
    let (prefix, declaration) = match prefix_of(description, property.ns) {
        Some(prefix) => (prefix.to_owned(), String::new()),
        None => {
            let prefix = free_prefix(description, property.prefix);
            let declaration = format!(" xmlns:{prefix}=\"{}\"", property.ns);
            (prefix, declaration)
        }
    };
    let name = format!("{prefix}:{}", property.local);
    let (array, language) = match container {
        Container::Bag => ("Bag", ""),
        Container::Seq => ("Seq", ""),
        Container::Alt => ("Alt", " xml:lang=\"x-default\""),
        Container::Text => {
            let value = entries.first().map_or_else(String::new, |value| escape(value));
            return format!("<{name}{declaration}>{value}</{name}>");
        }
    };
    let mut new = format!("<{name}{declaration}>{line}{indent} <{rdf}{array}>");
    for entry in entries {
        new.push_str(&format!(
            "{line}{indent}  <{rdf}li{language}>{}</{rdf}li>",
            escape(entry)
        ));
    }
    new.push_str(&format!("{line}{indent} </{rdf}{array}>{line}{indent}</{name}>"));
    new
}

fn line_break(text: &str) -> &'static str {
    if text.contains("\r\n") { "\r\n" } else { "\n" }
}

/// The white space between the start of the line of `at` and `at`; empty when something else stands there.
pub(super) fn indent_of(text: &str, at: usize) -> &str {
    let space = &text[before_space(text, at)..at];
    space.rfind(['\r', '\n']).map_or("", |found| &space[found + 1..])
}

/// The name of an element as the document writes it, prefix included.
fn tag_name<'t>(text: &'t str, element: Node<'_, '_>) -> &'t str {
    text[element.range().start + 1..]
        .split([' ', '\t', '\r', '\n', '/', '>'])
        .next()
        .unwrap_or_default()
}
