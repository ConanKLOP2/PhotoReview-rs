//! Rust-only, no C# counterpart: Basic mode, the app as it was before the Lightroom-style features. It is a view on the
//! same data: ratings, edits, collections, the stored layout and the other choices stay on disk and count again once
//! the mode is off. Performance work, bug fixes, the journal, undo and the sidecars that travel with a photo are not
//! part of the switch.

use super::state::{ChangeSet, MainViewModel};
use super::workspace::workspace_change;
use crate::localization::feature_texts::{FeatureText, text_for};

impl MainViewModel {
    /// Every later feature is hidden and its command, key and background work are off.
    pub fn basic_mode(&self) -> bool {
        self.workspace.settings.basic_mode
    }

    /// `(Basic mode on, UI language code)` for its menu entry; `None` without a settings store (no entry).
    pub fn basic_switch_state(&self) -> Option<(bool, String)> {
        self.workspace.store.as_ref()?;
        Some((self.basic_mode(), self.language_code()))
    }

    /// Switches Basic mode, at once and in both directions, and remembers it. It does not turn on while a job runs.
    pub fn toggle_basic_mode(&mut self) -> ChangeSet {
        if self.is_closed || self.workspace.store.is_none() {
            return ChangeSet::default();
        }
        if self.basic_mode() {
            return self.leave_basic_mode();
        }
        if self.basic_mode_must_wait() {
            let text = text_for(&self.language_code(), FeatureText::BasicModeBusy);
            return self.set_status_text(&text);
        }
        self.enter_basic_mode()
    }

    /// A job that Basic mode would leave running with nothing on screen to stop it (a cloud analysis costs money, a
    /// download), or a file change that is not over.
    fn basic_mode_must_wait(&self) -> bool {
        self.other_heavy_job()
            || self.ai_fetch_blocked()
            || self.analysis_running()
            || self.batch_running()
            || self.rating_batch.is_some()
            || self.is_file_action_in_progress()
            || !self.queued_file_commands.is_empty()
            || !self.deferred.is_empty()
    }

    /// Ends what is on screen or running of the later features (each through its own "leave", while it still counts as
    /// on), then sets the flag.
    fn enter_basic_mode(&mut self) -> ChangeSet {
        let mut result = workspace_change();
        if self.workspace_layout_on() {
            result.merge(self.leave_workspace_views());
        }
        result.merge(self.leave_edit_mode());
        if self.presenter.survey().is_open() {
            result.merge(self.close_survey());
        }
        result.merge(self.clear_library_view());
        result.merge(self.stop_bursts());
        self.stop_library_scan();
        result.merge(self.stop_features_for_basic_mode());
        result.merge(self.reset_compare_view());
        self.workspace.settings.basic_mode = true;
        result.merge(self.apply_basic_mode());
        result.merge(self.leave_list_for_classic());
        result
    }

    fn leave_basic_mode(&mut self) -> ChangeSet {
        let mut result = workspace_change();
        self.workspace.settings.basic_mode = false;
        result.merge(self.apply_basic_mode());
        result
    }

    /// Makes what is on screen follow the flag, in either direction.
    fn apply_basic_mode(&mut self) -> ChangeSet {
        let basic = self.basic_mode();
        self.presenter.set_edits_suppressed(basic);
        // The filter panel and the badge follow.
        self.workspace.library_rev = self.workspace.library_rev.wrapping_add(1);
        self.metadata_requested = None;
        self.refresh_metadata_read();
        let mut result = self.sync_develop_detail();
        result.merge(self.sync_stacks());
        result.merge(self.follow_basic_mode_in_features());
        if self.catalog.current_index() >= 0 {
            result.merge(self.represent_current_after_settings());
        }
        self.queue_workspace_save();
        result.workspace = true;
        result.metadata = true;
        result.features = true;
        result
    }
}
