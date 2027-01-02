//! Rust-only, no C# counterpart: stacks of photos. Its state, events and hooks; `features` calls them.
//!
//! Stacks are a second layer of the shown list, after the filtered view (`library`), in the workspace layout only. The
//! layer is arranged again when it is marked dirty: the stored stacks changed, a view was applied or cleared, the photos
//! of the list changed (load, removal, rename, undo) or the layout was switched. A list that only changed its order or
//! its hidden photos is not a reason, so applying the layer never asks for itself again.

use std::collections::{HashMap, HashSet, VecDeque};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::sync::Arc;

use pr_core::catalog::stack_view::{self, Arranged, StackGroup, StackInput};
use pr_core::catalog::types::CatalogEntry;
use pr_core::library::stacks::{Stack, StackStore};
use pr_core::text::dotnet_path::{get_directory_name, get_directory_name_raw, get_full_path};
use pr_core::text::{eq_ignore_case, ignore_case_key};

use super::batch::image_paths;
use super::features::FeatureEvent;
use super::state::{ChangeSet, MainEvent, MainProperty, MainViewModel};
use super::thumbnails::StackBadge;
use crate::coordinators::zoom_detail::catch_job;
use crate::input::feature_keys::{FeatureKey, FeatureKeySet};
use crate::input::key_id::KeyId;
use crate::input::primitives::KeyModifiers;
use crate::input::review_command::ReviewCommand;
use crate::input::shortcut_router::{RouteState, ShortcutRouter};
use crate::localization::burst_texts;
use crate::localization::stack_texts as texts;
use crate::menus::model::{MenuItemKind, MenuItemModel};

/// Start of every menu id of this feature. The entries act on the photo shown when the menu opened.
const MENU_ID: &str = "Feature.File.Stacks";
const WORKER: &str = "stacks";

/// One job on the store. They run one at a time, so a read never overtakes a write.
#[derive(Debug)]
enum StackOp {
    Load,
    Group {
        members: Vec<String>,
        collapsed: bool,
    },
    /// Many collapsed stacks in one write.
    GroupMany(Vec<Vec<String>>),
    Unstack(Vec<String>),
    /// `own` leaves its stack; `rest` stays one.
    Remove {
        own: Vec<String>,
        rest: Vec<String>,
        collapsed: bool,
    },
    Top(String),
    Collapse {
        paths: Vec<String>,
        collapsed: bool,
    },
    CollapseAll {
        folders: Vec<String>,
        collapsed: bool,
    },
}

#[derive(Debug, Clone, Copy)]
enum StackCommand {
    Group,
    Ungroup,
    Toggle,
    Top,
    SelectStack,
    Remove,
    CollapseAll,
    OpenAll,
}

#[derive(Debug, Default)]
pub(super) struct StacksState {
    store: Option<Arc<StackStore>>,
    /// The first read was asked for.
    asked: bool,
    loaded: bool,
    list: Vec<Stack>,
    ops: VecDeque<StackOp>,
    running: bool,
    /// The running job writes the store.
    writing: bool,
    dirty: bool,
    /// The layout at the last look: a switch marks the layer dirty.
    workspace: bool,
    /// The layer folds something now.
    applied: bool,
    /// The current photo of this load was looked at, see [`MainViewModel::stacks_arrange`].
    settled: bool,
    /// The photo this load was asked to show.
    opened_by_name: Option<String>,
    /// The collapsed stacks of the catalog after the last arrangement: a photo that was taken out and put back
    /// changes them although the same photos are listed.
    adopted: Vec<StackGroup>,
    /// Members whose stacks stay open for this load.
    open_for_now: HashSet<String>,
    /// What the applied filtered view shows, stacks aside.
    pub(super) filtered: Option<Vec<String>>,
    /// Reset count and structural version at the last look at the photos.
    seen: Option<(u64, i32)>,
    /// Fingerprint of the photos, shown and hidden, whatever their order.
    content: Option<(usize, u64)>,
    badges: HashMap<String, stack_view::StackBadge>,
    /// The members to select once their stack is open.
    pending_select: Option<Vec<String>>,
    /// Folded away photos that the file command holding the gate leaves alone.
    running_left: usize,
    /// The same of a command that did something: to be said when nothing runs.
    untouched: usize,
}

impl StacksState {
    /// The filtered view was cleared or dropped.
    pub(super) fn forget_filter(&mut self) {
        self.filtered = None;
        self.dirty = true;
    }

    /// What the layer shows has changed: it is arranged again.
    pub(super) fn rearrange(&mut self) {
        self.dirty = true;
    }

