//! Rust-only, no C# counterpart (`docs/LIGHTROOM-PLAN.md`, L7): named sets of photos, kept by path in
//! `collections.json` (see [`json_store`](super::json_store) for the sharing and damage rules).
//!
//! A member is a full path. It follows a move, a rename and their undo ([`CollectionStore::follow`]); a member whose
//! file is recycled or missing is kept. Paths are compared OrdinalIgnoreCase.
//!
//! ```json
//! {"version": 1, "collections": [{"name": "Quick Collection", "members": ["D:\\photos\\1.jpg"]}]}
//! ```

use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use serde_json::{Map, Value};

use super::json_store::{JsonStore, StoreError};
use crate::abstractions::FileSystem;
use crate::file_actions::rename::PathKeyMap;
use crate::text::ignore_case_key;

const VERSION: u64 = 1;
const COLLECTIONS: &str = "collections";
const NAME: &str = "name";
const MEMBERS: &str = "members";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Collection {
    pub name: String,
    pub members: Vec<String>,
}

#[derive(Debug)]
pub struct CollectionStore {
    store: JsonStore,
}

/// A collection as it is in the file: what this build knows, and the object with what it does not.
struct Stored {
    collection: Collection,
    fields: Map<String, Value>,
}

/// `Damaged` for any shape this build does not write, so nothing of it is dropped by a rewrite.
fn parse(fields: &Map<String, Value>) -> Result<Vec<Stored>, StoreError> {
    let Some(list) = fields.get(COLLECTIONS) else {
        return Ok(Vec::new());
    };
    let list = list.as_array().ok_or(StoreError::Damaged)?;
    list.iter()
        .map(|item| {
            let fields = item.as_object()?.clone();
            let name = fields.get(NAME)?.as_str()?.to_owned();
            let members = fields
                .get(MEMBERS)?
                .as_array()?
                .iter()
                .map(|member| member.as_str().map(str::to_owned))
                .collect::<Option<Vec<_>>>()?;
            Some(Stored {
                collection: Collection { name, members },
                fields,
            })
        })
        .collect::<Option<Vec<_>>>()
        .ok_or(StoreError::Damaged)
}

fn put(fields: &mut Map<String, Value>, stored: Vec<Stored>) {
    let list = stored
        .into_iter()
        .map(|Stored { collection, mut fields }| {
            fields.insert(NAME.into(), collection.name.into());
            fields.insert(MEMBERS.into(), collection.members.into());
            Value::Object(fields)
        })
        .collect::<Vec<_>>();
    fields.insert(COLLECTIONS.into(), list.into());
}

impl CollectionStore {
    pub fn new(file_system: Arc<dyn FileSystem>, path: PathBuf) -> Self {
        Self {
            store: JsonStore::new(file_system, path, VERSION),
        }
    }

    #[must_use]
    pub fn with_lock_wait(mut self, wait: Duration) -> Self {
        self.store = self.store.with_lock_wait(wait);
        self
    }

    pub fn load(&self) -> Result<Vec<Collection>, StoreError> {
        let stored = parse(&self.store.read()?)?;
        Ok(stored.into_iter().map(|stored| stored.collection).collect())
    }

    /// Adds `paths` to the collection `name`, which is created when there is none. Names are compared ignoring case.
    pub fn add(&self, name: &str, paths: &[String]) -> Result<(), StoreError> {
        self.change(|stored| {
            let key = ignore_case_key(name);
            let found = stored
                .iter()
                .position(|item| ignore_case_key(&item.collection.name) == key);
            let created = found.is_none();
            let at = found.unwrap_or_else(|| {
                stored.push(Stored {
                    collection: Collection {
                        name: name.to_owned(),
                        members: Vec::new(),
                    },
                    fields: Map::new(),
                });
                stored.len() - 1
            });
            let Some(item) = stored.get_mut(at) else {
                return false;
            };
            let members = &mut item.collection.members;
            let mut present: HashSet<String> = members.iter().map(|member| ignore_case_key(member)).collect();
            let before = members.len();
            members.extend(
                paths
                    .iter()
                    .filter(|path| present.insert(ignore_case_key(path)))
                    .cloned(),
            );
            created || members.len() != before
        })
    }

    /// Takes `paths` out of the collection `name`; the collection stays.
    pub fn remove(&self, name: &str, paths: &[String]) -> Result<(), StoreError> {
        let gone: HashSet<String> = paths.iter().map(|path| ignore_case_key(path)).collect();
        let key = ignore_case_key(name);
        self.change(|stored| {
            let mut changed = false;
            for item in stored
                .iter_mut()
                .filter(|item| ignore_case_key(&item.collection.name) == key)
            {
                let before = item.collection.members.len();
                item.collection
                    .members
                    .retain(|member| !gone.contains(&ignore_case_key(member)));
                changed |= item.collection.members.len() != before;
            }
            changed
        })
    }

    /// Files went from the keys of `moves` to their values: every member follows. Nothing is created when there is no
    /// file yet, and nothing is written when no member is among them.
    pub fn follow(&self, moves: &PathKeyMap) -> Result<(), StoreError> {
        if moves.is_empty() || !self.store.exists() {
            return Ok(());
        }
        self.change(|stored| {
            let mut changed = false;
            for item in stored {
                let members = &mut item.collection.members;
                let mut followed = false;
                for member in members.iter_mut() {
                    if let Some(new) = moves.get(member)
                        && new != member
                    {
                        member.clone_from(new);
                        followed = true;
                    }
                }
                if followed {
                    // A missing member may already have had the new path.
                    let mut seen = HashSet::new();
                    members.retain(|member| seen.insert(ignore_case_key(member)));
                    changed = true;
                }
            }
            changed
        })
    }

    fn change(&self, change: impl FnOnce(&mut Vec<Stored>) -> bool) -> Result<(), StoreError> {
        self.store.update(|fields| {
            let mut stored = parse(fields)?;
            let changed = change(&mut stored);
            if changed {
                put(fields, stored);
            }
            Ok(changed)
        })
    }
}
