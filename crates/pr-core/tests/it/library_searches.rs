//! The store of saved filters on real files under a `TempRoot`. Rust-only, no C# counterpart.

use std::fs;
use std::path::PathBuf;
use std::sync::Arc;

use pr_core::io::physical::PhysicalFileSystem;
use pr_core::library::json_store::StoreError;
use pr_core::library::meta::{CaptureDay, FlagValue, Stars, TextSearch};
use pr_core::library::query::{CapturedRule, IsoRule, LastDays, MatchMode, PhotoKind, Query, RatingRule, Rule};
use pr_core::library::searches::{
    Invalid, MAX_NAME_CHARS, MAX_RULES, MAX_SEARCHES, MAX_VALUES, RenameOutcome, SaveOutcome, SavedSearch, Scope,
    SearchEntry, SearchStore,
};
use pr_core::library::view::{SortKey, SortSpec};
use pr_core::time::DateTimeUtc;
use pr_test_support::TempRoot;
use serde_json::{Value, json};

struct Fixture {
    _root: TempRoot,
    file: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        let root = TempRoot::new("searches");
        let file = root.path().join("data").join("searches.json");
        Self { _root: root, file }
    }

    fn store(&self) -> SearchStore {
        SearchStore::new(Arc::new(PhysicalFileSystem), self.file.clone())
    }

    fn put(&self, document: &Value) {
        fs::create_dir_all(self.file.parent().expect("folder")).expect("folder");
        fs::write(&self.file, document.to_string()).expect("write");
    }

    fn bytes(&self) -> Vec<u8> {
        fs::read(&self.file).expect("searches.json")
    }

    fn document(&self) -> Value {
        serde_json::from_slice(&self.bytes()).expect("json")
    }

    fn load(&self) -> Vec<SearchEntry> {
        self.store().load().expect("load")
    }
}

fn search(name: &str, rules: Vec<Rule>) -> SavedSearch {
    SavedSearch {
        name: name.to_owned(),
        scope: Scope::View,
        query: Query {
            match_mode: MatchMode::All,
            rules,
        },
        sort: None,
    }
}

fn rated(name: &str) -> SavedSearch {
    search(name, vec![Rule::MissingExif])
}

/// A stored search as JSON, with one rule.
fn item(name: &str, rule: Value) -> Value {
    json!({"name": name, "scope": {"kind": "view"}, "match": "all", "rules": [rule]})
}

fn good_rule() -> Value {
    json!({"field": "rating", "op": "atLeast", "value": 4})
}

fn day(text: &str) -> CaptureDay {
    CaptureDay::of(DateTimeUtc::parse_json(text).expect("date").0)
}

fn save(store: &SearchStore, search: &SavedSearch) -> SaveOutcome {
    store.save_as(search, None).expect("save")
}

