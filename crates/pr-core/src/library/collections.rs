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
use crate::output::app_backup::StoreMerge;
use crate::text::ignore_case_key;

/// The collection the `B` key toggles (L8). This is the name in the file: it is not translated.
pub const QUICK_COLLECTION: &str = "Quick Collection";

const VERSION: u64 = 1;
const COLLECTIONS: &str = "collections";
const NAME: &str = "name";
const MEMBERS: &str = "members";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Collection {
    pub name: String,
    pub members: Vec<String>,
}

/// What one [`CollectionStore::change_members`] did.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MemberChange {
    /// This call made the collection.
    pub created: bool,
    pub added: Vec<String>,
    /// The members taken out, spelled as they were stored.
    pub removed: Vec<String>,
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
            let object = item.as_object()?;
            let name = object.get(NAME)?.as_str()?.to_owned();
            let members = object
                .get(MEMBERS)?
                .as_array()?
                .iter()
                .map(|member| member.as_str().map(str::to_owned))
                .collect::<Option<Vec<_>>>()?;
            // Without the members, which `put` writes from the collection: no second copy of a long list.
            let fields = object
                .iter()
                .filter(|(key, _)| *key != MEMBERS)
                .map(|(key, value)| (key.clone(), value.clone()))
                .collect();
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

/// Adds `paths` to the collection `name`, which is created when there is none. The paths that became members;
/// `None` when nothing changed (a collection created from no paths is a change).
fn insert(stored: &mut Vec<Stored>, name: &str, paths: &[String]) -> Option<Vec<String>> {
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
    let item = stored.get_mut(at)?;
    let members = &mut item.collection.members;
    let mut present: HashSet<String> = members.iter().map(|member| ignore_case_key(member)).collect();
    let added: Vec<String> = paths
        .iter()
        .filter(|path| present.insert(ignore_case_key(path)))
        .cloned()
        .collect();
    members.extend_from_slice(&added);
    (created || !added.is_empty()).then_some(added)
}

/// Whether a `B`-like change of `name` may write: the collection is there, or it is the [`QUICK_COLLECTION`].
fn is_writable(stored: &[Stored], name: &str) -> bool {
    let key = ignore_case_key(name);
    key == ignore_case_key(QUICK_COLLECTION) || stored.iter().any(|item| ignore_case_key(&item.collection.name) == key)
}

/// Takes `paths` out of every collection called `name`. The members that went, as they were stored.
fn take_out(stored: &mut [Stored], name: &str, paths: &[String]) -> Vec<String> {
    let gone: HashSet<String> = paths.iter().map(|path| ignore_case_key(path)).collect();
    let key = ignore_case_key(name);
    let mut taken = Vec::new();
    for item in stored
        .iter_mut()
        .filter(|item| ignore_case_key(&item.collection.name) == key)
    {
        item.collection.members.retain(|member| {
            let keep = !gone.contains(&ignore_case_key(member));
            if !keep {
                taken.push(member.clone());
            }
            keep
        });
    }
    taken
}

