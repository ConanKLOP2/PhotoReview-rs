//! Rust-only (no C# counterpart): the stored stacks of photos, kept by full path in `stacks.json` (see
//! [`json_store`](super::json_store) for the sharing and damage rules). Never written to a photo or a sidecar.
//!
//! The first member of a stack is its top. A stack is made of photos of one folder; a member that is moved, renamed or
//! recycled afterwards stays in its stack ([`StackStore::follow`]), so that an Undo restores the stack, and what shows
//! stacks skips the members that are not there. A photo is in one stack at most. Paths are compared
//! OrdinalIgnoreCase.
//!
//! ```json
//! {"version": 1, "stacks": [{"members": ["D:\\photos\\1.jpg", "D:\\photos\\2.jpg"], "collapsed": true}]}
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
use crate::text::dotnet_path::get_directory_name;
use crate::text::ignore_case_key;

const VERSION: u64 = 1;
const STACKS: &str = "stacks";
const MEMBERS: &str = "members";
const COLLAPSED: &str = "collapsed";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Stack {
    /// Full paths; the first is the top.
    pub members: Vec<String>,
    pub collapsed: bool,
}

#[derive(Debug)]
pub struct StackStore {
    store: JsonStore,
}

/// A stack as it is in the file: what this build knows, and the object with what it does not.
struct Stored {
    stack: Stack,
    fields: Map<String, Value>,
}

/// `Damaged` for any shape this build does not write, so nothing of it is dropped by a rewrite.
fn parse(fields: &Map<String, Value>) -> Result<Vec<Stored>, StoreError> {
    let Some(list) = fields.get(STACKS) else {
        return Ok(Vec::new());
    };
    let list = list.as_array().ok_or(StoreError::Damaged)?;
    list.iter()
        .map(|item| {
            let object = item.as_object()?;
            let members = object
                .get(MEMBERS)?
                .as_array()?
                .iter()
                .map(|member| member.as_str().map(str::to_owned))
                .collect::<Option<Vec<_>>>()?;
            let collapsed = object.get(COLLAPSED)?.as_bool()?;
            // Without the members, which `put` writes from the stack: no second copy of a long list.
            let fields = object
                .iter()
                .filter(|(key, _)| *key != MEMBERS)
                .map(|(key, value)| (key.clone(), value.clone()))
                .collect();
            Some(Stored {
                stack: Stack { members, collapsed },
                fields,
            })
        })
        .collect::<Option<Vec<_>>>()
        .ok_or(StoreError::Damaged)
}

fn put(fields: &mut Map<String, Value>, stored: Vec<Stored>) {
    let list = stored
        .into_iter()
        .map(|Stored { stack, mut fields }| {
            fields.insert(MEMBERS.into(), stack.members.into());
            fields.insert(COLLAPSED.into(), stack.collapsed.into());
            Value::Object(fields)
        })
        .collect::<Vec<_>>();
    fields.insert(STACKS.into(), list.into());
}

fn keys(paths: &[String]) -> HashSet<String> {
    paths.iter().map(|path| ignore_case_key(path)).collect()
}

fn folder_key(path: &str) -> String {
    ignore_case_key(&get_directory_name(path).unwrap_or_default())
}

fn holds_any(stack: &Stack, wanted: &HashSet<String>) -> bool {
    stack
        .members
        .iter()
        .any(|member| wanted.contains(&ignore_case_key(member)))
}

/// One photo is no stack.
fn drop_small(stored: &mut Vec<Stored>) {
    stored.retain(|item| item.stack.members.len() >= 2);
}

/// Makes a stack of `paths`, in their order, taking them out of their old stacks. `false`, with nothing changed, for
/// fewer than two photos or photos of more than one folder.
fn make(stored: &mut Vec<Stored>, paths: &[String], collapsed: bool) -> bool {
    let mut taken = HashSet::new();
    let members: Vec<String> = paths
        .iter()
        .filter(|path| taken.insert(ignore_case_key(path)))
        .cloned()
        .collect();
    let folder = members.first().map(|first| folder_key(first));
    if members.len() < 2 || members.iter().any(|member| Some(folder_key(member)) != folder) {
        return false;
    }
    for item in stored.iter_mut() {
        item.stack
            .members
            .retain(|member| !taken.contains(&ignore_case_key(member)));
    }
    drop_small(stored);
    stored.push(Stored {
        stack: Stack { members, collapsed },
        fields: Map::new(),
    });
    true
}

