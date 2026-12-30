//! Rust-only, no C# counterpart: following a folder that receives photos. Its state, events and hooks; `features` calls them.
//!
//! The camera maker's program saves into the open folder; the app only watches it and copies nothing. A watcher thread
//! reports the finished files; they wait here while the list may not change and are then added with one `add_files` call
//! per pump.

use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};
use std::fmt;
use std::io;
use std::sync::Arc;
use std::time::{Duration, Instant};

use pr_core::catalog::natural_cmp::compare_natural;
use pr_core::catalog::review_catalog::NewFile;
use pr_core::catalog::types::CatalogEntry;
use pr_core::metadata::metadata_key;
use pr_core::model::ImageSortMode;
use pr_core::text::dotnet_path::get_file_name;
use pr_core::text::ignore_case_key;
use pr_core::time::DateTimeUtc;

use super::features::FeatureEvent;
use super::state::{ChangeSet, EventStatus, MainEvent, MainProperty, MainViewModel};
use crate::coordinators::presenter::state::PresentRequest;
use crate::input::feature_keys::FeatureKey;
use crate::input::shortcut_router::WorkspaceKeys;
use crate::localization::import_texts as texts;
use crate::menus::model::{MenuItemKind, MenuItemModel};

const TOGGLE: &str = "Feature.Follow.Toggle";
const JUMP: &str = "Feature.Follow.Jump";
const STOP_WORKER: &str = "follow-stop";
/// How long the user must not have moved before the newest photo is shown.
const QUIET: Duration = Duration::from_secs(3);

/// What the watcher of the followed folder reports. Paths are full paths.
#[derive(Debug)]
pub enum Followed {
    /// A new photo, completely written.
    Photo(NewFile),
    /// The sidecar of a photo that was reported before.
    Sidecar(String),
    /// The folder cannot be listed now; the watch goes on.
    Failed,
}

/// Watches folders for new files.
pub trait FolderFollower: Send + Sync {
    /// Follows `folder` until the handle is dropped; what the folder holds at the start is not reported. `report` runs
    /// on the watcher's thread. Dropping the handle may block, so it is done on a worker.
    fn follow(
        &self,
        folder: &str,
        raw_enabled: bool,
        webp_heic_enabled: bool,
        video_enabled: bool,
        report: Box<dyn Fn(Followed) + Send>,
    ) -> io::Result<Box<dyn Send>>;
}

struct Watch {
    /// Reports of an earlier watch are dropped.
    id: u64,
    handle: Box<dyn Send>,
}

#[derive(Default)]
pub(super) struct FollowState {
    follower: Option<Arc<dyn FolderFollower>>,
    now: Option<Box<dyn Fn() -> Instant>>,
    watch: Option<Watch>,
    next_id: u64,
    /// Show the newest arrival; kept until the window closes.
    jump: bool,
    /// Arrivals not yet in the list.
    waiting: Vec<NewFile>,
    waiting_sidecars: Vec<String>,
    /// Every sidecar reported since the start: the catalog keeps none.
    sidecars: Vec<String>,
    /// Listed but not yet announced, with the time each was written.
    fresh: Vec<(String, DateTimeUtc)>,
    /// The interaction generation at the last look, and when it was last seen to change.
    interaction: i64,
    moved_at: Option<Instant>,
    /// The name box of Rename is up; it runs without a borrow, so the pump goes on.
    name_box_open: bool,
    /// The right-click menu is up; it pumps messages.
    menu_open: bool,
    /// The pointer holds the photo (a press or a drag).
    photo_held: bool,
    /// The watch ended without a caller that reports the title.
    title_changed: bool,
}

impl fmt::Debug for FollowState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("FollowState")
            .field("following", &self.watch.is_some())
            .field("waiting", &self.waiting.len())
            .finish_non_exhaustive()
    }
}

/// What a worker of this feature answered.
#[derive(Debug)]
pub enum FollowEvent {
    Seen { id: u64, file: Followed },
}

