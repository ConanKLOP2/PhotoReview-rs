//! Rust-only, no C# counterpart: where the features of the view model are called from. Each feature module owns its
//! state, its event enum and its hooks, so that a feature is built without editing the shared files.

use std::cell::RefCell;
use std::fmt;

use pr_core::abstractions::UiAction;

use super::app_backup::{AppBackupEvent, AppBackupState};
use super::follow::{FollowEvent, FollowState};
use super::import::{ImportEvent, ImportState};
use super::kept_view::KeptViewState;
use super::people::{PeopleEvent, PeopleState};
use super::photo_book::{PhotoBookEvent, PhotoBookState};
use super::places::{PlacesEvent, PlacesState};
use super::print::{PrintEvent, PrintState};
use super::proof::{ProofEvent, ProofState};
use super::recent::RecentState;
use super::second_screen::{SecondScreenEvent, SecondScreenState};
use super::slideshow::{SlideshowEvent, SlideshowState};
use super::stacks::{StacksEvent, StacksState};
use super::state::{ChangeSet, MainViewModel};
use super::video::{VideoEvent, VideoState};
use super::web_gallery::{WebGalleryEvent, WebGalleryState};
use crate::input::feature_keys::{FeatureKey, FeatureKeySet};
use crate::input::review_command::ReviewCommand;
use crate::localization::is_vietnamese;
use crate::menus::builder::separator;
use crate::menus::model::{MenuItemKind, MenuItemModel};

/// The submenu of the right-click menu that holds the entries of the features.
const MENU_ID: &str = "Feature";

/// The state of every feature.
#[derive(Debug, Default)]
// Each feature reads its own field; a feature that is still empty reads nothing.
#[allow(dead_code)]
pub(super) struct Features {
    pub(super) second_screen: SecondScreenState,
    pub(super) stacks: StacksState,
    pub(super) slideshow: SlideshowState,
    pub(super) print: PrintState,
    pub(super) photo_book: PhotoBookState,
    pub(super) web_gallery: WebGalleryState,
    pub(super) import: ImportState,
    pub(super) follow: FollowState,
    pub(super) app_backup: AppBackupState,
    pub(super) proof: ProofState,
    pub(super) places: PlacesState,
    pub(super) people: PeopleState,
    pub(super) video: VideoState,
    pub(super) recent: RecentState,
    pub(super) kept_view: KeptViewState,
    close_waiters: CloseWaiters,
}

/// Close waiters that wait for a heavy job of a feature to end.
#[derive(Default)]
struct CloseWaiters(RefCell<Vec<UiAction>>);

impl fmt::Debug for CloseWaiters {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "CloseWaiters({})", self.0.borrow().len())
    }
}

/// A worker result of a feature.
#[derive(Debug)]
pub enum FeatureEvent {
    SecondScreen(SecondScreenEvent),
    Stacks(StacksEvent),
    Slideshow(SlideshowEvent),
    Print(PrintEvent),
    PhotoBook(PhotoBookEvent),
    WebGallery(WebGalleryEvent),
    Import(ImportEvent),
    Follow(FollowEvent),
    AppBackup(AppBackupEvent),
    Proof(ProofEvent),
    Places(PlacesEvent),
    People(PeopleEvent),
    Video(VideoEvent),
}

/// The end of the right-click menu for the entries of the features: a separator and one submenu; nothing without
/// entries.
pub fn more_tools_menu(entries: Vec<MenuItemModel>, language: &str) -> Vec<MenuItemModel> {
    if entries.is_empty() {
        return entries;
    }
    let text = if is_vietnamese(language) {
        "Công cụ thêm"
    } else {
        "More tools"
    };
    vec![
        separator(format!("Separator.{MENU_ID}")),
        MenuItemModel {
            id: MENU_ID.to_owned(),
            kind: MenuItemKind::Submenu,
            text: text.to_owned(),
            shortcut_text: None,
            is_enabled: true,
            is_checked: false,
            children: entries,
            automation_name: Some(text.to_owned()),
        },
    ]
}

impl MainViewModel {
    pub(super) fn features_idle(&self) -> bool {
        self.second_screen_idle()
            && self.stacks_idle()
            && self.slideshow_idle()
            && self.print_idle()
            && self.photo_book_idle()
            && self.web_gallery_idle()
            && self.import_idle()
            && self.follow_idle()
            && self.app_backup_idle()
            && self.proof_idle()
            && self.places_idle()
            && self.people_idle()
            && self.video_idle()
    }

    pub(super) fn features_heavy(&self) -> bool {
        self.second_screen_heavy()
            || self.stacks_heavy()
            || self.slideshow_heavy()
            || self.print_heavy()
            || self.photo_book_heavy()
            || self.web_gallery_heavy()
            || self.import_heavy()
            || self.follow_heavy()
            || self.app_backup_heavy()
            || self.proof_heavy()
            || self.places_heavy()
            || self.people_heavy()
            || self.video_heavy()
    }

