//! Rust-only, no C# counterpart: `add_to_collection` and `remove_from_collection`. Only `collections.json` is written.
//! As in `get_collection`, a collection without a member in the listed folders does not exist here, except that a
//! collection with no member at all hides nothing and can be added to.

use std::collections::HashSet;

use pr_core::library::assistant_log::CollectionRecord;
use pr_core::library::collections::{Collection, CollectionStore, MemberChange};
use pr_core::library::json_store::StoreError;
use pr_core::text::untrusted::clean_text;
use pr_core::text::{eq_ignore_case, ignore_case_key};
use serde::Deserialize;
use serde_json::{Map, Value, json};

use super::collections::load;
use super::marks::{Failure, Listings, MAX_PATHS, Recording, UNRECORDED, distinct, error_schema};
use super::{Refusal, Stop, ToolReply, ToolSpec, parse_arguments};
use crate::access::{Access, require_unpackaged};
use crate::guard::{Guard, GuardError, GuardedPath, MAX_PATH_CHARS, Members};
use crate::limits::Limits;
use crate::server::Services;
use crate::values::COLLECTION_CHARS;

pub(super) const ADD_NAME: &str = "add_to_collection";
pub(super) const REMOVE_NAME: &str = "remove_from_collection";

fn reply_schema(counts: [(&str, &str); 2], created: bool) -> Value {
    let mut properties: Map<String, Value> = counts
        .into_iter()
        .map(|(name, kind)| (name.to_owned(), json!({"type": kind})))
        .collect();
    let mut required = vec!["name", "errors"];
    required.extend(counts.map(|(name, _)| name));
    properties.insert("name".to_owned(), json!({"type": "string"}));
    properties.insert(
        "errors".to_owned(),
        json!({"type": "array", "items": {
            "type": "object",
            "properties": {"path": {"type": "string"}, "error": error_schema()},
            "required": ["path", "error"],
            "additionalProperties": false,
        }}),
    );
    if created {
        properties.insert("created".to_owned(), json!({"type": "boolean"}));
        required.push("created");
    }
    properties.insert("warning".to_owned(), json!({"type": "string"}));
    json!({"type": "object", "properties": properties, "required": required, "additionalProperties": false})
}

fn input_schema(create: bool) -> Value {
    let mut schema = json!({
        "type": "object",
        "properties": {
            "name": {"type": "string", "minLength": 1, "maxLength": COLLECTION_CHARS},
            "paths": {"type": "array", "items": {"type": "string"}, "minItems": 1, "maxItems": MAX_PATHS},
        },
        "required": ["name", "paths"],
        "additionalProperties": false,
    });
    if create {
        schema["properties"]["create"] = json!({"type": "boolean"});
    }
    schema
}

pub(super) fn add_spec() -> ToolSpec {
    ToolSpec::writing(
        ADD_NAME,
        "Add to collection",
        "Adds up to 50 photos to a collection; both files of a RAW and JPEG pair are added. Set create for a new \
collection. No file is copied or moved.",
        false,
        input_schema(true),
        reply_schema([("added", "integer"), ("already_there", "integer")], true),
    )
}

