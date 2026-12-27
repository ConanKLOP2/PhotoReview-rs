//! Rust-only (no C# counterpart): the list of photos with stacks folded.
//!
//! Pure list logic. The caller applies [`Arranged::order`] with `ReviewCatalog::apply_view`, then hands
//! [`Arranged::groups`] to `ReviewCatalog::set_stack_groups`.

use std::collections::{HashMap, HashSet};

use crate::catalog::types::CatalogEntry;
use crate::catalog::view_state::entry_paths;
use crate::text::dotnet_path::get_directory_name_raw;
use crate::text::{eq_ignore_case, ignore_case_key};

/// One saved stack.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StackInput {
    /// Image paths, the top one first.
    pub members: Vec<String>,
    pub collapsed: bool,
}

/// One stack of the arranged list, by entry paths.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StackGroup {
    /// The first visible member in stack order.
    pub shown: String,
    /// The other visible members in stack order; not listed while the stack is collapsed.
    pub others: Vec<String>,
    pub collapsed: bool,
}

/// What a listed member of a stack is marked with.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StackBadge {
    /// Visible members.
    pub count: usize,
    /// 1-based place in stack order.
    pub position: usize,
    pub collapsed: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Arranged {
    /// The entry paths to list, in order.
    pub order: Vec<String>,
    pub groups: Vec<StackGroup>,
    /// By the entry path of each listed member.
    pub badges: HashMap<String, StackBadge>,
    /// Entry path of a folded away member -> entry path of the shown one.
    pub representative_of: HashMap<String, String>,
}

/// Folds `stacks` into `visible` (the list after filter and sort). A member names any path of an entry. Only the
/// members that are visible and in the folder of the first of them count, fewer than two are no stack, and a photo
/// belongs to the first stack that takes it. A stack with a member whose `ignore_case_key` is in `open_for_now` is
/// open whatever it says. Paths of `visible` that no entry holds are left out.
pub fn arrange(
    visible: &[String],
    entries: &[CatalogEntry],
    stacks: &[StackInput],
    open_for_now: &HashSet<String>,
) -> Arranged {
    let mut by_path: HashMap<String, usize> = HashMap::with_capacity(entries.len());
    for (i, entry) in entries.iter().enumerate() {
        for path in entry_paths(entry) {
            by_path.entry(ignore_case_key(path)).or_insert(i);
        }
    }
    let mut is_visible = vec![false; entries.len()];
    let mut listed: Vec<usize> = Vec::with_capacity(visible.len());
    for path in visible {
        if let Some(&i) = by_path.get(&ignore_case_key(path))
            && !std::mem::replace(&mut is_visible[i], true)
        {
            listed.push(i);
        }
    }

    let mut arranged = Arranged::default();
    // Entry index -> index into `formed`.
    let mut stack_of: Vec<Option<usize>> = vec![None; entries.len()];
    let mut formed: Vec<(Vec<usize>, bool)> = Vec::new();
    for stack in stacks {
        let mut members: Vec<usize> = Vec::new();
        let mut own: HashSet<usize> = HashSet::new();
        let mut folder: Option<&str> = None;
        for path in &stack.members {
            let Some(&i) = by_path.get(&ignore_case_key(path)) else {
                continue;
            };
            if !is_visible[i] || stack_of[i].is_some() {
                continue;
            }
            let own_folder = get_directory_name_raw(entries[i].path());
            if !eq_ignore_case(folder.get_or_insert(own_folder), own_folder) {
                continue;
            }
            if own.insert(i) {
                members.push(i);
            }
        }
        if members.len() < 2 {
            continue;
        }
        let open = members
            .iter()
            .any(|&i| entry_paths(&entries[i]).any(|path| open_for_now.contains(&ignore_case_key(path))));
        let collapsed = stack.collapsed && !open;
        let count = members.len();
        let shown = entries[members[0]].path().to_owned();
        for (at, &i) in members.iter().enumerate() {
            stack_of[i] = Some(formed.len());
            let path = entries[i].path().to_owned();
            if collapsed && at > 0 {
                arranged.representative_of.insert(path, shown.clone());
            } else {
                let badge = StackBadge {
                    count,
                    position: at + 1,
                    collapsed,
                };
                arranged.badges.insert(path, badge);
            }
        }
        arranged.groups.push(StackGroup {
            shown,
            others: members[1..].iter().map(|&i| entries[i].path().to_owned()).collect(),
            collapsed,
        });
        formed.push((members, collapsed));
    }

    let mut emitted = vec![false; formed.len()];
    for &i in &listed {
        let Some(stack) = stack_of[i] else {
            arranged.order.push(entries[i].path().to_owned());
            continue;
        };
        let (members, collapsed) = &formed[stack];
        if *collapsed {
            if members[0] == i {
                arranged.order.push(entries[i].path().to_owned());
            }
        } else if !std::mem::replace(&mut emitted[stack], true) {
            arranged
                .order
                .extend(members.iter().map(|&m| entries[m].path().to_owned()));
        }
    }
    arranged
}