fn repaint() -> ChangeSet {
    ChangeSet {
        features: true,
        ..ChangeSet::default()
    }
}

/// The order of the folder listing for `mode`; `sizes` are by [`ignore_case_key`] of the path, for the size sorts.
fn listing_order(mode: ImageSortMode, sizes: HashMap<String, i64>) -> impl Fn(&str, &str) -> Ordering {
    move |a, b| {
        let by_name = || compare_natural(get_file_name(a), get_file_name(b));
        let size = |path: &str| sizes.get(&ignore_case_key(path)).copied().unwrap_or(-1);
        match mode {
            ImageSortMode::NameDescending => by_name().reverse(),
            ImageSortMode::SizeAscending => size(a).cmp(&size(b)).then_with(by_name),
            ImageSortMode::SizeDescending => size(b).cmp(&size(a)).then_with(by_name),
            _ => by_name(),
        }
    }
}

impl MainViewModel {
    /// Connects following; without it there is no menu entry.
    pub fn set_folder_follower(&mut self, follower: Arc<dyn FolderFollower>) {
        self.features.follow.follower = Some(follower);
    }

    /// The time source of the "user has not moved" rule (tests).
    pub fn set_follow_clock(&mut self, now: Box<dyn Fn() -> Instant>) {
        self.features.follow.now = Some(now);
    }

    /// The open folder is followed.
    pub fn is_following(&self) -> bool {
        self.features.follow.watch.is_some()
    }

    /// The window title with the mark that says new photos are followed.
    pub(super) fn follow_marked_title(&self, title: String) -> String {
        if !self.is_following() {
            return title;
        }
        format!("{title} - {}", texts::follow_mark(&self.language()))
    }

    pub(super) fn follow_idle(&self) -> bool {
        true
    }

    /// A job runs that no other heavy job may run beside.
    pub(super) fn follow_heavy(&self) -> bool {
        false
    }

    /// Cancels the heavy job because the window closes; `follow_heavy` stays true until it has cleaned up.
    pub(super) fn follow_stop_job(&self) {}

    /// A folder is on screen (not a list over folders) and nothing else is on its way.
    fn follow_folder(&self) -> Option<String> {
        if self.is_closed || self.pending_open.is_some() || self.list.shown.is_some() || self.list.loading.is_some() {
            return None;
        }
        self.shown_folder.clone()
    }

    pub(super) fn follow_menu(&self) -> Vec<MenuItemModel> {
        if self.features.follow.follower.is_none() || self.follow_folder().is_none() {
            return Vec::new();
        }
        let code = self.language();
        let item = |id: &str, text: String, checked: bool| MenuItemModel {
            id: id.to_owned(),
            kind: MenuItemKind::Toggle,
            automation_name: Some(text.clone()),
            text,
            shortcut_text: None,
            is_enabled: true,
            is_checked: checked,
            children: Vec::new(),
        };
        vec![
            item(TOGGLE, texts::follow_menu(&code), self.is_following()),
            item(JUMP, texts::follow_jump(&code), self.features.follow.jump),
        ]
    }

    pub(super) fn follow_action(&mut self, id: &str) -> ChangeSet {
        match id {
            TOGGLE if self.is_following() => {
                self.follow_stop();
                let mut result = self.update_folder_title(None);
                result.merge(self.set_status_text(&texts::follow_off(&self.language())));
                result.merge(repaint());
                result
            }
            TOGGLE => self.follow_start(),
            JUMP => {
                self.features.follow.jump = !self.features.follow.jump;
                repaint()
            }
            _ => ChangeSet::default(),
        }
    }