/// Moves every member of `moves` to its new path. `false` when none of them is a member.
fn follow_members(stored: &mut Vec<Stored>, moves: &PathKeyMap) -> bool {
    let arrived: HashSet<String> = stored
        .iter()
        .flat_map(|item| &item.stack.members)
        .filter_map(|member| moves.get(member).filter(|new| *new != member))
        .map(|new| ignore_case_key(new))
        .collect();
    if arrived.is_empty() {
        return false;
    }
    for item in stored.iter_mut() {
        item.stack.members.retain_mut(|member| match moves.get(member) {
            Some(new) if new != member => {
                member.clone_from(new);
                true
            }
            // What was recorded at a path a member arrived at is a file that is gone.
            _ => !arrived.contains(&ignore_case_key(member)),
        });
    }
    drop_small(stored);
    true
}

/// Sets `collapsed` on the stacks `which` names. Whether one of them changed.
fn collapse(stored: &mut [Stored], collapsed: bool, which: impl Fn(&Stack) -> bool) -> bool {
    let mut changed = false;
    for item in stored {
        if item.stack.collapsed != collapsed && which(&item.stack) {
            item.stack.collapsed = collapsed;
            changed = true;
        }
    }
    changed
}

/// For a restore of a backup: a stack that shares no photo with one here is added as it is; one that shares photos with
/// one stack gives that stack its other photos, below the ones it has. One that shares photos with several is a
/// conflict and changes nothing.
pub(crate) fn merge_backup(
    fields: &mut Map<String, Value>,
    incoming: &Map<String, Value>,
    map: &dyn Fn(&str) -> String,
) -> Result<StoreMerge, StoreError> {
    let theirs = parse(incoming)?;
    let mut ours = parse(fields)?;
    let mut merge = StoreMerge::default();
    for Stored {
        mut stack,
        fields: unknown,
    } in theirs
    {
        let mut seen = HashSet::new();
        stack.members = stack
            .members
            .iter()
            .map(|member| map(member))
            .filter(|member| seen.insert(ignore_case_key(member)))
            .collect();
        if stack.members.len() < 2 {
            continue;
        }
        let shared: Vec<usize> = ours
            .iter()
            .enumerate()
            .filter(|(_, item)| holds_any(&item.stack, &seen))
            .map(|(at, _)| at)
            .collect();
        match shared.as_slice() {
            [] => {
                ours.push(Stored { stack, fields: unknown });
                merge.added += 1;
            }
            &[at] => {
                if let Some(item) = ours.get_mut(at) {
                    let present = keys(&item.stack.members);
                    for member in stack.members {
                        if !present.contains(&ignore_case_key(&member)) {
                            item.stack.members.push(member);
                            merge.added += 1;
                        }
                    }
                }
            }
            _ => merge.conflicts.extend(stack.members.first().cloned()),
        }
    }
    if merge.added > 0 {
        put(fields, ours);
    }
    Ok(merge)
}

impl StackStore {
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

    /// Whether there can be any stack; takes no lock and creates nothing.
    pub fn may_exist(&self) -> bool {
        self.store.exists()
    }

    /// Every stack, in file order. Without a file there is none, and nothing is created.
    pub fn load(&self) -> Result<Vec<Stack>, StoreError> {
        if !self.may_exist() {
            return Ok(Vec::new());
        }
        let stored = parse(&self.store.read()?)?;
        Ok(stored.into_iter().map(|item| item.stack).collect())
    }

    /// Stacks `paths`, the first on top; they leave their old stacks. `false`, with nothing written, for fewer than two
    /// photos or photos of more than one folder.
    pub fn group(&self, paths: &[String], collapsed: bool) -> Result<bool, StoreError> {
        let mut made = false;
        self.change(|stored| {
            made = make(stored, paths, collapsed);
            made
        })?;
        Ok(made)
    }

