//! Rust-only, no C# counterpart: `set_text`, one title and caption of its own for each photo. A field is written only
//! while it is empty, or while it holds the text the caller names; no text is ever removed. Only .xmp sidecars are
//! written.

use std::collections::HashSet;

use pr_core::metadata::{TextEdit, TextField, XmpChange, parse_text};
use serde::Deserialize;
use serde_json::{Map, Value, json};

use super::marks::{
    MAX_PATHS, SAME_SIDECAR, check_all, metadata_settings, path_key, refused_item, reply_schema, write_all,
};
use super::{Stop, ToolReply, ToolSpec, parse_arguments};
use crate::access::{Access, require_unpackaged};
use crate::limits::Limits;
use crate::server::Services;
use crate::values::{clean_field, given_text};

pub(super) const NAME: &str = "set_text";

const BAD_ENTRY: &str = "each photo needs title or caption, and expected_title or expected_caption only beside it";
const BAD_TEXT: &str = "title must be one line of at most 256 characters and caption at most 2000, both without empty, \
control or invisible text, blank lines or spaces at the ends";
const BAD_EXPECTED: &str = "expected_title and expected_caption must not be empty";

pub(super) fn spec() -> ToolSpec {
    let text = json!({"type": "string"});
    ToolSpec::writing(
        NAME,
        "Set title or caption",
        "Writes a title and/or caption of its own for each of up to 50 photos into .xmp files; it never removes one. A \
field is written only while it is empty. To replace a text, send it as expected_title or expected_caption: only when \
get_photo_info gave it with title_exact or caption_exact true and the user asked for it.",
        true,
        json!({
            "type": "object",
            "properties": {
                "photos": {"type": "array", "minItems": 1, "maxItems": MAX_PATHS, "items": {
                    "type": "object",
                    "properties": {
                        "path": text,
                        "title": text,
                        "caption": text,
                        "expected_title": text,
                        "expected_caption": text,
                    },
                    "required": ["path"],
                    "additionalProperties": false,
                }},
            },
            "required": ["photos"],
            "additionalProperties": false,
        }),
        output_schema(),
    )
}

/// The frame of `set_marks`, with texts as values.
fn output_schema() -> Value {
    let mut schema = reply_schema();
    let change = &mut schema["properties"]["photos"]["items"]["properties"]["changes"]["items"]["properties"];
    change["previous"] = json!({"type": ["string", "null"]});
    change["current"] = json!({"type": ["string", "null"]});
    change["previous_exact"] = json!({"type": "boolean"});
    schema
}

