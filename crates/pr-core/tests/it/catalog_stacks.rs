//! Stacks (Rust-only, no C# counterpart): arranging the list, and the next photo of a collapsed stack taking the place
//! of a removed one.

use std::collections::HashSet;

use pr_core::catalog::review_catalog::ReviewCatalog;
use pr_core::catalog::stack_view::{Arranged, StackBadge, StackGroup, StackInput, arrange};
use pr_core::catalog::types::CatalogEntry;
use pr_core::file_actions::rename::PathKeyMap;
use pr_core::model::RawPairMode;
use pr_core::text::ignore_case_key;

fn p(name: &str) -> String {
    format!("C:\\p\\{name}")
}

fn ps(names: &[&str]) -> Vec<String> {
    names.iter().map(|n| p(n)).collect()
}

fn entries(paths: &[String]) -> Vec<CatalogEntry> {
    paths
        .iter()
        .map(|path| CatalogEntry::new(path.as_str()).unwrap())
        .collect()
}

fn stack(names: &[&str], collapsed: bool) -> StackInput {
    StackInput {
        members: ps(names),
        collapsed,
    }
}

fn group(shown: &str, others: &[&str], collapsed: bool) -> StackGroup {
    StackGroup {
        shown: p(shown),
        others: ps(others),
        collapsed,
    }
}

fn arranged(names: &[&str], stacks: &[StackInput]) -> Arranged {
    let paths = ps(names);
    arrange(&paths, &entries(&paths), stacks, &HashSet::new())
}

fn catalog_in(mode: RawPairMode, names: &[&str]) -> ReviewCatalog {
    let mut c = ReviewCatalog::new();
    c.reset(entries(&ps(names)), mode, None);
    c
}

fn fold(c: &mut ReviewCatalog, stacks: &[StackInput]) {
    let all = c.base_entries();
    let visible: Vec<String> = all.iter().map(|e| e.path().to_owned()).collect();
    let result = arrange(&visible, &all, stacks, &HashSet::new());
    c.apply_view(&result.order);
    c.set_stack_groups(&result.groups);
}