    /// [`Self::group`] for many stacks in one write, all collapsed. How many were made.
    pub fn group_many(&self, groups: &[Vec<String>]) -> Result<usize, StoreError> {
        let mut made = 0;
        self.change(|stored| {
            for paths in groups {
                if make(stored, paths, true) {
                    made += 1;
                }
            }
            made > 0
        })?;
        Ok(made)
    }

    /// Drops the whole stacks that any of `paths` is in (never a photo).
    pub fn unstack(&self, paths: &[String]) -> Result<(), StoreError> {
        let wanted = keys(paths);
        self.change_existing(|stored| {
            let before = stored.len();
            stored.retain(|item| !holds_any(&item.stack, &wanted));
            stored.len() != before
        })
    }

    /// Puts `path` on top of its stack.
    pub fn set_top(&self, path: &str) -> Result<(), StoreError> {
        let key = ignore_case_key(path);
        self.change_existing(|stored| {
            for item in stored {
                let members = &mut item.stack.members;
                if let Some(at) = members.iter().position(|member| ignore_case_key(member) == key) {
                    let top = members.remove(at);
                    members.insert(0, top);
                    return at != 0;
                }
            }
            false
        })
    }

    /// Collapses or expands the stacks that any of `paths` is in.
    pub fn set_collapsed(&self, paths: &[String], collapsed: bool) -> Result<(), StoreError> {
        let wanted = keys(paths);
        self.change_existing(|stored| collapse(stored, collapsed, |stack| holds_any(stack, &wanted)))
    }

    /// Collapses or expands every stack whose top is in one of `folders`.
    pub fn set_all_collapsed(&self, folders: &[String], collapsed: bool) -> Result<(), StoreError> {
        let wanted = keys(folders);
        self.change_existing(|stored| {
            collapse(stored, collapsed, |stack| {
                stack
                    .members
                    .first()
                    .is_some_and(|top| wanted.contains(&folder_key(top)))
            })
        })
    }

    /// Files went from the keys of `moves` to their values: every member follows. Nothing is created when there is no
    /// file yet, and nothing is written when no member is among them.
    pub fn follow(&self, moves: &PathKeyMap) -> Result<(), StoreError> {
        if moves.is_empty() {
            return Ok(());
        }
        self.change_existing(|stored| follow_members(stored, moves))
    }

