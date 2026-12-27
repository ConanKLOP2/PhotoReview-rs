//! Rust-only, no C# counterpart: `list_collections` and `get_collection`. Only members inside the listed folders exist
//! here; a collection without one is answered like a missing one.

use pr_core::library::collections::{Collection, CollectionStore};
use pr_core::library::json_store::StoreError;
use pr_core::text::eq_ignore_case;
use pr_core::text::untrusted::clean_text;
use serde::Deserialize;
use serde_json::{Map, Value, json};

use super::{Refusal, Stop, ToolReply, ToolSpec, parse_arguments};
use crate::access::Access;
use crate::guard::Members;
use crate::server::Services;
use crate::values::{COLLECTION_CHARS, Cursor, Paged, page_limit, shareable};

pub(super) const LIST_NAME: &str = "list_collections";
pub(super) const GET_NAME: &str = "get_collection";

pub(super) fn list_spec() -> ToolSpec {
    ToolSpec::reading(
        LIST_NAME,
        "List collections",
        "Lists the collections that have photos in the visible folders.",
        json!({"type": "object", "properties": {}, "additionalProperties": false}),
        json!({
            "type": "object",
            "properties": {
                "collections": {"type": "array", "items": {
                    "type": "object",
                    "properties": {"name": {"type": "string"}, "visible_photos": {"type": "integer"}},
                    "required": ["name", "visible_photos"],
                    "additionalProperties": false,
                }},
            },
            "required": ["collections"],
            "additionalProperties": false,
        }),
    )
}

pub(super) fn get_spec() -> ToolSpec {
    ToolSpec::reading(
        GET_NAME,
        "Show collection",
        "Lists the paths of one collection that are inside the visible folders.",
        json!({
            "type": "object",
            "properties": {
                "name": {"type": "string"},
                "limit": {"type": "integer", "minimum": 1, "maximum": 100},
                "cursor": {"type": "string"},
            },
            "required": ["name"],
            "additionalProperties": false,
        }),
        json!({
            "type": "object",
            "properties": {
                "name": {"type": "string"},
                "paths": {"type": "array", "items": {"type": "string"}},
                "next_cursor": {"type": ["string", "null"]},
                "left_out": {"type": "integer", "description": "Members whose path holds hidden characters."},
            },
            "required": ["name", "paths", "next_cursor"],
            "additionalProperties": false,
        }),
    )
}

pub(super) fn load(services: &Services) -> Result<Vec<Collection>, Refusal> {
    CollectionStore::new(services.file_system.clone(), services.paths.collections_file())
        .load()
        .map_err(|error| match error {
            StoreError::Busy => Refusal::retry("busy", "PhotoReview is using the collections. Try again."),
            StoreError::Damaged | StoreError::Newer | StoreError::TooLarge | StoreError::Io(_) => {
                Refusal::new("store_unreadable", "The collections cannot be read.")
            }
        })
}

/// The members that exist for a client.
fn visible<'a>(shown: &mut Members<'_, '_>, collection: &'a Collection) -> Vec<&'a str> {
    collection
        .members
        .iter()
        .map(String::as_str)
        .filter(|member| shown.shows(member))
        .collect()
}

pub(super) fn list_collections(services: &Services, arguments: &Map<String, Value>) -> Result<ToolReply, Stop> {
    let file_system = services.file_system.as_ref();
    let access = Access::load(file_system, &services.paths);
    access.require_enabled()?;
    if !arguments.is_empty() {
        return Err(Stop::Arguments("params.arguments takes no fields"));
    }
    let guard = access.guard(file_system);
    let mut shown = Members::new(&guard);
    let collections: Vec<Value> = load(services)?
        .iter()
        .filter_map(|collection| {
            let photos = visible(&mut shown, collection)
                .into_iter()
                .filter(|member| shareable(member))
                .count();
            (photos > 0)
                .then(|| json!({"name": clean_text(&collection.name, COLLECTION_CHARS), "visible_photos": photos}))
        })
        .collect();
    Ok(ToolReply::Json(json!({"collections": collections})))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct GetArguments {
    name: String,
    limit: Option<i64>,
    cursor: Option<String>,
}

pub(super) fn get_collection(services: &Services, arguments: &Map<String, Value>) -> Result<ToolReply, Stop> {
    let file_system = services.file_system.as_ref();
    let access = Access::load(file_system, &services.paths);
    access.require_enabled()?;
    let arguments: GetArguments = parse_arguments(
        arguments,
        "params.arguments takes name (text) and optionally limit and cursor",
    )?;
    let limit = page_limit(arguments.limit)?;
    let cursor = Cursor::parse(arguments.cursor.as_deref())?;
    let guard = access.guard(file_system);
    // The client knows the name only as it was cleaned.
    let wanted = clean_text(&arguments.name, COLLECTION_CHARS);
    let collections = load(services)?;
    let mut shown = Members::new(&guard);
    let (name, members) = collections
        .iter()
        .map(|collection| (clean_text(&collection.name, COLLECTION_CHARS), collection))
        .filter(|(name, _)| eq_ignore_case(name, &wanted))
        .map(|(name, collection)| (name, visible(&mut shown, collection)))
        .find(|(_, members)| !members.is_empty())
        .ok_or_else(|| {
            Refusal::new(
                "not_found",
                "There is no collection of this name with photos in the visible folders.",
            )
        })?;
    let found = members.len();
    let members: Vec<&str> = members.into_iter().filter(|member| shareable(member)).collect();
    let left_out = found.saturating_sub(members.len());
    let paged = Paged::new(members.iter().copied());
    let start = paged.start(cursor)?;
    let paths: Vec<&str> = members.iter().copied().skip(start).take(limit).collect();
    let end = start.saturating_add(paths.len());
    let mut reply = json!({
        "name": name,
        "paths": paths,
        "next_cursor": paged.next(end, members.len()),
    });
    if left_out > 0 {
        reply["left_out"] = json!(left_out);
    }
    Ok(ToolReply::Json(reply))
}