fn folded(names: &[&str], stacks: &[StackInput]) -> ReviewCatalog {
    let mut c = catalog_in(RawPairMode::Separate, names);
    fold(&mut c, stacks);
    c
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
fn a_collapsed_stack_keeps_only_its_top_at_the_top_s_own_place() {
    let result = arranged(
        &["a.jpg", "b.jpg", "c.jpg", "d.jpg"],
        &[stack(&["c.jpg", "a.jpg"], true)],
    );
    assert_eq!(result.order, ps(&["b.jpg", "c.jpg", "d.jpg"]));
    assert_eq!(result.groups, vec![group("c.jpg", &["a.jpg"], true)]);
    assert_eq!(result.representative_of.len(), 1);
    assert_eq!(result.representative_of.get(&p("a.jpg")), Some(&p("c.jpg")));
    let badge = StackBadge {
        count: 2,
        position: 1,
        collapsed: true,
    };
    assert_eq!(result.badges.len(), 1);
    assert_eq!(result.badges.get(&p("c.jpg")), Some(&badge));
}

#[test]
fn an_open_stack_stands_together_where_its_first_visible_member_was() {
    let result = arranged(
        &["a.jpg", "b.jpg", "c.jpg", "d.jpg"],
        &[stack(&["d.jpg", "b.jpg"], false)],
    );
    assert_eq!(result.order, ps(&["a.jpg", "d.jpg", "b.jpg", "c.jpg"]));
    assert_eq!(result.groups, vec![group("d.jpg", &["b.jpg"], false)]);
    assert!(result.representative_of.is_empty());
    let second = StackBadge {
        count: 2,
        position: 2,
        collapsed: false,
    };
    assert_eq!(result.badges.len(), 2);
    assert_eq!(result.badges.get(&p("b.jpg")), Some(&second));
}

#[test]
fn a_stack_opened_for_now_is_open_whichever_member_is_named() {
    let paths = ps(&["a.jpg", "b.jpg", "c.jpg"]);
    let open = HashSet::from([ignore_case_key(&p("C.JPG"))]);
    let stacks = [stack(&["a.jpg", "c.jpg"], true)];
    let result = arrange(&paths, &entries(&paths), &stacks, &open);
    assert_eq!(result.order, ps(&["a.jpg", "c.jpg", "b.jpg"]));
    assert!(!result.groups[0].collapsed);
}

#[test]
fn members_that_are_not_visible_unknown_or_elsewhere_do_not_count() {
    let all = vec![p("a.jpg"), p("b.jpg"), "C:\\q\\c.jpg".to_owned(), p("d.jpg")];
    let list = entries(&all);
    let visible = vec![all[0].clone(), all[2].clone(), all[3].clone()];
    // b is filtered out, c is in another folder, x does not exist: a and d are left.
    let stacks = [StackInput {
        members: vec![p("x.jpg"), p("b.jpg"), p("A.JPG"), all[2].clone(), p("d.jpg")],
        collapsed: true,
    }];
    let result = arrange(&visible, &list, &stacks, &HashSet::new());
    assert_eq!(result.order, vec![all[0].clone(), all[2].clone()]);
    assert_eq!(result.groups, vec![group("a.jpg", &["d.jpg"], true)]);

    let alone = arranged(&["a.jpg", "b.jpg"], &[stack(&["a.jpg", "a.jpg", "x.jpg"], true)]);
    assert_eq!(alone.order, ps(&["a.jpg", "b.jpg"]));
    assert!(alone.groups.is_empty() && alone.badges.is_empty());
}

#[test]
fn the_first_stack_that_takes_a_photo_keeps_it() {
    let result = arranged(
        &["a.jpg", "b.jpg", "c.jpg", "d.jpg"],
        &[
            stack(&["a.jpg", "b.jpg"], true),
            stack(&["b.jpg", "c.jpg", "d.jpg"], true),
        ],
    );
    assert_eq!(result.order, ps(&["a.jpg", "c.jpg"]));
    assert_eq!(
        result.groups,
        vec![group("a.jpg", &["b.jpg"], true), group("c.jpg", &["d.jpg"], true)]
    );
}

#[test]
fn a_member_may_name_either_half_of_a_capture() {
    let mut c = catalog_in(RawPairMode::PreferJpeg, &["a.jpg", "a.cr2", "b.jpg", "c.jpg"]);
    fold(&mut c, &[stack(&["b.jpg", "a.cr2"], true)]);
    assert_eq!(shown(&c), ps(&["b.jpg", "c.jpg"]));
    assert_eq!(c.stack_groups(), [group("b.jpg", &["a.jpg"], true)]);
    c.remove(&p("b.jpg"));
    assert_eq!(shown(&c), ps(&["a.jpg", "c.jpg"]));
    assert!(c.find(&p("a.cr2")).is_some());
}

#[test]
fn removing_the_shown_photo_lists_the_next_one_in_its_place() {
    let names = ["a.jpg", "b.jpg", "c.jpg", "d.jpg", "e.jpg"];
    let mut c = folded(&names, &[stack(&["b.jpg", "c.jpg", "d.jpg"], true)]);
    c.set_current(1);
    assert_eq!(c.remove(&p("b.jpg")), 1);
    assert_eq!(shown(&c), ps(&["a.jpg", "c.jpg", "e.jpg"]));
    assert_eq!(hidden(&c), ps(&["d.jpg"]));
    assert_eq!(current(&c), p("c.jpg"));
    assert_eq!(c.index_of(&p("c.jpg")), 1);
    assert_eq!(c.index_of(&p("b.jpg")), -1);
    assert_eq!(c.stack_groups(), [group("c.jpg", &["d.jpg"], true)]);

    assert_eq!(c.remove(&p("c.jpg")), 1);
    assert_eq!(shown(&c), ps(&["a.jpg", "d.jpg", "e.jpg"]));
    assert!(c.stack_groups().is_empty());
    assert_eq!(c.remove(&p("d.jpg")), 1);
    assert_eq!(shown(&c), ps(&["a.jpg", "e.jpg"]));
}

#[test]
fn a_removal_before_the_current_photo_leaves_it_current() {
    let names = ["a.jpg", "b.jpg", "c.jpg", "d.jpg"];
    let mut c = folded(&names, &[stack(&["a.jpg", "b.jpg"], true)]);
    c.set_current(2);
    assert_eq!(c.remove(&p("a.jpg")), 2);
    assert_eq!(shown(&c), ps(&["b.jpg", "c.jpg", "d.jpg"]));
    assert_eq!(current(&c), p("d.jpg"));
}

#[test]
fn removing_a_hidden_member_only_shortens_the_stack() {
    let names = ["a.jpg", "b.jpg", "c.jpg", "d.jpg"];
    let mut c = folded(&names, &[stack(&["a.jpg", "b.jpg", "c.jpg"], true)]);
    c.remove(&p("b.jpg"));
    assert_eq!(shown(&c), ps(&["a.jpg", "d.jpg"]));
    assert_eq!(c.stack_groups(), [group("a.jpg", &["c.jpg"], true)]);
    c.remove(&p("c.jpg"));
    assert!(c.stack_groups().is_empty());
}

#[test]
fn the_last_stack_is_promoted_before_the_view_could_be_dropped() {
    let mut c = folded(&["a.jpg", "b.jpg"], &[stack(&["a.jpg", "b.jpg"], true)]);
    assert_eq!(c.remove(&p("a.jpg")), 0);
    assert_eq!(shown(&c), ps(&["b.jpg"]));
    assert!(c.view_active());
    assert!(!c.take_view_dropped());

    let mut c = folded(&["a.jpg", "b.jpg"], &[stack(&["a.jpg", "b.jpg"], true)]);
    assert_eq!(c.remove_paths(&ps(&["a.jpg"])), ps(&["a.jpg"]));
    assert_eq!(shown(&c), ps(&["b.jpg"]));
    assert!(!c.take_view_dropped());
}

#[test]
fn an_undone_removal_comes_back_in_front_of_its_successor() {
    let names = ["a.jpg", "b.jpg", "c.jpg", "d.jpg", "e.jpg"];
    let stacks = [stack(&["b.jpg", "c.jpg", "d.jpg"], true)];
    let mut c = folded(&names, &stacks);
    c.set_current(1);
    c.remove(&p("b.jpg"));
    assert!(c.restore(&p("b.jpg"), 1));
    assert_eq!(shown(&c), ps(&["a.jpg", "b.jpg", "c.jpg", "e.jpg"]));
    assert_eq!(current(&c), p("c.jpg"));
    fold(&mut c, &stacks);
    assert_eq!(shown(&c), ps(&["a.jpg", "b.jpg", "e.jpg"]));
    assert_eq!(hidden(&c), ps(&["c.jpg", "d.jpg"]));
}

#[test]
fn a_batch_removal_promotes_in_every_stack_and_skips_members_that_go_too() {
    let names = ["a.jpg", "b.jpg", "c.jpg", "d.jpg", "e.jpg", "f.jpg"];
    let stacks = [
        stack(&["a.jpg", "b.jpg", "c.jpg"], true),
        stack(&["d.jpg", "e.jpg"], true),
    ];
    let mut c = folded(&names, &stacks);
    c.set_current(1);
    assert_eq!(c.remove_paths(&ps(&["a.jpg", "d.jpg"])), ps(&["a.jpg", "d.jpg"]));
    assert_eq!(shown(&c), ps(&["b.jpg", "e.jpg", "f.jpg"]));
    assert_eq!(current(&c), p("e.jpg"));
    assert_eq!(c.stack_groups(), [group("b.jpg", &["c.jpg"], true)]);

    let mut c = folded(&names, &stacks);
    assert_eq!(c.remove_paths(&ps(&["b.jpg", "a.jpg"])), ps(&["a.jpg", "b.jpg"]));
    assert_eq!(shown(&c), ps(&["c.jpg", "d.jpg", "f.jpg"]));
    assert_eq!(current(&c), p("c.jpg"));

    let mut c = folded(&names, &stacks);
    c.remove_paths(&ps(&["d.jpg", "e.jpg"]));
    assert_eq!(shown(&c), ps(&["a.jpg", "f.jpg"]));
    assert_eq!(c.stack_groups(), [group("a.jpg", &["b.jpg", "c.jpg"], true)]);
}

#[test]
fn a_stack_follows_its_shown_capture_when_a_half_goes_missing() {
    let names = ["a.jpg", "a.cr2", "b.jpg"];
    let stacks = [stack(&["a.jpg", "b.jpg"], true)];
    let mut c = catalog_in(RawPairMode::PreferJpeg, &names);
    fold(&mut c, &stacks);
    assert!(c.degrade_entry(&p("a.jpg"), &p("a.cr2")));
    assert_eq!(c.stack_groups(), [group("a.cr2", &["b.jpg"], true)]);
    c.remove(&p("a.cr2"));
    assert_eq!(shown(&c), ps(&["b.jpg"]));

    let mut c = catalog_in(RawPairMode::PreferJpeg, &names);
    fold(&mut c, &stacks);
    c.remove_paths(&ps(&["a.jpg"]));
    assert_eq!(c.stack_groups(), [group("a.cr2", &["b.jpg"], true)]);
}

#[test]
fn a_hidden_capture_that_loses_a_half_is_still_promoted() {
    let mut c = catalog_in(RawPairMode::PreferJpeg, &["a.jpg", "a.cr2", "b.jpg"]);
    fold(&mut c, &[stack(&["b.jpg", "a.jpg"], true)]);
    assert_eq!(c.remove_paths(&ps(&["a.jpg"])), ps(&["a.jpg"]));
    assert_eq!(c.stack_groups(), [group("b.jpg", &["a.cr2"], true)]);
    c.remove(&p("b.jpg"));
    assert_eq!(shown(&c), ps(&["a.cr2"]));
}

#[test]
fn a_batch_taken_out_promotes_instead_of_dropping_the_view_and_goes_back_in_place() {
    let mut c = folded(&["a.jpg", "b.jpg", "c.jpg"], &[stack(&["a.jpg", "b.jpg"], true)]);
    let taken = c.take_out(&ps(&["a.jpg", "c.jpg"]));
    assert_eq!(taken.len(), 2);
    assert_eq!(shown(&c), ps(&["b.jpg"]));
    assert_eq!(current(&c), p("b.jpg"));
    assert!(c.view_active());
    assert!(!c.take_view_dropped());
    assert!(c.stack_groups().is_empty());
    assert_eq!(c.put_back(taken), 2);
    assert_eq!(shown(&c), ps(&["a.jpg", "b.jpg", "c.jpg"]));
    assert_eq!(current(&c), p("b.jpg"));
}

#[test]
fn a_batch_takes_no_promoted_photo_that_goes_too() {
    let names = ["a.jpg", "b.jpg", "c.jpg", "d.jpg"];
    let mut c = folded(&names, &[stack(&["a.jpg", "b.jpg", "c.jpg"], true)]);
    let taken = c.take_out(&ps(&["a.jpg", "b.jpg"]));
    let gone: Vec<&str> = taken.iter().map(|item| item.entry.path()).collect();
    assert_eq!(gone, ps(&["a.jpg", "b.jpg"]));
    assert_eq!(shown(&c), ps(&["c.jpg", "d.jpg"]));
    assert!(hidden(&c).is_empty());
}

#[test]
fn a_renamed_shown_photo_still_has_its_stack() {
    let mut c = folded(&["a.jpg", "b.jpg"], &[stack(&["a.jpg", "b.jpg"], true)]);
    let mut renames = PathKeyMap::new();
    renames.insert(p("a.jpg"), p("z.jpg"));
    renames.insert(p("b.jpg"), p("y.jpg"));
    assert!(c.rename_entries(&renames));
    assert_eq!(c.stack_groups(), [group("z.jpg", &["y.jpg"], true)]);
    c.remove(&p("z.jpg"));
    assert_eq!(shown(&c), ps(&["y.jpg"]));
}

#[test]
fn a_new_view_or_list_forgets_the_stacks() {
    let names = ["a.jpg", "b.jpg", "c.jpg"];
    let stacks = [stack(&["a.jpg", "b.jpg"], true)];

    let mut c = folded(&names, &stacks);
    c.apply_view(&ps(&["a.jpg", "c.jpg"]));
    assert!(c.stack_groups().is_empty());
    c.remove(&p("a.jpg"));
    assert_eq!(shown(&c), ps(&["c.jpg"]));

    let mut c = folded(&names, &stacks);
    assert!(c.clear_view());
    assert!(c.stack_groups().is_empty());

    let mut c = folded(&names, &stacks);
    c.reset(entries(&ps(&names)), RawPairMode::Separate, None);
    assert!(c.stack_groups().is_empty());
}

#[test]
fn only_collapsed_stacks_that_fit_the_view_are_kept() {
    let mut c = catalog_in(RawPairMode::Separate, &["a.jpg", "b.jpg", "c.jpg"]);
    c.apply_view(&ps(&["a.jpg", "c.jpg"]));
    c.set_stack_groups(&[
        group("a.jpg", &["b.jpg"], false),
        group("x.jpg", &["b.jpg"], true),
        group("a.jpg", &["c.jpg", "x.jpg"], true),
        group("c.jpg", &["b.jpg", "x.jpg"], true),
    ]);
    assert_eq!(c.stack_groups(), [group("c.jpg", &["b.jpg"], true)]);
}

/// A small deterministic generator: the runs are the same everywhere.
struct Dice(u64);

impl Dice {
    fn below(&mut self, limit: usize) -> usize {
        self.0 = self.0.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1);
        ((self.0 >> 33) % limit as u64) as usize
    }
}