/// The result of a written field: the text before and after, cleaned.
pub(super) fn replaced(field: &str, previous: &TextEdit, written: &TextEdit) -> Value {
    // A new sidecar that took the same text from the JPEG: saved, but neither side of it is known here.
    if written.set.is_empty() {
        return json!({"field": field, "ok": true});
    }
    let given = |edit: &TextEdit| {
        edit.set
            .first()
            .map_or((None, true), |(field, values)| given_text(*field, values))
    };
    let (previous, previous_exact) = given(previous);
    let (current, _) = given(written);
    json!({
        "field": field,
        "ok": true,
        "previous": previous,
        "previous_exact": previous_exact,
        "current": current,
    })
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Arguments {
    photos: Vec<Entry>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Entry {
    path: String,
    title: Option<String>,
    caption: Option<String>,
    expected_title: Option<String>,
    expected_caption: Option<String>,
}

fn line_feeds(field: TextField, text: &str) -> String {
    if field == TextField::Caption {
        text.replace("\r\n", "\n")
    } else {
        text.to_owned()
    }
}

/// Whether cleaning leaves `text` as it is, but for joiners between two visible characters, which emoji and some scripts
/// are written with.
fn survives_cleaning(field: TextField, text: &str) -> bool {
    let visible = |c: char| !clean_field(TextField::Title, c.encode_utf8(&mut [0; 4])).is_empty();
    let chars: Vec<char> = text.chars().collect();
    let mut bare = String::new();
    for (at, &c) in chars.iter().enumerate() {
        if !matches!(c, '\u{200C}' | '\u{200D}') {
            bare.push(c);
            continue;
        }
        let mut before = chars.iter().take(at).rev().copied();
        let mut previous = before.next();
        // An emoji may carry a variation selector before the joiner.
        if previous.is_some_and(|c| matches!(c, '\u{FE00}'..='\u{FE0F}')) {
            previous = before.next();
        }
        let next = chars.get(at.saturating_add(1)).copied();
        if !(previous.is_some_and(visible) && next.is_some_and(visible)) {
            return false;
        }
    }
    clean_field(field, &bare) == bare
}

/// The change of one field: over an empty one, or over exactly `expected`.
fn change(field: TextField, typed: Option<&str>, expected: Option<&str>) -> Result<Option<XmpChange>, Stop> {
    let Some(typed) = typed else {
        return match expected {
            Some(_) => Err(Stop::Arguments(BAD_ENTRY)),
            None => Ok(None),
        };
    };
    let typed = line_feeds(field, typed);
    let values = parse_text(field, &typed).map_err(|_| Stop::Arguments(BAD_TEXT))?;
    // No values would remove the text.
    if values.is_empty() || !survives_cleaning(field, &typed) {
        return Err(Stop::Arguments(BAD_TEXT));
    }
    let only_if = match expected {
        None => Vec::new(),
        Some("") => return Err(Stop::Arguments(BAD_EXPECTED)),
        Some(expected) => vec![line_feeds(field, expected)],
    };
    Ok(Some(XmpChange::Text(TextEdit {
        set: vec![(field, values)],
        only_if: vec![(field, only_if)],
    })))
}

/// The title and the caption as two changes, so that each gets its own result.
fn changes_of(entry: &Entry) -> Result<Vec<XmpChange>, Stop> {
    let changes: Vec<XmpChange> = [
        change(
            TextField::Title,
            entry.title.as_deref(),
            entry.expected_title.as_deref(),
        )?,
        change(
            TextField::Caption,
            entry.caption.as_deref(),
            entry.expected_caption.as_deref(),
        )?,
    ]
    .into_iter()
    .flatten()
    .collect();
    if changes.is_empty() {
        return Err(Stop::Arguments(BAD_ENTRY));
    }
    Ok(changes)
}

pub(super) fn set_text(
    services: &Services,
    limits: &mut Limits,
    arguments: &Map<String, Value>,
) -> Result<ToolReply, Stop> {
    let file_system = services.file_system.as_ref();
    let access = Access::load(file_system, &services.paths);
    access.require_writes()?;
    access.require_texts()?;
    require_unpackaged(services.packaged)?;
    let arguments: Arguments = parse_arguments(
        arguments,
        "params.arguments takes photos, a list of path with title and/or caption, and optionally expected_title and \
         expected_caption",
    )?;
    if !(1..=MAX_PATHS).contains(&arguments.photos.len()) {
        return Err(Stop::Arguments("photos must hold 1 to 50 photos"));
    }
    let mut seen = HashSet::new();
    if !arguments.photos.iter().all(|entry| seen.insert(path_key(&entry.path))) {
        return Err(Stop::Arguments("photos names a path twice"));
    }
    let changes = arguments.photos.iter().map(changes_of).collect::<Result<Vec<_>, _>>()?;
    let paths: Vec<&str> = arguments.photos.iter().map(|entry| entry.path.as_str()).collect();
    let settings = metadata_settings(services);
    let guard = access.guard(file_system);
    let mut sidecars = HashSet::new();
    let photos = check_all(services, &guard, &settings, &paths)
        .into_iter()
        .zip(&paths)
        .map(|(photo, asked)| match photo {
            Ok(photo) if !sidecars.insert(photo.sidecar.clone()) => Err(refused_item(asked, SAME_SIDECAR)),
            other => other,
        })
        .collect();
    write_all(services, limits, NAME, &settings.label_names, photos, |at, _| {
        changes.get(at).cloned().unwrap_or_default()
    })
}
