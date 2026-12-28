//! `ReviewCatalog::add_files` (Rust-only, no C# counterpart): arriving files join the open list.

use std::cmp::Ordering;
use std::collections::BTreeSet;

use pr_core::abstractions::FileStat;
use pr_core::catalog::review_catalog::{Added, NewFile, ReviewCatalog};
use pr_core::catalog::stack_view::StackGroup;
use pr_core::catalog::types::CatalogEntry;
use pr_core::model::RawPairMode;
use pr_core::text::{eq_ignore_case, ignore_case_key};
use pr_core::time::DateTimeUtc;

const MODES: [RawPairMode; 3] = [RawPairMode::Separate, RawPairMode::PreferJpeg, RawPairMode::PreferRaw];

fn p(name: &str) -> String {
    format!("C:\\p\\{name}")
}

fn ps(names: &[&str]) -> Vec<String> {
    names.iter().map(|n| p(n)).collect()
}

fn by_name(a: &str, b: &str) -> Ordering {
    ignore_case_key(a).cmp(&ignore_case_key(b))
}

fn stat(length: u64) -> FileStat {
    FileStat {
        length,
        last_write_utc: DateTimeUtc::from_ticks(5).unwrap(),
    }
}

fn arrivals(paths: &[String]) -> Vec<NewFile> {
    paths
        .iter()
        .map(|path| NewFile {
            path: path.clone(),
            stat: stat(1),
        })
        .collect()
}

fn catalog(mode: RawPairMode, names: &[&str]) -> ReviewCatalog {
    let mut c = ReviewCatalog::new();
    let entries = names.iter().map(|n| CatalogEntry::new(p(n)).unwrap()).collect();
    c.reset(entries, mode, None);
    c
}

fn add(c: &mut ReviewCatalog, names: &[&str]) -> Added {
    c.add_files(&arrivals(&ps(names)), &[], by_name)
}

fn shown(c: &ReviewCatalog) -> Vec<String> {
    c.paths().to_vec()
}

fn hidden(c: &ReviewCatalog) -> Vec<String> {
    c.hidden_entries().iter().map(|e| e.path().to_owned()).collect()
}

fn current(c: &ReviewCatalog) -> String {
    c.current().map(|e| e.path().to_owned()).unwrap_or_default()
}

fn members(entry: &CatalogEntry) -> Vec<String> {
    match &entry.capture_group {
        Some(group) => group.image_paths().to_vec(),
        None => vec![entry.path().to_owned()],
    }
}

/// Entry path, image members and sidecar of every shown entry.
fn shape(c: &ReviewCatalog) -> Vec<(String, Vec<String>, Option<String>)> {
    c.entries_snapshot()
        .iter()
        .map(|entry| {
            let xmp = entry
                .capture_group
                .as_ref()
                .and_then(|g| g.xmp_path().map(str::to_owned));
            (entry.path().to_owned(), members(entry), xmp)
        })
        .collect()
}

struct Rng(u64);

impl Rng {
    fn new(seed: u64) -> Self {
        Self(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1)
    }

    fn below(&mut self, n: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 11) as usize % n.max(1)
    }

    fn shuffle<T>(&mut self, items: &mut [T]) {
        for i in (1..items.len()).rev() {
            items.swap(i, self.below(i + 1));
        }
    }
}

/// Names that pair, fail to pair (two JPEGs or RAWs) and interleave with each other in name order.
fn universe() -> Vec<String> {
    let mut all = ps(&[
        "a.cr2", "a.d.png", "a.jpg", "B.JPG", "b.cr2", "b.jpeg", "c.jpg", "c.nef", "c.raf", "d.jpg", "d.z.jpg",
        "d.z.arw", "e.cr2", "f.png", "g.jpg", "G.DNG",
    ]);
    all.push("C:\\q\\a.jpg".to_owned());
    all.push("C:\\q\\a.cr2".to_owned());
    all.sort_by(|a, b| by_name(a, b));
    all
}