    fn follow_start(&mut self) -> ChangeSet {
        let (Some(follower), Some(folder)) = (self.features.follow.follower.clone(), self.follow_folder()) else {
            return ChangeSet::default();
        };
        self.features.follow.next_id = self.features.follow.next_id.wrapping_add(1);
        let id = self.features.follow.next_id;
        let inbox = self.inbox.clone();
        let report = Box::new(move |file: Followed| {
            inbox.send(MainEvent::Feature(FeatureEvent::Follow(FollowEvent::Seen { id, file })));
        });
        let settings = self.settings.current();
        let started = follower.follow(
            &folder,
            settings.raw_support_enabled,
            settings.webp_heic_support_enabled,
            self.videos_shown(),
            report,
        );
        match started {
            Ok(handle) => {
                self.features.follow.interaction = self.clock.current_interaction();
                self.features.follow.moved_at = None;
                self.features.follow.watch = Some(Watch { id, handle });
                let mut result = self.update_folder_title(None);
                result.merge(self.set_status_text(&texts::follow_on(&self.language())));
                result.merge(repaint());
                result
            }
            Err(error) => {
                self.log.error("Could not follow the folder", Some(&error));
                let text = texts::follow_not_started(&self.language(), &error.to_string());
                self.set_failure_status(&text)
            }
        }
    }

    pub(super) fn follow_stop_for_basic_mode(&mut self) -> ChangeSet {
        if !self.is_following() {
            return ChangeSet::default();
        }
        self.follow_stop();
        self.update_folder_title(None)
    }

    /// Ends the watch and forgets what waited. The title is the caller's to update.
    fn follow_stop(&mut self) {
        let state = &mut self.features.follow;
        state.waiting.clear();
        state.waiting_sidecars.clear();
        state.sidecars.clear();
        state.fresh.clear();
        if let Some(watch) = state.watch.take() {
            let handle = watch.handle;
            self.runner.run(STOP_WORKER, Box::new(move || drop(handle)));
        }
    }

    pub(super) fn follow_takes(&self, _key: FeatureKey) -> bool {
        false
    }

    pub(super) fn follow_key(&mut self, _key: FeatureKey) -> ChangeSet {
        ChangeSet::default()
    }

    pub(super) fn follow_event(&mut self, event: FollowEvent) -> ChangeSet {
        let FollowEvent::Seen { id, file } = event;
        if self.features.follow.watch.as_ref().is_none_or(|watch| watch.id != id) {
            return ChangeSet::default();
        }
        match file {
            Followed::Photo(file) => self.features.follow.waiting.push(file),
            Followed::Sidecar(path) => self.features.follow.waiting_sidecars.push(path),
            Followed::Failed => {
                let text = texts::follow_unreadable(&self.language());
                return self.set_failure_status(&text);
            }
        }
        ChangeSet::default()
    }

    pub(super) fn follow_pumped(&mut self) -> ChangeSet {
        let mut result = ChangeSet::default();
        if std::mem::take(&mut self.features.follow.title_changed) {
            result.main.insert(MainProperty::FolderTitle);
        }
        if self.is_closed || !self.is_following() {
            return result;
        }
        self.follow_note_movement();
        result.merge(self.follow_add());
        result.merge(self.follow_announce());
        result
    }

    /// The list is presented anew. While arrivals are being placed this is the app's own doing, not the user moving.
    pub(super) fn follow_present(&mut self) -> ChangeSet {
        let arrivals = !self.features.follow.fresh.is_empty();
        if arrivals {
            self.follow_note_movement();
        }
        let result = self.present_changed_view();
        if arrivals {
            self.features.follow.interaction = self.clock.current_interaction();
        }
        result
    }

    pub(super) fn follow_name_box_opened(&mut self) {
        self.features.follow.name_box_open = true;
    }

    /// What arrived while the box was up is listed now.
    pub(super) fn follow_name_box_closed(&mut self) -> ChangeSet {
        self.features.follow.name_box_open = false;
        self.follow_pumped()
    }

    /// The right-click menu opened or closed. The list and the photo wait while it is up, so that its file commands
    /// still find the photo they were offered for.
    pub fn follow_menu_shown(&mut self, open: bool) -> ChangeSet {
        self.features.follow.menu_open = open;
        if open {
            return ChangeSet::default();
        }
        self.follow_pumped()
    }