    /// A feature has a change of user data that is not written yet; a window close waits for it.
    pub(super) fn features_writes_pending(&self) -> bool {
        self.stacks_writes_pending() || self.people_writes_pending()
    }

    /// The window closes: cancels the heavy jobs, the way a running export is cancelled.
    pub(super) fn features_stop_jobs(&self) {
        self.second_screen_stop_job();
        self.stacks_stop_job();
        self.slideshow_stop_job();
        self.print_stop_job();
        self.photo_book_stop_job();
        self.web_gallery_stop_job();
        self.import_stop_job();
        self.follow_stop_job();
        self.app_backup_stop_job();
        self.proof_stop_job();
        self.places_stop_job();
        self.people_stop_job();
        self.video_stop_job();
    }

    /// Asks `when_file_action_idle` again for `waiter` once no feature has a heavy job or a pending write.
    pub(super) fn keep_feature_waiter(&self, waiter: UiAction) {
        self.features.close_waiters.0.borrow_mut().push(waiter);
    }

    fn release_feature_waiters(&mut self) {
        if self.features_heavy() || self.features_writes_pending() {
            return;
        }
        let waiters = std::mem::take(self.features.close_waiters.0.get_mut());
        for waiter in waiters {
            self.when_file_action_idle(waiter);
        }
    }

    /// An export, a blend, an AI job or a heavy job of a feature runs. Only one of them runs at a time: every one of
    /// them asks this before it starts.
    pub fn other_heavy_job(&self) -> bool {
        self.is_exporting() || self.is_merging() || self.is_ai_running() || self.features_heavy()
    }

    /// The "More tools" end of the right-click menu; empty while no feature has an entry.
    pub fn feature_menu(&self) -> Vec<MenuItemModel> {
        if self.basic_mode() {
            return Vec::new();
        }
        let mut entries = self.second_screen_menu();
        entries.extend(self.stacks_menu());
        entries.extend(self.slideshow_menu());
        entries.extend(self.print_menu());
        entries.extend(self.photo_book_menu());
        entries.extend(self.web_gallery_menu());
        entries.extend(self.import_menu());
        entries.extend(self.follow_menu());
        entries.extend(self.app_backup_menu());
        entries.extend(self.proof_menu());
        entries.extend(self.places_menu());
        entries.extend(self.people_menu());
        entries.extend(self.video_menu());
        entries.extend(self.cull_menu());
        more_tools_menu(entries, &self.language())
    }

    /// Runs the menu entry `id` (`Feature.<Name>...`); a feature ignores the ids of the others.
    pub fn apply_feature(&mut self, id: &str) -> ChangeSet {
        if self.basic_mode() {
            return ChangeSet::default();
        }
        let mut result = self.second_screen_action(id);
        result.merge(self.stacks_action(id));
        result.merge(self.slideshow_action(id));
        result.merge(self.print_action(id));
        result.merge(self.photo_book_action(id));
        result.merge(self.web_gallery_action(id));
        result.merge(self.import_action(id));
        result.merge(self.follow_action(id));
        result.merge(self.app_backup_action(id));
        result.merge(self.proof_action(id));
        result.merge(self.places_action(id));
        result.merge(self.people_action(id));
        result.merge(self.video_action(id));
        result.merge(self.cull_action(id));
        result
    }

    /// The feature keys that are on now, for the shortcut router.
    pub fn feature_keys(&self) -> FeatureKeySet {
        if self.basic_mode() {
            return FeatureKeySet::default();
        }
        FeatureKey::ALL
            .into_iter()
            .filter(|key| self.feature_takes(*key))
            .collect()
    }

    fn feature_takes(&self, key: FeatureKey) -> bool {
        self.second_screen_takes(key)
            || self.stacks_takes(key)
            || self.slideshow_takes(key)
            || self.print_takes(key)
            || self.photo_book_takes(key)
            || self.web_gallery_takes(key)
            || self.import_takes(key)
            || self.follow_takes(key)
            || self.app_backup_takes(key)
            || self.proof_takes(key)
            || self.places_takes(key)
            || self.people_takes(key)
            || self.video_takes(key)
            || self.pick_filter_takes(key)
    }

