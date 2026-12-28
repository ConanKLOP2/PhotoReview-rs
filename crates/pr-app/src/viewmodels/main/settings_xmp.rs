//! Rust-only, no C# counterpart: "Save settings to XMP" and "Remove saved settings", their Undo and what they report.
//! The write itself waits in the queue of the rating writes (`coordinators::metadata`).

use pr_core::edit::recipe::EditRecipe;
use pr_core::metadata::{
    Frame, Placed, RawFrame, SettingsBlock, SettingsRefusal, WriteOutcome, needs_frame, placed_settings, takes_settings,
};
use pr_core::text::dotnet_path::get_file_name;
use pr_imaging::develop::geometry::straightened_size;

use super::edit::EditEvent;
use super::rating::AfterWrites;
use super::state::{ChangeSet, MainEvent, MainViewModel};
use crate::coordinators::metadata::{MetadataEvent, SettingsOutcome, reason_text};
use crate::coordinators::zoom_detail::catch_job;
use crate::localization::settings_xmp_texts as texts;
use crate::menus::edit::SettingsXmpMenu;

const FRAME_THREAD: &str = "PhotoReviewRs.XmpFrame";

impl MainViewModel {
    /// What the "Quick edit" submenu offers of this feature; `None` while no writer is connected.
    pub(super) fn settings_xmp_menu(&self) -> Option<SettingsXmpMenu> {
        self.metadata.as_ref()?;
        Some(SettingsXmpMenu {
            on: self.settings_xmp,
            can_save: self.edit_photo_and_recipe().is_some(),
        })
    }

    fn settings_command_refused(&self) -> bool {
        matches!(self.after_writes, Some(AfterWrites::Undo { .. })) || !self.deferred.is_empty()
    }

    fn settings_xmp_text(&self, text: impl FnOnce(&str) -> String) -> String {
        self.with_ctx(|ctx| text(ctx.texts.code()))
    }

    fn refuse_settings_of(&mut self, photo: &str) -> ChangeSet {
        let file = get_file_name(photo);
        let text =
            self.settings_xmp_text(|code| texts::failed(code, file, &texts::refused(code, SettingsRefusal::NotARaw)));
        self.set_failure_status(&text)
    }

    /// Asks, then queues the develop values of the photo in edit mode for its sidecar.
    pub(super) fn save_settings_xmp(&mut self) -> ChangeSet {
        if !self.settings_xmp || self.is_closed || self.metadata.is_none() {
            return ChangeSet::default();
        }
        if self.settings_command_refused() {
            return self.show_operation_busy();
        }
        let Some((photo, recipe)) = self.edit_photo_and_recipe() else {
            return ChangeSet::default();
        };
        if !takes_settings(&photo) {
            return self.refuse_settings_of(&photo);
        }
        // Crop and masks need the frame of the file, which a worker reads.
        if needs_frame(&recipe)
            && let Some(source) = self.edit.source.clone()
        {
            let id = self.edit.take_id();
            self.edit.settings_frame = Some(id);
            let folder_epoch = self.folder_load_epoch;
            let inbox = self.inbox.clone();
            self.runner.run(
                FRAME_THREAD,
                Box::new(move || {
                    let frame = catch_job(|| source.raw_frame(&photo), |_| None);
                    inbox.send(MainEvent::Edit(EditEvent::SettingsFrame {
                        id,
                        folder_epoch,
                        photo,
                        recipe: Box::new(recipe),
                        frame,
                    }));
                }),
            );
            return ChangeSet::default();
        }
        self.ask_settings_xmp(photo, recipe, None)
    }

    /// The frame of the file was read for the save that asked with `id`; only the latest one counts.
    pub(super) fn on_settings_frame(
        &mut self,
        id: u64,
        folder_epoch: i64,
        photo: String,
        recipe: EditRecipe,
        raw: Option<RawFrame>,
    ) -> ChangeSet {
        if self.edit.settings_frame != Some(id) {
            return ChangeSet::default();
        }
        self.edit.settings_frame = None;
        if self.is_closed
            || !self.settings_xmp
            || folder_epoch != self.folder_load_epoch
            || self.settings_command_refused()
            || self.edit_photo_and_recipe() != Some((photo.clone(), recipe.clone()))
        {
            return self.show_action_not_run();
        }
        let frame = raw.zip(self.presenter.uncropped_size()).map(|(raw, picture)| Frame {
            raw,
            picture,
            straightened: straightened_size(picture.0, picture.1, recipe.geometry.straighten),
        });
        self.ask_settings_xmp(photo, recipe, frame)
    }