    /// The pointer pressed or let go of the photo; letting go counts as the user moving.
    pub fn follow_photo_held(&mut self, held: bool) {
        self.features.follow.photo_held = held;
        if !held {
            let now = self.follow_now();
            self.features.follow.moved_at = Some(now);
        }
    }

    fn follow_now(&self) -> Instant {
        match &self.features.follow.now {
            Some(now) => now(),
            None => Instant::now(),
        }
    }

    fn follow_note_movement(&mut self) {
        let interaction = self.clock.current_interaction();
        if interaction != self.features.follow.interaction {
            let now = self.follow_now();
            self.features.follow.interaction = interaction;
            self.features.follow.moved_at = Some(now);
        }
    }

    /// The list may not change now.
    fn follow_blocked(&self) -> bool {
        self.pending_open.is_some()
            || self.folder_coordinator.pending_order()
            || self.file_action_gate.is_held()
            || !self.queued_file_commands.is_empty()
            || !self.deferred.is_empty()
            // A pair that gets its JPEG changes its path, which would drop the name being typed.
            || self.features.follow.name_box_open
            || self.features.follow.menu_open
            || self.arrivals_would_close_compare()
    }

    /// Adds everything that waits to the list, in one call.
    fn follow_add(&mut self) -> ChangeSet {
        let state = &self.features.follow;
        if (state.waiting.is_empty() && state.waiting_sidecars.is_empty()) || self.follow_blocked() {
            return ChangeSet::default();
        }
        let files = std::mem::take(&mut self.features.follow.waiting);
        let new_sidecars = std::mem::take(&mut self.features.follow.waiting_sidecars);
        self.features.follow.sidecars.extend_from_slice(&new_sidecars);

        let settings = self.settings.current();
        // The order of an Explorer window cannot be asked for one file: the names decide then.
        let mode = if self.explorer_order_applied {
            ImageSortMode::Name
        } else {
            settings.image_sort_mode_or_default()
        };
        let mut sizes = HashMap::new();
        let mut sidecars = self.features.follow.sidecars.clone();
        for entry in self.catalog.base_entry_refs() {
            if let Some(length) = entry.length {
                sizes.insert(ignore_case_key(entry.path()), length);
            }
            if let Some(xmp) = entry.capture_group.as_ref().and_then(|group| group.xmp_path()) {
                sidecars.push(xmp.to_owned());
            }
        }
        for file in &files {
            sizes.insert(
                ignore_case_key(&file.path),
                i64::try_from(file.stat.length).unwrap_or(i64::MAX),
            );
        }

        let selected = self.held_selection();
        let version = self.catalog.structural_version();
        let was_empty = self.catalog.current_index() < 0;
        let added = self.catalog.add_files(&files, &sidecars, listing_order(mode, sizes));

        let mut result = ChangeSet::default();
        if self.catalog.structural_version() != version {
            let arrived: HashSet<&str> = added.added.iter().map(String::as_str).collect();
            let fresh = files
                .iter()
                .filter(|file| arrived.contains(file.path.as_str()))
                .map(|file| (file.path.clone(), file.stat.last_write_utc));
            self.features.follow.fresh.extend(fresh);
            if !added.added.is_empty() || !added.joined.is_empty() {
                self.library.note_arrivals();
            }
            result.merge(self.follow_list_changed(was_empty, &selected));
            // Nothing above is the user moving.
            self.features.follow.interaction = self.clock.current_interaction();
        }
        self.follow_reread(&new_sidecars);
        result
    }