    /// A load starts that was asked to show `path`.
    pub(super) fn opened_by(&mut self, path: Option<&str>) {
        self.opened_by_name = path.and_then(|path| get_full_path(path).ok());
    }
}

/// What a job did to the store.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Written {
    Done,
    /// The store refused the stack; nothing was written.
    Refused,
    /// How many stacks of [`StackOp::GroupMany`] were made.
    Stacked(usize),
}

/// What a worker of this feature answered.
#[derive(Debug)]
pub enum StacksEvent {
    Done {
        written: Result<Written, String>,
        stacks: Result<Vec<Stack>, String>,
    },
}

fn run_op(store: &StackStore, op: &StackOp) -> Result<Written, String> {
    let made = |made: bool| if made { Written::Done } else { Written::Refused };
    let done = match op {
        StackOp::Load => Ok(Written::Done),
        StackOp::Group { members, collapsed } => store.group(members, *collapsed).map(made),
        StackOp::GroupMany(groups) => store.group_many(groups).map(Written::Stacked),
        StackOp::Unstack(paths) => store.unstack(paths).map(|()| Written::Done),
        // Unstacked first: `group` alone would leave `own` with the members that were moved to another folder.
        StackOp::Remove { own, rest, collapsed } => store.unstack(own).and_then(|()| {
            if rest.len() < 2 {
                Ok(Written::Done)
            } else {
                store.group(rest, *collapsed).map(made)
            }
        }),
        StackOp::Top(path) => store.set_top(path).map(|()| Written::Done),
        StackOp::Collapse { paths, collapsed } => store.set_collapsed(paths, *collapsed).map(|()| Written::Done),
        StackOp::CollapseAll { folders, collapsed } => {
            store.set_all_collapsed(folders, *collapsed).map(|()| Written::Done)
        }
    };
    done.map_err(|error| error.to_string())
}

/// The filtered list with the listed photos it does not know (an Undo, a rename) behind their neighbour.
fn merged(filtered: &[String], listed: &[String]) -> Vec<String> {
    let mut base = filtered.to_vec();
    let known: HashSet<String> = filtered.iter().map(|path| ignore_case_key(path)).collect();
    let mut previous: Option<&String> = None;
    for path in listed {
        if !known.contains(&ignore_case_key(path)) {
            let at = previous
                .and_then(|previous| base.iter().position(|other| eq_ignore_case(other, previous)))
                .map_or(0, |at| at + 1);
            base.insert(at, path.clone());
        }
        previous = Some(path);
    }
    base
}

impl MainViewModel {
    /// Connect the stack store: its members follow moves, renames, their undo and a folder of the library found
    /// again. Once, before the first key. Nothing is read here.
    pub fn set_stack_store(&mut self, store: Arc<StackStore>) {
        self.features.stacks.store = Some(Arc::clone(&store));
        self.file_action_controller.set_stack_store(Arc::clone(&store));
        self.roots.set_stacks(store);
    }

    /// The file of stacks was changed elsewhere in the app; nothing is read that was not read before.
    pub(super) fn reload_stacks(&mut self) {
        if self.features.stacks.asked {
            self.stacks_queue(StackOp::Load);
        }
    }

    /// Logs the stacks a file action could not take along; the last sentence is for the status line.
    pub(super) fn note_stack_follow_failures(&mut self) -> Option<String> {
        let mut last = None;
        for detail in self.file_action_controller.take_stack_failures() {
            let detail = self.store_detail(&detail, "stacks.json");
            let text = self.with_ctx(|ctx| texts::not_followed(ctx.texts.code(), &detail));
            self.log.error(&text, None);
            if self.close_deferred.get() {
                self.close_failures.push(text.clone());
            }
            last = Some(text);
        }
        last
    }

    pub(super) fn stacks_idle(&self) -> bool {
        !self.features.stacks.running && self.features.stacks.ops.is_empty()
    }

    /// A change of the stacks is queued or being written; a window close waits for it.
    pub(super) fn stacks_writes_pending(&self) -> bool {
        let state = &self.features.stacks;
        state.writing || state.ops.iter().any(|op| !matches!(op, StackOp::Load))
    }

    /// A job runs that no other heavy job may run beside.
    pub(super) fn stacks_heavy(&self) -> bool {
        false
    }

    /// Cancels the heavy job because the window closes; `stacks_heavy` stays true until it has cleaned up.
    pub(super) fn stacks_stop_job(&self) {}