    /// [`Self::change`] for what cannot make a stack: without a file nothing is locked or created.
    fn change_existing(&self, change: impl FnOnce(&mut Vec<Stored>) -> bool) -> Result<(), StoreError> {
        if !self.may_exist() {
            return Ok(());
        }
        self.change(change)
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

#[cfg(test)]
mod tests {
    use std::fs;

    use pr_test_support::TempRoot;

    use super::*;
    use crate::io::physical::PhysicalFileSystem;

    struct Fixture {
        _root: TempRoot,
        file: PathBuf,
    }

    impl Fixture {
        fn new() -> Self {
            let root = TempRoot::new("stacks");
            let file = root.path().join("data").join("stacks.json");
            Self { _root: root, file }
        }

        fn store(&self) -> StackStore {
            StackStore::new(Arc::new(PhysicalFileSystem), self.file.clone())
        }

        fn text(&self) -> String {
            fs::read_to_string(&self.file).expect("stacks.json")
        }

        fn put(&self, content: &[u8]) {
            fs::create_dir_all(self.file.parent().expect("folder")).expect("folder");
            fs::write(&self.file, content).expect("write");
        }
    }

    fn paths(list: &[&str]) -> Vec<String> {
        list.iter().map(|path| (*path).to_owned()).collect()
    }

    fn moves(list: &[(&str, &str)]) -> PathKeyMap {
        list.iter()
            .map(|(old, new)| ((*old).to_owned(), (*new).to_owned()))
            .collect()
    }

    fn members(store: &StackStore) -> Vec<Vec<String>> {
        store
            .load()
            .expect("load")
            .into_iter()
            .map(|stack| stack.members)
            .collect()
    }

    const A: &str = r"C:\p\a.jpg";
    const B: &str = r"C:\p\b.jpg";
    const C: &str = r"C:\p\c.jpg";
    const D: &str = r"C:\p\d.jpg";
    const E: &str = r"C:\p\e.jpg";

    #[test]
    fn without_a_file_nothing_is_read_written_or_created() {
        let f = Fixture::new();
        let store = f.store();
        assert!(!store.may_exist());
        assert!(store.load().expect("load").is_empty());
        store.unstack(&paths(&[A])).expect("unstack");
        store.set_top(A).expect("top");
        store.set_collapsed(&paths(&[A]), true).expect("collapsed");
        store.set_all_collapsed(&paths(&[r"C:\p"]), true).expect("all");
        store.follow(&moves(&[(A, B)])).expect("follow");
        assert!(!f.file.parent().expect("folder").exists());
    }

    #[test]
    fn a_stack_is_stored_in_the_given_order() {
        let f = Fixture::new();
        assert!(f.store().group(&paths(&[B, A, C]), true).expect("group"));

        let stacks = f.store().load().expect("load");

        assert_eq!(
            stacks,
            [Stack {
                members: paths(&[B, A, C]),
                collapsed: true,
            }]
        );
        assert!(f.store().may_exist());
    }

    #[test]
    fn a_stack_needs_two_photos_of_one_folder() {
        let f = Fixture::new();
        let store = f.store();
        store.group(&paths(&[A, B]), false).expect("group");
        let before = f.text();

        for refused in [
            paths(&[]),
            paths(&[A]),
            paths(&[A, r"c:\P\A.JPG"]),
            paths(&[A, r"C:\q\c.jpg"]),
        ] {
            assert!(!store.group(&refused, false).expect("group"), "{refused:?}");
        }

        assert_eq!(f.text(), before);
    }

    #[test]
    fn members_leave_their_old_stack_and_a_stack_of_one_is_dropped() {
        let f = Fixture::new();
        let store = f.store();
        store.group(&paths(&[A, B, C]), false).expect("first");
        store.group(&paths(&[D, E]), false).expect("second");

        store.group(&paths(&[r"c:\P\E.JPG", B]), false).expect("third");

        assert_eq!(members(&store), [paths(&[A, C]), paths(&[r"c:\P\E.JPG", B])]);
    }

    #[test]
    fn many_stacks_are_made_collapsed_and_the_refused_ones_are_skipped() {
        let f = Fixture::new();
        let store = f.store();

        let made = store
            .group_many(&[paths(&[A, B]), paths(&[C]), paths(&[D, E])])
            .expect("group");

        assert_eq!(made, 2);
        let stacks = store.load().expect("load");
        assert!(stacks.iter().all(|stack| stack.collapsed));
        assert_eq!(members(&store), [paths(&[A, B]), paths(&[D, E])]);
    }

    #[test]
    fn unstack_drops_the_whole_stacks_of_the_photos() {
        let f = Fixture::new();
        let store = f.store();
        store.group(&paths(&[A, B, C]), false).expect("first");
        store.group(&paths(&[D, E]), false).expect("second");

        store.unstack(&paths(&[r"C:\P\B.jpg"])).expect("unstack");

        assert_eq!(members(&store), [paths(&[D, E])]);
    }

    #[test]
    fn the_top_and_the_collapsed_state_are_changed() {
        let f = Fixture::new();
        let store = f.store();
        store.group(&paths(&[A, B, C]), false).expect("first");
        store
            .group(&paths(&[r"C:\q\1.jpg", r"C:\q\2.jpg"]), false)
            .expect("second");
        let collapsed = |store: &StackStore| -> Vec<bool> {
            store
                .load()
                .expect("load")
                .iter()
                .map(|stack| stack.collapsed)
                .collect()
        };

        store.set_top(r"C:\P\C.JPG").expect("top");
        assert_eq!(members(&store)[0], paths(&[C, A, B]));
        store.set_collapsed(&paths(&[B]), true).expect("collapse");
        assert_eq!(collapsed(&store), [true, false]);
        store.set_all_collapsed(&paths(&[r"c:\Q"]), true).expect("folder");
        assert_eq!(collapsed(&store), [true, true]);
        store.set_all_collapsed(&paths(&[r"C:\p"]), false).expect("folder");
        assert_eq!(collapsed(&store), [false, true]);
        let before = f.text();
        store.set_top(C).expect("already");
        store.set_top(D).expect("no member");
        store.set_collapsed(&paths(&[D]), true).expect("no member");
        assert_eq!(f.text(), before);
    }

    #[test]
    fn members_follow_a_swap_a_change_of_case_and_a_move_of_part_and_back() {
        let f = Fixture::new();
        let store = f.store();
        store.group(&paths(&[A, B, C]), true).expect("group");

        store.follow(&moves(&[(A, B), (B, A)])).expect("swap");
        assert_eq!(members(&store), [paths(&[B, A, C])]);

        store.follow(&moves(&[(C, r"C:\p\C.jpg")])).expect("case");
        assert_eq!(members(&store), [paths(&[B, A, r"C:\p\C.jpg"])]);

        let away = r"C:\p\Sorted\a.jpg";
        store.follow(&moves(&[(A, away)])).expect("move");
        assert_eq!(members(&store), [paths(&[B, away, r"C:\p\C.jpg"])]);
        store.follow(&moves(&[(away, A)])).expect("undo");
        assert_eq!(members(&store), [paths(&[B, A, r"C:\p\C.jpg"])]);
    }

    #[test]
    fn a_member_that_arrives_replaces_the_entry_of_a_file_that_is_gone() {
        let f = Fixture::new();
        let store = f.store();
        store.group(&paths(&[A, B]), false).expect("first");
        store.group(&paths(&[C, D, E]), false).expect("second");

        store.follow(&moves(&[(C, B)])).expect("onto a recycled member");

        assert_eq!(members(&store), [paths(&[B, D, E])]);
    }

    #[test]
    fn following_no_member_rewrites_nothing() {
        let f = Fixture::new();
        f.put(br#"{"version":1,"stacks":[{"members":["C:\\p\\a.jpg","C:\\p\\b.jpg"],"collapsed":false}]}"#);
        let before = f.text();

        f.store().follow(&moves(&[(C, D)])).expect("follow");
        f.store().follow(&moves(&[(A, A)])).expect("same");

        assert_eq!(f.text(), before);
    }

    #[test]
    fn unknown_fields_are_kept() {
        let f = Fixture::new();
        f.put(br#"{"version":1,"later":7,"stacks":[{"members":["C:\\p\\a.jpg","C:\\p\\b.jpg"],"collapsed":false,"note":"x"}]}"#);

        f.store().follow(&moves(&[(A, C)])).expect("follow");

        let value: Value = serde_json::from_str(&f.text()).expect("json");
        assert_eq!(value["later"], 7);
        assert_eq!(value["stacks"][0]["note"], "x");
        assert_eq!(value["stacks"][0]["members"], serde_json::json!([C, B]));
    }

    #[test]
    fn a_damaged_or_newer_file_is_left_as_it_is() {
        for content in [
            &b"x"[..],
            br#"{"version":1,"stacks":{}}"#,
            br#"{"version":1,"stacks":[1]}"#,
            br#"{"version":1,"stacks":[{"members":[1],"collapsed":true}]}"#,
            br#"{"version":1,"stacks":[{"members":[]}]}"#,
            br#"{"version":1,"stacks":[{"collapsed":true}]}"#,
            br#"{"version":2,"stacks":[]}"#,
        ] {
            let f = Fixture::new();
            f.put(content);
            let store = f.store();
            assert!(store.load().is_err(), "{content:?}");
            assert!(store.group(&paths(&[A, B]), false).is_err(), "{content:?}");
            assert!(store.follow(&moves(&[(A, B)])).is_err(), "{content:?}");
            assert_eq!(fs::read(&f.file).expect("read"), content);
        }
    }

    #[test]
    fn a_lock_that_cannot_be_taken_is_an_error_and_writes_nothing() {
        let f = Fixture::new();
        f.store().group(&paths(&[A, B]), false).expect("group");
        let before = f.text();
        let mut lock = f.file.clone().into_os_string();
        lock.push(".lock");
        let lock = PathBuf::from(lock);
        fs::remove_file(&lock).expect("lock file");
        fs::create_dir(&lock).expect("block the lock");

        assert!(f.store().follow(&moves(&[(A, C)])).is_err());

        assert_eq!(f.text(), before);
    }
}
