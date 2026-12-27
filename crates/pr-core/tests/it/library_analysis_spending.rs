//! `analysis-spending.json` on real files under a `TempRoot`. Rust-only, no C# counterpart.

use std::fs;
use std::path::PathBuf;
use std::sync::Arc;

use pr_core::io::physical::PhysicalFileSystem;
use pr_core::library::analysis_spending::{AnalysisSpending, MonthSpending, Reserved};
use pr_core::library::json_store::StoreError;
use pr_core::time::DateTimeUtc;
use pr_test_support::TempRoot;
use serde_json::{Value, json};

struct Fixture {
    _root: TempRoot,
    file: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        let root = TempRoot::new("analysis-spending");
        let file = root.path().join("analysis-spending.json");
        Self { _root: root, file }
    }

    /// Another window, or this one started again.
    fn open(&self) -> AnalysisSpending {
        AnalysisSpending::new(Arc::new(PhysicalFileSystem), self.file.clone())
    }

    fn saved(&self) -> Value {
        serde_json::from_str(&fs::read_to_string(&self.file).expect("file")).expect("JSON")
    }
}

fn at(text: &str) -> DateTimeUtc {
    DateTimeUtc::parse_json(text).expect("a time").0
}

fn january() -> DateTimeUtc {
    at("2026-01-31T23:59:59Z")
}

fn held(spent: u64, unconfirmed: u64) -> MonthSpending {
    MonthSpending { spent, unconfirmed }
}

#[test]
fn reading_without_a_file_creates_nothing() {
    let f = Fixture::new();
    assert_eq!(f.open().month(january()).expect("read"), held(0, 0));
    let folder = f.file.parent().expect("folder");
    assert_eq!(fs::read_dir(folder).expect("folder").count(), 0);
}

#[test]
fn two_windows_cannot_pass_the_limit_together_and_exactly_the_limit_fits() {
    let f = Fixture::new();
    let (first, second) = (f.open(), f.open());
    let limit = Some(100);
    assert_eq!(first.reserve("a", january(), 60, limit).expect("a"), Reserved::Yes);
    assert_eq!(
        second.reserve("b", january(), 41, limit).expect("b"),
        Reserved::Refused(held(0, 60))
    );
    assert_eq!(second.reserve("c", january(), 40, limit).expect("c"), Reserved::Yes);
    assert_eq!(first.month(january()).expect("read"), held(0, 100));
    // What was booked counts as what is reserved does.
    first.settle("a", 60, 0).expect("settle");
    second.settle("c", 0, 40).expect("settle");
    assert_eq!(first.month(january()).expect("read"), held(60, 40));
    assert_eq!(
        first.reserve("d", january(), 1, limit).expect("d"),
        Reserved::Refused(held(60, 40))
    );
}

#[test]
fn a_reservation_survives_a_restart_and_counts_until_it_is_settled_once() {
    let f = Fixture::new();
    f.open().reserve("a", january(), 70, None).expect("a");
    let again = f.open();
    assert_eq!(again.month(january()).expect("read"), held(0, 70));
    assert_eq!(
        again.reserve("b", january(), 31, Some(100)).expect("b"),
        Reserved::Refused(held(0, 70))
    );

    again.settle("a", 6, 70).expect("settle");
    again.settle("a", 6, 70).expect("a second time");
    again.settle("never reserved", 6, 70).expect("unknown");
    assert_eq!(again.month(january()).expect("read"), held(6, 70));
    assert_eq!(
        f.saved(),
        json!({"version": 1, "months": {"2026-01": {"spent": 6, "atMost": 70, "requests": 1}}, "pending": []})
    );

    // A request that cost nothing is not counted.
    again.reserve("c", january(), 5, None).expect("c");
    again.settle("c", 0, 0).expect("free");
    assert_eq!(f.saved()["months"]["2026-01"]["requests"], 1);
}

#[test]
fn a_retry_raises_the_reservation_under_the_same_check() {
    let f = Fixture::new();
    let spending = f.open();
    spending.reserve("a", january(), 40, Some(100)).expect("a");
    assert_eq!(
        spending.raise("a", 61, Some(100)).expect("raise"),
        Reserved::Refused(held(0, 40))
    );
    assert_eq!(spending.month(january()).expect("read"), held(0, 40));
    assert_eq!(spending.raise("a", 60, Some(100)).expect("raise"), Reserved::Yes);
    assert_eq!(spending.month(january()).expect("read"), held(0, 100));
    assert_eq!(spending.raise("a", u64::MAX, None).expect("no limit"), Reserved::Yes);
    assert_eq!(spending.month(january()).expect("read"), held(0, u64::MAX));
    assert!(matches!(spending.raise("gone", 1, None), Err(StoreError::Io(_))));
}