    pub(super) fn stacks_menu(&self) -> Vec<MenuItemModel> {
        if !self.stacks_usable() {
            return Vec::new();
        }
        let code = self.with_ctx(|ctx| ctx.texts.code().to_owned());
        let badge = self
            .catalog
            .current()
            .and_then(|entry| self.features.stacks.badges.get(entry.path()))
            .copied();
        let targets = self.stacks_targets();
        let stacked = targets.iter().any(|path| self.stored_stack(path).is_some());
        let current_stored = self
            .catalog
            .current()
            .is_some_and(|entry| self.stored_stack(entry.path()).is_some());
        let any = !self.features.stacks.list.is_empty();
        let item = |name: &str, text: String, enabled: bool, shortcut_text: Option<String>| MenuItemModel {
            id: format!("{MENU_ID}.{name}"),
            kind: MenuItemKind::Command,
            automation_name: Some(text.clone()),
            text,
            shortcut_text,
            is_enabled: enabled,
            is_checked: false,
            children: Vec::new(),
        };
        let both = KeyModifiers::CONTROL | KeyModifiers::SHIFT;
        let toggle = if badge.is_some_and(|badge| badge.collapsed) {
            texts::open(&code)
        } else {
            texts::collapse(&code)
        };
        let children = vec![
            item(
                "Group",
                texts::group(&code),
                targets.len() >= 2,
                self.stacks_shortcut(FeatureKey::StackGroup, KeyId::G, KeyModifiers::CONTROL, "Ctrl+G"),
            ),
            item(
                "Ungroup",
                texts::ungroup(&code),
                stacked,
                self.stacks_shortcut(FeatureKey::StackUngroup, KeyId::G, both, "Ctrl+Shift+G"),
            ),
            item(
                "Toggle",
                toggle,
                badge.is_some(),
                self.stacks_shortcut(FeatureKey::StackToggle, KeyId::G, KeyModifiers::SHIFT, "Shift+G"),
            ),
            item(
                "Top",
                texts::set_top(&code),
                badge.is_some_and(|badge| badge.position > 1),
                self.stacks_shortcut(FeatureKey::StackTop, KeyId::S, KeyModifiers::SHIFT, "Shift+S"),
            ),
            item("Select", texts::select_stack(&code), badge.is_some(), None),
            item("Remove", texts::remove(&code), current_stored, None),
            item("CollapseAll", texts::collapse_all(&code), any, None),
            item("OpenAll", texts::open_all(&code), any, None),
        ];
        let title = texts::name(&code);
        vec![MenuItemModel {
            id: MENU_ID.to_owned(),
            kind: MenuItemKind::Submenu,
            automation_name: Some(title.clone()),
            text: title,
            shortcut_text: None,
            is_enabled: true,
            is_checked: false,
            children,
        }]
    }

    /// `label` while the key reaches the feature, `None` when the user bound it to something else.
    fn stacks_shortcut(&self, feature: FeatureKey, key: KeyId, modifiers: KeyModifiers, label: &str) -> Option<String> {
        let settings = self.settings.current();
        let router = ShortcutRouter::from_settings(&settings.shortcuts, &settings.actions);
        let state = RouteState {
            features: [feature].into_iter().collect::<FeatureKeySet>(),
            ..self.route_state()
        };
        (router.try_resolve(key, KeyId::NONE, modifiers, state) == Some(ReviewCommand::feature(feature)))
            .then(|| label.to_owned())
    }

    pub(super) fn stacks_action(&mut self, id: &str) -> ChangeSet {
        let Some(name) = id.strip_prefix(MENU_ID).and_then(|rest| rest.strip_prefix('.')) else {
            return ChangeSet::default();
        };
        let command = match name {
            "Group" => StackCommand::Group,
            "Ungroup" => StackCommand::Ungroup,
            "Toggle" => StackCommand::Toggle,
            "Top" => StackCommand::Top,
            "Select" => StackCommand::SelectStack,
            "Remove" => StackCommand::Remove,
            "CollapseAll" => StackCommand::CollapseAll,
            "OpenAll" => StackCommand::OpenAll,
            _ => return ChangeSet::default(),
        };
        self.stacks_run(command)
    }

    pub(super) fn stacks_takes(&self, key: FeatureKey) -> bool {
        self.features.stacks.store.is_some()
            && self.workspace_layout_on()
            && matches!(
                key,
                FeatureKey::StackGroup | FeatureKey::StackUngroup | FeatureKey::StackToggle | FeatureKey::StackTop
            )
    }

    pub(super) fn stacks_key(&mut self, key: FeatureKey) -> ChangeSet {
        let command = match key {
            FeatureKey::StackGroup => StackCommand::Group,
            FeatureKey::StackUngroup => StackCommand::Ungroup,
            FeatureKey::StackToggle => StackCommand::Toggle,
            FeatureKey::StackTop => StackCommand::Top,
            _ => return ChangeSet::default(),
        };
        self.stacks_run(command)
    }

