//! The stored results of the photo analysis on real files under a `TempRoot`. Rust-only, no C# counterpart.

use std::fs;
use std::path::PathBuf;
use std::sync::{Arc, Barrier};
use std::thread;
use std::time::Duration;

use pr_core::abstractions::FileStat;
use pr_core::analysis::answer::Description;
use pr_core::file_actions::rename::PathKeyMap;
use pr_core::io::physical::PhysicalFileSystem;
use pr_core::library::analysis_results::{AnalysisResults, MAX_RESULTS, StoredResult};
use pr_core::library::json_store::StoreError;
use pr_core::time::DateTimeUtc;
use pr_test_support::{FakeFileSystem, FsOp, TempRoot};
use serde_json::{Value, json};

const MODIFIED: &str = "2026-12-01T10:00:00.25Z";

struct Fixture {
    _root: TempRoot,
    file: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        let root = TempRoot::new("analysis-results");
        let file = root.path().join("data").join("analysis-results.json");
        Self { _root: root, file }
    }

    fn store(&self) -> AnalysisResults {
        AnalysisResults::new(Arc::new(PhysicalFileSystem), self.file.clone())
    }

    fn load(&self) -> Vec<StoredResult> {
        self.store().load().expect("load")
    }

    fn put(&self, content: &[u8]) {
        fs::create_dir_all(self.file.parent().expect("folder")).expect("folder");
        fs::write(&self.file, content).expect("write");
    }

    fn document(&self) -> Value {
        serde_json::from_slice(&fs::read(&self.file).expect("file")).expect("JSON")
    }
}

fn result(path: &str) -> StoredResult {
    StoredResult {
        path: path.to_owned(),
        length: 1000,
        modified: MODIFIED.to_owned(),
        model: "claude-opus-5-6".to_owned(),
        at: "2026-12-02T08:30:00Z".to_owned(),
        language: "en".to_owned(),
        description: Description {
            title: "Boats".to_owned(),
            caption: "Two boats\nat dawn.".to_owned(),
            keywords: vec!["boat".to_owned(), "dawn".to_owned()],
            technical: "Well exposed.".to_owned(),
            aesthetic: "Calm.".to_owned(),
            rating: 4,
        },
        cost: 16_276_000,
        applied_keywords: false,
        applied_rating: false,
    }
}

fn stat(length: u64, modified: &str) -> FileStat {
    FileStat {
        length,
        last_write_utc: DateTimeUtc::parse_json(modified).expect("time").0,
    }
}

fn paths(results: &[StoredResult]) -> Vec<&str> {
    results.iter().map(|result| result.path.as_str()).collect()
}

#[test]
fn without_a_file_there_is_nothing_and_nothing_is_created() {
    let f = Fixture::new();
    let store = f.store();
    assert_eq!(store.load().expect("load"), []);
    store.put(&[]).expect("put");
    store.mark_applied(r"D:\Photos\1.jpg", true, true).expect("mark");
    let one = [r"D:\Photos\1.jpg".to_owned()];
    store.mark_applied_many(&one, true, true).expect("mark");
    store.mark_not_applied_many(&one, true, true).expect("unmark");
    let same = stat(1000, MODIFIED);
    store.restat(r"D:\Photos\1.jpg", &same, &same).expect("restat");
    store.forget(None).expect("forget");
    assert!(!f.file.parent().expect("folder").exists());
}

#[test]
fn a_result_is_read_back_and_replaced_by_one_of_another_case_of_the_path() {
    let f = Fixture::new();
    let first = result(r"D:\Photos\Ảnh.jpg");
    let other = result(r"D:\Photos\2.jpg");
    f.store().put(&[first.clone(), other.clone()]).expect("put");
    assert_eq!(f.load(), [first, other.clone()]);

    let mut newer = result(r"d:\photos\ảnh.JPG");
    newer.cost = 1;
    let mut newest = newer.clone();
    newest.cost = 2;
    f.store().put(&[newer, newest.clone()]).expect("put");
    assert_eq!(f.load(), [other, newest]);
}

#[test]
fn the_oldest_entries_go_beyond_the_limit_by_time_not_by_text() {
    let f = Fixture::new();
    let mut results: Vec<StoredResult> = (0..=MAX_RESULTS)
        .map(|n| result(&format!(r"D:\Photos\{n}.jpg")))
        .collect();
    // As texts the later of these two sorts first.
    results[7].at = "2026-01-01T00:00:00Z".to_owned();
    results[3].at = "2026-01-01T00:00:00.5Z".to_owned();
    f.store().put(&results).expect("put");

    results.remove(7);
    assert_eq!(f.load(), results);
}