#[test]
fn each_month_counts_alone_and_is_that_of_the_reservation() {
    let f = Fixture::new();
    let spending = f.open();
    let february = at("2026-02-01T00:00:00Z");
    spending.reserve("a", january(), 90, Some(100)).expect("a");
    assert_eq!(
        spending.reserve("b", february, 90, Some(100)).expect("b"),
        Reserved::Yes
    );
    spending.settle("a", 90, 0).expect("settle");
    assert_eq!(spending.month(january()).expect("read"), held(90, 0));
    assert_eq!(spending.month(february).expect("read"), held(0, 90));
}

#[test]
fn twenty_four_months_are_kept() {
    let f = Fixture::new();
    let spending = f.open();
    let month = |index: u32| at(&format!("{}-{:02}-15T00:00:00Z", 2024 + index / 12, index % 12 + 1));
    spending.reserve("left open", month(0), 7, None).expect("open");
    for index in 1..25 {
        let id = index.to_string();
        spending.reserve(&id, month(index), 3, None).expect("reserve");
        spending.settle(&id, 3, 0).expect("settle");
    }
    assert_eq!(spending.month(month(0)).expect("read"), held(0, 0));
    assert_eq!(spending.month(month(1)).expect("read"), held(3, 0));
    let saved = f.saved();
    assert_eq!(saved["months"].as_object().map(serde_json::Map::len), Some(24));
    assert_eq!(saved["pending"], json!([]));
}

#[test]
fn a_month_older_than_all_kept_ones_still_holds_its_reservation() {
    let f = Fixture::new();
    let spending = f.open();
    let month = |index: u32| at(&format!("{}-{:02}-15T00:00:00Z", 2030 + index / 12, index % 12 + 1));
    for index in 0..24 {
        let id = index.to_string();
        spending.reserve(&id, month(index), 3, None).expect("reserve");
        spending.settle(&id, 3, 0).expect("settle");
    }
    // The clock of the PC was set back.
    let limit = Some(100);
    assert_eq!(spending.reserve("a", january(), 60, limit).expect("a"), Reserved::Yes);
    assert_eq!(spending.month(january()).expect("read"), held(0, 60));
    assert_eq!(
        spending.reserve("b", january(), 41, limit).expect("b"),
        Reserved::Refused(held(0, 60))
    );
    assert_eq!(spending.month(month(0)).expect("read"), held(0, 0));
    assert_eq!(f.saved()["months"].as_object().map(serde_json::Map::len), Some(24));
}

#[test]
fn unknown_fields_are_kept_at_the_top_and_in_a_month() {
    let f = Fixture::new();
    fs::write(
        &f.file,
        r#"{"version":1,"later":{"a":1},"months":{"2026-01":{"spent":1,"note":"kept"}}}"#,
    )
    .expect("write");
    let spending = f.open();
    spending.reserve("a", january(), 2, None).expect("a");
    spending.settle("a", 2, 0).expect("settle");
    let saved = f.saved();
    assert_eq!(saved["later"], json!({"a": 1}));
    assert_eq!(saved["months"]["2026-01"]["note"], "kept");
    assert_eq!(saved["months"]["2026-01"]["spent"], 3);
    assert_eq!(saved["version"], 1);
    // And it reads again.
    assert_eq!(f.open().month(january()).expect("read"), held(3, 0));
}

#[test]
fn a_damaged_or_newer_record_is_left_as_it_is() {
    for (content, newer) in [
        ("[", false),
        (r#"{"version":1,"months":{"2026-01":{"spent":-1}}}"#, false),
        (r#"{"version":2}"#, true),
    ] {
        let f = Fixture::new();
        fs::write(&f.file, content).expect("write");
        let spending = f.open();
        let refused = spending.reserve("a", january(), 1, None);
        match refused {
            Err(StoreError::Newer) => assert!(newer, "{content}"),
            Err(StoreError::Damaged) => assert!(!newer, "{content}"),
            other => panic!("{content}: {other:?}"),
        }
        assert!(spending.settle("a", 1, 0).is_err(), "{content}");
        assert!(spending.month(january()).is_err(), "{content}");
        assert_eq!(fs::read_to_string(&f.file).expect("file"), content);
    }
}