    /// A key of a feature: the first one that takes it gets it.
    pub fn apply_feature_command(&mut self, command: ReviewCommand) -> ChangeSet {
        let Some(key) = command.feature_key().filter(|_| !self.basic_mode()) else {
            return ChangeSet::default();
        };
        if self.second_screen_takes(key) {
            self.second_screen_key(key)
        } else if self.stacks_takes(key) {
            self.stacks_key(key)
        } else if self.slideshow_takes(key) {
            self.slideshow_key(key)
        } else if self.print_takes(key) {
            self.print_key(key)
        } else if self.photo_book_takes(key) {
            self.photo_book_key(key)
        } else if self.web_gallery_takes(key) {
            self.web_gallery_key(key)
        } else if self.import_takes(key) {
            self.import_key(key)
        } else if self.follow_takes(key) {
            self.follow_key(key)
        } else if self.app_backup_takes(key) {
            self.app_backup_key(key)
        } else if self.proof_takes(key) {
            self.proof_key(key)
        } else if self.places_takes(key) {
            self.places_key(key)
        } else if self.people_takes(key) {
            self.people_key(key)
        } else if self.video_takes(key) {
            self.video_key(key)
        } else if self.pick_filter_takes(key) {
            self.toggle_pick_filter()
        } else {
            ChangeSet::default()
        }
    }

    pub(super) fn handle_feature_event(&mut self, event: FeatureEvent) -> ChangeSet {
        match event {
            FeatureEvent::SecondScreen(event) => self.second_screen_event(event),
            FeatureEvent::Stacks(event) => self.stacks_event(event),
            FeatureEvent::Slideshow(event) => self.slideshow_event(event),
            FeatureEvent::Print(event) => self.print_event(event),
            FeatureEvent::PhotoBook(event) => self.photo_book_event(event),
            FeatureEvent::WebGallery(event) => self.web_gallery_event(event),
            FeatureEvent::Import(event) => self.import_event(event),
            FeatureEvent::Follow(event) => self.follow_event(event),
            FeatureEvent::AppBackup(event) => self.app_backup_event(event),
            FeatureEvent::Proof(event) => self.proof_event(event),
            FeatureEvent::Places(event) => self.places_event(event),
            FeatureEvent::People(event) => self.people_event(event),
            FeatureEvent::Video(event) => self.video_event(event),
        }
    }

    pub(super) fn features_pumped(&mut self) -> ChangeSet {
        let mut result = self.second_screen_pumped();
        result.merge(self.stacks_pumped());
        result.merge(self.slideshow_pumped());
        result.merge(self.print_pumped());
        result.merge(self.photo_book_pumped());
        result.merge(self.web_gallery_pumped());
        result.merge(self.import_pumped());
        result.merge(self.follow_pumped());
        result.merge(self.app_backup_pumped());
        result.merge(self.proof_pumped());
        result.merge(self.places_pumped());
        result.merge(self.people_pumped());
        result.merge(self.video_pumped());
        self.release_feature_waiters();
        result
    }

    /// The folder or list on screen is being left.
    pub(super) fn features_source_left(&mut self) {
        self.second_screen_source_left();
        self.stacks_source_left();
        self.slideshow_source_left();
        self.print_source_left();
        self.photo_book_source_left();
        self.web_gallery_source_left();
        self.import_source_left();
        self.follow_source_left();
        self.app_backup_source_left();
        self.proof_source_left();
        self.places_source_left();
        self.people_source_left();
        self.video_source_left();
    }

    /// The window closes.
    pub(super) fn features_close(&mut self) {
        self.second_screen_close();
        self.stacks_close();
        self.slideshow_close();
        self.print_close();
        self.photo_book_close();
        self.web_gallery_close();
        self.import_close();
        self.follow_close();
        self.app_backup_close();
        self.proof_close();
        self.places_close();
        self.people_close();
        self.video_close();
    }

    /// Basic mode turns on: whatever a feature has running or on screen ends. Stored settings stay as they are.
    pub(super) fn stop_features_for_basic_mode(&mut self) -> ChangeSet {
        let mut result = self.slideshow_stop_for_dialog();
        result.merge(self.video_stop());
        result.merge(self.follow_stop_for_basic_mode());
        self.second_screen_source_left();
        self.leave_second_grid();
        result
    }

    /// Basic mode changed: what a feature shows without being asked follows it.
    pub(super) fn follow_basic_mode_in_features(&mut self) -> ChangeSet {
        let mut result = self.video_follow_basic_mode();
        result.merge(self.proof_follow_basic_mode());
        result
    }

    /// Esc: stops what the first feature has to stop.
    pub fn cancel_features(&mut self) -> bool {
        self.second_screen_cancel()
            || self.stacks_cancel()
            || self.slideshow_cancel()
            || self.print_cancel()
            || self.photo_book_cancel()
            || self.web_gallery_cancel()
            || self.import_cancel()
            || self.follow_cancel()
            || self.app_backup_cancel()
            || self.proof_cancel()
            || self.places_cancel()
            || self.people_cancel()
            || self.video_cancel()
    }
}