    /// The Library Grid or Loupe shows a list and the stored stacks are read.
    pub(super) fn stacks_usable(&self) -> bool {
        self.features.stacks.store.is_some()
            && self.features.stacks.loaded
            && self.selection_view()
            && self.pending_open.is_none()
            && self.has_images()
    }

    /// The selected photos, or the one on screen.
    fn stacks_targets(&self) -> Vec<String> {
        let selected = self.selected_photos();
        if selected.is_empty() {
            self.action_source().into_iter().collect()
        } else {
            selected
        }
    }

    /// The image paths of the listed photo `path`.
    fn stack_image_paths(&self, path: &str) -> Vec<String> {
        self.catalog
            .find(path)
            .map_or_else(|| vec![path.to_owned()], image_paths)
    }

    /// The stored stack that holds the listed photo `path`, with the member that names it.
    fn stored_stack(&self, path: &str) -> Option<(&Stack, &str)> {
        let own = self.stack_image_paths(path);
        self.features.stacks.list.iter().find_map(|stack| {
            let member = stack
                .members
                .iter()
                .find(|member| own.iter().any(|path| eq_ignore_case(path, member)))?;
            Some((stack, member.as_str()))
        })
    }

    fn stacks_run(&mut self, command: StackCommand) -> ChangeSet {
        if !self.stacks_usable() {
            return ChangeSet::default();
        }
        let Some(current) = self.catalog.current().map(|entry| entry.path().to_owned()) else {
            return ChangeSet::default();
        };
        let badge = self.features.stacks.badges.get(&current).copied();
        match command {
            StackCommand::Group => return self.group_stack(&current),
            StackCommand::Ungroup => {
                let targets = self.stacks_targets();
                if targets.iter().any(|path| self.stored_stack(path).is_some()) {
                    let paths = targets.iter().flat_map(|path| self.stack_image_paths(path)).collect();
                    self.stacks_queue(StackOp::Unstack(paths));
                }
            }
            StackCommand::Toggle => {
                if let Some(badge) = badge {
                    if !badge.collapsed
                        && let Some((stack, _)) = self.stored_stack(&current)
                    {
                        let members: Vec<String> = stack.members.iter().map(|path| ignore_case_key(path)).collect();
                        for member in &members {
                            self.features.stacks.open_for_now.remove(member);
                        }
                    }
                    let paths = self.stack_image_paths(&current);
                    self.stacks_queue(StackOp::Collapse {
                        paths,
                        collapsed: !badge.collapsed,
                    });
                }
            }
            StackCommand::Top => {
                if badge.is_some_and(|badge| badge.position > 1)
                    && let Some((_, member)) = self.stored_stack(&current)
                {
                    let member = member.to_owned();
                    self.stacks_queue(StackOp::Top(member));
                }
            }
            StackCommand::SelectStack => {
                if let Some(badge) = badge
                    && self.can_select()
                    && let Some((stack, _)) = self.stored_stack(&current)
                {
                    let members = stack.members.clone();
                    if !badge.collapsed {
                        return self.select_stack(&members);
                    }
                    self.features.stacks.pending_select = Some(members);
                    let paths = self.stack_image_paths(&current);
                    self.stacks_queue(StackOp::Collapse {
                        paths,
                        collapsed: false,
                    });
                }
            }
            StackCommand::Remove => self.remove_from_stack(&current),
            StackCommand::CollapseAll => self.fold_all(true),
            StackCommand::OpenAll => self.fold_all(false),
        }
        ChangeSet::default()
    }

    /// Stacks the selected photos, collapsed, with the current one on top.
    fn group_stack(&mut self, current: &str) -> ChangeSet {
        let targets = self.stacks_targets();
        let code = self.with_ctx(|ctx| ctx.texts.code().to_owned());
        let Some(folder) = targets.first().map(|first| get_directory_name_raw(first)) else {
            return ChangeSet::default();
        };
        if targets.len() < 2 {
            return self.set_status_text(&texts::need_two(&code));
        }
        if !targets
            .iter()
            .all(|path| eq_ignore_case(get_directory_name_raw(path), folder))
        {
            return self.set_status_text(&texts::one_folder(&code));
        }
        let mut members = targets.clone();
        members.sort_by_key(|path| !eq_ignore_case(path, current));
        for member in &members {
            self.features.stacks.open_for_now.remove(&ignore_case_key(member));
        }
        self.stacks_queue(StackOp::Group {
            members,
            collapsed: true,
        });
        ChangeSet::default()
    }