    fn ask_settings_xmp(&mut self, photo: String, recipe: EditRecipe, frame: Option<Frame>) -> ChangeSet {
        let (settings, left_out) = placed_settings(&recipe, frame.as_ref());
        let placed = settings.placed != Placed::default();
        let Some(block) = SettingsBlock::of(&settings) else {
            let text = self.settings_xmp_text(|code| texts::nothing_to_write(code, &left_out));
            return self.set_failure_status(&text);
        };
        let title = self.settings_xmp_text(texts::title);
        let question = self.settings_xmp_text(|code| texts::question(code, get_file_name(&photo), &left_out, placed));
        let epoch = self.folder_load_epoch;
        if !self.dialog_service.show_confirmation(&title, &question) {
            return ChangeSet::default();
        }
        // The dialog ran a nested loop.
        if self.is_closed
            || !self.settings_xmp
            || epoch != self.folder_load_epoch
            || self.settings_command_refused()
            || self.edit_photo_and_recipe() != Some((photo.clone(), recipe))
        {
            return self.show_action_not_run();
        }
        self.submit_settings_xmp(&photo, Some(block));
        ChangeSet::default()
    }

    /// Queues the removal of the app's own settings from the sidecar of the photo on screen.
    pub(super) fn remove_settings_xmp(&mut self) -> ChangeSet {
        if !self.settings_xmp || self.is_closed || self.metadata.is_none() {
            return ChangeSet::default();
        }
        if self.settings_command_refused() {
            return self.show_operation_busy();
        }
        let Some(photo) = self.presenter.current_presented_path().map(str::to_owned) else {
            return ChangeSet::default();
        };
        if !takes_settings(&photo) {
            return self.refuse_settings_of(&photo);
        }
        self.submit_settings_xmp(&photo, None);
        ChangeSet::default()
    }

    fn submit_settings_xmp(&mut self, photo: &str, block: Option<SettingsBlock>) {
        let stamp = self.next_ticket;
        self.next_ticket += 1;
        let jpeg = self.jpeg_target(photo);
        if let Some(metadata) = self.metadata.as_mut() {
            metadata.submit_settings(photo, block, jpeg.as_deref(), stamp);
        }
    }

    /// Ctrl+Z, when [`newest_undo`](Self::newest_undo) is the settings.
    pub(super) fn undo_settings_xmp(&mut self) -> ChangeSet {
        if let Some(metadata) = self.metadata.as_mut() {
            metadata.submit_settings_undo();
        }
        ChangeSet::default()
    }

    /// The worker report of one settings write.
    pub(super) fn handle_settings_event(&mut self, event: MetadataEvent) -> ChangeSet {
        let Some(SettingsOutcome {
            photo,
            removal,
            undo,
            result: outcome,
        }) = self
            .metadata
            .as_mut()
            .and_then(|metadata| metadata.complete_settings(event))
        else {
            return ChangeSet::default();
        };
        let file = get_file_name(&photo);
        let mut result = ChangeSet::default();
        match outcome {
            Ok(outcome) => {
                // A new sidecar is what the photo shows from now on.
                if outcome == WriteOutcome::Created {
                    self.metadata_requested = None;
                    self.refresh_metadata_read();
                }
                let text = self.settings_xmp_text(|code| match outcome {
                    WriteOutcome::Unchanged => texts::unchanged(code, file),
                    _ if undo => texts::restored(code, file),
                    _ if removal => texts::removed(code, file),
                    _ => texts::saved(code, file),
                });
                result.merge(self.set_status_text(&text));
            }
            Err(failure) => {
                // An Undo that waited for this write would now revert something older than what was asked for.
                if matches!(self.after_writes, Some(AfterWrites::Undo { .. })) {
                    self.after_writes = None;
                    self.release_active_turn();
                }
                let text =
                    self.settings_xmp_text(|code| texts::failed(code, file, &reason_text(&failure, false, code)));
                self.log.error(&text, None);
                if self.close_deferred.get() {
                    self.close_failures.push(text.clone());
                }
                result.merge(self.set_failure_status(&text));
            }
        }
        self.start_held_export();
        // Before anything can release a gate: a waiting close must not run under the dialog.
        self.show_close_failures();
        result.merge(self.resume_after_writes());
        result.merge(self.run_parked());
        self.release_idle_waiters();
        result
    }
}