#[test]
fn every_rule_scope_and_sort_reads_back_as_saved() {
    let f = Fixture::new();
    let stars = Stars::from_value(4);
    let rules = vec![
        Rule::Rating(RatingRule::AtLeast(stars)),
        Rule::Rating(RatingRule::AtMost(stars)),
        Rule::Rating(RatingRule::Equals(Stars::UNRATED)),
        Rule::Rating(RatingRule::In(vec![Stars::MAX, stars])),
        Rule::Flag(FlagValue::ALL.to_vec()),
        Rule::Label(vec![None, Some("Red".to_owned())]),
        Rule::Camera(vec!["Canon R5".to_owned()]),
        Rule::Lens(vec!["RF50".to_owned()]),
        Rule::Iso(IsoRule::AtLeast(100)),
        Rule::Iso(IsoRule::AtMost(6400)),
        Rule::Iso(IsoRule::Between(100, 800)),
        Rule::Iso(IsoRule::In(vec![200, 400])),
        Rule::Captured(CapturedRule::Between(day("2024-02-29"), day("2026-12-31"))),
        Rule::Captured(CapturedRule::Days(vec![day("0001-01-01")])),
        Rule::Captured(CapturedRule::LastDays(LastDays::new(30).expect("days"))),
        Rule::MissingExif,
        Rule::NameContains("IMG".to_owned()),
        Rule::FolderUnder(r"D:\photos".to_owned()),
        Rule::Edited(false),
        Rule::Collection("Trip".to_owned()),
    ];
    assert_eq!(rules.len(), MAX_RULES);
    let first = SavedSearch {
        name: "All rules".to_owned(),
        scope: Scope::Folders(vec![r"D:\photos".to_owned()]),
        query: Query {
            match_mode: MatchMode::Any,
            rules,
        },
        sort: Some(SortSpec {
            key: SortKey::CaptureDate,
            descending: true,
        }),
    };
    let mut second = search(
        "Kinds",
        vec![
            Rule::Kind(PhotoKind::Jpeg),
            Rule::Kind(PhotoKind::Raw),
            Rule::Kind(PhotoKind::Other),
            Rule::Keyword(vec![None, Some("Sea".to_owned())]),
            Rule::Text(TextSearch::Title, "Harbour".to_owned()),
            Rule::Text(TextSearch::Caption, "dawn".to_owned()),
            Rule::Text(TextSearch::Creator, "Ann".to_owned()),
        ],
    );
    second.scope = Scope::Library;
    let mut expected = vec![first, second];
    for (at, key) in [
        SortKey::Name,
        SortKey::Rating,
        SortKey::Iso,
        SortKey::Camera,
        SortKey::Lens,
    ]
    .into_iter()
    .enumerate()
    {
        let mut sorted = rated(&format!("Sort {at}"));
        sorted.sort = Some(SortSpec { key, descending: false });
        expected.push(sorted);
    }
    for search in &expected {
        assert_eq!(save(&f.store(), search), SaveOutcome::Saved);
    }

    let expected: Vec<SearchEntry> = expected.into_iter().map(SearchEntry::Ready).collect();
    assert_eq!(f.load(), expected);
    assert_eq!(f.document()["version"], 1);
    assert_eq!(f.document()["searches"][0]["rules"][12]["from"], "2024-02-29");
}

#[test]
fn an_item_with_anything_unknown_is_listed_as_newer() {
    let with = |key: &str, value: Value| {
        let mut item = item("x", good_rule());
        item[key] = value;
        item
    };
    let rule = |rule: Value| item("x", rule);
    let unknown = [
        rule(json!({"field": "gps", "op": "in", "values": ["a"]})),
        rule(json!({"field": "rating", "op": "not", "value": 4})),
        rule(json!({"field": "rating", "op": "atLeast", "value": 4, "exclude": true})),
        rule(json!({"field": "rating", "op": "in", "values": [4], "value": 4})),
        rule(json!({"field": "exif", "op": "missing", "value": true})),
        rule(json!({"field": "rating", "op": "atLeast", "value": 6})),
        rule(json!({"field": "rating", "op": "atLeast", "value": "4"})),
        rule(json!({"field": "rating", "op": "atLeast"})),
        rule(json!({"field": "flag", "op": "in", "values": ["maybe"]})),
        rule(json!({"field": "camera", "op": "in", "values": []})),
        rule(json!({"field": "iso", "op": "in", "values": vec![100; MAX_VALUES + 1]})),
        rule(json!({"field": "name", "op": "contains", "value": ""})),
        rule(json!({"field": "captured", "op": "in", "values": ["2026-02-30"]})),
        rule(json!({"field": "captured", "op": "lastDays", "value": 0})),
        with("limit", json!(10)),
        with("match", json!("none")),
        with("scope", json!({"kind": "disk"})),
        with("scope", json!({"kind": "view", "depth": 1})),
        with("scope", json!({"kind": "view", "folders": ["D:\\a"]})),
        with("scope", json!({"kind": "folders", "folders": []})),
        with("sort", json!({"key": "size", "descending": false})),
        with("sort", json!({"key": "name", "descending": false, "then": "iso"})),
        with("sort", Value::Null),
        with("rules", json!([])),
        with("rules", Value::Array(vec![good_rule(); MAX_RULES + 1])),
    ];
    let newer = [SearchEntry::Newer { name: "x".to_owned() }];
    for item in unknown {
        let f = Fixture::new();
        f.put(&json!({"version": 1, "searches": [item]}));
        assert_eq!(f.load(), newer, "{item}");
    }
    // The base item of the cases above is a good one.
    let f = Fixture::new();
    f.put(&json!({"version": 1, "searches": [item("x", good_rule())]}));
    assert!(matches!(f.load().as_slice(), [SearchEntry::Ready(_)]));
}