    /// Makes each of `groups` a collapsed stack, its first photo on top.
    pub(super) fn stacks_group_many(&mut self, groups: Vec<Vec<String>>) {
        for member in groups.iter().flatten() {
            self.features.stacks.open_for_now.remove(&ignore_case_key(member));
        }
        self.stacks_queue(StackOp::GroupMany(groups));
    }

    /// The keys of every photo that is in a stored stack.
    pub(super) fn stacks_member_keys(&self) -> HashSet<String> {
        self.features
            .stacks
            .list
            .iter()
            .flat_map(|stack| &stack.members)
            .map(|member| ignore_case_key(member))
            .collect()
    }

    /// Opens the stacks of the listed photos `tops` and selects `members` once that is applied.
    pub(super) fn stacks_open_and_select(&mut self, tops: &[String], members: Vec<String>) {
        if !self.stacks_usable() {
            return;
        }
        let paths = tops.iter().flat_map(|top| self.stack_image_paths(top)).collect();
        self.features.stacks.pending_select = Some(members);
        self.stacks_queue(StackOp::Collapse {
            paths,
            collapsed: false,
        });
    }

    /// Takes the current photo out of its stack; a stack of one is no stack.
    fn remove_from_stack(&mut self, current: &str) {
        let Some((stack, _)) = self.stored_stack(current) else {
            return;
        };
        let collapsed = stack.collapsed;
        let own = self.stack_image_paths(current);
        // A member that was moved away is still stored with the stack, and a stack is of one folder.
        let folder = get_directory_name_raw(current);
        let rest: Vec<String> = stack
            .members
            .iter()
            .filter(|member| eq_ignore_case(get_directory_name_raw(member), folder))
            .filter(|member| !own.iter().any(|path| eq_ignore_case(path, member)))
            .cloned()
            .collect();
        self.stacks_queue(StackOp::Remove { own, rest, collapsed });
    }

    /// Collapses or opens every stack of the folders of the list.
    fn fold_all(&mut self, collapsed: bool) {
        let mut seen = HashSet::new();
        let folders: Vec<String> = self
            .catalog
            .base_entry_refs()
            .into_iter()
            .filter_map(|entry| get_directory_name(entry.path()))
            .filter(|folder| seen.insert(ignore_case_key(folder)))
            .collect();
        self.features.stacks.open_for_now.clear();
        self.stacks_queue(StackOp::CollapseAll { folders, collapsed });
    }

    /// Selects the listed members, the photo on screen staying when it is one.
    fn select_stack(&mut self, members: &[String]) -> ChangeSet {
        let mut listed: Vec<String> = members
            .iter()
            .filter_map(|member| usize::try_from(self.catalog.index_of(member)).ok())
            .map(|at| self.catalog.path_at(at).to_owned())
            .collect();
        if let Some(current) = self.catalog.current() {
            listed.sort_by_key(|path| !eq_ignore_case(path, current.path()));
        }
        self.select_listed(&listed)
    }

    fn stacks_queue(&mut self, op: StackOp) {
        let state = &mut self.features.stacks;
        // A read that waits already will see what this one would.
        if matches!(op, StackOp::Load) && state.ops.iter().any(|other| matches!(other, StackOp::Load)) {
            return;
        }
        state.ops.push_back(op);
        self.stacks_next();
    }

    fn stacks_next(&mut self) {
        let state = &mut self.features.stacks;
        if state.running {
            return;
        }
        let Some(store) = state.store.clone() else {
            return;
        };
        let Some(op) = state.ops.pop_front() else {
            return;
        };
        state.running = true;
        state.writing = !matches!(op, StackOp::Load);
        let inbox = self.inbox.clone();
        self.runner.run(
            WORKER,
            Box::new(move || {
                let (written, stacks) = catch_job(
                    || {
                        let written = run_op(&store, &op);
                        let stacks = store.load().map_err(|error| error.to_string());
                        (written, stacks)
                    },
                    |text| (Err(text.clone()), Err(text)),
                );
                let event = StacksEvent::Done { written, stacks };
                inbox.send(MainEvent::Feature(FeatureEvent::Stacks(event)));
            }),
        );
    }

