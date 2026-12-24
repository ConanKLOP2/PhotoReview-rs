//! Multi-select S6: taking a batch out of `ReviewCatalog` and putting it back (Rust-only, no C# counterpart).

use pr_core::catalog::batch_view::TakenOut;
use pr_core::catalog::review_catalog::ReviewCatalog;
use pr_core::catalog::types::CatalogEntry;
use pr_core::model::RawPairMode;
use pr_core::time::DateTimeUtc;

fn p(name: &str) -> String {
    format!("C:\\p\\{name}")
}

fn ps(names: &[&str]) -> Vec<String> {
    names.iter().map(|n| p(n)).collect()
}

/// Every file has its own size, time and dimensions, so a lost or swapped entry shows.
fn entry(path: String, seed: i32) -> CatalogEntry {
    let mut entry = CatalogEntry::new(path).unwrap();
    entry.length = Some(i64::from(seed) + 1);
    entry.last_write_utc = DateTimeUtc::from_ticks(i64::from(seed) + 1);
    entry.width = Some(seed + 2);
    entry.height = Some(seed + 3);
    entry
}

fn catalog_in(mode: RawPairMode, names: &[&str]) -> ReviewCatalog {
    let mut c = ReviewCatalog::new();
    let entries = names.iter().zip(0..).map(|(n, i)| entry(p(n), i)).collect();
    c.reset(entries, mode, None);
    c
}

fn catalog(names: &[&str]) -> ReviewCatalog {
    catalog_in(RawPairMode::Separate, names)
}

fn shown(c: &ReviewCatalog) -> Vec<String> {
    c.paths().to_vec()
}

fn current(c: &ReviewCatalog) -> String {
    c.current().map(|e| e.path().to_owned()).unwrap_or_default()
}

fn taken_paths(taken: &[TakenOut]) -> Vec<String> {
    taken.iter().map(|t| t.entry.path().to_owned()).collect()
}

const NAMES: [&str; 6] = ["a.jpg", "b.jpg", "c.jpg", "d.jpg", "e.jpg", "f.jpg"];

#[test]
fn take_out_any_subset_put_back_returns_each_to_its_place() {
    let views: [Option<&[&str]>; 4] = [
        None,
        // Filter.
        Some(&["a.jpg", "c.jpg", "d.jpg", "f.jpg"]),
        // Sort.
        Some(&["d.jpg", "f.jpg", "a.jpg", "e.jpg", "c.jpg", "b.jpg"]),
        // Filter and sort.
        Some(&["e.jpg", "b.jpg", "d.jpg", "a.jpg"]),
    ];
    for view in views {
        let fresh = || {
            let mut c = catalog(&NAMES);
            if let Some(view) = view {
                c.apply_view(&ps(view));
            }
            c
        };
        let before = fresh().entries_snapshot();
        let hidden = fresh().hidden_entries().to_vec();
        for mask in 1_u32..(1 << before.len()) {
            for start in 0..before.len() {
                let mut c = fresh();
                c.set_current(start as i32);
                // Named last first: the order of the request does not matter.
                let picked: Vec<String> = (0..before.len())
                    .rev()
                    .filter(|i| mask & (1 << *i) != 0)
                    .map(|i| before[i].path().to_owned())
                    .collect();
                let expected_current = (start..before.len())
                    .chain((0..start).rev())
                    .find(|i| mask & (1 << *i) == 0)
                    .map(|i| before[i].path().to_owned());

                let taken = c.take_out(&picked);

                assert_eq!(taken.len(), picked.len(), "{view:?} {mask} {start}");
                let dropped = expected_current.is_none() && !hidden.is_empty();
                assert_eq!(c.take_view_dropped(), dropped, "{view:?} {mask} {start}");
                if let Some(expected) = &expected_current {
                    assert_eq!(&current(&c), expected, "{view:?} {mask} {start}");
                }
                let stood_at = current(&c);

                assert_eq!(c.put_back(taken), picked.len());

                if dropped {
                    assert_eq!(c.entries_snapshot(), catalog(&NAMES).entries_snapshot());
                } else {
                    assert_eq!(c.entries_snapshot(), before, "{view:?} {mask} {start}");
                    assert_eq!(c.hidden_entries(), hidden.as_slice());
                }
                assert!(!c.has_unplaced());
                if stood_at.is_empty() {
                    assert_eq!(c.current_index(), 0);
                } else {
                    assert_eq!(current(&c), stood_at, "{view:?} {mask} {start}");
                }
            }
        }
    }
}

#[test]
fn put_back_some_of_the_batch_keeps_their_order_and_the_others_can_follow() {
    let mut c = catalog(&NAMES);
    let taken = c.take_out(&ps(&["B.JPG", "c.jpg", "e.jpg", "nothing.jpg", " "]));
    assert_eq!(taken_paths(&taken), ps(&["b.jpg", "c.jpg", "e.jpg"]));
    assert_eq!(taken.iter().map(|t| t.index).collect::<Vec<_>>(), [1, 2, 4]);

    assert_eq!(c.put_back(vec![taken[2].clone()]), 1);
    assert_eq!(shown(&c), ps(&["a.jpg", "d.jpg", "e.jpg", "f.jpg"]));
    assert_eq!(c.put_back(taken), 2, "the listed one is left out");
    assert_eq!(shown(&c), ps(&NAMES));
}