#[test]
fn adding_in_any_order_equals_a_fresh_load_of_all_files() {
    let all = universe();
    let sidecars = ps(&["a.xmp", "c.jpg.xmp", "g.xmp"]);
    for mode in MODES {
        let mut fresh = ReviewCatalog::new();
        let entries = all.iter().map(|n| CatalogEntry::new(n.clone()).unwrap()).collect();
        fresh.reset(entries, mode, Some(&sidecars));
        for seed in 1..=300_u64 {
            let mut rng = Rng::new(seed);
            let mut rest = all.clone();
            rng.shuffle(&mut rest);
            let mut first = rest.split_off(rng.below(rest.len() + 1));
            first.sort_by(|a, b| by_name(a, b));
            let mut c = ReviewCatalog::new();
            let entries = first.iter().map(|n| CatalogEntry::new(n.clone()).unwrap()).collect();
            c.reset(entries, mode, Some(&sidecars));
            if !first.is_empty() {
                c.set_current(rng.below(c.count()) as i32);
            }
            while !rest.is_empty() {
                let batch = rest.split_off(rest.len() - 1 - rng.below(rest.len().min(5)));
                let stood_at = current(&c);
                let added = c.add_files(&arrivals(&batch), &sidecars, by_name);
                assert!(added.skipped.is_empty());
                assert_eq!(added.added.len() + added.joined.len(), batch.len());
                if !stood_at.is_empty() {
                    let entry = c.current().unwrap();
                    assert!(members(entry).contains(&stood_at), "{mode:?} seed {seed}");
                }
            }
            assert_eq!(shape(&c), shape(&fresh), "{mode:?} seed {seed}");
        }
    }
}

/// Every existing file is listed exactly once, shown or hidden, and `index_of` agrees.
#[test]
fn random_adds_removals_restores_and_views_keep_the_index_consistent() {
    let all = universe();
    for mode in MODES {
        for seed in 1..=60_u64 {
            let mut rng = Rng::new(seed);
            let mut c = ReviewCatalog::new();
            let mut present: BTreeSet<String> = BTreeSet::new();
            let mut removed: Vec<String> = Vec::new();
            for step in 0..200 {
                match rng.below(5) {
                    0 => {
                        let batch: Vec<String> = all.iter().filter(|_| rng.below(4) == 0).cloned().collect();
                        c.add_files(&arrivals(&batch), &[], by_name);
                        present.extend(batch.iter().cloned());
                        removed.retain(|path| !batch.contains(path));
                    }
                    1 if !present.is_empty() => {
                        let path = present.iter().nth(rng.below(present.len())).unwrap().clone();
                        let gone = c
                            .entries_snapshot()
                            .iter()
                            .chain(c.hidden_entries())
                            .map(members)
                            .find(|paths| paths.contains(&path))
                            .unwrap();
                        c.remove(&path);
                        for path in gone {
                            present.remove(&path);
                            removed.push(path);
                        }
                    }
                    2 if !removed.is_empty() => {
                        let path = removed.remove(rng.below(removed.len()));
                        assert!(c.restore(&path, rng.below(8) as i32));
                        present.insert(path);
                    }
                    3 => {
                        let visible: Vec<String> = c.paths().iter().filter(|_| rng.below(2) == 0).cloned().collect();
                        c.apply_view(&visible);
                        if let Some(first) = c.paths().first().cloned() {
                            let others = hidden(&c).into_iter().take(2).collect();
                            c.set_stack_groups(&[StackGroup {
                                shown: first,
                                others,
                                collapsed: true,
                            }]);
                        }
                    }
                    _ => {
                        c.clear_view();
                    }
                }

                let context = format!("{mode:?} seed {seed} step {step}");
                let mut listed: Vec<String> = Vec::new();
                for (at, entry) in c.entries_snapshot().iter().enumerate() {
                    for path in members(entry) {
                        assert_eq!(c.index_of(&path), at as i32, "{context}");
                        listed.push(path);
                    }
                }
                for entry in c.hidden_entries() {
                    for path in members(entry) {
                        assert_eq!(c.index_of(&path), -1, "{context}");
                        listed.push(path);
                    }
                }
                listed.sort();
                assert_eq!(listed, present.iter().cloned().collect::<Vec<_>>(), "{context}");
                assert_eq!(c.current().is_some(), c.count() > 0, "{context}");
            }
        }
    }
}

#[test]
fn an_empty_catalog_gets_the_first_photo_as_current() {
    let mut c = ReviewCatalog::new();
    add(&mut c, &["b.jpg", "a.jpg"]);
    assert_eq!(shown(&c), ps(&["a.jpg", "b.jpg"]));
    assert_eq!(c.current_index(), 0);
}