    pub(super) fn stacks_event(&mut self, event: StacksEvent) -> ChangeSet {
        let StacksEvent::Done { written, stacks } = event;
        let state = &mut self.features.stacks;
        state.running = false;
        state.writing = false;
        state.loaded = true;
        state.dirty = true;
        match stacks {
            Ok(list) => state.list = list,
            Err(detail) => self.log.error(&format!("The stacks could not be read: {detail}"), None),
        }
        let code = self.with_ctx(|ctx| ctx.texts.code().to_owned());
        let result = match written {
            Ok(Written::Done) => ChangeSet::default(),
            Ok(Written::Stacked(0)) => self.set_status_text(&burst_texts::nothing_to_stack(&code)),
            Ok(Written::Stacked(made)) => self.set_status_text(&burst_texts::stacked(&code, made)),
            Ok(Written::Refused) => {
                self.features.stacks.pending_select = None;
                self.set_status_text(&texts::one_folder(&code))
            }
            Err(detail) => {
                self.features.stacks.pending_select = None;
                let text = texts::not_saved(&code, &self.store_detail(&detail, "stacks.json"));
                self.log.error(&format!("{text} [{detail}]"), None);
                if self.close_deferred.get() {
                    self.close_failures.push(text.clone());
                }
                self.set_failure_status(&text)
            }
        };
        self.stacks_next();
        self.show_close_failures();
        result
    }

    /// The first read, when the workspace layout is first shown.
    fn stacks_start_load(&mut self) {
        let state = &mut self.features.stacks;
        if state.asked || state.store.is_none() || !self.workspace_layout_on() {
            return;
        }
        self.features.stacks.asked = true;
        self.stacks_queue(StackOp::Load);
    }

    /// Marks the layer dirty when other photos are listed than at the last look; the stored stacks are then read again,
    /// as their members follow the files.
    fn stacks_check_content(&mut self) {
        let seen = (self.catalog.reset_count(), self.catalog.structural_version());
        if self.features.stacks.seen == Some(seen) {
            return;
        }
        let paths = self.catalog.paths();
        let hidden = self.catalog.hidden_entries().iter().map(CatalogEntry::path);
        let mut count = 0usize;
        let mut sum = 0u64;
        for path in paths.iter().map(String::as_str).chain(hidden) {
            let mut hasher = DefaultHasher::new();
            path.hash(&mut hasher);
            count += 1;
            sum = sum.wrapping_add(hasher.finish());
        }
        // A failed Delete or Move leaves the photos as they were, but not the stacks of the catalog.
        let regrouped = self.features.stacks.adopted != self.catalog.stack_groups();
        let state = &mut self.features.stacks;
        state.seen = Some(seen);
        state.dirty |= regrouped;
        if state.content.replace((count, sum)) != Some((count, sum)) {
            state.dirty = true;
            if !state.list.is_empty() {
                self.stacks_queue(StackOp::Load);
            }
        }
    }

    /// The list of `base` (after filter and sort) with the stacks folded; `None` when there is nothing to fold. A
    /// current photo of a new load that would be folded away was asked for by name, or resumed by the session: its
    /// stack opens for this load.
    pub(super) fn stacks_arrange(&mut self, base: &[String]) -> Option<Arranged> {
        if !self.workspace_layout_on() || (self.features.stacks.list.is_empty() && !self.places_filter_on()) {
            return None;
        }
        let mut placed: Vec<String> = base
            .iter()
            .filter(|path| self.passes_place_filter(path))
            .cloned()
            .collect();
        // Nothing with a place: the list stays whole, and the switch turns itself off.
        if placed.is_empty() {
            placed = base.to_vec();
        }
        let base = placed;
        let entries = self.catalog.base_entries();
        let inputs: Vec<StackInput> = self
            .features
            .stacks
            .list
            .iter()
            .map(|stack| StackInput {
                members: stack.members.clone(),
                collapsed: stack.collapsed,
            })
            .collect();
        let mut arranged = stack_view::arrange(&base, &entries, &inputs, &self.features.stacks.open_for_now);
        let first = !std::mem::replace(&mut self.features.stacks.settled, true);
        let named = self.features.stacks.opened_by_name.as_deref();
        // A current photo that is not the first one was chosen by the session or the keys.
        if first
            && let Some(current) = self.catalog.current()
            && arranged.representative_of.contains_key(current.path())
            && (self.catalog.current_index() > 0
                || named.is_some_and(|named| image_paths(current).iter().any(|path| eq_ignore_case(path, named))))
        {
            self.features
                .stacks
                .open_for_now
                .insert(ignore_case_key(current.path()));
            arranged = stack_view::arrange(&base, &entries, &inputs, &self.features.stacks.open_for_now);
        }
        Some(arranged)
    }