#[test]
fn take_out_of_nothing_listed_changes_nothing() {
    let mut c = catalog(&["a.jpg", "b.jpg"]);
    let version = c.structural_version();
    assert!(c.take_out(&ps(&["x.jpg"])).is_empty());
    assert!(c.take_out(&[]).is_empty());
    assert_eq!(c.put_back(Vec::new()), 0);
    assert_eq!(c.structural_version(), version);
    assert!(!c.tracks_base_order());
}

#[test]
fn take_out_starts_the_base_order_so_a_later_view_keeps_the_place() {
    let mut c = catalog(&["a.jpg", "b.jpg", "c.jpg", "d.jpg"]);
    let taken = c.take_out(&ps(&["b.jpg"]));
    assert!(c.tracks_base_order());
    assert_eq!(c.base_paths(), ps(&["a.jpg", "b.jpg", "c.jpg", "d.jpg"]));

    c.apply_view(&ps(&["d.jpg", "c.jpg", "a.jpg"]));
    c.put_back(taken);

    assert!(c.has_unplaced(), "the sorted view never ordered it");
    assert_eq!(c.take_unplaced(), ps(&["b.jpg"]));
    c.clear_view();
    assert_eq!(shown(&c), ps(&["a.jpg", "b.jpg", "c.jpg", "d.jpg"]));
}

#[test]
fn put_back_after_the_order_was_replaced_uses_the_old_index() {
    let mut c = catalog(&["a.jpg", "b.jpg", "c.jpg", "d.jpg"]);
    let taken = c.take_out(&ps(&["b.jpg", "d.jpg"]));
    assert!(c.replace_order(&ps(&["c.jpg", "a.jpg"])));
    assert_eq!(c.put_back(taken), 2);
    assert_eq!(shown(&c), ps(&["c.jpg", "b.jpg", "a.jpg", "d.jpg"]));
}

#[test]
fn put_back_a_photo_the_new_base_order_does_not_know_joins_it() {
    let mut c = catalog(&["a.jpg", "b.jpg", "c.jpg"]);
    let taken = c.take_out(&ps(&["b.jpg"]));
    assert!(c.replace_order(&ps(&["c.jpg", "a.jpg"])));
    c.apply_view(&ps(&["c.jpg", "a.jpg"]));
    c.put_back(taken);
    assert_eq!(shown(&c), ps(&["c.jpg", "b.jpg", "a.jpg"]));
    assert_eq!(c.base_paths(), ps(&["c.jpg", "b.jpg", "a.jpg"]));
}

#[test]
fn take_out_by_either_member_takes_the_whole_pair_once() {
    for mode in [RawPairMode::PreferJpeg, RawPairMode::PreferRaw] {
        for named in [&["a.jpg"][..], &["a.cr2"], &["a.jpg", "a.cr2"]] {
            let mut c = catalog_in(mode, &["a.jpg", "a.cr2", "b.jpg", "b.cr2", "c.jpg"]);
            let before = c.entries_snapshot();

            let taken = c.take_out(&ps(named));

            assert_eq!(taken.len(), 1, "{mode:?} {named:?}");
            assert_eq!(taken[0].entry, before[0]);
            assert_eq!(c.index_of(&p("a.jpg")), -1);
            assert_eq!(c.index_of(&p("a.cr2")), -1);
            assert_eq!(c.put_back(taken), 1);
            assert_eq!(c.entries_snapshot(), before);
        }
    }
}

#[test]
fn put_back_replaces_the_surviving_member_of_a_partly_deleted_pair() {
    for view in [None, Some(&["a.jpg", "b.jpg"][..])] {
        for survivor in ["a.jpg", "a.cr2"] {
            let mut c = catalog_in(RawPairMode::PreferJpeg, &["a.jpg", "a.cr2", "b.jpg", "c.jpg"]);
            if let Some(view) = view {
                c.apply_view(&ps(view));
            }
            let before = c.entries_snapshot();
            let hidden = c.hidden_entries().to_vec();
            assert_eq!(hidden.is_empty(), view.is_none());
            let group = before[0].capture_group.clone();
            let taken = c.take_out(&ps(&["a.jpg"]));
            assert!(c.restore_members(&ps(&[survivor]), 0, group.as_ref(), true));
            c.set_current(0);
            assert_eq!(current(&c), p(survivor));

            assert_eq!(c.put_back(taken), 1);

            assert_eq!(c.entries_snapshot(), before, "{view:?} {survivor}");
            assert_eq!(c.hidden_entries(), hidden.as_slice(), "{view:?} {survivor}");
            assert_eq!(current(&c), p("a.jpg"));
        }
    }
}