pub(super) fn remove_spec() -> ToolSpec {
    ToolSpec::writing(
        REMOVE_NAME,
        "Remove from collection",
        "Takes up to 50 photos out of a collection. The photos and the collection stay.",
        true,
        input_schema(false),
        reply_schema([("removed", "integer"), ("not_there", "integer")], false),
    )
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct AddArguments {
    name: String,
    paths: Vec<String>,
    #[serde(default)]
    create: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RemoveArguments {
    name: String,
    paths: Vec<String>,
}

/// The trimmed name, refused when cleaning would change it.
fn collection_name(typed: &str) -> Result<&str, Stop> {
    let name = typed.trim();
    if name.is_empty() || clean_text(name, COLLECTION_CHARS) != name {
        return Err(Stop::Arguments("name must be 1 to 200 plain characters"));
    }
    Ok(name)
}

/// The stored name of the collection shown as `name` that has a member in the listed folders, or else, with
/// `empty_too`, of one without any member; and whether any collection is shown as `name` at all.
fn find<'a>(guard: &Guard<'_>, collections: &'a [Collection], name: &str, empty_too: bool) -> (Option<&'a str>, bool) {
    let same: Vec<&'a Collection> = collections
        .iter()
        .filter(|collection| eq_ignore_case(&clean_text(&collection.name, COLLECTION_CHARS), name))
        .collect();
    let mut shown = Members::new(guard);
    let usable = same
        .iter()
        .copied()
        .find(|collection| collection.members.iter().any(|member| shown.shows(member)))
        .or_else(|| {
            same.iter()
                .copied()
                .find(|collection| empty_too && collection.members.is_empty())
        });
    (usable.map(|collection| collection.name.as_str()), !same.is_empty())
}

fn missing() -> Refusal {
    Refusal::new(
        "not_found",
        "There is no collection of this name with photos in the visible folders.",
    )
}

/// The photos of one call, each with its files, and the paths that were refused.
struct Photos {
    groups: Vec<Vec<String>>,
    errors: Vec<Value>,
}

impl Photos {
    /// Each path widened to the files of its pair; `check` decides which paths pass.
    fn collect(services: &Services, paths: &[&str], check: impl Fn(&str) -> Result<GuardedPath, GuardError>) -> Self {
        let mut listings = Listings::new(services);
        let mut seen = HashSet::new();
        let mut photos = Self {
            groups: Vec::new(),
            errors: Vec::new(),
        };
        for asked in paths {
            match check(asked) {
                Ok(guarded) => {
                    let path = guarded.as_path().to_string_lossy();
                    let mut files = listings.files(&path);
                    files.retain(|file| check(file).is_ok() && seen.insert(ignore_case_key(file)));
                    // Empty when the other file of its pair came first.
                    if !files.is_empty() {
                        photos.groups.push(files);
                    }
                }
                Err(error) => photos.errors.push(json!({
                    "path": clean_text(asked, MAX_PATH_CHARS),
                    "error": Failure::from(error).json(),
                })),
            }
        }
        photos
    }

    fn files(&self) -> Vec<String> {
        self.groups.iter().flatten().cloned().collect()
    }

    /// How many photos have a file among `files`.
    fn count_in(&self, files: &[String]) -> usize {
        let keys: HashSet<String> = files.iter().map(|file| ignore_case_key(file)).collect();
        self.groups
            .iter()
            .filter(|group| group.iter().any(|file| keys.contains(&ignore_case_key(file))))
            .count()
    }
}

fn change(
    services: &Services,
    name: &str,
    add: &[String],
    remove: &[String],
    create: bool,
) -> Result<MemberChange, Refusal> {
    CollectionStore::new(services.file_system.clone(), services.paths.collections_file())
        .change_members(name, add, remove, create)
        .map_err(|error| match error {
            StoreError::Busy => Refusal::retry("busy", "PhotoReview is using the collections. Try again."),
            StoreError::Damaged | StoreError::Newer | StoreError::TooLarge | StoreError::Io(_) => {
                Refusal::new("write_failed", "The change could not be saved.")
            }
        })?
        .ok_or_else(missing)
}

/// The change as asked for, until what it did is known: should that never be saved, the files are still on record.
fn collection_record(name: &str, add: &[String], remove: &[String]) -> CollectionRecord {
    CollectionRecord {
        name: name.to_owned(),
        added: add.to_vec(),
        removed: remove.to_vec(),
        created: false,
        undone: false,
    }
}

/// Changes the members between the two records of the call. The flag: what was done is recorded.
fn recorded_change(
    services: &Services,
    tool: &str,
    name: &str,
    add: &[String],
    remove: &[String],
    create: bool,
) -> Result<(MemberChange, bool), Refusal> {
    let mut recording = Recording::begin(services, tool, Vec::new(), Some(collection_record(name, add, remove)))?;
    let done = match change(services, name, add, remove, create) {
        Ok(done) => done,
        Err(refusal) => {
            recording.discard();
            return Err(refusal);
        }
    };
    if let Some(record) = recording.entry.collection.as_mut() {
        record.added.clone_from(&done.added);
        record.removed.clone_from(&done.removed);
        record.created = done.created;
    }
    let recorded = recording.finish();
    Ok((done, recorded))
}

pub(super) fn add_to_collection(
    services: &Services,
    limits: &mut Limits,
    arguments: &Map<String, Value>,
) -> Result<ToolReply, Stop> {
    let file_system = services.file_system.as_ref();
    let access = Access::load(file_system, &services.paths);
    access.require_writes()?;
    require_unpackaged(services.packaged)?;
    let arguments: AddArguments = parse_arguments(
        arguments,
        "params.arguments takes name (text), paths and optionally create (true or false)",
    )?;
    let name = collection_name(&arguments.name)?;
    let paths = distinct(&arguments.paths)?;
    let guard = access.guard(file_system);
    let collections = load(services)?;
    let stored = match find(&guard, &collections, name, true) {
        (Some(stored), _) => Some(stored),
        (None, false) if arguments.create => Some(name),
        // Taken by a collection that does not exist here. That is said only to a call that would have created one and
        // has been counted, so that asking about names is neither free nor possible without a photo.
        (None, true) if arguments.create => None,
        (None, _) => return Err(missing().into()),
    };
    let photos = Photos::collect(services, &paths, |path| guard.photo(path));
    let shown = clean_text(stored.unwrap_or(name), COLLECTION_CHARS);
    if photos.groups.is_empty() {
        return Ok(ToolReply::Untried(
            json!({"name": shown, "created": false, "added": 0, "already_there": 0, "errors": photos.errors}),
        ));
    }
    limits.photo_writes(photos.groups.len())?;
    let Some(stored) = stored else {
        return Err(Refusal::new("name_taken", "Choose another name.").into());
    };
    let files = photos.files();
    let (done, recorded) = recorded_change(services, ADD_NAME, stored, &files, &[], arguments.create)?;
    let added = photos.count_in(&done.added);
    let mut reply = json!({
        "name": shown,
        "created": done.created,
        "added": added,
        "already_there": photos.groups.len().saturating_sub(added),
        "errors": photos.errors,
    });
    if !recorded {
        reply["warning"] = json!(UNRECORDED);
    }
    Ok(ToolReply::Json(reply))
}

pub(super) fn remove_from_collection(
    services: &Services,
    limits: &mut Limits,
    arguments: &Map<String, Value>,
) -> Result<ToolReply, Stop> {
    let file_system = services.file_system.as_ref();
    let access = Access::load(file_system, &services.paths);
    access.require_writes()?;
    require_unpackaged(services.packaged)?;
    let arguments: RemoveArguments = parse_arguments(arguments, "params.arguments takes name (text) and paths")?;
    let name = collection_name(&arguments.name)?;
    let paths = distinct(&arguments.paths)?;
    let guard = access.guard(file_system);
    let collections = load(services)?;
    let stored = find(&guard, &collections, name, false).0.ok_or_else(missing)?;
    let photos = Photos::collect(services, &paths, |path| guard.member(path));
    let shown = clean_text(stored, COLLECTION_CHARS);
    if photos.groups.is_empty() {
        return Ok(ToolReply::Untried(
            json!({"name": shown, "removed": 0, "not_there": 0, "errors": photos.errors}),
        ));
    }
    limits.photo_writes(photos.groups.len())?;
    let files = photos.files();
    let (done, recorded) = recorded_change(services, REMOVE_NAME, stored, &[], &files, false)?;
    let removed = photos.count_in(&done.removed);
    let mut reply = json!({
        "name": shown,
        "removed": removed,
        "not_there": photos.groups.len().saturating_sub(removed),
        "errors": photos.errors,
    });
    if !recorded {
        reply["warning"] = json!(UNRECORDED);
    }
    Ok(ToolReply::Json(reply))
}
