//! The log of what the assistant server changed, on real files under a `TempRoot`. Rust-only, no C# counterpart.

use std::fs;
use std::path::PathBuf;
use std::sync::Arc;

use pr_core::io::physical::PhysicalFileSystem;
use pr_core::library::assistant_log::{
    AssistantLog, ChangeRecord, CollectionRecord, Entry, EntryState, MAX_ENTRIES, PhotoRecord, PhotoState,
};
use pr_core::library::json_store::StoreError;
use pr_core::metadata::{Flag, KeywordEdit, Label, Rating, TextEdit, TextField, XmpChange};
use pr_core::time::{DateTimeUtc, TICKS_PER_SECOND};
use pr_test_support::TempRoot;

const OLD_DAMAGED: &str = "20000101T0000000000000Z-0000000001-0000000000";
const OLD_NEWER: &str = "20000101T0000000000000Z-0000000001-0000000001";

struct Fixture {
    _root: TempRoot,
    folder: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        let root = TempRoot::new("assistant-log");
        let folder = root.path().join("data").join("assistant-changes");
        Self { _root: root, folder }
    }

    fn log(&self) -> AssistantLog {
        AssistantLog::new(Arc::new(PhysicalFileSystem), self.folder.clone())
    }

    fn file(&self, id: &str) -> PathBuf {
        self.folder.join(format!("{id}.json"))
    }

    fn put(&self, name: &str, text: &str) {
        fs::create_dir_all(&self.folder).expect("folder");
        fs::write(self.folder.join(name), text).expect("write");
    }

    fn ids(&self) -> Vec<String> {
        self.log()
            .list()
            .expect("list")
            .into_iter()
            .map(|listed| listed.id)
            .collect()
    }
}

/// `seconds` after a fixed instant.
fn at(seconds: i64) -> DateTimeUtc {
    let (base, _) = DateTimeUtc::parse_json("2026-06-15T12:00:00Z").expect("time");
    base.checked_add_ticks(seconds * TICKS_PER_SECOND).expect("in range")
}

fn entry(seconds: i64, state: EntryState) -> Entry {
    Entry {
        id: String::new(),
        time: at(seconds),
        tool: "set_marks".to_owned(),
        state,
        photos: vec![PhotoRecord::waiting(r"D:\photos\a.cr3".to_owned())],
        collection: None,
    }
}

fn words(list: &[&str]) -> Vec<String> {
    list.iter().map(|word| (*word).to_owned()).collect()
}

fn every_change() -> Vec<XmpChange> {
    let mut changes = vec![
        XmpChange::Rating(Rating::UNRATED),
        XmpChange::Rating(Rating::MAX),
        XmpChange::Flag(Flag::Rejected),
        XmpChange::Flag(Flag::Unflagged),
        XmpChange::Flag(Flag::Picked),
        XmpChange::Label(None),
    ];
    changes.extend(
        [
            Label::Red,
            Label::Yellow,
            Label::Green,
            Label::Blue,
            Label::Custom("Chờ duyệt".to_owned()),
        ]
        .map(|label| XmpChange::Label(Some(label))),
    );
    changes.push(XmpChange::Keywords(KeywordEdit {
        add: words(&["Biển", "biển"]),
        remove: words(&["Núi"]),
        add_paths: words(&["Địa điểm|Việt Nam|Đà Nẵng"]),
        remove_paths: words(&["Địa điểm|Việt Nam|Huế"]),
        exact: true,
    }));
    let fields: Vec<(TextField, Vec<String>)> = TextField::ALL
        .into_iter()
        .map(|field| (field, words(&["Dòng một\nDòng hai"])))
        .collect();
    changes.push(XmpChange::Text(TextEdit {
        set: fields.clone(),
        only_if: vec![(TextField::Title, Vec::new())],
    }));
    changes.push(XmpChange::Text(TextEdit {
        set: vec![(TextField::Caption, Vec::new())],
        only_if: Vec::new(),
    }));
    changes
}