#[test]
fn a_thousand_files_are_one_change_and_keep_the_current_photo() {
    let mut c = catalog(RawPairMode::PreferJpeg, &["m.jpg"]);
    let names: Vec<String> = (0..1000).map(|i| p(&format!("f{i:04}.jpg"))).collect();
    let version = c.structural_version();
    let added = c.add_files(&arrivals(&names), &[], by_name);
    assert_eq!(added.added, names);
    assert_eq!(c.structural_version(), version + 1);
    assert_eq!(c.count(), 1001);
    assert_eq!(c.current_index(), 1000);
    assert_eq!(current(&c), p("m.jpg"));
}

#[test]
fn listed_repeated_and_blank_paths_are_skipped_without_a_change() {
    let mut c = catalog(RawPairMode::PreferJpeg, &["a.jpg", "a.cr2"]);
    let version = c.structural_version();
    let added = add(&mut c, &["A.JPG", "a.CR2"]);
    assert_eq!(added.skipped, ps(&["A.JPG", "a.CR2"]));
    assert_eq!(c.structural_version(), version);
    assert!(!c.tracks_base_order());
    let added = c.add_files(&arrivals(&[" ".to_owned(), p("b.jpg"), p("B.jpg")]), &[], by_name);
    assert_eq!(added.added, ps(&["b.jpg"]));
    assert_eq!(added.skipped, vec![" ".to_owned(), p("B.jpg")]);
}

#[test]
fn videos_are_listed_only_when_the_list_shows_them() {
    let mut c = catalog(RawPairMode::Separate, &["a.jpg"]);
    assert_eq!(add(&mut c, &["b.mp4"]).skipped, ps(&["b.mp4"]));
    c.set_videos_listed(true);
    assert_eq!(add(&mut c, &["b.mp4"]).added, ps(&["b.mp4"]));
}

#[test]
fn a_raw_that_sorts_first_moves_its_pair_to_its_place() {
    let mut c = catalog(RawPairMode::PreferJpeg, &["a.d.png", "a.jpg"]);
    c.set_current(1);
    let added = add(&mut c, &["a.cr2"]);
    assert_eq!(added.joined, ps(&["a.cr2"]));
    assert!(added.added.is_empty());
    assert_eq!(shown(&c), ps(&["a.jpg", "a.d.png"]));
    assert_eq!(current(&c), p("a.jpg"));
}

#[test]
fn the_representative_of_a_new_pair_brings_its_own_stat_or_keeps_the_known_one() {
    for (mode, length) in [(RawPairMode::PreferJpeg, 7), (RawPairMode::PreferRaw, 1)] {
        let mut c = ReviewCatalog::new();
        let entry = CatalogEntry::new(p("a.jpg")).unwrap();
        c.reset(
            vec![entry.with_metadata(7, DateTimeUtc::from_ticks(5).unwrap(), Some(3), Some(2))],
            mode,
            None,
        );
        add(&mut c, &["a.cr2"]);
        assert_eq!(c.current().unwrap().length, Some(length), "{mode:?}");
    }
}

#[test]
fn a_path_removed_earlier_takes_its_old_place_again() {
    let mut c = catalog(RawPairMode::Separate, &["a.jpg", "b.jpg", "c.jpg"]);
    c.apply_view(&ps(&["a.jpg", "b.jpg", "c.jpg"]));
    c.clear_view();
    c.remove(&p("b.jpg"));
    // An order that would put an unknown file first.
    c.add_files(&arrivals(&ps(&["b.jpg"])), &[], |a, b| by_name(b, a));
    assert_eq!(shown(&c), ps(&["a.jpg", "b.jpg", "c.jpg"]));
}

#[test]
fn an_undo_after_an_add_returns_the_photo_to_its_place() {
    let mut c = catalog(RawPairMode::Separate, &["b.jpg", "c.jpg", "d.jpg"]);
    add(&mut c, &["a.jpg"]);
    c.remove(&p("c.jpg"));
    assert!(c.restore(&p("c.jpg"), 0));
    assert_eq!(shown(&c), ps(&["a.jpg", "b.jpg", "c.jpg", "d.jpg"]));
}

#[test]
fn with_a_view_a_new_photo_is_hidden_and_left_to_the_caller() {
    let mut c = catalog(RawPairMode::Separate, &["a.jpg", "c.jpg", "d.jpg"]);
    c.apply_view(&ps(&["d.jpg", "a.jpg"]));
    c.set_current(1);
    assert_eq!(add(&mut c, &["b.jpg"]).added, ps(&["b.jpg"]));
    assert_eq!(shown(&c), ps(&["d.jpg", "a.jpg"]));
    assert_eq!(current(&c), p("a.jpg"));
    assert_eq!(hidden(&c), ps(&["c.jpg", "b.jpg"]));
    assert_eq!(c.take_unplaced(), ps(&["b.jpg"]));
    c.clear_view();
    assert_eq!(shown(&c), ps(&["a.jpg", "b.jpg", "c.jpg", "d.jpg"]));
}