    /// The catalog took arrivals: the counts, the preload, the view and the stacks follow.
    fn follow_list_changed(&mut self, was_empty: bool, selected: &[String]) -> ChangeSet {
        let mut result = ChangeSet {
            catalog_changed: true,
            ..ChangeSet::default()
        };
        if let Some(shown) = self.folder_text_folder.clone() {
            let count = i32::try_from(self.catalog.count()).unwrap_or(i32::MAX);
            let applied = self.explorer_order_applied;
            result.merge(self.set_folder_text(&shown, count, applied));
        }
        let current = self.catalog.current_index();
        if was_empty && current >= 0 {
            self.event_status = EventStatus::default();
            result.merge(self.present_request(PresentRequest::new(current)));
        } else if current >= 0
            && let Some(preload) = &self.preload_controller
        {
            preload.catalog_changed(&self.catalog);
            if !self.presenter.survey().is_open() {
                drop(preload.preload_around(current));
            }
        }
        if !selected.is_empty() && selected.iter().all(|path| self.catalog.index_of(path) >= 0) {
            result.merge(self.select_again(selected));
        }
        result.merge(self.try_apply_view());
        result.merge(self.sync_stacks());
        result.merge(self.notify_navigation_state_changed());
        result
    }

    /// Reads the badges of the photos of these sidecars (`<base>.xmp` or `<file>.<ext>.xmp`) again.
    fn follow_reread(&mut self, sidecars: &[String]) {
        if sidecars.is_empty() {
            return;
        }
        let keys: HashSet<String> = sidecars
            .iter()
            .flat_map(|path| {
                // The path without `.xmp`.
                let base = path.get(..path.len().saturating_sub(4)).unwrap_or(path);
                [ignore_case_key(base), metadata_key(base)]
            })
            .collect();
        let photos: Vec<String> = self
            .catalog
            .base_entry_refs()
            .into_iter()
            .map(CatalogEntry::path)
            .filter(|path| keys.contains(&ignore_case_key(path)) || keys.contains(&metadata_key(path)))
            .map(str::to_owned)
            .collect();
        if !photos.is_empty() {
            self.reread_sidecars_of(&photos);
        }
    }

    /// Nothing the user is busy with would be taken away by showing another photo.
    fn follow_may_jump(&self) -> bool {
        let quiet = self
            .features
            .follow
            .moved_at
            .is_none_or(|moved| self.follow_now().saturating_duration_since(moved) >= QUIET);
        quiet
            && !self.follow_blocked()
            && !self.features.follow.photo_held
            && !self.presenter.survey().is_open()
            && !self.multi_view_visible()
            && !self.slideshow_running()
            && !self.is_edit_mode()
            && self.workspace_keys() != WorkspaceKeys::Develop
            && self.selected_count() < 2
            && self.pending_rename_prompt.is_none()
    }

    /// Shows the newest arrival, or says how many there are.
    fn follow_announce(&mut self) -> ChangeSet {
        // Arrivals under a view are not at their place yet.
        if self.features.follow.fresh.is_empty() || self.catalog.has_unplaced() {
            return ChangeSet::default();
        }
        let fresh = std::mem::take(&mut self.features.follow.fresh);
        if self.features.follow.jump && self.follow_may_jump() {
            let newest = fresh
                .iter()
                .filter(|(path, _)| self.catalog.index_of(path) >= 0)
                .max_by_key(|(_, written)| *written);
            if let Some((path, _)) = newest {
                let index = self.catalog.index_of(path);
                if index == self.catalog.current_index() {
                    return ChangeSet::default();
                }
                self.clock.next_interaction();
                // Our own move is not the user's.
                self.features.follow.interaction = self.clock.current_interaction();
                if self.export_progress_text().is_none() && self.merge_progress_text().is_none() {
                    self.event_status = EventStatus::default();
                }
                return self.present_request(PresentRequest::new(index));
            }
        }
        let text = texts::follow_arrived(&self.language(), fresh.len());
        self.set_status_text(&text)
    }

    pub(super) fn follow_source_left(&mut self) {
        let followed = self.is_following();
        self.follow_stop();
        // The old list stays on screen when the next one cannot be read: its title loses the mark now.
        if followed {
            let _ = self.update_folder_title(None);
            self.features.follow.title_changed = true;
        }
    }

    pub(super) fn follow_close(&mut self) {
        self.follow_stop();
    }

    /// Esc: true when this call stopped something.
    pub(super) fn follow_cancel(&mut self) -> bool {
        false
    }
}