fn assert_consistent(c: &ReviewCatalog) {
    let mut seen = HashSet::new();
    for path in shown(c).iter().chain(&hidden(c)) {
        assert!(seen.insert(path.clone()), "{path} is listed twice");
    }
    for (i, path) in shown(c).iter().enumerate() {
        assert_eq!(c.index_of(path), i as i32);
    }
    if c.count() == 0 {
        assert_eq!(c.current_index(), -1);
    } else {
        assert!(c.current().is_some());
    }
    let hidden = hidden(c);
    for stack in c.stack_groups() {
        assert!(c.index_of(&stack.shown) >= 0, "{} is not shown", stack.shown);
        assert!(!stack.others.is_empty());
        for other in &stack.others {
            assert!(hidden.contains(other), "{other} is not hidden");
        }
    }
}

#[test]
fn arranged_lists_and_removals_stay_consistent() {
    let mut dice = Dice(7);
    for _ in 0..300 {
        let all: Vec<String> = (0..2 + dice.below(10))
            .map(|i| {
                let folder = if dice.below(5) == 0 { "q" } else { "p" };
                format!("C:\\{folder}\\{i}.jpg")
            })
            .collect();
        let stacks: Vec<StackInput> = (0..dice.below(4))
            .map(|_| StackInput {
                members: (0..dice.below(5)).map(|_| all[dice.below(all.len())].clone()).collect(),
                collapsed: dice.below(3) != 0,
            })
            .collect();
        let mut visible: Vec<String> = all.iter().filter(|_| dice.below(5) != 0).cloned().collect();
        if !visible.is_empty() {
            let turn = dice.below(visible.len());
            visible.rotate_left(turn);
        }
        let list = entries(&all);
        let result = arrange(&visible, &list, &stacks, &HashSet::new());
        for path in &visible {
            let listed = result.order.iter().filter(|other| *other == path).count();
            let folded_away = result
                .groups
                .iter()
                .filter(|stack| stack.collapsed && stack.others.contains(path))
                .count();
            assert_eq!(listed + folded_away, 1, "{path}");
            assert_eq!(folded_away == 1, result.representative_of.contains_key(path));
        }
        assert_eq!(result.order.len() + result.representative_of.len(), visible.len());

        let mut c = ReviewCatalog::new();
        c.reset(list, RawPairMode::Separate, None);
        c.apply_view(&result.order);
        c.set_stack_groups(&result.groups);
        assert_consistent(&c);
        let mut gone: Vec<String> = Vec::new();
        for _ in 0..12 {
            let path = all[dice.below(all.len())].clone();
            match dice.below(5) {
                0 => {
                    let second = all[dice.below(all.len())].clone();
                    gone.extend(c.remove_paths(&[path, second]));
                }
                1 => {
                    if let Some(back) = gone.pop() {
                        c.restore(&back, dice.below(all.len()) as i32);
                    }
                }
                2 => {
                    let second = all[dice.below(all.len())].clone();
                    let taken = c.take_out(&[path, second]);
                    gone.extend(taken.iter().map(|item| item.entry.path().to_owned()));
                }
                _ => {
                    let listed = c.index_of(&path) >= 0 || hidden(&c).contains(&path);
                    c.remove(&path);
                    if listed {
                        gone.push(path);
                    }
                }
            }
            assert_consistent(&c);
        }
    }
}