#[test]
fn a_view_that_has_nothing_left_shows_what_arrives() {
    let mut c = catalog(RawPairMode::Separate, &["a.jpg"]);
    c.apply_view(&ps(&["a.jpg"]));
    c.remove(&p("a.jpg"));
    assert!(add(&mut c, &["b.jpg"]).view_ended);
    assert_eq!(shown(&c), ps(&["b.jpg"]));
    assert_eq!(c.current_index(), 0);
    assert!(!c.view_active());
    assert!(!add(&mut c, &["c.jpg"]).view_ended);
}

#[test]
fn a_sidecar_that_arrives_later_joins_its_capture() {
    let mut c = catalog(RawPairMode::PreferJpeg, &["a.jpg", "a.cr2"]);
    let version = c.structural_version();
    let xmp = ps(&["a.xmp"]);
    c.add_files(&[], &xmp, by_name);
    assert_eq!(shape(&c)[0].2, Some(p("a.xmp")));
    assert_eq!(c.structural_version(), version + 1);
    c.add_files(&[], &xmp, by_name);
    assert_eq!(c.structural_version(), version + 1);
}

#[test]
fn a_late_sidecar_reaches_a_hidden_capture_in_a_call_with_other_files() {
    let mut c = catalog(RawPairMode::PreferJpeg, &["a.jpg", "a.cr2", "b.jpg"]);
    c.apply_view(&ps(&["b.jpg"]));
    c.add_files(&arrivals(&ps(&["c.jpg"])), &ps(&["a.jpg.xmp"]), by_name);
    c.clear_view();
    assert_eq!(shape(&c)[0].2, Some(p("a.jpg.xmp")));
}

#[test]
fn a_removed_pair_still_counts_as_its_first_file_when_others_arrive() {
    let mut c = catalog(RawPairMode::PreferJpeg, &["a.cr2", "a.jpg", "z.jpg"]);
    add(&mut c, &["x.jpg"]);
    let group = c.entries_snapshot()[0].capture_group.clone();
    c.remove(&p("a.jpg"));
    add(&mut c, &["a.d.png"]);
    assert!(c.restore_members(&ps(&["a.jpg", "a.cr2"]), 0, group.as_ref(), true));
    assert_eq!(shown(&c), ps(&["a.jpg", "a.d.png", "x.jpg", "z.jpg"]));
}

#[test]
fn a_photo_removed_before_the_first_add_returns_to_its_place() {
    let mut c = catalog(RawPairMode::Separate, &["b.jpg", "c.jpg", "d.jpg"]);
    c.remove(&p("c.jpg"));
    add(&mut c, &["a.jpg"]);
    assert!(c.restore(&p("c.jpg"), 1));
    assert_eq!(shown(&c), ps(&["a.jpg", "b.jpg", "c.jpg", "d.jpg"]));
}

#[test]
fn a_collapsed_stack_stays_and_follows_a_new_pair() {
    let mut c = catalog(RawPairMode::PreferRaw, &["a.jpg", "b.jpg", "c.jpg"]);
    c.apply_view(&ps(&["a.jpg", "c.jpg"]));
    let stack = StackGroup {
        shown: p("a.jpg"),
        others: ps(&["b.jpg"]),
        collapsed: true,
    };
    c.set_stack_groups(std::slice::from_ref(&stack));
    add(&mut c, &["d.jpg"]);
    assert_eq!(c.stack_groups(), [stack]);
    add(&mut c, &["a.cr2"]);
    assert_eq!(shown(&c), ps(&["a.cr2", "c.jpg"]));
    assert!(eq_ignore_case(&c.stack_groups()[0].shown, &p("a.cr2")));
}

#[cfg(debug_assertions)]
#[test]
#[should_panic(expected = "ReviewCatalog.AddFiles called on thread")]
fn add_files_on_another_thread_panics() {
    let mut c = std::thread::spawn(|| {
        let mut c = ReviewCatalog::new();
        c.bind_to_current_thread();
        c
    })
    .join()
    .unwrap();
    add(&mut c, &["a.jpg"]);
}