/// For a restore of a backup: the collections and members of `incoming` that `fields` lacks are added, member paths
/// mapped by `map`. Nothing is removed or reordered.
pub(crate) fn merge_backup(
    fields: &mut Map<String, Value>,
    incoming: &Map<String, Value>,
    map: &dyn Fn(&str) -> String,
) -> Result<StoreMerge, StoreError> {
    let theirs = parse(incoming)?;
    let mut ours = parse(fields)?;
    let mut merge = StoreMerge::default();
    for Stored {
        collection,
        fields: unknown,
    } in theirs
    {
        let members: Vec<String> = collection.members.iter().map(|member| map(member)).collect();
        let before = ours.len();
        let Some(added) = insert(&mut ours, &collection.name, &members) else {
            continue;
        };
        merge.added += added.len();
        if ours.len() > before {
            merge.added += 1;
            if let Some(new) = ours.last_mut() {
                new.fields = unknown;
            }
        }
    }
    if merge.added > 0 {
        put(fields, ours);
    }
    Ok(merge)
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

    /// The file itself, for the backup.
    pub(crate) fn json(&self) -> &JsonStore {
        &self.store
    }

    /// Every collection, in file order. Without a file there is none, and nothing is created (no lock file either).
    pub fn load(&self) -> Result<Vec<Collection>, StoreError> {
        if !self.store.exists() {
            return Ok(Vec::new());
        }
        let stored = parse(&self.store.read()?)?;
        Ok(stored.into_iter().map(|stored| stored.collection).collect())
    }

    /// Adds `paths` to the collection `name`, which is created when there is none. Names are compared ignoring case.
    pub fn add(&self, name: &str, paths: &[String]) -> Result<(), StoreError> {
        self.change(|stored| insert(stored, name, paths).is_some())
    }

    /// Adds `paths` to the collection `name` and returns those that were not members yet, so that
    /// [`remove`](Self::remove) of them takes back exactly this addition. `None`: there is no collection `name` and
    /// nothing is written; as with [`toggle`](Self::toggle), only the [`QUICK_COLLECTION`] is made when missing.
    pub fn add_new(&self, name: &str, paths: &[String]) -> Result<Option<Vec<String>>, StoreError> {
        let mut added = None;
        self.change(|stored| {
            if !is_writable(stored, name) {
                return false;
            }
            let new = insert(stored, name, paths);
            let changed = new.is_some();
            added = Some(new.unwrap_or_default());
            changed
        })?;
        Ok(added)
    }

    /// Takes `paths` out of the collection `name`; the collection stays.
    pub fn remove(&self, name: &str, paths: &[String]) -> Result<(), StoreError> {
        self.change(|stored| !take_out(stored, name, paths).is_empty())
    }

    /// One photo's files in one locked step: when any of `paths` is in the collection `name` they are all taken out
    /// (`Some(false)`), else they are all added (`Some(true)`). `None`: there is no collection `name` (another window
    /// deleted or renamed it) and nothing is written; only the [`QUICK_COLLECTION`] is made by a toggle.
    pub fn toggle(&self, name: &str, paths: &[String]) -> Result<Option<bool>, StoreError> {
        let mut added = None;
        self.change(|stored| {
            if !is_writable(stored, name) {
                return false;
            }
            if !take_out(stored, name, paths).is_empty() {
                added = Some(false);
                return true;
            }
            added = Some(true);
            insert(stored, name, paths).is_some()
        })?;
        Ok(added)
    }

    /// Takes `remove` out of the collection `name`, then adds `add`, in one locked step that tells what it did.
    /// `create`: make the collection when there is none. `None`: there is none and `create` is false; nothing is
    /// written, for the [`QUICK_COLLECTION`] too.
    pub fn change_members(
        &self,
        name: &str,
        add: &[String],
        remove: &[String],
        create: bool,
    ) -> Result<Option<MemberChange>, StoreError> {
        let key = ignore_case_key(name);
        let mut done = None;
        self.change(|stored| {
            let created = !stored.iter().any(|item| ignore_case_key(&item.collection.name) == key);
            if created && !create {
                return false;
            }
            let removed = take_out(stored, name, remove);
            // `None` from `insert`: the collection was there and got no new member.
            let added = insert(stored, name, add);
            let changed = added.is_some() || !removed.is_empty();
            done = Some(MemberChange {
                created,
                added: added.unwrap_or_default(),
                removed,
            });
            changed
        })?;
        Ok(done)
    }

    /// A new, empty collection. `false`: the name is taken (ignoring case).
    pub fn create(&self, name: &str) -> Result<bool, StoreError> {
        let key = ignore_case_key(name);
        let mut created = false;
        self.change(|stored| {
            created = !stored.iter().any(|item| ignore_case_key(&item.collection.name) == key);
            created && insert(stored, name, &[]).is_some()
        })?;
        Ok(created)
    }

    /// `false`: there is no `from`, or `to` names another collection. A change of case only is a rename.
    pub fn rename(&self, from: &str, to: &str) -> Result<bool, StoreError> {
        let (from_key, to_key) = (ignore_case_key(from), ignore_case_key(to));
        let mut renamed = false;
        self.change(|stored| {
            let Some(at) = stored
                .iter()
                .position(|item| ignore_case_key(&item.collection.name) == from_key)
            else {
                return false;
            };
            let taken = stored
                .iter()
                .enumerate()
                .any(|(other, item)| other != at && ignore_case_key(&item.collection.name) == to_key);
            let Some(item) = stored.get_mut(at).filter(|_| !taken) else {
                return false;
            };
            renamed = true;
            let changed = item.collection.name != to;
            to.clone_into(&mut item.collection.name);
            changed
        })?;
        Ok(renamed)
    }

    /// Removes the collection (never a photo). `false`: there was none.
    pub fn delete(&self, name: &str) -> Result<bool, StoreError> {
        let key = ignore_case_key(name);
        let mut deleted = false;
        self.change(|stored| {
            let before = stored.len();
            stored.retain(|item| ignore_case_key(&item.collection.name) != key);
            deleted = stored.len() != before;
            deleted
        })?;
        Ok(deleted)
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