#[test]
fn every_kind_of_change_comes_back_as_it_was_written() {
    let fixture = Fixture::new();
    let mut written = entry(0, EntryState::Writing);
    written.photos[0].changes = every_change()
        .into_iter()
        .map(|change| ChangeRecord {
            previous: Some(change.clone()),
            written: change,
            undone: false,
        })
        .collect();
    written.photos[0].changes.push(ChangeRecord {
        previous: None,
        written: XmpChange::Rating(Rating::MAX),
        undone: false,
    });
    written.photos[0].state = PhotoState::Trying;
    written.photos[0].unknown = true;
    written.collection = Some(CollectionRecord {
        name: "Chuyến đi".to_owned(),
        added: words(&[r"D:\photos\a.cr3"]),
        removed: words(&[r"D:\photos\b.cr3"]),
        created: true,
        undone: false,
    });
    fixture.log().begin(&mut written).expect("begin");

    let listed = fixture.log().list().expect("list");
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].id, written.id);
    assert_eq!(listed[0].entry.as_ref(), Some(&written));

    written.state = EntryState::Done;
    fixture.log().update(&written).expect("update");
    assert_eq!(fixture.log().list().expect("list")[0].entry.as_ref(), Some(&written));

    assert!(
        fixture
            .log()
            .mark_undone(&written.id, &[(0, 1), (0, 999), (7, 0)], true)
            .expect("mark")
    );
    let marked = fixture.log().list().expect("list").remove(0).entry.expect("entry");
    let undone: Vec<usize> = marked.photos[0]
        .changes
        .iter()
        .enumerate()
        .filter(|(_, change)| change.undone)
        .map(|(at, _)| at)
        .collect();
    assert_eq!(undone, [1]);
    assert!(marked.collection.expect("collection").undone);

    fixture.log().remove(std::slice::from_ref(&written.id)).expect("remove");
    assert!(fixture.ids().is_empty());
    assert!(!fixture.log().mark_undone(&written.id, &[], false).expect("mark"));
}

#[test]
fn the_newest_entry_comes_first_and_no_folder_is_an_empty_list() {
    let fixture = Fixture::new();
    assert!(fixture.ids().is_empty());
    assert!(!fixture.folder.exists());

    let (mut late, mut early) = (entry(10, EntryState::Done), entry(1, EntryState::Done));
    fixture.log().begin(&mut late).expect("begin");
    fixture.log().begin(&mut early).expect("begin");
    assert_eq!(fixture.ids(), [late.id, early.id]);
}

#[test]
fn damaged_newer_and_foreign_files_are_left_as_they_are() {
    let fixture = Fixture::new();
    let mut good = entry(0, EntryState::Done);
    fixture.log().begin(&mut good).expect("begin");
    let newer = r#"{"version":2,"anything":true}"#;
    let unknown_kind = r#"{"version":1,"id":"x","time":"2026-01-01T00:00:00Z","tool":"t","state":"done","photos":[
        {"path":"p","state":"done","unknown":false,"changes":[
        {"previous":null,"written":{"kind":"shape","value":1},"undone":false}]}]}"#;
    let other = "20000101T0000000000000Z-0000000001-0000000002";
    fixture.put(&format!("{OLD_DAMAGED}.json"), "not json");
    fixture.put(&format!("{OLD_NEWER}.json"), newer);
    fixture.put(&format!("{other}.json"), unknown_kind);
    fixture.put("notes.json", "mine");
    fixture.put("20000101.txt", "mine");

    let listed = fixture.log().list().expect("list");
    let readable: Vec<(&str, bool)> = listed
        .iter()
        .map(|listed| (listed.id.as_str(), listed.entry.is_some()))
        .collect();
    assert_eq!(
        readable,
        [
            (good.id.as_str(), true),
            (other, false),
            (OLD_NEWER, false),
            (OLD_DAMAGED, false),
        ]
    );

    for id in [OLD_DAMAGED, OLD_NEWER, other] {
        let mut over = good.clone();
        over.id = id.to_owned();
        assert!(fixture.log().update(&over).is_err(), "{id}");
        assert!(fixture.log().mark_undone(id, &[], true).is_err(), "{id}");
    }
    fixture
        .log()
        .remove(&["notes".to_owned(), r"..\assistant-changes\notes".to_owned()])
        .expect("remove");
    assert_eq!(fs::read_to_string(fixture.file(OLD_NEWER)).expect("newer"), newer);
    assert_eq!(
        fs::read_to_string(fixture.file(OLD_DAMAGED)).expect("damaged"),
        "not json"
    );
    assert_eq!(fs::read_to_string(fixture.file("notes")).expect("foreign"), "mine");
}

