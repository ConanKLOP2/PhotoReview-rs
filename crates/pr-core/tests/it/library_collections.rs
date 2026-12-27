//! The collection store (`docs/LIGHTROOM-PLAN.md`, L7) on real files under a `TempRoot`. Rust-only, no C# counterpart.

use std::fs;
use std::path::PathBuf;
use std::sync::Arc;
use std::thread;
use std::time::Duration;

use pr_core::file_actions::rename::PathKeyMap;
use pr_core::io::physical::PhysicalFileSystem;
use pr_core::library::collections::{Collection, CollectionStore, MemberChange, QUICK_COLLECTION};
use pr_core::library::json_store::StoreError;
use pr_test_support::TempRoot;

struct Fixture {
    _root: TempRoot,
    file: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        let root = TempRoot::new("collections");
        let file = root.path().join("data").join("collections.json");
        Self { _root: root, file }
    }

    fn store(&self) -> CollectionStore {
        CollectionStore::new(Arc::new(PhysicalFileSystem), self.file.clone())
    }

    fn text(&self) -> String {
        fs::read_to_string(&self.file).expect("collections.json")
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

fn members(store: &CollectionStore) -> Vec<String> {
    store
        .load()
        .expect("load")
        .into_iter()
        .flat_map(|c| c.members)
        .collect()
}

#[test]
fn two_instances_writing_in_turn_lose_nothing() {
    let f = Fixture::new();
    let (first, second) = (f.store(), f.store());
    first.add("Quick Collection", &paths(&[r"C:\p\1.jpg"])).expect("add");
    second.add("Trip", &paths(&[r"C:\q\2.jpg"])).expect("add");
    first
        .add("quick collection", &paths(&[r"C:\p\3.jpg", r"c:\P\1.JPG"]))
        .expect("add");
    second
        .follow(&moves(&[(r"C:\p\1.jpg", r"C:\p\Sorted\1.jpg")]))
        .expect("follow");
    first.remove("Trip", &paths(&[r"C:\Q\2.jpg"])).expect("remove");

    assert_eq!(
        second.load().expect("load"),
        [
            Collection {
                name: "Quick Collection".to_owned(),
                members: paths(&[r"C:\p\Sorted\1.jpg", r"C:\p\3.jpg"]),
            },
            Collection {
                name: "Trip".to_owned(),
                members: Vec::new(),
            },
        ]
    );
}

#[test]
fn instances_writing_at_once_lose_nothing() {
    let f = Fixture::new();
    thread::scope(|scope| {
        for window in 0..4 {
            let store = f.store().with_lock_wait(Duration::from_secs(60));
            scope.spawn(move || {
                for photo in 0..10 {
                    store.add("all", &[format!(r"C:\{window}\{photo}.jpg")]).expect("add");
                }
            });
        }
    });
    assert_eq!(members(&f.store()).len(), 40);
}

#[test]
fn a_held_lock_is_reported_and_nothing_is_written() {
    use std::os::windows::fs::OpenOptionsExt;

    let f = Fixture::new();
    f.store().add("a", &paths(&[r"C:\1.jpg"])).expect("add");
    let before = f.text();
    let mut lock = f.file.clone().into_os_string();
    lock.push(".lock");
    let held = fs::OpenOptions::new()
        .write(true)
        .share_mode(0)
        .open(&lock)
        .expect("lock");

    let store = f.store().with_lock_wait(Duration::ZERO);
    assert!(matches!(store.add("a", &paths(&[r"C:\2.jpg"])), Err(StoreError::Busy)));
    assert!(matches!(
        store.add_new("a", &paths(&[r"C:\2.jpg"])),
        Err(StoreError::Busy)
    ));
    assert!(matches!(store.load(), Err(StoreError::Busy)));
    drop(held);

    assert_eq!(f.text(), before);
    store.add("a", &paths(&[r"C:\2.jpg"])).expect("free again");
}

#[test]
fn a_damaged_file_is_never_overwritten() {
    for content in [
        &b"not json"[..],
        b"[]",
        b"{}",
        br#"{"version":"1"}"#,
        br#"{"version":1,"collections":{}}"#,
        br#"{"version":1,"collections":[{"name":"a","members":[1]}]}"#,
        br#"{"version":1,"collections":[{"members":[]}]}"#,
        br#"{"version":1,"collections":[1]}"#,
        br#"{"version":1,"collections":[{"name":1,"members":[]}]}"#,
        br#"{"version":1,"collections":[{"name":"a"}]}"#,
        br#"{"version":1,"collections":[{"name":"a","members":{}}]}"#,
        br#"{"version":1,"collections":[{"name":"a","members":["C:\\1.jpg",null]}]}"#,
        b"{\"version\":1,\"collections\":[{\"name\":\"a\",\"members\":[\"C:\\\\\xff.jpg\"]}]}",
    ] {
        let f = Fixture::new();
        f.put(content);
        let store = f.store();
        assert!(matches!(store.load(), Err(StoreError::Damaged)), "{content:?}");
        assert!(matches!(
            store.add("a", &paths(&[r"C:\1.jpg"])),
            Err(StoreError::Damaged)
        ));
        assert!(matches!(
            store.follow(&moves(&[(r"C:\1.jpg", r"C:\2.jpg")])),
            Err(StoreError::Damaged)
        ));
        assert_eq!(fs::read(&f.file).expect("read"), content);
    }
}

#[test]
fn a_file_of_a_newer_version_is_read_only() {
    let f = Fixture::new();
    let content = br#"{"version":2,"collections":[{"name":"a","members":["C:\\1.jpg"]}]}"#;
    f.put(content);
    let store = f.store();
    assert!(matches!(store.load(), Err(StoreError::Newer)));
    assert!(matches!(store.add("a", &paths(&[r"C:\2.jpg"])), Err(StoreError::Newer)));
    assert!(matches!(
        store.follow(&moves(&[(r"C:\1.jpg", r"C:\2.jpg")])),
        Err(StoreError::Newer)
    ));
    assert_eq!(fs::read(&f.file).expect("read"), content);
}

#[test]
fn unknown_fields_are_kept() {
    let f = Fixture::new();
    f.put(b"\xEF\xBB\xBF{\"version\":1,\"extra\":7,\"collections\":[{\"name\":\"a\",\"colour\":\"red\",\"members\":[\"C:\\\\1.jpg\"]}]}");
    f.store().follow(&moves(&[(r"C:\1.jpg", r"C:\2.jpg")])).expect("follow");

    let value: serde_json::Value = serde_json::from_str(&f.text()).expect("json");
    assert_eq!(value["extra"], 7);
    assert_eq!(value["collections"][0]["colour"], "red");
    assert_eq!(value["collections"][0]["members"], serde_json::json!([r"C:\2.jpg"]));
}

#[test]
fn a_followed_member_rewrites_the_file_with_every_unknown_field() {
    let f = Fixture::new();
    f.put(br#"{"version":1,"later":{"b":[1,true,null],"a":"x"},"collections":[{"name":"a","colour":"red","members":["C:\\1.jpg"],"sort":{"by":"date"}},{"name":"b","members":[],"note":""}]}"#);

    f.store().follow(&moves(&[(r"C:\1.jpg", r"C:\2.jpg")])).expect("follow");

    let expected = r#"{
  "collections": [
    {
      "colour": "red",
      "members": [
        "C:\\2.jpg"
      ],
      "name": "a",
      "sort": {
        "by": "date"
      }
    },
    {
      "members": [],
      "name": "b",
      "note": ""
    }
  ],
  "later": {
    "a": "x",
    "b": [
      1,
      true,
      null
    ]
  },
  "version": 1
}"#;
    assert_eq!(f.text(), expected);
}

#[test]
fn a_failed_write_is_reported_and_the_file_stays() {
    let f = Fixture::new();
    f.store().add("a", &paths(&[r"C:\1.jpg"])).expect("add");
    let before = f.text();
    let mut permissions = fs::metadata(&f.file).expect("metadata").permissions();
    permissions.set_readonly(true);
    fs::set_permissions(&f.file, permissions.clone()).expect("read-only");

    let result = f.store().follow(&moves(&[(r"C:\1.jpg", r"C:\2.jpg")]));

    assert!(matches!(result, Err(StoreError::Io(_))), "{result:?}");
    assert_eq!(f.text(), before);
    // Writable again so that the temp folder can be removed.
    #[allow(clippy::permissions_set_readonly_false)] // Windows only: clears the read-only attribute set above.
    permissions.set_readonly(false);
    fs::set_permissions(&f.file, permissions).expect("writable");
}

#[test]
fn following_creates_and_rewrites_nothing_without_a_member() {
    let f = Fixture::new();
    f.store()
        .follow(&moves(&[(r"C:\1.jpg", r"C:\2.jpg")]))
        .expect("no file");
    assert!(!f.file.parent().expect("folder").exists());

    f.put(br#"{"version":1,"collections":[{"name":"a","members":["C:\\9.jpg"]}]}"#);
    let before = f.text();
    f.store()
        .follow(&moves(&[(r"C:\1.jpg", r"C:\2.jpg")]))
        .expect("no member");
    assert_eq!(f.text(), before);
}

#[test]
fn a_member_follows_a_change_of_case_and_merges_with_a_missing_one_of_the_new_path() {
    let f = Fixture::new();
    let store = f.store();
    store
        .add("a", &paths(&[r"C:\a.jpg", r"C:\gone.jpg", r"C:\b.jpg"]))
        .expect("add");

    store.follow(&moves(&[(r"C:\A.JPG", r"C:\A.jpg")])).expect("case");
    assert_eq!(members(&store), paths(&[r"C:\A.jpg", r"C:\gone.jpg", r"C:\b.jpg"]));

    store
        .follow(&moves(&[(r"C:\b.jpg", r"C:\gone.jpg")]))
        .expect("onto a missing member");
    assert_eq!(members(&store), paths(&[r"C:\A.jpg", r"C:\gone.jpg"]));
}

#[test]
fn a_change_that_would_make_the_file_too_large_to_read_is_refused() {
    let f = Fixture::new();
    let store = f.store();
    store.add("a", &paths(&[r"C:\1.jpg"])).expect("add");
    let before = f.text();
    // The most the store reads back is 16 MiB.
    let long = format!(r"C:\{}.jpg", "x".repeat(16 * 1024 * 1024));

    let added = store.add("a", std::slice::from_ref(&long));
    let followed = store.follow(&moves(&[(r"C:\1.jpg", &long)]));

    assert!(matches!(added, Err(StoreError::TooLarge)), "{added:?}");
    assert!(matches!(followed, Err(StoreError::TooLarge)), "{followed:?}");
    assert_eq!(f.text(), before);
    assert_eq!(members(&store), paths(&[r"C:\1.jpg"]));
}

#[test]
fn toggling_adds_every_file_of_a_photo_or_removes_them_all() {
    let f = Fixture::new();
    let store = f.store();
    let pair = paths(&[r"C:\p\1.jpg", r"C:\p\1.cr3"]);

    assert_eq!(store.toggle("Quick Collection", &pair).expect("add"), Some(true));
    assert_eq!(members(&store), pair);
    assert_eq!(
        store
            .toggle("quick collection", &paths(&[r"C:\P\1.CR3", r"C:\p\1.jpg"]))
            .expect("remove"),
        Some(false)
    );
    assert!(members(&store).is_empty());

    store.add("Quick Collection", &paths(&[r"C:\p\1.cr3"])).expect("add");
    assert_eq!(
        store
            .toggle("Quick Collection", &pair)
            .expect("one member is enough to remove"),
        Some(false)
    );
    assert!(members(&store).is_empty());
}

#[test]
fn toggling_does_not_bring_back_a_collection_that_is_gone() {
    let f = Fixture::new();
    let store = f.store();
    let one = paths(&[r"C:\1.jpg"]);

    assert_eq!(store.toggle("Trip", &one).expect("no file"), None);
    assert!(!f.file.exists());

    assert!(store.create("Trip").expect("create"));
    assert!(store.rename("Trip", "Trip 2024").expect("rename"));
    let before = f.text();
    assert_eq!(store.toggle("Trip", &one).expect("renamed away"), None);
    assert_eq!(f.text(), before);
    assert_eq!(store.toggle("trip 2024", &one).expect("there"), Some(true));
}

#[test]
fn a_taken_name_is_neither_created_nor_renamed_to() {
    let f = Fixture::new();
    f.put(br#"{"version":1,"collections":[{"name":"Trip","colour":"red","members":["C:\\1.jpg"]},{"name":"Other","members":[]}]}"#);
    let store = f.store();
    let before = f.text();

    assert!(!store.create("TRIP").expect("taken"));
    assert!(!store.rename("Trip", "other").expect("taken"));
    assert!(!store.rename("Gone", "New").expect("no such collection"));
    assert!(!store.delete("Gone").expect("no such collection"));
    assert_eq!(f.text(), before);

    assert!(store.rename("trip", "TRIP").expect("case only"));
    assert!(store.create("New").expect("create"));
    assert!(store.delete("OTHER").expect("delete"));
    let value: serde_json::Value = serde_json::from_str(&f.text()).expect("json");
    assert_eq!(value["collections"][0]["name"], "TRIP");
    assert_eq!(value["collections"][0]["colour"], "red");
    assert_eq!(value["collections"][0]["members"], serde_json::json!([r"C:\1.jpg"]));
    assert_eq!(value["collections"][1]["name"], "New");
    assert_eq!(value["collections"].as_array().map(Vec::len), Some(2));
}

#[test]
fn loading_without_a_file_creates_nothing() {
    let f = Fixture::new();
    assert!(f.store().load().expect("no file").is_empty());
    assert!(!f.file.parent().expect("folder").exists());
}

#[test]
fn a_damaged_file_refuses_every_change() {
    let f = Fixture::new();
    f.put(b"{");
    let store = f.store();
    let one = paths(&[r"C:\1.jpg"]);

    assert!(matches!(store.toggle("a", &one), Err(StoreError::Damaged)));
    assert!(matches!(store.add_new("a", &one), Err(StoreError::Damaged)));
    assert!(matches!(store.create("a"), Err(StoreError::Damaged)));
    assert!(matches!(store.rename("a", "b"), Err(StoreError::Damaged)));
    assert!(matches!(store.delete("a"), Err(StoreError::Damaged)));
    assert_eq!(f.text(), "{");
}

#[test]
fn adding_returns_only_the_new_members_and_removing_them_keeps_the_old_ones() {
    let f = Fixture::new();
    let store = f.store();
    store.add("Trip", &paths(&[r"C:\p\1.jpg"])).expect("add");

    let added = store
        .add_new(
            "trip",
            &paths(&[r"c:\P\1.JPG", r"C:\p\2.jpg", r"C:\p\2.cr3", r"C:\P\2.JPG"]),
        )
        .expect("add new")
        .expect("there");
    assert_eq!(added, paths(&[r"C:\p\2.jpg", r"C:\p\2.cr3"]));
    assert_eq!(members(&store), paths(&[r"C:\p\1.jpg", r"C:\p\2.jpg", r"C:\p\2.cr3"]));

    store.remove("Trip", &added).expect("take back");
    assert_eq!(members(&store), paths(&[r"C:\p\1.jpg"]));
}

#[test]
fn adding_only_members_returns_none_of_them_and_writes_nothing() {
    let f = Fixture::new();
    // Not as the store formats it: a rewrite would show.
    f.put(br#"{"version":1,"collections":[{"name":"a","members":["C:\\1.jpg"]}]}"#);
    let before = f.text();

    let added = f.store().add_new("A", &paths(&[r"c:\1.JPG"])).expect("add new");

    assert_eq!(added, Some(Vec::new()));
    assert_eq!(f.text(), before);
}

#[test]
fn adding_to_a_collection_that_is_gone_writes_nothing() {
    let f = Fixture::new();
    let store = f.store();
    let one = paths(&[r"C:\1.jpg"]);

    assert_eq!(store.add_new("Trip", &one).expect("no file"), None);
    assert!(!f.file.exists());

    assert!(store.create("Other").expect("create"));
    let before = f.text();
    assert_eq!(store.add_new("Trip", &one).expect("deleted"), None);
    assert_eq!(f.text(), before);
}

#[test]
fn adding_new_members_creates_a_missing_quick_collection() {
    let f = Fixture::new();
    let store = f.store();
    let pair = paths(&[r"C:\p\1.jpg", r"C:\p\1.cr3"]);

    assert_eq!(
        store.add_new(QUICK_COLLECTION, &pair).expect("add new"),
        Some(pair.clone())
    );
    assert_eq!(
        store.load().expect("load"),
        [Collection {
            name: QUICK_COLLECTION.to_owned(),
            members: pair,
        }]
    );
}

#[test]
fn change_members_removes_then_adds_in_one_step_and_tells_both() {
    let f = Fixture::new();
    let store = f.store();
    store
        .add("Trip", &paths(&[r"C:\p\One.jpg", r"C:\p\2.jpg"]))
        .expect("add");

    let done = store
        .change_members(
            "trip",
            &paths(&[r"c:\P\2.JPG", r"C:\p\3.jpg"]),
            &paths(&[r"c:\p\ONE.JPG", r"C:\p\absent.jpg"]),
            false,
        )
        .expect("change");

    assert_eq!(
        done,
        Some(MemberChange {
            created: false,
            added: paths(&[r"C:\p\3.jpg"]),
            removed: paths(&[r"C:\p\One.jpg"]),
        })
    );
    assert_eq!(members(&store), paths(&[r"C:\p\2.jpg", r"C:\p\3.jpg"]));
}

#[test]
fn change_members_keeps_a_path_that_is_both_removed_and_added() {
    let f = Fixture::new();
    let store = f.store();
    let one = paths(&[r"C:\p\1.jpg"]);
    store.add("Trip", &one).expect("add");

    let done = store.change_members("Trip", &one, &one, false).expect("change");

    assert_eq!(
        done,
        Some(MemberChange {
            created: false,
            added: one.clone(),
            removed: one.clone(),
        })
    );
    assert_eq!(members(&store), one);
}

#[test]
fn change_members_of_no_collection_writes_nothing_without_create() {
    let f = Fixture::new();
    let store = f.store();
    let one = paths(&[r"C:\1.jpg"]);
    for name in ["Trip", QUICK_COLLECTION] {
        assert_eq!(store.change_members(name, &one, &[], false).expect("no file"), None);
    }
    assert!(!f.file.exists());

    f.put(br#"{"version":1,"collections":[{"name":"a","members":["C:\\9.jpg"]}]}"#);
    let before = f.text();
    for name in ["Trip", QUICK_COLLECTION] {
        assert_eq!(store.change_members(name, &one, &one, false).expect("not there"), None);
    }
    assert_eq!(f.text(), before);
}

#[test]
fn change_members_that_changes_nothing_writes_nothing() {
    let f = Fixture::new();
    f.put(br#"{"version":1,"collections":[{"name":"a","members":["C:\\9.jpg"]}]}"#);
    let before = f.text();

    let done = f
        .store()
        .change_members("a", &paths(&[r"c:\9.JPG"]), &paths(&[r"C:\1.jpg"]), true)
        .expect("change");

    assert_eq!(done, Some(MemberChange::default()));
    assert_eq!(f.text(), before);
}

#[test]
fn change_members_with_create_makes_the_collection_once() {
    let f = Fixture::new();
    let store = f.store();

    let made = store.change_members("Trip", &[], &[], true).expect("create");
    let again = store
        .change_members("TRIP", &paths(&[r"C:\1.jpg"]), &[], true)
        .expect("there");

    assert_eq!(made.map(|done| done.created), Some(true));
    assert_eq!(
        again,
        Some(MemberChange {
            created: false,
            added: paths(&[r"C:\1.jpg"]),
            removed: Vec::new(),
        })
    );
    assert_eq!(store.load().expect("load").len(), 1);
}

#[test]
fn change_members_of_two_stores_on_one_file_loses_nothing() {
    let f = Fixture::new();
    let (first, second) = (f.store(), f.store());
    first
        .change_members("a", &paths(&[r"C:\1.jpg"]), &[], true)
        .expect("first");
    second
        .change_members("a", &paths(&[r"C:\2.jpg"]), &[], true)
        .expect("second");
    assert_eq!(members(&first), paths(&[r"C:\1.jpg", r"C:\2.jpg"]));
}

#[test]
fn change_members_of_same_named_collections_removes_from_all_and_adds_to_the_first() {
    let f = Fixture::new();
    f.put(
        br#"{"version":1,"collections":[{"name":"a","members":["C:\\1.jpg"]},{"name":"A","members":["c:\\1.JPG"]}]}"#,
    );
    let store = f.store();

    let done = store
        .change_members("a", &paths(&[r"C:\2.jpg"]), &paths(&[r"C:\1.jpg"]), false)
        .expect("change");

    assert_eq!(done.map(|done| done.removed), Some(paths(&[r"C:\1.jpg", r"c:\1.JPG"])));
    let lists: Vec<_> = store.load().expect("load").into_iter().map(|c| c.members).collect();
    assert_eq!(lists, [paths(&[r"C:\2.jpg"]), Vec::new()]);
}

#[test]
fn change_members_leaves_a_damaged_file_as_it_is() {
    let f = Fixture::new();
    f.put(b"{");
    let result = f.store().change_members("a", &paths(&[r"C:\1.jpg"]), &[], true);
    assert!(matches!(result, Err(StoreError::Damaged)), "{result:?}");
    assert_eq!(f.text(), "{");
}

#[test]
fn change_members_reports_a_held_lock_and_writes_nothing() {
    use std::os::windows::fs::OpenOptionsExt;

    let f = Fixture::new();
    f.store().add("a", &paths(&[r"C:\1.jpg"])).expect("add");
    let before = f.text();
    let mut lock = f.file.clone().into_os_string();
    lock.push(".lock");
    let held = fs::OpenOptions::new()
        .write(true)
        .share_mode(0)
        .open(&lock)
        .expect("lock");

    let result = f
        .store()
        .with_lock_wait(Duration::ZERO)
        .change_members("a", &paths(&[r"C:\2.jpg"]), &[], false);

    assert!(matches!(result, Err(StoreError::Busy)), "{result:?}");
    drop(held);
    assert_eq!(f.text(), before);
}