#[test]
fn put_back_a_pair_that_is_already_listed_is_left_out() {
    let mut c = catalog_in(RawPairMode::PreferJpeg, &["a.jpg", "a.cr2", "b.jpg"]);
    let taken = c.take_out(&ps(&["a.jpg"]));
    assert_eq!(c.put_back(taken.clone()), 1);
    let version = c.structural_version();
    assert_eq!(c.put_back(taken), 0);
    assert_eq!(c.structural_version(), version);
    assert_eq!(shown(&c), ps(&["a.jpg", "b.jpg"]));
}

#[test]
fn take_out_of_every_shown_photo_drops_the_view_and_names_them_all() {
    let mut c = catalog_in(RawPairMode::PreferJpeg, &["a.jpg", "b.jpg", "b.cr2", "c.jpg", "d.jpg"]);
    c.apply_view(&ps(&["a.jpg", "b.jpg"]));

    let taken = c.take_out(&ps(&["a.jpg", "b.jpg"]));

    assert!(c.take_view_dropped());
    assert!(!c.view_active());
    assert_eq!(c.dropped_paths(), ps(&["a.jpg", "b.jpg", "b.cr2"]));
    assert_eq!(shown(&c), ps(&["c.jpg", "d.jpg"]));
    assert_eq!(current(&c), p("c.jpg"));
    assert_eq!(c.put_back(taken), 2);
    assert_eq!(shown(&c), ps(&["a.jpg", "b.jpg", "c.jpg", "d.jpg"]));
}

#[test]
fn take_out_that_does_not_empty_a_view_names_no_dropped_photos() {
    // Everything goes and nothing is hidden: the list is empty, no view was dropped.
    let mut c = catalog(&["a.jpg", "b.jpg"]);
    c.take_out(&ps(&["a.jpg", "b.jpg"]));
    assert_eq!(c.current_index(), -1);
    assert!(!c.take_view_dropped());
    assert!(c.dropped_paths().is_empty());

    // A photo stays hidden, but the shown list is not emptied.
    let mut c = catalog(&["a.jpg", "b.jpg", "c.jpg"]);
    c.apply_view(&ps(&["a.jpg", "b.jpg"]));
    c.take_out(&ps(&["a.jpg"]));
    assert!(c.view_active());
    assert!(c.dropped_paths().is_empty());
}

#[test]
fn take_out_reaches_a_hidden_photo() {
    let mut c = catalog(&["a.jpg", "b.jpg", "c.jpg"]);
    c.apply_view(&ps(&["a.jpg", "c.jpg"]));
    let taken = c.take_out(&ps(&["b.jpg"]));
    assert_eq!((taken_paths(&taken), taken[0].index), (ps(&["b.jpg"]), -1));
    assert_eq!(c.hidden_count(), 0);
    assert_eq!(c.put_back(taken), 1);
    c.clear_view();
    assert_eq!(shown(&c), ps(&["a.jpg", "b.jpg", "c.jpg"]));
}

#[test]
fn a_batch_over_the_remembered_limit_keeps_every_stat() {
    let mut c = ReviewCatalog::new();
    let entries: Vec<CatalogEntry> = (0..700).map(|i| entry(p(&format!("{i:04}.jpg")), i)).collect();
    c.reset(entries, RawPairMode::Separate, None);
    let before = c.entries_snapshot();
    let every_other: Vec<String> = before.iter().step_by(2).map(|e| e.path().to_owned()).collect();
    assert!(every_other.len() > 256);

    let taken = c.take_out(&every_other);
    // A single restore of any of them still finds its stat.
    assert!(c.restore(before[0].path(), 0));
    assert_eq!(c.find(before[0].path()), Some(&before[0]));
    assert_eq!(c.put_back(taken), every_other.len() - 1);

    assert_eq!(c.entries_snapshot(), before);
}

#[test]
fn put_back_rebuilds_the_path_index_once() {
    let mut c = catalog(&NAMES);
    c.set_current(3);
    let taken = c.take_out(&ps(&["a.jpg", "c.jpg", "e.jpg"]));
    assert_eq!(c.index_of(&p("d.jpg")), 1);
    let rebuilds = c.index_rebuild_count_for_tests();

    c.put_back(taken);

    assert_eq!(c.index_of(&p("e.jpg")), 4);
    assert_eq!(c.index_rebuild_count_for_tests(), rebuilds + 1);
    assert_eq!(current(&c), p("d.jpg"));
}

#[test]
fn take_out_and_put_back_bump_the_version_and_drop_the_cached_paths() {
    let mut c = catalog(&NAMES);
    assert_eq!(shown(&c), ps(&NAMES));
    assert_eq!(c.index_of(&p("c.jpg")), 2);
    let version = c.structural_version();

    let taken = c.take_out(&ps(&["b.jpg", "e.jpg"]));

    assert_ne!(c.structural_version(), version);
    assert_eq!(shown(&c), ps(&["a.jpg", "c.jpg", "d.jpg", "f.jpg"]));
    assert_eq!(c.index_of(&p("c.jpg")), 1);
    let version = c.structural_version();

    assert_eq!(c.put_back(taken), 2);

    assert_ne!(c.structural_version(), version);
    assert_eq!(shown(&c), ps(&NAMES));
    assert_eq!(c.index_of(&p("c.jpg")), 2);
}