#[test]
fn restat_moves_only_the_entry_that_matches_the_old_file() {
    let f = Fixture::new();
    let path = r"D:\Photos\1.jpg";
    f.store().put(&[result(path)]).expect("put");
    f.store().mark_applied(r"d:\PHOTOS\1.jpg", false, true).expect("mark");
    let before = stat(1000, MODIFIED);
    let after = stat(1200, "2026-12-03T00:00:00Z");

    for other in [stat(999, MODIFIED), stat(1000, "2026-12-01T10:00:00Z")] {
        f.store().restat(path, &other, &after).expect("restat");
        assert!(f.load()[0].matches(&before));
    }
    f.store().restat(r"d:\photos\1.JPG", &before, &after).expect("restat");
    let loaded = f.load().remove(0);
    assert!(loaded.matches(&after) && !loaded.matches(&before));
    assert_eq!(loaded.modified, "2026-12-03T00:00:00Z");
    assert!(loaded.applied_rating && !loaded.applied_keywords);

    f.store().mark_applied(path, true, false).expect("mark");
    let marked = f.load().remove(0);
    assert!(marked.applied_rating && marked.applied_keywords);

    f.store().put(&[result(path)]).expect("put");
    assert_eq!(f.load(), [result(path)]);
}

#[test]
fn forget_removes_some_results_or_all() {
    let f = Fixture::new();
    let all = [result(r"D:\a.jpg"), result(r"D:\b.jpg"), result(r"D:\c.jpg")];
    f.store().put(&all).expect("put");
    let gone = [r"d:\A.JPG".to_owned(), r"D:\c.jpg".to_owned()];
    f.store().forget(Some(&gone)).expect("forget");
    assert_eq!(paths(&f.load()), [r"D:\b.jpg"]);
    f.store().forget(None).expect("forget");
    assert_eq!(f.load(), []);
    assert_eq!(f.document()["results"], json!([]));
}

#[test]
fn a_renamed_file_takes_its_result_along() {
    let f = Fixture::new();
    let renames = |pairs: &[(&str, &str)]| {
        pairs
            .iter()
            .map(|(from, to)| ((*from).to_owned(), (*to).to_owned()))
            .collect::<PathKeyMap>()
    };
    f.store()
        .rename(&renames(&[(r"D:\a.jpg", r"D:\z.jpg")]))
        .expect("no file");
    assert!(!f.file.exists());

    // `c` holds a stale result that the one of `b` replaces; nothing comes to `a`, so it stays.
    f.store()
        .put(&[result(r"D:\a.jpg"), result(r"D:\b.jpg"), result(r"D:\c.jpg")])
        .expect("put");
    let moved = renames(&[(r"d:\B.jpg", r"D:\c.jpg"), (r"D:\gone.jpg", r"D:\a.jpg")]);
    f.store().rename(&moved).expect("rename");
    assert_eq!(paths(&f.load()), [r"D:\a.jpg", r"D:\c.jpg"]);
    // A second time there is nothing left to move.
    f.store().rename(&moved).expect("rename");
    assert_eq!(paths(&f.load()), [r"D:\a.jpg", r"D:\c.jpg"]);
}

#[test]
fn an_entry_outside_the_limits_is_not_listed_and_unknown_fields_stay() {
    let f = Fixture::new();
    f.store().put(&[result(r"D:\1.jpg"), result(r"D:\2.jpg")]).expect("put");
    let mut document = f.document();
    document["later"] = json!(true);
    document["results"][0]["description"]["rating"] = json!(9);
    document["results"][1]["description"]["title"] = json!("t".repeat(200));
    document["results"][1]["extra"] = json!("kept");
    f.put(document.to_string().as_bytes());
    let written = fs::read(&f.file).expect("file");

    let loaded = f.load();
    assert_eq!(paths(&loaded), [r"D:\2.jpg"]);
    assert_eq!(loaded[0].description.title, format!("{}\u{2026}", "t".repeat(119)));
    assert_eq!(fs::read(&f.file).expect("file"), written);

    f.store().mark_applied(r"D:\2.jpg", true, false).expect("mark");
    let after = f.document();
    assert_eq!(after["later"], json!(true));
    assert_eq!(after["results"][0]["description"]["rating"], json!(9));
    assert_eq!(after["results"][1]["extra"], json!("kept"));
}