#[test]
fn old_entries_go_but_not_a_call_that_may_still_run() {
    let fixture = Fixture::new();
    let begin = |seconds: i64, state: EntryState| {
        let mut made = entry(seconds, state);
        fixture.log().begin(&mut made).expect("begin");
        // The end of a call is what makes room.
        if state == EntryState::Done {
            fixture.log().update(&made).expect("end");
        }
        made.id
    };
    // More than a day before every other one.
    let stale = begin(-2 * 86_400, EntryState::Writing);
    let running = begin(0, EntryState::Writing);
    let first_done = begin(1, EntryState::Done);
    for seconds in 2..i64::try_from(MAX_ENTRIES - 1).expect("small") {
        begin(seconds, EntryState::Done);
    }
    assert_eq!(fixture.ids().len(), MAX_ENTRIES);

    // A call that begins, and then goes because it changed nothing, costs no other entry.
    let mut nothing = entry(999, EntryState::Writing);
    fixture.log().begin(&mut nothing).expect("begin");
    fixture.log().remove(std::slice::from_ref(&nothing.id)).expect("remove");
    assert!(fixture.ids().contains(&stale));
    assert_eq!(fixture.ids().len(), MAX_ENTRIES);

    begin(1000, EntryState::Done);
    let ids = fixture.ids();
    assert_eq!(ids.len(), MAX_ENTRIES);
    assert!(!ids.contains(&stale));

    begin(1001, EntryState::Done);
    begin(1002, EntryState::Done);
    let ids = fixture.ids();
    assert!(ids.contains(&running));
    assert!(!ids.contains(&first_done));
    assert_eq!(ids.len(), MAX_ENTRIES + 1);

    // A clock set back does not make the new entry delete itself.
    let early = begin(-3 * 86_400, EntryState::Done);
    assert!(fixture.ids().contains(&early));
}

#[test]
fn a_call_that_may_still_run_is_not_marked_as_taken_back() {
    let fixture = Fixture::new();
    let now = DateTimeUtc::now();
    let mut running = entry(0, EntryState::Writing);
    running.time = now;
    fixture.log().begin(&mut running).expect("begin");
    let before = fs::read(fixture.file(&running.id)).expect("entry");
    assert!(matches!(
        fixture.log().mark_undone(&running.id, &[], true),
        Err(StoreError::Busy)
    ));
    assert_eq!(fs::read(fixture.file(&running.id)).expect("entry"), before);

    // Nine minutes old: it may still run.
    let mut young = entry(0, EntryState::Writing);
    young.time = now.checked_add_ticks(-540 * TICKS_PER_SECOND).expect("in range");
    fixture.log().begin(&mut young).expect("begin");
    assert!(matches!(
        fixture.log().mark_undone(&young.id, &[], true),
        Err(StoreError::Busy)
    ));

    // Left open for eleven minutes: the app offers its Undo, so it can be marked.
    let mut left = entry(0, EntryState::Writing);
    left.time = now.checked_add_ticks(-660 * TICKS_PER_SECOND).expect("in range");
    fixture.log().begin(&mut left).expect("begin");
    assert!(fixture.log().mark_undone(&left.id, &[], true).expect("mark"));
}

#[cfg(windows)]
#[test]
fn a_held_lock_is_busy_and_nothing_is_written() {
    use std::os::windows::fs::OpenOptionsExt;
    use std::time::Duration;

    let fixture = Fixture::new();
    let mut made = entry(0, EntryState::Writing);
    fixture.log().begin(&mut made).expect("begin");
    let before = fs::read(fixture.file(&made.id)).expect("entry");
    let _held = fs::OpenOptions::new()
        .write(true)
        .share_mode(0)
        .open(fixture.folder.join("log.lock"))
        .expect("lock");
    let log = fixture.log().with_lock_wait(Duration::ZERO);

    let mut second = entry(1, EntryState::Writing);
    assert!(matches!(log.begin(&mut second), Err(StoreError::Busy)));
    made.state = EntryState::Done;
    assert!(matches!(log.update(&made), Err(StoreError::Busy)));
    assert!(matches!(log.list(), Err(StoreError::Busy)));
    assert_eq!(fs::read(fixture.file(&made.id)).expect("entry"), before);
    let files = fs::read_dir(&fixture.folder).expect("folder").count();
    assert_eq!(files, 2);
}
