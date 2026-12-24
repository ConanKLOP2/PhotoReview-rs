//! Mutation-killing tests for `ReviewCatalog::place_in_view` (view order bookkeeping of a capture group).

use pr_core::catalog::review_catalog::ReviewCatalog;
use pr_core::catalog::types::CatalogEntry;
use pr_core::model::RawPairMode;

fn p(name: &str) -> String {
    format!("C:\\p\\{name}")
}

fn ps(names: &[&str]) -> Vec<String> {
    names.iter().map(|n| p(n)).collect()
}

fn catalog_in(mode: RawPairMode, names: &[&str]) -> ReviewCatalog {
    let mut c = ReviewCatalog::new();
    let entries = names.iter().map(|n| CatalogEntry::new(p(n)).unwrap()).collect();
    c.reset(entries, mode, None);
    c
}

#[test]
fn a_placed_capture_group_enters_the_view_order_with_all_its_paths_and_comes_back_to_its_place() {
    let mut c = catalog_in(RawPairMode::PreferJpeg, &["x.jpg", "a.jpg", "a.cr3", "b.jpg"]);
    c.remove(&p("a.jpg"));
    c.apply_view(&ps(&["x.jpg", "b.jpg"]));
    assert!(c.restore(&p("a.jpg"), 0));
    assert!(c.has_unplaced());
    let paths = c.take_unplaced();
    assert_eq!(c.paths().to_vec(), ps(&["a.jpg", "x.jpg", "b.jpg"]));

    // The group moves to the very end of the view order after the others.
    let order = ps(&["x.jpg", "b.jpg", "a.jpg", "a.cr3"]);
    assert!(c.place_in_view(&paths, &order));
    assert_eq!(c.paths().to_vec(), ps(&["x.jpg", "b.jpg", "a.jpg"]));

    // A later restore finds the group in the view order, not as unplaced.
    c.remove(&p("a.jpg"));
    assert!(c.restore(&p("a.jpg"), 2));
    assert!(!c.has_unplaced());
    assert_eq!(c.paths().to_vec(), ps(&["x.jpg", "b.jpg", "a.jpg"]));

    // And to the very front (insert position 0 for the first path, 1 for the second).
    let front = ps(&["a.jpg", "a.cr3", "x.jpg", "b.jpg"]);
    assert!(c.place_in_view(&paths, &front));
    assert_eq!(c.paths().to_vec(), ps(&["a.jpg", "x.jpg", "b.jpg"]));
    c.remove(&p("a.jpg"));
    assert!(c.restore(&p("a.jpg"), 2));
    assert!(!c.has_unplaced());
    assert_eq!(c.paths().to_vec(), ps(&["a.jpg", "x.jpg", "b.jpg"]));
}

#[test]
fn placing_a_shown_capture_group_records_every_member_in_the_view_order() {
    let mut c = catalog_in(RawPairMode::PreferJpeg, &["x.jpg", "a.jpg", "a.cr3", "b.jpg"]);
    c.apply_view(&ps(&["x.jpg", "a.jpg", "b.jpg"]));
    c.set_current(2);
    assert_eq!(c.paths().to_vec(), ps(&["x.jpg", "a.jpg", "b.jpg"]));

    // The group moves to the front: its first member is inserted at 0, the second one right behind it.
    let order = ps(&["a.jpg", "a.cr3", "x.jpg", "b.jpg"]);
    assert!(c.place_in_view(&ps(&["a.jpg"]), &order));
    assert_eq!(c.paths().to_vec(), ps(&["a.jpg", "x.jpg", "b.jpg"]));
    assert_eq!(c.current().map(|e| e.path().to_owned()), Some(p("b.jpg")));

    // Putting x behind b leaves the group where it is; the view order kept the group in front of x.
    assert!(c.place_in_view(&ps(&["x.jpg"]), &ps(&["a.jpg", "b.jpg", "x.jpg"])));
    assert_eq!(c.paths().to_vec(), ps(&["a.jpg", "b.jpg", "x.jpg"]));
    c.remove(&p("a.jpg"));
    assert!(c.restore(&p("a.jpg"), 2));
    assert_eq!(c.paths().to_vec(), ps(&["a.jpg", "b.jpg", "x.jpg"]));
    assert!(!c.has_unplaced());
}
