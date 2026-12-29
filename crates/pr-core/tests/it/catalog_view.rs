//! L2 view inside `ReviewCatalog` (Rust-only, no C# counterpart).

use std::collections::HashSet;

use pr_core::catalog::review_catalog::ReviewCatalog;
use pr_core::catalog::types::CatalogEntry;
use pr_core::catalog::view_state::ViewOutcome;
use pr_core::file_actions::rename::PathKeyMap;
use pr_core::model::RawPairMode;
use pr_core::text::eq_ignore_case;
use pr_core::time::DateTimeUtc;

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

fn catalog(names: &[&str]) -> ReviewCatalog {
    catalog_in(RawPairMode::Separate, names)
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

#[test]
fn no_view_restore_uses_the_index_and_nothing_is_tracked() {
    let mut c = catalog(&["a.jpg", "b.jpg", "c.jpg"]);
    c.remove(&p("a.jpg"));
    assert!(!c.tracks_base_order());
    assert!(c.restore(&p("a.jpg"), 2));
    assert_eq!(shown(&c), ps(&["b.jpg", "c.jpg", "a.jpg"]));
    assert!(!c.clear_view());
    assert_eq!(c.previous_path_in_order(&p("c.jpg")), Some(p("b.jpg")));
    assert_eq!(c.previous_path_in_order(&p("b.jpg")), None);
}

#[test]
fn apply_view_shows_in_the_given_order_and_hides_the_rest() {
    let mut c = catalog(&["a.jpg", "b.jpg", "c.jpg", "d.jpg"]);
    c.set_current(1);
    let version = c.structural_version();
    let outcome = c.apply_view(&ps(&["d.jpg", "B.JPG", "b.jpg", "nothing.jpg"]));
    assert_eq!(outcome, ViewOutcome::Applied { shown: 2, hidden: 2 });
    assert_ne!(c.structural_version(), version);
    assert_eq!(shown(&c), ps(&["d.jpg", "b.jpg"]));
    assert_eq!(hidden(&c), ps(&["a.jpg", "c.jpg"]));
    assert_eq!(current(&c), p("b.jpg"));
    assert_eq!(c.index_of(&p("a.jpg")), -1);
    assert!(c.clear_view());
    assert_eq!(shown(&c), ps(&["a.jpg", "b.jpg", "c.jpg", "d.jpg"]));
    assert_eq!(current(&c), p("b.jpg"));
    assert_eq!(c.hidden_count(), 0);
}

#[test]
fn a_hidden_current_photo_moves_to_the_next_shown_one_else_the_previous() {
    let mut c = catalog(&["a.jpg", "b.jpg", "c.jpg", "d.jpg"]);
    c.set_current(1);
    c.apply_view(&ps(&["a.jpg", "d.jpg"]));
    assert_eq!(current(&c), p("d.jpg"));
    c.clear_view();
    c.set_current(3);
    c.apply_view(&ps(&["a.jpg", "b.jpg"]));
    assert_eq!(current(&c), p("b.jpg"));
}

#[test]
fn a_view_with_nothing_visible_is_dropped() {
    let mut c = catalog(&["a.jpg", "b.jpg"]);
    c.apply_view(&ps(&["b.jpg"]));
    assert_eq!(c.apply_view(&[]), ViewOutcome::Dropped);
    assert!(!c.view_active());
    assert_eq!(shown(&c), ps(&["a.jpg", "b.jpg"]));
}

#[test]
fn removing_the_last_shown_photo_drops_the_view_and_says_so() {
    let mut c = catalog(&["a.jpg", "b.jpg", "c.jpg"]);
    c.apply_view(&ps(&["b.jpg"]));
    assert!(!c.take_view_dropped());
    assert_eq!(c.remove(&p("b.jpg")), 1);
    assert!(c.take_view_dropped());
    assert!(!c.take_view_dropped());
    assert!(!c.view_active());
    assert_eq!(shown(&c), ps(&["a.jpg", "c.jpg"]));
    assert_eq!(current(&c), p("c.jpg"));
    // A failed action puts it back at its place, whatever visible index the caller saw.
    assert!(c.restore(&p("b.jpg"), 0));
    assert_eq!(shown(&c), ps(&["a.jpg", "b.jpg", "c.jpg"]));
}

#[test]
fn remove_paths_of_the_shown_photos_drops_the_view() {
    let mut c = catalog(&["a.jpg", "b.jpg", "c.jpg"]);
    c.apply_view(&ps(&["c.jpg"]));
    assert_eq!(c.remove_paths(&ps(&["c.jpg"])), ps(&["c.jpg"]));
    assert!(c.take_view_dropped());
    assert_eq!(current(&c), p("b.jpg"));
}

#[test]
fn hidden_files_can_be_removed_too() {
    let mut c = catalog(&["a.jpg", "b.jpg", "c.jpg"]);
    c.apply_view(&ps(&["a.jpg"]));
    assert_eq!(c.remove_paths(&ps(&["b.jpg"])), ps(&["b.jpg"]));
    assert_eq!(c.remove(&p("c.jpg")), 0);
    assert_eq!((c.count(), c.hidden_count()), (1, 0));
    assert!(!c.take_view_dropped());
}

#[test]
fn restore_uses_the_base_order_not_the_visible_index() {
    let mut c = catalog(&["a.jpg", "b.jpg", "c.jpg", "d.jpg", "e.jpg"]);
    c.apply_view(&ps(&["a.jpg", "c.jpg", "e.jpg"]));
    c.set_current(1);
    c.remove(&p("c.jpg"));
    // Index 0 is what a caller counting visible entries might say.
    assert!(c.restore(&p("c.jpg"), 0));
    assert_eq!(shown(&c), ps(&["a.jpg", "c.jpg", "e.jpg"]));
    assert_eq!(current(&c), p("e.jpg"));
    assert!(!c.restore(&p("b.jpg"), 0), "hidden photos are already listed");
    c.remove(&p("a.jpg"));
    c.clear_view();
    assert!(c.restore(&p("a.jpg"), 9));
    assert_eq!(shown(&c), ps(&["a.jpg", "b.jpg", "c.jpg", "d.jpg", "e.jpg"]));
}

#[test]
fn restore_in_a_sorted_view_returns_to_its_place_in_that_order() {
    let mut c = catalog(&["a.jpg", "b.jpg", "c.jpg"]);
    c.apply_view(&ps(&["c.jpg", "b.jpg", "a.jpg"]));
    c.remove(&p("b.jpg"));
    assert!(c.restore(&p("b.jpg"), 0));
    assert_eq!(shown(&c), ps(&["c.jpg", "b.jpg", "a.jpg"]));
}

#[test]
fn a_photo_removed_before_the_view_is_placed_with_the_remembered_predecessor() {
    let mut c = catalog(&["a.jpg", "b.jpg", "c.jpg"]);
    c.remember_base_position(&ps(&["x.jpg"]), None);
    assert!(c.base_paths().is_empty(), "no view yet");
    c.remove(&p("b.jpg"));
    c.apply_view(&ps(&["a.jpg", "c.jpg"]));
    c.remember_base_position(&ps(&["b.jpg"]), Some(&p("a.jpg")));
    assert!(c.restore(&p("b.jpg"), 9));
    c.clear_view();
    assert_eq!(shown(&c), ps(&["a.jpg", "b.jpg", "c.jpg"]));
}

#[test]
fn previous_path_in_order_counts_hidden_photos() {
    let mut c = catalog(&["a.jpg", "b.jpg", "c.jpg"]);
    c.apply_view(&ps(&["c.jpg", "a.jpg"]));
    assert_eq!(c.previous_path_in_order(&p("c.jpg")), Some(p("b.jpg")));
    assert_eq!(c.previous_path_in_order(&p("a.jpg")), None);
}

#[test]
fn a_restored_entry_gets_its_size_and_time_back() {
    let mut c = catalog(&["a.jpg", "b.jpg"]);
    c.apply_view(&ps(&["a.jpg"]));
    let time = DateTimeUtc::from_ticks(1234).unwrap();
    assert!(c.update_metadata(&p("a.jpg"), 7, time, Some(10), Some(20)));
    assert!(c.update_metadata(&p("b.jpg"), 8, time, None, None), "hidden");
    c.remove(&p("a.jpg"));
    assert!(c.restore(&p("a.jpg"), 0));
    let entry = c.find(&p("a.jpg")).unwrap();
    assert_eq!(
        (entry.length, entry.last_write_utc, entry.width, entry.height),
        (Some(7), Some(time), Some(10), Some(20))
    );
    assert_eq!(c.hidden_entries(), [] as [CatalogEntry; 0]);
}

#[test]
fn replace_order_is_refused_while_a_view_is_active() {
    let mut c = catalog(&["a.jpg", "b.jpg"]);
    c.apply_view(&ps(&["a.jpg", "b.jpg"]));
    assert!(!c.replace_order(&ps(&["b.jpg", "a.jpg"])));
    assert_eq!(shown(&c), ps(&["a.jpg", "b.jpg"]));
    c.clear_view();
    assert!(c.replace_order(&ps(&["b.jpg", "a.jpg"])));
    assert!(!c.tracks_base_order());
}

#[test]
fn rename_reaches_hidden_photos_and_refuses_their_names() {
    let mut c = catalog(&["a.jpg", "b.jpg", "c.jpg"]);
    c.apply_view(&ps(&["a.jpg"]));
    assert!(!c.rename_entry(&p("a.jpg"), &p("b.jpg")));
    assert!(c.rename_entry(&p("b.jpg"), &p("z.jpg")));
    assert!(c.rename_entry(&p("a.jpg"), &p("y.jpg")));
    c.clear_view();
    assert_eq!(shown(&c), ps(&["y.jpg", "z.jpg", "c.jpg"]));
}

#[test]
fn renaming_to_a_removed_photos_name_keeps_the_renamed_photos_place() {
    let mut c = catalog(&["a.jpg", "b.jpg", "c.jpg"]);
    c.apply_view(&ps(&["a.jpg", "b.jpg", "c.jpg"]));
    c.remove(&p("a.jpg"));
    assert!(c.rename_entry(&p("c.jpg"), &p("A.jpg")));
    assert_eq!(c.base_paths(), ps(&["b.jpg", "A.jpg"]));
    c.clear_view();
    assert_eq!(shown(&c), ps(&["b.jpg", "A.jpg"]));
    // A case-only rename keeps its slot.
    assert!(c.rename_entry(&p("b.jpg"), &p("B.jpg")));
    assert_eq!(c.base_paths(), ps(&["B.jpg", "A.jpg"]));
}

#[test]
fn a_new_view_clears_an_unread_dropped_notice() {
    let mut c = catalog(&["a.jpg", "b.jpg", "c.jpg"]);
    c.apply_view(&ps(&["b.jpg"]));
    c.remove(&p("b.jpg"));
    c.apply_view(&ps(&["a.jpg"]));
    assert!(!c.take_view_dropped());
}

#[test]
fn a_reformed_capture_gets_back_the_size_and_time_of_its_representative() {
    let mut c = ReviewCatalog::new();
    let entries = ["a.jpg", "a.cr2", "b.jpg"]
        .iter()
        .map(|n| {
            let mut entry = CatalogEntry::new(p(n)).unwrap();
            entry.length = Some(7);
            entry.last_write_utc = DateTimeUtc::from_ticks(5);
            entry.width = Some(3);
            entry.height = Some(2);
            entry
        })
        .collect();
    c.reset(entries, RawPairMode::PreferJpeg, None);
    let group = c.find(&p("a.jpg")).unwrap().capture_group.clone().unwrap();
    c.apply_view(&ps(&["a.jpg", "b.jpg"]));
    c.remove(&p("a.jpg"));
    assert!(c.restore_members(&ps(&["a.cr2"]), 0, Some(&group), true));
    assert!(c.restore_members(&ps(&["a.jpg"]), 0, Some(&group), true));
    let entry = c.find(&p("a.jpg")).unwrap();
    assert_eq!(entry.path(), p("a.jpg"));
    assert_eq!(
        (entry.length, entry.last_write_utc, entry.width, entry.height),
        (Some(7), DateTimeUtc::from_ticks(5), Some(3), Some(2))
    );
}

#[test]
fn reset_forgets_the_view() {
    let mut c = catalog(&["a.jpg", "b.jpg"]);
    c.apply_view(&ps(&["a.jpg"]));
    c.reset(
        vec![CatalogEntry::new(p("n.jpg")).unwrap()],
        RawPairMode::Separate,
        None,
    );
    assert!(!c.view_active() && !c.tracks_base_order());
    assert_eq!(c.hidden_count(), 0);
}

#[test]
fn a_partly_restored_capture_reforms_with_its_hidden_partner() {
    let mut c = catalog_in(RawPairMode::PreferJpeg, &["a.jpg", "a.cr2", "b.jpg", "c.jpg"]);
    let group = c.find(&p("a.jpg")).unwrap().capture_group.clone().unwrap();
    c.apply_view(&ps(&["a.jpg", "b.jpg"]));
    c.remove(&p("a.jpg"));
    // Only the RAW came back; a new view then hides it.
    assert!(c.restore_members(&ps(&["a.cr2"]), 0, Some(&group), true));
    assert_eq!(shown(&c), ps(&["a.cr2", "b.jpg"]));
    c.apply_view(&ps(&["b.jpg"]));
    assert!(c.restore_members(&ps(&["a.jpg"]), 0, Some(&group), true));
    c.clear_view();
    assert_eq!(shown(&c), ps(&["a.jpg", "b.jpg", "c.jpg"]));
    assert_eq!(c.find(&p("a.cr2")).unwrap().capture_group, Some(group));
}

struct Rng(u64);

impl Rng {
    fn below(&mut self, n: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 11) as usize % n.max(1)
    }
}