#[test]
fn an_unknown_item_survives_edits_of_others_and_is_not_replaced() {
    let f = Fixture::new();
    let strange = item(
        "Future",
        json!({"field": "rating", "op": "atLeast", "value": 4, "not": true}),
    );
    let nameless = json!({"rules": "?"});
    f.put(&json!({"version": 1, "later": 7, "searches": [strange, nameless, item("Mine", good_rule())]}));
    let store = f.store();

    assert_eq!(save(&store, &rated("Other")), SaveOutcome::Saved);
    assert_eq!(store.rename("mine", "Ours").expect("rename"), RenameOutcome::Renamed);
    assert!(store.delete("OTHER").expect("delete"));
    assert_eq!(save(&store, &rated("future")), SaveOutcome::HeldByNewer);

    let document = f.document();
    assert_eq!(document["later"], 7);
    assert_eq!(document["searches"][0], strange);
    assert_eq!(document["searches"][1], nameless);
    assert_eq!(document["searches"].as_array().expect("list").len(), 3);
    let loaded = f.load();
    assert_eq!(loaded.len(), 2);
    assert_eq!(
        loaded[0],
        SearchEntry::Newer {
            name: "Future".to_owned()
        }
    );
    assert_eq!(loaded[1].name(), "Ours");

    // Renaming it changes the name alone; deleting it is the user's choice.
    assert_eq!(store.rename("Future", "Later").expect("rename"), RenameOutcome::Renamed);
    let mut renamed = strange.clone();
    renamed["name"] = json!("Later");
    assert_eq!(f.document()["searches"][0], renamed);
    assert!(store.delete("later").expect("delete"));
    assert_eq!(f.load().len(), 1);
}

#[test]
fn a_newer_or_damaged_file_is_never_written() {
    let newer = json!({"version": 2, "searches": [item("Mine", good_rule())]});
    let damaged = json!({"version": 1, "searches": {"Mine": 1}});
    for (document, is_newer) in [(newer, true), (damaged, false)] {
        let f = Fixture::new();
        f.put(&document);
        let before = f.bytes();
        let store = f.store();
        let errors = [
            store.load().err(),
            store.save_as(&rated("New"), None).err(),
            store.rename("Mine", "Ours").err(),
            store.delete("Mine").err(),
            store.rename_collection("a", "b").err(),
        ];
        for error in errors {
            match error.expect("an error") {
                StoreError::Newer => assert!(is_newer),
                StoreError::Damaged => assert!(!is_newer),
                other => panic!("{other}"),
            }
        }
        assert_eq!(f.bytes(), before);
    }
}

#[test]
fn a_missing_file_creates_nothing() {
    let f = Fixture::new();
    let store = f.store();
    assert!(store.load().expect("load").is_empty());
    assert_eq!(store.rename("a", "b").expect("rename"), RenameOutcome::NotFound);
    assert!(!store.delete("a").expect("delete"));
    assert!(!store.rename_collection("a", "b").expect("follow"));
    assert!(!f.file.parent().expect("folder").exists());
}

#[test]
fn a_search_that_cannot_be_read_back_is_refused() {
    let f = Fixture::new();
    let store = f.store();
    let refused = [
        (rated("  "), Invalid::Name),
        (rated(&"n".repeat(MAX_NAME_CHARS + 1)), Invalid::Name),
        (search("a", Vec::new()), Invalid::NoRules),
        (
            search("a", vec![Rule::MissingExif; MAX_RULES + 1]),
            Invalid::TooManyRules,
        ),
        (search("a", vec![Rule::Camera(Vec::new())]), Invalid::Value),
        (
            search("a", vec![Rule::Iso(IsoRule::In(vec![100; MAX_VALUES + 1]))]),
            Invalid::Value,
        ),
        (search("a", vec![Rule::NameContains(String::new())]), Invalid::Value),
        (
            SavedSearch {
                scope: Scope::Folders(Vec::new()),
                ..rated("a")
            },
            Invalid::Value,
        ),
    ];
    for (search, why) in refused {
        assert_eq!(save(&store, &search), SaveOutcome::Invalid(why), "{search:?}");
    }
    assert!(!f.file.exists());

    let longest = "n".repeat(MAX_NAME_CHARS);
    let padded = rated(&format!(" {longest} "));
    assert_eq!(save(&store, &padded), SaveOutcome::Saved);
    assert_eq!(f.load()[0].name(), longest);
    // The file holds the trimmed name, so the same input saves nothing again.
    assert_eq!(f.document()["searches"][0]["name"], json!(longest));
    assert_eq!(save(&store, &padded), SaveOutcome::Unchanged);
}