#[test]
fn an_entry_with_a_field_that_cannot_be_read_is_not_listed() {
    let f = Fixture::new();
    for (field, value) in [
        ("path", json!("")),
        ("length", json!(-1)),
        ("modified", json!("yesterday")),
        ("at", json!("")),
        ("model", json!("m".repeat(65))),
        ("language", json!(1)),
        ("cost", json!("free")),
        ("appliedRating", json!("yes")),
        ("description", json!("text")),
    ] {
        f.store().forget(None).expect("forget");
        f.store().put(&[result(r"D:\1.jpg")]).expect("put");
        let mut document = f.document();
        document["results"][0][field] = value;
        f.put(document.to_string().as_bytes());
        assert_eq!(f.load(), [], "{field}");
    }
}

#[test]
fn a_damaged_or_newer_file_is_never_overwritten() {
    for (content, newer) in [
        ("not json", false),
        ("[]", false),
        (r#"{"version":1,"results":{}}"#, false),
        (r#"{"version":2,"results":[]}"#, true),
    ] {
        let f = Fixture::new();
        f.put(content.as_bytes());
        let store = f.store();
        let same = stat(1000, MODIFIED);
        let outcomes = [
            store.load().map(drop),
            store.put(&[result(r"D:\1.jpg")]),
            store.mark_applied(r"D:\1.jpg", true, true),
            store.restat(r"D:\1.jpg", &same, &same),
            store.forget(None),
        ];
        for outcome in outcomes {
            match outcome {
                Err(StoreError::Newer) => assert!(newer, "{content}"),
                Err(StoreError::Damaged) => assert!(!newer, "{content}"),
                other => panic!("{content}: {other:?}"),
            }
        }
        assert_eq!(fs::read_to_string(&f.file).expect("file"), content);
    }
}

#[test]
fn two_stores_writing_at_once_lose_nothing() {
    let f = Fixture::new();
    let start = Barrier::new(2);
    thread::scope(|scope| {
        for window in 0..2 {
            let store = f.store().with_lock_wait(Duration::from_secs(60));
            let start = &start;
            scope.spawn(move || {
                start.wait();
                for photo in 0..10 {
                    store.put(&[result(&format!(r"D:\{window}\{photo}.jpg"))]).expect("put");
                }
            });
        }
    });
    assert_eq!(f.load().len(), 20);
}

#[test]
fn a_held_lock_is_reported_and_nothing_is_written() {
    use std::os::windows::fs::OpenOptionsExt;

    let f = Fixture::new();
    f.store().put(&[result(r"D:\1.jpg")]).expect("put");
    let before = fs::read(&f.file).expect("file");
    let mut lock = f.file.clone().into_os_string();
    lock.push(".lock");
    let held = fs::OpenOptions::new()
        .write(true)
        .share_mode(0)
        .open(&lock)
        .expect("lock");

    let store = f.store().with_lock_wait(Duration::ZERO);
    assert!(matches!(store.put(&[result(r"D:\2.jpg")]), Err(StoreError::Busy)));
    assert!(matches!(store.load(), Err(StoreError::Busy)));
    drop(held);

    assert_eq!(fs::read(&f.file).expect("file"), before);
}

#[test]
fn marking_many_gives_the_file_of_a_loop_of_single_marks() {
    let seed = Fixture::new();
    let names = [r"D:\a.jpg", r"D:\b.jpg", r"D:\c.jpg", r"D:\d.jpg"];
    seed.store().put(&names.map(result)).expect("put");
    let mut document = seed.document();
    document["later"] = json!(true);
    // Entries this build cannot list, one of them a second one of `a`.
    let mut again = document["results"][0].clone();
    again["path"] = json!(r"D:\A.JPG");
    again["cost"] = json!("free");
    document["results"][1]["description"]["rating"] = json!(9);
    // Flags that are set already, or not there.
    document["results"][2]["appliedKeywords"] = json!(true);
    document["results"][2]
        .as_object_mut()
        .expect("entry")
        .remove("appliedRating");
    let list = document["results"].as_array_mut().expect("list");
    list.push(again);
    list.push(json!("not an entry"));
    let content = document.to_string();
    let paths = [r"d:\A.JPG", r"D:\b.jpg", r"D:\unknown.jpg", r"D:\a.jpg", r"D:\c.jpg"].map(str::to_owned);

    for (keywords, rating) in [(true, false), (false, true), (true, true)] {
        let (many, single) = (Fixture::new(), Fixture::new());
        many.put(content.as_bytes());
        single.put(content.as_bytes());
        for set in [true, false] {
            let store = single.store();
            for path in &paths {
                if set {
                    store.mark_applied(path, keywords, rating).expect("mark");
                } else {
                    store.mark_not_applied(path, keywords, rating).expect("unmark");
                }
            }
            if set {
                many.store().mark_applied_many(&paths, keywords, rating).expect("mark");
            } else {
                many.store()
                    .mark_not_applied_many(&paths, keywords, rating)
                    .expect("unmark");
            }
            assert_eq!(
                fs::read(&many.file).expect("file"),
                fs::read(&single.file).expect("file")
            );
            let after = many.document();
            for at in [0_usize, 1, 2, 4] {
                let entry = &after["results"][at];
                if keywords {
                    assert_eq!(entry["appliedKeywords"], json!(set), "{at}");
                }
                if rating {
                    assert_eq!(entry["appliedRating"], json!(set), "{at}");
                }
            }
            assert_eq!(after["results"][3]["appliedKeywords"], json!(false));
            assert_eq!(after["results"][3]["appliedRating"], json!(false));
            assert_eq!(after["results"][5], json!("not an entry"));
            assert_eq!(after["later"], json!(true));
        }
    }
}

#[test]
fn marking_many_replaces_the_file_once() {
    let root = TempRoot::new("analysis-marks");
    // The lock file is a real one, so its folder has to be.
    let file = root.path().join("analysis-results.json");
    let fake = Arc::new(FakeFileSystem::new());
    let store = AnalysisResults::new(fake.clone(), file);
    let names = [r"D:\a.jpg", r"D:\b.jpg", r"D:\c.jpg"];
    store.put(&names.map(result)).expect("put");
    let paths = names.map(str::to_owned);
    let writes = |change: &dyn Fn() -> Result<(), StoreError>| {
        fake.reset_counts();
        change().expect("change");
        fake.count(FsOp::WriteAtomic)
    };

    assert_eq!(writes(&|| store.mark_applied_many(&paths, true, true)), 1);
    assert_eq!(writes(&|| store.mark_applied_many(&paths, true, true)), 0);
    assert_eq!(writes(&|| store.mark_applied_many(&[], true, true)), 0);
    let unknown = [r"D:\unknown.jpg".to_owned()];
    assert_eq!(writes(&|| store.mark_not_applied_many(&unknown, true, true)), 0);
    assert_eq!(writes(&|| store.mark_not_applied_many(&paths, false, true)), 1);
    assert_eq!(writes(&|| store.mark_not_applied_many(&paths, false, true)), 0);
    let loaded = store.load().expect("load");
    assert!(
        loaded
            .iter()
            .all(|result| result.applied_keywords && !result.applied_rating)
    );
}

#[test]
fn restat_of_a_path_without_a_result_does_not_read_an_unchanged_file_again() {
    let root = TempRoot::new("analysis-restat");
    // The lock file is a real one, so its folder has to be.
    let file = root.path().join("analysis-results.json");
    let fake = Arc::new(FakeFileSystem::new());
    let store = AnalysisResults::new(fake.clone(), file.clone());
    store.put(&[result(r"D:\a.jpg")]).expect("put");
    let before = stat(1000, MODIFIED);
    let after = stat(1200, "2026-12-03T00:00:00Z");
    let reads = |path: &str| {
        fake.reset_counts();
        store.restat(path, &before, &after).expect("restat");
        fake.count(FsOp::OpenRead)
    };

    assert_eq!(reads(r"D:\x.jpg"), 1);
    assert_eq!(reads(r"D:\y.jpg"), 0);

    // Another window adds a result: the file has another length.
    AnalysisResults::new(fake.clone(), file.clone())
        .put(&[result(r"D:\x.jpg")])
        .expect("put");
    assert_eq!(reads(r"d:\X.jpg"), 1);
    assert!(store.load().expect("load")[1].matches(&after));

    // That restat wrote the file, so it is read once more.
    assert_eq!(reads(r"D:\y.jpg"), 1);
    assert_eq!(reads(r"D:\y.jpg"), 0);

    // The same length at another time is another file too.
    let (later, _) = DateTimeUtc::parse_json("2030-01-01T00:00:00Z").expect("time");
    fake.set_last_write(&file, later);
    assert_eq!(reads(r"D:\y.jpg"), 1);

    assert_eq!(reads(r"D:\a.jpg"), 1);
    assert!(store.load().expect("load")[0].matches(&after));
}