    /// Takes over the arrangement of the view just applied. `current` is the photo to stand on: a folded away one
    /// gives way to the shown one of its stack. True when a badge changed.
    pub(super) fn stacks_adopt(&mut self, arranged: Option<Arranged>, current: Option<String>) -> bool {
        let Some(arranged) = arranged else {
            self.features.stacks.adopted = self.catalog.stack_groups().to_vec();
            self.features.stacks.applied = false;
            let had = !self.features.stacks.badges.is_empty();
            self.features.stacks.badges.clear();
            return had;
        };
        self.catalog.set_stack_groups(&arranged.groups);
        // Photos the place filter hid come back through this layer too.
        let placed = self.places_filter_on();
        self.features.stacks.adopted = self.catalog.stack_groups().to_vec();
        if let Some(current) = current {
            let target = arranged.representative_of.get(&current).unwrap_or(&current);
            let at = self.catalog.index_of(target);
            if at >= 0 {
                self.catalog.set_current(at);
            }
        }
        let state = &mut self.features.stacks;
        state.applied = placed || !arranged.groups.is_empty();
        let changed = state.badges != arranged.badges;
        state.badges = arranged.badges;
        changed
    }

    /// Arranges the shown list again when it is dirty and nothing runs that it must wait for.
    pub(super) fn sync_stacks(&mut self) -> ChangeSet {
        let mut result = ChangeSet::default();
        if self.is_closed {
            return result;
        }
        self.stacks_start_load();
        let workspace = self.workspace_layout_on();
        let state = &mut self.features.stacks;
        if state.workspace != workspace {
            state.workspace = workspace;
            state.dirty = true;
        }
        if !state.loaded {
            return result;
        }
        let placed = self.places_filter_on();
        let state = &mut self.features.stacks;
        // Without a stack, and with none folded, a folder costs nothing here.
        if !state.applied && state.list.is_empty() && !placed {
            state.dirty = false;
            state.settled = true;
            return result;
        }
        if (!state.applied && !workspace)
            || self.list_change_blocked()
            || self.presenter.survey().is_open()
            || self.batch_running()
            || self.rating_batch.is_some()
        {
            return result;
        }
        self.stacks_check_content();
        if !std::mem::take(&mut self.features.stacks.dirty) {
            return result;
        }
        let listed = self.catalog.paths();
        let filtered = self.filter_applied();
        let base: Vec<String> = if filtered {
            match self.features.stacks.filtered.take() {
                Some(mut shown) => {
                    // A name that is gone must not keep its place for a later photo of that name, and a new name must
                    // stay known while its stack folds it away.
                    let hidden = self.catalog.hidden_entries().iter().map(CatalogEntry::path);
                    let known: HashSet<String> = listed
                        .iter()
                        .map(String::as_str)
                        .chain(hidden)
                        .map(ignore_case_key)
                        .collect();
                    shown.retain(|path| known.contains(&ignore_case_key(path)));
                    let base = merged(&shown, &listed);
                    self.features.stacks.filtered = Some(base.clone());
                    base
                }
                None => listed.to_vec(),
            }
        } else {
            self.catalog
                .base_entry_refs()
                .into_iter()
                .map(|entry| entry.path().to_owned())
                .collect()
        };
        let was_applied = self.features.stacks.applied;
        let arranged = self.stacks_arrange(&base);
        // No stack of this list, now or before: its order is not this layer's business.
        if !was_applied && !placed && arranged.as_ref().is_none_or(|arranged| arranged.groups.is_empty()) {
            return result;
        }
        let current = self.catalog.current().map(|entry| entry.path().to_owned());
        let order = arranged.as_ref().map_or(&base, |arranged| &arranged.order);
        if order.is_empty() {
            return result;
        }
        if order[..] == listed[..] {
            if self.stacks_adopt(arranged, current) {
                self.workspace.rating_rev = self.workspace.rating_rev.wrapping_add(1);
                result.workspace |= workspace;
                result.features = true;
            }
            return result;
        }
        let selected = self.held_selection();
        let status = self.event_status.clone();
        if !filtered && order[..] == base[..] {
            self.catalog.clear_view();
        } else {
            self.catalog.apply_view(order);
        }
        self.stacks_adopt(arranged, current);
        result.merge(self.follow_present());
        self.event_status = status;
        result.main.insert(MainProperty::StatusText);
        if !selected.is_empty() && selected.iter().all(|path| self.catalog.index_of(path) >= 0) {
            result.merge(self.select_again(&selected));
        }
        self.note_library_values(&mut result);
        result.features = true;
        result
    }

    /// Opens every stack that folds one of `paths` away.
    pub(super) fn stacks_open_for(&mut self, paths: &[String]) -> ChangeSet {
        let wanted: HashSet<String> = paths.iter().map(|path| ignore_case_key(path)).collect();
        let folded: Vec<String> = self
            .catalog
            .stack_groups()
            .iter()
            .flat_map(|group| &group.others)
            .map(|other| ignore_case_key(other))
            .filter(|key| wanted.contains(key))
            .collect();
        if folded.is_empty() {
            return ChangeSet::default();
        }
        self.features.stacks.open_for_now.extend(folded);
        self.features.stacks.dirty = true;
        self.sync_stacks()
    }