#[test]
fn a_taken_name_is_replaced_only_with_what_was_asked_about() {
    let f = Fixture::new();
    let store = f.store();
    let old = rated("Keepers");
    let new = search("keepers", vec![Rule::Edited(true)]);
    assert_eq!(save(&store, &old), SaveOutcome::Saved);
    assert_eq!(save(&store, &old), SaveOutcome::Unchanged);
    assert_eq!(save(&store, &new), SaveOutcome::NameTaken(old.clone()));
    assert_eq!(
        store.save_as(&new, Some(&new)).expect("save"),
        SaveOutcome::NameTaken(old.clone())
    );
    assert_eq!(f.load(), [SearchEntry::Ready(old.clone())]);
    assert_eq!(store.save_as(&new, Some(&old)).expect("save"), SaveOutcome::Saved);
    assert_eq!(f.load(), [SearchEntry::Ready(new)]);
}

#[test]
fn rename_keeps_names_apart_ignoring_case() {
    let f = Fixture::new();
    let store = f.store();
    save(&store, &rated("One"));
    save(&store, &rated("Two"));
    assert_eq!(store.rename("One", "TWO").expect("rename"), RenameOutcome::NameTaken);
    assert_eq!(store.rename("One", " ").expect("rename"), RenameOutcome::InvalidName);
    assert_eq!(store.rename("Three", "Four").expect("rename"), RenameOutcome::NotFound);
    assert_eq!(store.rename(" one ", "ONE").expect("rename"), RenameOutcome::Renamed);
    let names: Vec<String> = f.load().iter().map(|entry| entry.name().to_owned()).collect();
    assert_eq!(names, ["ONE", "Two"]);
}

#[test]
fn a_full_file_takes_no_new_search_but_replaces_one() {
    let f = Fixture::new();
    let items: Vec<Value> = (0..MAX_SEARCHES)
        .map(|at| item(&format!("s{at}"), good_rule()))
        .collect();
    f.put(&json!({"version": 1, "searches": items}));
    let store = f.store();
    let before = f.bytes();
    assert_eq!(save(&store, &rated("one more")), SaveOutcome::Full);
    assert_eq!(f.bytes(), before);
    let SaveOutcome::NameTaken(old) = save(&store, &rated("s0")) else {
        panic!("s0 is stored");
    };
    assert_eq!(
        store.save_as(&rated("s0"), Some(&old)).expect("save"),
        SaveOutcome::Saved
    );
}

#[test]
fn collection_rules_follow_a_renamed_collection() {
    let f = Fixture::new();
    let collection = |name: &str| json!({"field": "collection", "op": "is", "value": name});
    let mut newer = item("Future", collection("Trip"));
    newer["limit"] = json!(1);
    let named_trip = item("Named", json!({"field": "name", "op": "contains", "value": "Trip"}));
    f.put(&json!({"version": 1, "searches": [newer, item("Mine", collection("TRIP")), named_trip]}));
    let store = f.store();

    assert!(store.rename_collection("trip", "Holiday").expect("follow"));
    let document = f.document();
    assert_eq!(document["searches"][0], newer);
    assert_eq!(document["searches"][1], item("Mine", collection("Holiday")));
    assert_eq!(document["searches"][2], named_trip);

    let before = f.bytes();
    assert!(!store.rename_collection("Nothing", "Else").expect("follow"));
    assert!(!store.rename_collection("Holiday", "Holiday").expect("follow"));
    assert_eq!(f.bytes(), before);
}

#[test]
fn of_two_searches_with_one_name_the_first_is_listed_and_deleted_alone() {
    let f = Fixture::new();
    let hidden = item(" mine ", json!({"field": "exif", "op": "missing"}));
    f.put(&json!({"version": 1, "searches": [item("Mine", good_rule()), hidden]}));
    assert_eq!(f.load().len(), 1);
    assert_eq!(f.load()[0].name(), "Mine");

    assert!(f.store().delete("MINE").expect("delete"));

    assert_eq!(f.document()["searches"], json!([hidden]));
    assert_eq!(f.load().len(), 1);
}