/// Visible + hidden = the files that exist, without duplicates; with no view the list is the base order.
#[test]
fn random_operations_keep_every_file_listed_once_and_in_base_order() {
    for seed in 1..=60_u64 {
        let mut rng = Rng(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
        let names: Vec<String> = (0..12).map(|i| p(&format!("{i:02}.jpg"))).collect();
        let mut c = ReviewCatalog::new();
        let entries = names.iter().map(|n| CatalogEntry::new(n.clone()).unwrap()).collect();
        c.reset(entries, RawPairMode::Separate, None);
        // Every file, removed ones included, in unfiltered order.
        let mut base = names.clone();
        let mut removed: Vec<String> = Vec::new();
        c.apply_view(&names);
        c.clear_view();
        let mut renamed = 0;

        for step in 0..300 {
            let existing: Vec<String> = base.iter().filter(|p| !removed.contains(p)).cloned().collect();
            match rng.below(8) {
                0 => {
                    let mut pick: Vec<String> = existing.iter().filter(|_| rng.below(2) == 0).cloned().collect();
                    if rng.below(2) == 0 {
                        pick.reverse();
                    }
                    let outcome = c.apply_view(&pick);
                    assert_eq!(outcome == ViewOutcome::Dropped, pick.is_empty() && !existing.is_empty());
                }
                1 => {
                    c.clear_view();
                }
                2 if !existing.is_empty() => {
                    let victim = existing[rng.below(existing.len())].clone();
                    c.remove(&victim);
                    removed.push(victim);
                }
                3 if !removed.is_empty() => {
                    let back = removed.remove(rng.below(removed.len()));
                    assert!(c.restore(&back, rng.below(14) as i32), "seed {seed} step {step}");
                }
                4 if !existing.is_empty() => {
                    let victims: Vec<String> = existing.iter().filter(|_| rng.below(4) == 0).cloned().collect();
                    assert_eq!(c.remove_paths(&victims).len(), victims.len());
                    removed.extend(victims);
                }
                5 if !existing.is_empty() => {
                    let from = existing[rng.below(existing.len())].clone();
                    renamed += 1;
                    // Sometimes the name of a removed photo, which is then gone for good.
                    let to = if !removed.is_empty() && rng.below(2) == 0 {
                        let to = removed.swap_remove(rng.below(removed.len()));
                        base.retain(|path| *path != to);
                        to
                    } else {
                        p(&format!("r{renamed}.jpg"))
                    };
                    let mut map = PathKeyMap::new();
                    map.insert(from.clone(), to.clone());
                    assert!(c.rename_entries(&map));
                    for path in base.iter_mut().filter(|path| **path == from) {
                        path.clone_from(&to);
                    }
                }
                6 => {
                    let count = c.count();
                    c.set_current(rng.below(count) as i32);
                }
                7 if c.view_active() => {
                    assert!(!c.replace_order(&c.paths()));
                }
                _ => {}
            }

            let existing: Vec<String> = base.iter().filter(|p| !removed.contains(p)).cloned().collect();
            let mut listed = shown(&c);
            listed.extend(hidden(&c));
            let unique: HashSet<&String> = listed.iter().collect();
            assert_eq!(unique.len(), listed.len(), "seed {seed} step {step}: duplicates");
            assert_eq!(
                unique,
                existing.iter().collect::<HashSet<_>>(),
                "seed {seed} step {step}"
            );
            assert!(
                c.count() > 0 || c.hidden_count() == 0,
                "seed {seed} step {step}: empty view"
            );
            if !c.view_active() {
                assert_eq!(shown(&c), existing, "seed {seed} step {step}: base order");
            }
            let in_range = c.current_index() >= 0 && (c.current_index() as usize) < c.count();
            assert!(
                in_range || (c.count() == 0 && c.current_index() == -1),
                "seed {seed} step {step}"
            );
        }
    }
}

#[test]
fn a_hidden_capture_is_listed_under_both_its_paths() {
    let mut c = catalog_in(RawPairMode::PreferJpeg, &["a.jpg", "a.cr2", "b.jpg"]);
    c.apply_view(&ps(&["b.jpg"]));
    assert!(!c.restore(&p("a.cr2"), 0), "the partner is already listed");
    assert!(c.in_base_order(&p("a.cr2")));
    assert!(c.rename_entry(&p("a.cr2"), &p("z.cr2")));
    c.clear_view();
    assert_eq!(c.index_of(&p("z.cr2")), 0);
}

#[test]
fn a_photo_removed_before_a_sorted_view_is_restored_unplaced_and_placed_by_the_order() {
    let mut c = catalog(&["a.jpg", "b.jpg", "c.jpg", "d.jpg"]);
    c.remove(&p("b.jpg"));
    c.apply_view(&ps(&["d.jpg", "c.jpg", "a.jpg"]));
    c.set_current(1);
    assert!(!c.has_unplaced());

    assert!(c.restore(&p("b.jpg"), 1));
    assert!(c.has_unplaced());
    let paths = c.take_unplaced();
    assert_eq!(paths, ps(&["b.jpg"]));
    assert!(c.place_in_view(&paths, &ps(&["d.jpg", "c.jpg", "b.jpg", "a.jpg"])));
    assert_eq!(shown(&c), ps(&["d.jpg", "c.jpg", "b.jpg", "a.jpg"]));
    assert_eq!(current(&c), p("c.jpg"));

    // The view order knows it now.
    c.remove(&p("b.jpg"));
    assert!(c.restore(&p("b.jpg"), 0));
    assert_eq!(shown(&c), ps(&["d.jpg", "c.jpg", "b.jpg", "a.jpg"]));
    assert!(!c.has_unplaced());
}

#[test]
fn place_in_view_places_two_neighbours_in_order() {
    let mut c = catalog(&["a.jpg", "b.jpg", "c.jpg", "d.jpg", "e.jpg"]);
    c.remove(&p("b.jpg"));
    c.remove(&p("c.jpg"));
    c.apply_view(&ps(&["e.jpg", "d.jpg", "a.jpg"]));
    assert!(c.restore(&p("b.jpg"), 1));
    assert!(c.restore(&p("c.jpg"), 2));

    let paths = c.take_unplaced();
    c.place_in_view(&paths, &ps(&["e.jpg", "d.jpg", "c.jpg", "b.jpg", "a.jpg"]));

    assert_eq!(shown(&c), ps(&["e.jpg", "d.jpg", "c.jpg", "b.jpg", "a.jpg"]));
}

#[test]
fn dropping_an_emptied_view_names_the_removed_photo() {
    let mut c = catalog_in(RawPairMode::PreferJpeg, &["a.jpg", "a.cr3", "b.jpg"]);
    c.apply_view(&ps(&["a.jpg"]));
    c.remove(&p("a.jpg"));
    assert!(c.take_view_dropped());
    assert_eq!(c.dropped_paths(), ps(&["a.jpg", "a.cr3"]));
}

#[test]
fn a_new_view_and_clear_view_forget_unplaced_photos() {
    let mut c = catalog(&["a.jpg", "b.jpg", "c.jpg"]);
    c.remove(&p("b.jpg"));
    c.apply_view(&ps(&["c.jpg", "a.jpg"]));
    c.restore(&p("b.jpg"), 1);
    assert!(c.has_unplaced());
    c.apply_view(&ps(&["c.jpg", "a.jpg"]));
    assert!(!c.has_unplaced());

    c.remove(&p("b.jpg"));
    c.apply_view(&ps(&["c.jpg", "a.jpg"]));
    c.restore(&p("b.jpg"), 1);
    assert!(c.has_unplaced());
    assert!(c.clear_view());
    assert!(!c.has_unplaced());
}

/// The answer the base order gave when it sorted copies of the whole folder.
fn previous_by_sorting(c: &ReviewCatalog, path: &str) -> Option<String> {
    let holds = |entry: &CatalogEntry| {
        let mut members = entry.capture_group.iter().flat_map(|group| group.image_paths());
        eq_ignore_case(entry.path(), path) || members.any(|member| eq_ignore_case(member, path))
    };
    let all = c.base_entries();
    let index = all.iter().position(holds)?;
    Some(all.get(index.checked_sub(1)?)?.path().to_owned())
}

#[test]
fn previous_path_in_order_matches_the_sorted_copy_of_the_folder() {
    let names = [
        "a.jpg", "b.jpg", "b.cr2", "c.jpg", "d.jpg", "e.jpg", "e.cr2", "f.jpg", "g.jpg",
    ];
    let fresh = || catalog_in(RawPairMode::PreferJpeg, &names);

    let mut sorted = fresh();
    sorted.apply_view(&ps(&["g.jpg", "e.jpg", "c.jpg", "a.jpg", "f.jpg", "d.jpg", "b.jpg"]));
    let mut filtered = fresh();
    filtered.apply_view(&ps(&["f.jpg", "a.jpg", "d.jpg"]));
    let mut gaps = fresh();
    gaps.apply_view(&ps(&["g.jpg", "a.jpg", "c.jpg", "e.jpg"]));
    gaps.remove(&p("c.jpg"));
    gaps.remove(&p("b.jpg"));
    let mut cleared = fresh();
    cleared.apply_view(&ps(&["d.jpg"]));
    cleared.clear_view();
    // Two photos the base order does not know: one stays shown, one gets hidden.
    let mut unknown = fresh();
    unknown.apply_view(&ps(&["a.jpg", "c.jpg", "d.jpg", "f.jpg"]));
    assert!(unknown.degrade_entry(&p("c.jpg"), &p("y.jpg")));
    assert!(unknown.degrade_entry(&p("a.jpg"), &p("z.jpg")));
    unknown.apply_view(&ps(&["y.jpg", "f.jpg"]));

    for (shape, c) in [
        ("sorted", sorted),
        ("filtered", filtered),
        ("gaps", gaps),
        ("cleared", cleared),
        ("unknown", unknown),
    ] {
        assert!(c.tracks_base_order(), "{shape}");
        let cloned: Vec<CatalogEntry> = c.base_entry_refs().into_iter().cloned().collect();
        assert_eq!(c.base_entries(), cloned, "{shape}");
        // The same photos, hidden ones too, in whatever order.
        let paths = |entries: Vec<&CatalogEntry>| {
            let mut paths: Vec<String> = entries.iter().map(|entry| entry.path().to_owned()).collect();
            paths.sort();
            paths
        };
        assert_eq!(paths(c.all_entries().collect()), paths(c.base_entry_refs()), "{shape}");
        for name in names.iter().chain(&["y.jpg", "z.jpg", "B.CR2", "nothing.jpg"]) {
            let path = p(name);
            assert_eq!(
                c.previous_path_in_order(&path),
                previous_by_sorting(&c, &path),
                "{shape}: {name}"
            );
        }
    }
}

#[test]
fn previous_path_in_order_puts_photos_unknown_to_the_base_order_last() {
    let mut c = catalog(&["a.jpg", "b.jpg", "c.jpg", "d.jpg"]);
    c.apply_view(&ps(&["a.jpg", "b.jpg", "c.jpg", "d.jpg"]));
    assert!(c.degrade_entry(&p("a.jpg"), &p("y.jpg")));
    assert!(c.degrade_entry(&p("c.jpg"), &p("z.jpg")));
    assert_eq!(c.previous_path_in_order(&p("b.jpg")), None);
    assert_eq!(c.previous_path_in_order(&p("y.jpg")), Some(p("d.jpg")));
    assert_eq!(c.previous_path_in_order(&p("z.jpg")), Some(p("y.jpg")));
}