    /// Rust-only: the layer folds something of the list now.
    pub(super) fn stacks_folding(&self) -> bool {
        self.features.stacks.applied
    }

    /// Opens the stack that folds `path` away: the photo was asked for by name.
    pub(super) fn stacks_reveal(&mut self, path: &str) -> ChangeSet {
        let folded = self
            .catalog
            .stack_groups()
            .iter()
            .any(|group| group.others.iter().any(|other| eq_ignore_case(other, path)));
        if !folded {
            return ChangeSet::default();
        }
        self.features.stacks.open_for_now.insert(ignore_case_key(path));
        self.features.stacks.dirty = true;
        self.sync_stacks()
    }

    /// How many folded away photos of their stacks a command on the shown `targets` leaves alone. Each command counts
    /// its own when it acts, so that one never reports another's.
    pub(super) fn stacks_left(&self, targets: &[String]) -> usize {
        self.catalog
            .stack_groups()
            .iter()
            .filter(|group| targets.iter().any(|path| eq_ignore_case(path, &group.shown)))
            .map(|group| group.others.len())
            .sum()
    }

    /// The file command holding the gate is about to act on `source`; `None` when it has nothing to report.
    pub(super) fn stacks_command_starts(&mut self, source: Option<&str>) {
        self.features.stacks.running_left = source.map_or(0, |source| self.stacks_left(&[source.to_owned()]));
    }

    /// That command is over, with or without success.
    pub(super) fn stacks_command_ended(&mut self, succeeded: bool) {
        let left = std::mem::take(&mut self.features.stacks.running_left);
        if succeeded {
            self.stacks_action_done(left);
        }
    }

    /// A command did its work, or its writes are on their way, and left `left` photos of stacks alone.
    pub(super) fn stacks_action_done(&mut self, left: usize) {
        if left > 0 {
            self.features.stacks.untouched = left;
        }
    }

    /// Once the action is over, the status line says how many photos it did not change.
    fn stacks_report_untouched(&mut self) -> ChangeSet {
        if self.features.stacks.untouched == 0
            || self.file_action_gate.is_held()
            || !self.queued_file_commands.is_empty()
            || !self.deferred.is_empty()
            || self.is_exporting()
            || self.metadata_busy()
            || self.batch_running()
            || self.rating_batch.is_some()
        {
            return ChangeSet::default();
        }
        let count = std::mem::take(&mut self.features.stacks.untouched);
        let more = self.with_ctx(|ctx| texts::not_changed(ctx.texts.code(), count));
        let status = self.event_status.clone();
        let text = if status.text.is_empty() {
            more
        } else {
            format!("{} {more}", status.text)
        };
        if status.failed {
            self.set_failure_status(&text)
        } else {
            self.set_status_text(&text)
        }
    }

    pub(super) fn stacks_pumped(&mut self) -> ChangeSet {
        let mut result = self.sync_stacks();
        let state = &self.features.stacks;
        if !state.running && !state.dirty && state.pending_select.is_some() && self.can_select() {
            let members = self.features.stacks.pending_select.take().unwrap_or_default();
            result.merge(self.select_stack(&members));
        }
        result.merge(self.stacks_report_untouched());
        result
    }

    pub(super) fn stacks_source_left(&mut self) {
        let state = &mut self.features.stacks;
        state.open_for_now.clear();
        state.settled = false;
        state.seen = None;
        state.content = None;
        state.pending_select = None;
        state.running_left = 0;
        state.untouched = 0;
        state.opened_by_name = None;
        state.forget_filter();
    }

    /// Queued writes still run: they are what the user asked for.
    pub(super) fn stacks_close(&mut self) {}

    /// Esc: true when this call stopped something.
    pub(super) fn stacks_cancel(&mut self) -> bool {
        false
    }

    /// The stack part of the badge of the cell of `path`; `None` while there is nothing to show.
    pub(super) fn stack_badge(&self, path: &str) -> Option<StackBadge> {
        if !self.workspace_layout_on() {
            return None;
        }
        let badge = self.features.stacks.badges.get(path)?;
        Some(StackBadge {
            count: u16::try_from(badge.count).unwrap_or(u16::MAX),
            position: u16::try_from(badge.position).unwrap_or(u16::MAX),
            collapsed: badge.collapsed,
        })
    }
}
