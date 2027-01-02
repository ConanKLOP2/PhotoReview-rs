//! Rust-only, no C# counterpart (`docs/LIGHTROOM-PLAN.md`, R5a): the rating, flag and label commands of the view model,
//! and what waits for their writes (file actions, Undo, duplicate cleanup, the window close).

use std::cell::Cell;
use std::io;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use pr_core::abstractions::FileStat;
use pr_core::catalog::types::{CatalogEntry, JPEG_EXTENSIONS, extension_in, get_extension};
use pr_core::file_actions::batch::BatchTarget;
use pr_core::file_actions::rename::PathKeyMap;
use pr_core::metadata::{TargetRefusal, TextField, XmpChange, XmpMetadata, metadata_key};
use pr_core::model::FileOperationType;
use pr_core::settings::metadata_settings::MetadataTemplate;
use pr_core::text::dotnet_path::get_file_name;
use pr_core::text::eq_ignore_case;

use super::navigation::Deferred;
use super::selection::PhotoCommand;
use super::state::{ChangeSet, MainEvent, MainViewModel};
use crate::coordinators::collection_paths::moved_paths;
use crate::coordinators::file_actions::recycle::{ExecOutcome, FileActionEvent, UndoOutcome};
use crate::coordinators::metadata::{
    MetadataCoordinator, MetadataEvent, MetadataFailure, MetadataWriter, Place, RatingStore, Rewritten, field,
};
use crate::coordinators::presenter::state::PresentRequest;
use crate::coordinators::zoom_detail::{BackgroundRunner, CompletionInbox, catch_job};
use crate::input::review_command::ReviewCommand;
use crate::localization::feature_texts::{FeatureText, text_for};
use crate::localization::{
    analysis_texts, batch_rating_texts, batch_texts, cull_texts, photo_info_texts, settings_xmp_texts,
};
use crate::overlay::metadata_badge::badge_text;
use crate::workspace::panels::PanelKind;

/// The file says writing into JPEG files is off although this window had it on.
fn jpeg_switched_off(failure: &MetadataFailure) -> bool {
    match failure {
        MetadataFailure::JpegSwitchedOff | MetadataFailure::Refused(TargetRefusal::LoneJpeg) => true,
        MetadataFailure::InJpeg(cause) => jpeg_switched_off(cause),
        MetadataFailure::Partly { saved, cause } => *saved == Place::Sidecar && jpeg_switched_off(cause),
        _ => false,
    }
}

/// The one holder of the file-action gate that waits for writes before it starts.
#[derive(Debug, Clone)]
pub(super) enum AfterWrites {
    /// A queued file command; its turn is in its record. `source` is the photo it was about to act on.
    FileTurn { ticket: u64, source: String },
    /// A file batch whose planning waits for videos to be let go; its turn is `active_gate_turn`.
    Batch { ticket: u64, targets: Vec<BatchTarget> },
    /// Undo; the turn is `active_gate_turn`. `undo_epoch` is the folder load the key was pressed in.
    Undo { undo_epoch: i64 },
    /// Duplicate cleanup; the turn is `duplicate_gate_turn`. It is dropped when the folder load `epoch` is over or Esc
    /// (or a window close) set `cancelled`.
    Duplicates {
        remove_numbered: bool,
        epoch: i64,
        cancelled: Cell<bool>,
    },
}

/// What became of a change for photos named by path ([`MainViewModel::apply_to_photo`],
/// [`MainViewModel::apply_to_each`]); both carry what to repaint.
#[derive(Debug)]
pub enum NamedApply {
    /// The writes are queued.
    Started(ChangeSet),
    /// Nothing was queued.
    Refused(ChangeSet),
}

/// Rust-only (R5b): a load or save of the rating switch finished.
#[derive(Debug)]
pub enum RatingSwitchEvent {
    Loaded(bool),
    Saved(Result<(), String>),
    /// The JPEG switch (R7b), when it loaded as on.
    JpegLoaded,
    JpegSaved(Result<(), String>),
    /// The switch of "Save settings to XMP", when it loaded as on.
    SettingsXmpLoaded,
    SettingsXmpSaved(Result<(), String>),
    /// The metadata template, when the file holds one.
    TemplateLoaded(MetadataTemplate),
    TemplateSaved(Result<(), String>),
    /// The auto-advance switch, when it loaded as on.
    AutoAdvanceLoaded,
    AutoAdvanceSaved(Result<(), String>),
}

/// The rating switch on disk, always read and written on a worker.
#[derive(Default)]
pub(super) struct RatingSwitch {
    store: Option<Arc<dyn RatingStore>>,
    loading: bool,
    saves: u32,
    /// The user switched before the load came back, so the loaded value no longer counts.
    chosen: bool,
    /// What the newest key or menu asked for; a save writes this, whichever job runs last.
    wanted: Arc<AtomicBool>,
    save_lock: Arc<Mutex<()>>,
    /// Used by `rating_switch` only: the template is loaded and saved with that switch.
    template: TemplateStore,
}

/// The metadata template of this session.
#[derive(Default)]
struct TemplateStore {
    value: MetadataTemplate,
    saves: u32,
    /// Changes not saved yet. Only these are written: the file may hold newer values of the other fields.
    unsaved: Arc<Mutex<TemplateChanges>>,
}

/// The newest values of each changed field.
type TemplateChanges = Vec<(TextField, Vec<String>)>;

/// Puts back what a failed save did not write; a field changed again meanwhile keeps the newer values.
fn keep_unsaved(unsaved: &mut TemplateChanges, failed: TemplateChanges) {
    for (field, values) in failed {
        if !unsaved.iter().any(|(newer, _)| *newer == field) {
            unsaved.push((field, values));
        }
    }
}

impl RatingSwitch {
    pub(super) fn is_idle(&self) -> bool {
        !self.loading && self.saves == 0 && self.template.saves == 0
    }

    /// Writes the newest `wanted` to `store` on a worker, one save at a time; `done` carries the result back.
    fn save(
        &mut self,
        store: Arc<dyn RatingStore>,
        runner: &dyn BackgroundRunner,
        inbox: CompletionInbox<MainEvent>,
        write: fn(&dyn RatingStore, bool) -> io::Result<()>,
        done: fn(Result<(), String>) -> RatingSwitchEvent,
    ) {
        self.saves = self.saves.saturating_add(1);
        let wanted = Arc::clone(&self.wanted);
        let save_lock = Arc::clone(&self.save_lock);
        runner.run(
            "rating-switch",
            Box::new(move || {
                let result = catch_job(
                    || {
                        let _one_at_a_time = save_lock.lock().unwrap_or_else(PoisonError::into_inner);
                        write(store.as_ref(), wanted.load(Ordering::SeqCst)).map_err(|error| error.to_string())
                    },
                    Err,
                );
                inbox.send(MainEvent::RatingSwitch(done(result)));
            }),
        );
    }
}

impl MainViewModel {
    /// Connect the place the rating switch is kept and load it on a worker. Once, at composition.
    pub fn set_rating_store(&mut self, store: Arc<dyn RatingStore>) {
        self.rating_switch.store = Some(Arc::clone(&store));
        self.rating_switch.loading = true;
        self.jpeg_switch.store = Some(Arc::clone(&store));
        self.jpeg_switch.save_lock = Arc::clone(&self.rating_switch.save_lock);
        self.settings_xmp_switch.store = Some(Arc::clone(&store));
        self.settings_xmp_switch.save_lock = Arc::clone(&self.rating_switch.save_lock);
        self.auto_advance_switch.store = Some(Arc::clone(&store));
        self.auto_advance_switch.save_lock = Arc::clone(&self.rating_switch.save_lock);
        let inbox = self.inbox.clone();
        self.runner.run(
            "rating-switch",
            Box::new(move || {
                let enabled = catch_job(|| store.load_enabled(), |_| false);
                let jpeg = catch_job(|| store.load_jpeg_xmp(), |_| false);
                if catch_job(|| store.load_settings_xmp(), |_| false) {
                    inbox.send(MainEvent::RatingSwitch(RatingSwitchEvent::SettingsXmpLoaded));
                }
                if catch_job(|| store.load_auto_advance(), |_| false) {
                    inbox.send(MainEvent::RatingSwitch(RatingSwitchEvent::AutoAdvanceLoaded));
                }
                let template = catch_job(|| store.load_template(), |_| MetadataTemplate::default());
                if !template.is_empty() {
                    inbox.send(MainEvent::RatingSwitch(RatingSwitchEvent::TemplateLoaded(template)));
                }
                // Sent first: the load counts as running until `Loaded` is handled.
                if jpeg {
                    inbox.send(MainEvent::RatingSwitch(RatingSwitchEvent::JpegLoaded));
                }
                inbox.send(MainEvent::RatingSwitch(RatingSwitchEvent::Loaded(enabled)));
            }),
        );
    }

    /// Rust-only: the texts the template command sets; empty while there is none.
    pub fn metadata_template(&self) -> &MetadataTemplate {
        &self.rating_switch.template.value
    }

    /// For the menu entry of the template: false while it holds nothing or no writer is connected.
    pub fn has_metadata_template(&self) -> bool {
        self.metadata.is_some() && !self.metadata_template().is_empty()
    }

    /// False until the stored template is here: it would replace a change made before.
    pub(super) fn metadata_template_loaded(&self) -> bool {
        !self.rating_switch.loading
    }

    /// Keeps `values` of `field` for this session and saves that field on a worker.
    pub(super) fn set_metadata_template(&mut self, field: TextField, values: Vec<String>) {
        self.rating_switch.template.value.set(field, values.clone());
        let Some(store) = self.rating_switch.store.clone() else {
            return;
        };
        let unsaved = Arc::clone(&self.rating_switch.template.unsaved);
        {
            let mut changes = unsaved.lock().unwrap_or_else(PoisonError::into_inner);
            changes.retain(|(older, _)| *older != field);
            changes.push((field, values));
        }
        self.rating_switch.template.saves = self.rating_switch.template.saves.saturating_add(1);
        let inbox = self.inbox.clone();
        let save_lock = Arc::clone(&self.rating_switch.save_lock);
        self.runner.run(
            "rating-switch",
            Box::new(move || {
                let one_at_a_time = save_lock.lock().unwrap_or_else(PoisonError::into_inner);
                let changes = std::mem::take(&mut *unsaved.lock().unwrap_or_else(PoisonError::into_inner));
                // An earlier job may have written this one's change already.
                let result = if changes.is_empty() {
                    Ok(())
                } else {
                    catch_job(|| store.save_template(&changes).map_err(|error| error.to_string()), Err)
                };
                if result.is_err() {
                    keep_unsaved(&mut unsaved.lock().unwrap_or_else(PoisonError::into_inner), changes);
                }
                drop(one_at_a_time);
                inbox.send(MainEvent::RatingSwitch(RatingSwitchEvent::TemplateSaved(result)));
            }),
        );
    }

    /// Rust-only (R7b): the user's on/off switch for writing into JPEG files; usable only while rating is on.
    pub fn toggle_jpeg_xmp(&mut self) -> ChangeSet {
        if !self.rating_enabled() {
            return ChangeSet::default();
        }
        let enabled = !self.jpeg_xmp;
        self.jpeg_switch.chosen = true;
        self.jpeg_switch.wanted.store(enabled, Ordering::SeqCst);
        if let Some(store) = self.jpeg_switch.store.clone() {
            store.announce_jpeg(enabled);
            self.jpeg_switch.save(
                store,
                self.runner.as_ref(),
                self.inbox.clone(),
                |store, on| store.save_jpeg_xmp(on),
                RatingSwitchEvent::JpegSaved,
            );
        }
        self.set_jpeg_xmp(enabled)
    }

    /// Rust-only: the user's on/off switch for "auto-advance after rating"; shows at once, saved on a worker.
    pub fn toggle_auto_advance(&mut self) -> ChangeSet {
        if !self.rating_enabled() {
            return ChangeSet::default();
        }
        let enabled = !self.auto_advance;
        self.auto_advance = enabled;
        self.auto_advance_switch.chosen = true;
        self.auto_advance_switch.wanted.store(enabled, Ordering::SeqCst);
        if let Some(store) = self.auto_advance_switch.store.clone() {
            self.auto_advance_switch.save(
                store,
                self.runner.as_ref(),
                self.inbox.clone(),
                |store, on| store.save_auto_advance(on),
                RatingSwitchEvent::AutoAdvanceSaved,
            );
        }
        // The panel shows the check.
        self.workspace.rating_rev = self.workspace.rating_rev.wrapping_add(1);
        ChangeSet {
            metadata: true,
            ..ChangeSet::default()
        }
    }

    /// For the check of the panel and the menu: a rating, flag or label key shows the next photo.
    pub fn auto_advance(&self) -> bool {
        self.auto_advance && self.rating_enabled()
    }

    /// Rust-only: the user's on/off switch for "Save settings to XMP"; shows at once, saved on a worker.
    pub(super) fn toggle_settings_xmp(&mut self) -> ChangeSet {
        if self.metadata.is_none() {
            return ChangeSet::default();
        }
        let enabled = !self.settings_xmp;
        self.settings_xmp = enabled;
        self.settings_xmp_switch.chosen = true;
        self.settings_xmp_switch.wanted.store(enabled, Ordering::SeqCst);
        if let Some(store) = self.settings_xmp_switch.store.clone() {
            store.announce_settings_xmp(enabled);
            self.settings_xmp_switch.save(
                store,
                self.runner.as_ref(),
                self.inbox.clone(),
                |store, on| store.save_settings_xmp(on),
                RatingSwitchEvent::SettingsXmpSaved,
            );
        }
        ChangeSet::default()
    }

    /// Writes into JPEG files too, and shows what a JPEG without a sidecar holds, or stops doing both.
    pub fn set_jpeg_xmp(&mut self, enabled: bool) -> ChangeSet {
        if self.jpeg_xmp == enabled {
            return ChangeSet::default();
        }
        self.jpeg_xmp = enabled;
        if let Some(store) = &self.jpeg_switch.store {
            store.show_jpeg_xmp(enabled);
        }
        if let Some(metadata) = self.metadata.as_mut() {
            metadata.forget_saved();
        }
        self.reread_sidecar_values();
        self.metadata_requested = None;
        self.refresh_metadata_read();
        ChangeSet {
            metadata: true,
            ..ChangeSet::default()
        }
    }

    /// For the JPEG entry of the menu: on or off; `None` while no writer is connected.
    pub fn jpeg_switch_state(&self) -> Option<bool> {
        self.metadata.as_ref()?;
        Some(self.jpeg_xmp)
    }

    /// The user's on/off switch: shows at once, saved on a worker.
    pub fn toggle_rating(&mut self) -> ChangeSet {
        if self.metadata.is_none() || self.basic_mode() {
            return ChangeSet::default();
        }
        let enabled = !self.rating_enabled;
        self.rating_switch.chosen = true;
        self.rating_switch.wanted.store(enabled, Ordering::SeqCst);
        if let Some(store) = self.rating_switch.store.clone() {
            store.announce(enabled);
            self.rating_switch.save(
                store,
                self.runner.as_ref(),
                self.inbox.clone(),
                |store, on| store.save_enabled(on),
                RatingSwitchEvent::Saved,
            );
        }
        self.set_rating_enabled(enabled)
    }

    pub(super) fn handle_rating_switch(&mut self, event: RatingSwitchEvent) -> ChangeSet {
        match event {
            RatingSwitchEvent::Loaded(enabled) => {
                self.rating_switch.loading = false;
                if self.rating_switch.chosen || enabled == self.rating_enabled {
                    ChangeSet::default()
                } else {
                    self.set_rating_enabled(enabled)
                }
            }
            RatingSwitchEvent::Saved(result) => {
                self.rating_switch.saves = self.rating_switch.saves.saturating_sub(1);
                let mut changes = ChangeSet::default();
                if let Err(detail) = result {
                    // A switch on that is not on disk would be refused at every write: fail closed.
                    if self.rating_switch.saves == 0 && self.rating_switch.wanted.load(Ordering::SeqCst) {
                        changes = self.set_rating_enabled(false);
                    }
                    let text = self
                        .with_ctx(|ctx| text_for(ctx.texts.code(), FeatureText::SwitchNotSaved { detail: &detail }));
                    self.log.error(&text, None);
                    changes.merge(self.set_failure_status(&text));
                }
                // The save may be the last thing a close waits for: what failed is shown before the window goes.
                self.show_close_failures();
                self.release_idle_waiters();
                changes
            }
            RatingSwitchEvent::JpegLoaded => {
                if self.jpeg_switch.chosen {
                    ChangeSet::default()
                } else {
                    self.set_jpeg_xmp(true)
                }
            }
            RatingSwitchEvent::JpegSaved(result) => {
                self.jpeg_switch.saves = self.jpeg_switch.saves.saturating_sub(1);
                let mut changes = ChangeSet::default();
                if let Err(detail) = result {
                    // Fail closed: a switch on that is not on disk would not write the photo file.
                    if self.jpeg_switch.saves == 0 && self.jpeg_switch.wanted.load(Ordering::SeqCst) {
                        changes = self.set_jpeg_xmp(false);
                    }
                    let text = self.with_ctx(|ctx| {
                        text_for(ctx.texts.code(), FeatureText::JpegSwitchNotSaved { detail: &detail })
                    });
                    self.log.error(&text, None);
                    changes.merge(self.set_failure_status(&text));
                }
                self.show_close_failures();
                self.release_idle_waiters();
                changes
            }
            RatingSwitchEvent::SettingsXmpLoaded => {
                if !self.settings_xmp_switch.chosen {
                    self.settings_xmp = true;
                }
                ChangeSet::default()
            }
            RatingSwitchEvent::SettingsXmpSaved(result) => {
                self.settings_xmp_switch.saves = self.settings_xmp_switch.saves.saturating_sub(1);
                let mut changes = ChangeSet::default();
                if let Err(detail) = result {
                    // Fail closed: a switch on that is not on disk would be refused at every command.
                    if self.settings_xmp_switch.saves == 0 && self.settings_xmp_switch.wanted.load(Ordering::SeqCst) {
                        self.settings_xmp = false;
                    }
                    let text = self.with_ctx(|ctx| settings_xmp_texts::switch_not_saved(ctx.texts.code(), &detail));
                    self.log.error(&text, None);
                    changes.merge(self.set_failure_status(&text));
                }
                self.show_close_failures();
                self.release_idle_waiters();
                changes
            }
            RatingSwitchEvent::AutoAdvanceLoaded => {
                if self.auto_advance_switch.chosen {
                    return ChangeSet::default();
                }
                self.auto_advance = true;
                self.workspace.rating_rev = self.workspace.rating_rev.wrapping_add(1);
                ChangeSet {
                    metadata: true,
                    ..ChangeSet::default()
                }
            }
            RatingSwitchEvent::AutoAdvanceSaved(result) => {
                self.auto_advance_switch.saves = self.auto_advance_switch.saves.saturating_sub(1);
                let mut changes = ChangeSet::default();
                if let Err(detail) = result {
                    let text = self.with_ctx(|ctx| cull_texts::auto_advance_not_saved(ctx.texts.code(), &detail));
                    self.log.error(&text, None);
                    changes.merge(self.set_failure_status(&text));
                }
                self.show_close_failures();
                self.release_idle_waiters();
                changes
            }
            RatingSwitchEvent::TemplateLoaded(template) => {
                self.rating_switch.template.value = template;
                if self.workspace_layout_on() {
                    self.note_panel_data(PanelKind::PhotoInfo)
                } else {
                    ChangeSet::default()
                }
            }
            RatingSwitchEvent::TemplateSaved(result) => {
                self.rating_switch.template.saves = self.rating_switch.template.saves.saturating_sub(1);
                let mut changes = ChangeSet::default();
                if let Err(detail) = result {
                    let text = self.with_ctx(|ctx| photo_info_texts::template_not_saved(ctx.texts.code(), &detail));
                    self.log.error(&text, None);
                    if self.close_deferred.get() {
                        self.close_failures.push(text.clone());
                    }
                    changes.merge(self.set_failure_status(&text));
                }
                self.show_close_failures();
                self.release_idle_waiters();
                changes
            }
        }
    }

    /// For the on/off entry of the menu: `(on, UI language code)`; `None` while no writer is connected.
    pub fn rating_switch_state(&self) -> Option<(bool, String)> {
        self.metadata.as_ref()?;
        Some((self.rating_enabled, self.with_ctx(|ctx| ctx.texts.code().to_owned())))
    }

    /// For the rating submenu: what the photo on screen has, the UI language code and that photo (the target of the
    /// menu); `None` when rating is off or there is no photo.
    pub fn rating_menu_state(&self) -> Option<(XmpMetadata, String, String)> {
        if !self.rating_enabled() {
            return None;
        }
        let photo = self.action_source()?;
        let values = self.metadata_value(&photo);
        Some((values, self.with_ctx(|ctx| ctx.texts.code().to_owned()), photo))
    }

    /// The badge of the photo on screen: its rating values (with rating on) and the Quick Collection mark (L8); empty
    /// (hidden) when there is neither.
    pub(super) fn metadata_badge_text(&self) -> String {
        if self.basic_mode() {
            return String::new();
        }
        let mut text = match self.rating_menu_state() {
            Some((values, code, _)) => badge_text(&values, &code),
            None => String::new(),
        };
        if self.auto_advance() {
            if !text.is_empty() {
                text.push_str("  ");
            }
            text.push_str(&self.with_ctx(|ctx| cull_texts::auto_advance_badge(ctx.texts.code())));
        }
        if self.in_quick_collection() {
            if !text.is_empty() {
                text.push_str("  ");
            }
            let name = self.with_ctx(|ctx| text_for(ctx.texts.code(), FeatureText::QuickCollection));
            text.push_str("◆ ");
            text.push_str(&name);
        }
        text
    }

    /// Asks for the sidecar of the photo on screen, once per photo and folder load. Nothing is read with rating off.
    pub(super) fn refresh_metadata_read(&mut self) {
        if !self.rating_enabled() {
            self.metadata_requested = None;
            return;
        }
        let Some(photo) = self.action_source() else {
            return;
        };
        let wanted = (self.folder_load_epoch, photo);
        if self.metadata_requested.as_ref() == Some(&wanted) {
            return;
        }
        if let Some(metadata) = self.metadata.as_mut() {
            metadata.request_read(&wanted.1);
            self.metadata_requested = Some(wanted);
        }
    }

    pub(super) fn metadata_reading(&self) -> bool {
        self.metadata.as_ref().is_some_and(MetadataCoordinator::is_reading)
    }

    /// Connect the writer of rating, flag and label changes. Once, before the first key.
    pub fn set_metadata_writer(&mut self, writer: Arc<dyn MetadataWriter>, rating_enabled: bool) {
        let inbox = self.inbox.clone();
        self.metadata = Some(MetadataCoordinator::new(
            writer,
            Arc::clone(&self.runner),
            move |event| inbox.send(MainEvent::Metadata(event)),
        ));
        self.rating_enabled = rating_enabled;
        if let Some(follow) = self.library_follow().cloned()
            && let Some(metadata) = self.metadata.as_mut()
        {
            metadata.set_library_follow(follow);
        }
        self.rewrites = Some(
            self.undo_service
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .rewrite_log(),
        );
    }

    /// Switch the rating feature on or off; accepted changes are still written.
    pub fn set_rating_enabled(&mut self, enabled: bool) -> ChangeSet {
        self.rating_enabled = enabled;
        // The filter panel offers the rating facets only with rating on.
        self.workspace.library_rev = self.workspace.library_rev.wrapping_add(1);
        self.refresh_metadata_read();
        ChangeSet {
            metadata: true,
            ..ChangeSet::default()
        }
    }

    /// True when the rating keys, badge and menu are on.
    pub fn rating_enabled(&self) -> bool {
        self.rating_enabled && self.metadata.is_some() && !self.basic_mode()
    }

    /// Rating, flag and label to show for `photo`: what its sidecar held at the last read (the photo on screen is read,
    /// R5b) or what this window saved since, under what its keys asked for. `None` in a field means "not set" or "not
    /// read yet".
    pub fn metadata_value(&self, photo: &str) -> XmpMetadata {
        self.metadata
            .as_ref()
            .map(|metadata| metadata.value(photo))
            .unwrap_or_default()
    }

    /// Change the photo on screen (the selected cell of Compare), fixed now; with `advance` show the next one at once.
    /// The write happens later on a worker. While commands wait for the Explorer order the key waits behind them, so it
    /// changes the photo they lead to. While an Undo waits for writes the key is refused: its change would become the
    /// one that Undo reverts.
    pub fn apply_metadata(&mut self, change: XmpChange, advance: bool) -> ChangeSet {
        if !self.rating_enabled() {
            return ChangeSet::default();
        }
        if let Some(refused) = self.route_photo_command(PhotoCommand::Metadata(change.clone())) {
            return refused;
        }
        if matches!(self.after_writes, Some(AfterWrites::Undo { .. })) {
            return self.show_operation_busy();
        }
        if !self.deferred.is_empty() {
            let pressed_at = self.next_ticket;
            self.deferred.push_back((
                pressed_at,
                Deferred::Metadata {
                    change,
                    advance,
                    pressed_at,
                },
            ));
            return ChangeSet::default();
        }
        // Said after the next photo is asked for, which clears the note of the command before.
        let note = advance.then(|| self.rating_note(&change)).flatten();
        if !self.submit_metadata(change, self.next_ticket) {
            return ChangeSet::default();
        }
        let mut changes = ChangeSet {
            metadata: true,
            ..ChangeSet::default()
        };
        if advance {
            if self.file_command_follows_selection() {
                // Rust-only: moving on would hand the waiting command the next photo.
                changes.merge(self.show_advance_held());
            } else {
                self.action_note.1.clear();
                changes.merge(if self.presenter.survey().is_open() {
                    // Rust-only (C8): the next cell; the survey stays open.
                    self.survey_step(1)
                } else {
                    self.next()
                });
                if let Some(note) = note {
                    changes.merge(self.add_action_note(&note));
                }
            }
        }
        changes
    }

    /// A choice of the rating submenu: `photo` is the one the menu was opened on. The menu is modal but messages still
    /// run, so when another photo is on screen by now, or keys wait to move on, nothing is changed.
    pub fn apply_metadata_from_menu(&mut self, photo: &str, change: XmpChange) -> ChangeSet {
        if !self.rating_enabled() {
            return ChangeSet::default();
        }
        if !self.deferred.is_empty() || self.action_source().as_deref() != Some(photo) {
            return self.show_action_not_run();
        }
        self.apply_metadata(change, false)
    }

    /// Changes `photo` of the current list, whatever is selected or on screen; no auto-advance. A write of this photo
    /// that is still on its way is no reason to refuse. With writing into JPEG files on, it asks first.
    pub fn apply_to_photo(&mut self, photo: &str, change: XmpChange) -> NamedApply {
        self.apply_to_photo_asking(photo, change, None, |_| true)
    }

    /// [`apply_to_photo`](Self::apply_to_photo) with a question of the caller ahead: one dialog with the one about the
    /// JPEG. After a yes nothing is written unless `holds` still says that what was asked about is so.
    pub(super) fn apply_to_photo_asking(
        &mut self,
        photo: &str,
        change: XmpChange,
        leading: Option<String>,
        holds: impl FnOnce(&Self) -> bool,
    ) -> NamedApply {
        if let Some(refused) = self.named_apply_refused(photo) {
            return NamedApply::Refused(refused);
        }
        let jpeg = self.jpeg_target(photo);
        let code = self.language();
        let asked = match (leading, &jpeg) {
            (None, None) => None,
            (None, Some(_)) => Some((
                batch_rating_texts::write_jpeg_title(&code),
                batch_rating_texts::confirm_write_jpeg(&code),
            )),
            (Some(question), None) => Some((batch_rating_texts::title(&code, &change), question)),
            (Some(question), Some(_)) => Some((
                batch_rating_texts::title(&code, &change),
                format!("{question}\n\n{}", batch_rating_texts::confirm_write_jpeg(&code)),
            )),
        };
        if let Some((title, question)) = asked {
            let epoch = self.folder_load_epoch;
            let folder_before = self.clock.current_folder();
            if !self.dialog_service.show_confirmation(&title, &question) {
                return NamedApply::Refused(self.set_status_text(""));
            }
            // The dialog ran a nested loop.
            if let Some(refused) = self.named_apply_refused(photo) {
                return NamedApply::Refused(refused);
            }
            if self.clock.current_folder() != folder_before
                || epoch != self.folder_load_epoch
                || self.jpeg_target(photo) != jpeg
                || !holds(self)
            {
                let text = self.with_ctx(|ctx| batch_rating_texts::list_changed(ctx.texts.code()));
                return NamedApply::Refused(self.set_failure_status(&text));
            }
        }
        if !self.submit_change(photo, change, self.next_ticket) {
            return NamedApply::Refused(ChangeSet::default());
        }
        NamedApply::Started(ChangeSet {
            metadata: true,
            ..ChangeSet::default()
        })
    }

    /// Why [`apply_to_photo`](Self::apply_to_photo) cannot run now, already told in the status line.
    fn named_apply_refused(&mut self, photo: &str) -> Option<ChangeSet> {
        if self.is_closed {
            return Some(self.show_operation_busy());
        }
        if !self.rating_enabled() {
            return Some(self.show_rating_off());
        }
        if self.catalog.find(photo).is_none() {
            return Some(self.show_action_not_run());
        }
        let busy = self.batch_running()
            || self.rating_batch.is_some()
            || self.is_file_action_in_progress()
            || !self.queued_file_commands.is_empty()
            || !self.deferred.is_empty()
            || matches!(self.after_writes, Some(AfterWrites::Undo { .. }));
        busy.then(|| self.show_operation_busy())
    }

    pub(super) fn show_rating_off(&mut self) -> ChangeSet {
        let text = self.with_ctx(|ctx| batch_rating_texts::switched_off(ctx.texts.code()));
        self.set_failure_status(&text)
    }

    /// Queues `change` for the photo on screen. False when there is none. `pressed_at` is the `next_ticket` of the key
    /// press: a file command with a smaller ticket was pressed before it.
    pub(super) fn submit_metadata(&mut self, change: XmpChange, pressed_at: u64) -> bool {
        let Some(photo) = self.action_source() else {
            return false;
        };
        let started = self.submit_change(&photo, change, pressed_at);
        if started {
            // Rust-only: says how many folded away photos of a stack the change leaves alone.
            self.stacks_action_done(self.stacks_left(std::slice::from_ref(&photo)));
        }
        started
    }

    /// [`submit_metadata`](Self::submit_metadata) for `photo`. False without a writer.
    fn submit_change(&mut self, photo: &str, change: XmpChange, pressed_at: u64) -> bool {
        let jpeg = self.jpeg_target(photo);
        let Some(metadata) = self.metadata.as_mut() else {
            return false;
        };
        if let Some(jpeg) = &jpeg {
            self.presenter.note_rewriting(jpeg);
        }
        self.library.note_change(photo, &change);
        metadata.submit_to(photo, change, pressed_at, jpeg.as_deref());
        self.workspace.rating_rev = self.workspace.rating_rev.wrapping_add(1);
        self.workspace.library_rev = self.workspace.library_rev.wrapping_add(1);
        self.library.note_counted();
        true
    }

    /// Rust-only (R7b): the JPEG a change of `photo` is also written into, with the switch on: `photo` itself, or the
    /// JPEG of the capture pair that `photo` is shown as one photo with.
    pub(super) fn jpeg_target(&self, photo: &str) -> Option<String> {
        if !self.jpeg_xmp {
            return None;
        }
        if extension_in(JPEG_EXTENSIONS, get_extension(photo)) {
            return Some(photo.to_owned());
        }
        let holds = |entry: &&CatalogEntry| {
            entry
                .capture_group
                .as_ref()
                .is_some_and(|group| group.paths().iter().any(|path| eq_ignore_case(path, photo)))
        };
        let entry = self
            .catalog
            .find(photo)
            .filter(holds)
            .or_else(|| self.catalog.current().filter(holds))?;
        entry.capture_group.as_ref().map(|group| group.jpeg_path().to_owned())
    }

    /// Rust-only (R7b): a write changed the size and write time of a photo, not its pixels. Everything that keys on
    /// them follows, so nothing is decoded again and nothing stale is shown.
    fn after_rewrite(&mut self, rewritten: &Rewritten) -> ChangeSet {
        let (mut result, listed) = self.rekey_rewritten(rewritten);
        result.merge(self.refresh_after_rewrites(listed));
        result
    }

    /// The part of [`after_rewrite`](Self::after_rewrite) that is per file. True when the list has a new stat.
    fn rekey_rewritten(&mut self, rewritten: &Rewritten) -> (ChangeSet, bool) {
        let Rewritten { path, before, after } = rewritten;
        let (before, after): (FileStat, FileStat) = (*before, *after);
        if let Some(rewrites) = &self.rewrites {
            rewrites.note(path, before, after);
        }
        self.ai_file_rewritten(path, before, after);
        self.analysis_file_rewritten(path, before, after);
        let mut result = ChangeSet::default();
        match self.presenter.restat_cached_path(path, before, after) {
            Ok(changes) => result.merge(self.finish_presenter_call(changes)),
            Err(error) => {
                self.log
                    .warn(&format!("Could not re-key '{path}' in the image cache: {error}"));
                if let Err(error) = self.presenter.evict_cached_path(path) {
                    self.log
                        .warn(&format!("Could not evict '{path}' from the image cache: {error}"));
                }
            }
        }
        // A hidden photo too. A pair shown as its RAW keeps the RAW's stat.
        let known = self.catalog.find(path).cloned().or_else(|| {
            self.catalog
                .hidden_entries()
                .iter()
                .find(|entry| eq_ignore_case(entry.path(), path))
                .cloned()
        });
        let mut listed = false;
        if let Some(entry) = known.filter(|entry| entry.matches(&before))
            && let Ok(length) = i64::try_from(after.length)
        {
            self.catalog
                .update_metadata(path, length, after.last_write_utc, entry.width, entry.height);
            listed = true;
        }
        (result, listed)
    }

    /// The part of [`after_rewrite`](Self::after_rewrite) that a batch does once: preload, when the list has a new stat
    /// (`listed`), and Compare.
    pub(super) fn refresh_after_rewrites(&mut self, listed: bool) -> ChangeSet {
        let mut result = ChangeSet::default();
        if listed && let Some(preload) = &self.preload_controller {
            preload.catalog_changed(&self.catalog);
            if self.catalog.current_index() >= 0 {
                drop(preload.preload_around(self.catalog.current_index()));
            }
        }
        // Compare writes the size and hash of both files under them.
        let settings = self.settings.current();
        if (settings.compare_size_enabled || settings.compare_hash_enabled)
            && self.presenter.multi_view_visible()
            && !self.presenter.survey().is_open()
            && !self.presenter.is_present_in_flight()
        {
            // The selected cell stays: the next key must not act on the other photo.
            self.presenter.keep_compare_selection(self.catalog.current_index());
            result.merge(self.represent_current_after_settings());
        }
        // A cell whose original was being decoded while the file changed is decoded again.
        if self.presenter.multi_view_visible()
            && !self.presenter.survey().is_open()
            && !self.presenter.is_present_in_flight()
        {
            let changes = self.with_presenter(|presenter, env| presenter.refresh_multi_detail(env));
            result.merge(self.finish_presenter_call(changes));
        }
        result
    }

    /// Rust-only (R6): the Undo of a rating, flag or label change, for when [`newest_undo`](Self::newest_undo) is that.
    /// `None`: there is none. Writes must be done (`metadata_busy`).
    pub(super) fn undo_metadata(&mut self) -> Option<ChangeSet> {
        if !self.rating_enabled() {
            return None;
        }
        let stamp = self.metadata.as_ref()?.undo_stamp()?;
        if self.metadata.as_ref()?.undo_batch().is_some() {
            return Some(self.undo_rating_batch(stamp));
        }
        // With two places, one whose old value cannot be written is left out and said so.
        let record = self.metadata.as_mut()?.take_undo()?.restorable();
        let Some(previous) = record.previous.clone() else {
            let text = self.old_value_unknown_text(&record);
            return Some(self.set_failure_status(&text));
        };
        if let Some(jpeg) = record.jpeg_path() {
            self.presenter.note_rewriting(jpeg);
        }
        self.library.note_change(&record.photo, &previous);
        self.metadata.as_mut()?.submit_undo(&record, previous);
        self.workspace.rating_rev = self.workspace.rating_rev.wrapping_add(1);
        self.workspace.library_rev = self.workspace.library_rev.wrapping_add(1);
        let mut result = ChangeSet {
            metadata: true,
            ..ChangeSet::default()
        };
        result.merge(self.show_undone_photo(&record.photo));
        Some(result)
    }

    /// Goes back to the photo whose rating, flag or label an Undo put back, when it is listed and not on screen.
    /// Compare, the survey, a selection and a step made while the Undo waited are left alone. Not `show_core`: an Undo does not dismiss a warning.
    fn show_undone_photo(&mut self, photo: &str) -> ChangeSet {
        // The user moved on while the Undo waited: the next key is meant for the photo on screen.
        let moved = self.catalog.current().map(|entry| entry.path()) != self.undo_pressed_on.as_deref();
        if moved
            || self.presenter.survey().is_open()
            || self.presenter.multi_view_visible()
            || self.selected_count() > 0
            || self.folder_coordinator.pending_order()
            || !self.deferred.is_empty()
        {
            return ChangeSet::default();
        }
        let index = self.catalog.index_of(photo);
        if index < 0 || index == self.catalog.current_index() {
            return ChangeSet::default();
        }
        self.clock.next_interaction();
        self.present_request(PresentRequest::new(index))
    }

    /// [`apply_metadata`](Self::apply_metadata) for a routed `SetRating` / `SetFlag` / `SetLabel` command.
    pub fn apply_metadata_command(&mut self, command: ReviewCommand) -> ChangeSet {
        if command == ReviewCommand::RATING_OFF_HINT {
            return self.show_rating_off_hint();
        }
        match command.metadata_change() {
            // With auto-advance on, Shift is the way to stay. Keys only: menu and panel clicks never move on.
            Some((change, shift)) => {
                let advance = shift != self.auto_advance;
                self.apply_metadata(change, advance)
            }
            None => ChangeSet::default(),
        }
    }

    /// A rating key while rating is off: one line that says where to turn it on.
    fn show_rating_off_hint(&mut self) -> ChangeSet {
        if !self.rating_off_hint_wanted() {
            return ChangeSet::default();
        }
        let text = self.with_ctx(|ctx| cull_texts::rating_off(ctx.texts.code()));
        self.set_status_text(&text)
    }

    /// Rating is connected and switched off (and the stored switch is read).
    pub fn rating_off_hint_wanted(&self) -> bool {
        self.metadata.is_some() && !self.rating_enabled && !self.rating_switch.loading && !self.basic_mode()
    }

    /// The photo a file command or a rating key acts on now.
    pub(super) fn action_source(&self) -> Option<String> {
        self.presenter
            .multi_selected_path()
            .or_else(|| self.catalog.current().map(pr_core::catalog::types::CatalogEntry::path))
            .filter(|path| !path.is_empty())
            .map(str::to_owned)
    }

    pub(super) fn metadata_busy(&self) -> bool {
        self.metadata.as_ref().is_some_and(MetadataCoordinator::is_busy)
    }

    /// An accepted change is not written yet (the rating switch included), or a key still waits for the photo it changes.
    pub(super) fn metadata_outstanding(&self) -> bool {
        self.metadata_busy()
            || self.rating_switch.saves > 0
            || self.jpeg_switch.saves > 0
            || self.settings_xmp_switch.saves > 0
            || self.auto_advance_switch.saves > 0
            || self.rating_switch.template.saves > 0
            // An Undo of the assistant's change, from its question to its mark in the record.
            || self.assistant.undo_running()
            || self
                .deferred
                .iter()
                .any(|(_, command)| matches!(command, Deferred::Metadata { .. }))
    }

    /// A worker report: tell the user about a failure, start what waited, and let a deferred close go on.
    pub(super) fn handle_metadata_event(&mut self, event: MetadataEvent) -> ChangeSet {
        if event.is_settings() {
            return self.handle_settings_event(event);
        }
        let shown = self.action_source();
        let before = shown.as_deref().map(|photo| self.metadata_value(photo));
        let read_before = shown.as_deref().map(|photo| self.photo_info_read(photo));
        let known_shown = shown
            .as_deref()
            .filter(|photo| self.metadata.as_ref().is_some_and(|metadata| metadata.is_known(photo)));
        let stamp = event.stamp();
        let logged = event.log_undo();
        // A batch reports once, at its end; so does the Undo of an assistant's change.
        let in_batch = logged.is_some() || stamp.is_some_and(|stamp| self.is_rating_batch(stamp));
        let Some(metadata) = self.metadata.as_mut() else {
            return ChangeSet::default();
        };
        let written = event.written_label();
        let saved = event.written_value();
        let undone = event
            .undone()
            .map(|(photo, change)| (get_file_name(photo).to_owned(), field(change)));
        // After an undo the disk says what is shown: a sidecar may differ from what went back into the JPEG, and a
        // label comes back as the text it was. After keywords and texts too: what was laid over the known values is a
        // guess, the file may hold other ones (a new sidecar, another program's save).
        let reread = undone.is_some() || matches!(written, Some((_, XmpChange::Keywords(_) | XmpChange::Text(_))));
        let rewritten = event.rewritten().cloned();
        // A sidecar read, done for every photo shown, changes nothing the workspace shows; a write does.
        let wrote = saved.is_some() || written.is_some() || undone.is_some() || rewritten.is_some();
        // A rating or flag was counted when its key noted it, unless its sidecar was not read by then: a report
        // since that count (a badge) may have brought it.
        let recount = written.is_some() || undone.is_some() || (saved.is_some() && self.library.reported_since_count());
        let taken_back = event.undone().map(|(photo, _)| photo.to_owned()).zip(event.stamp());
        let not_saved = metadata.complete(event);
        // A value that was kept drops what was known without saving anything: read it again.
        let dropped = known_shown.is_some_and(|photo| !metadata.is_known(photo));
        self.workspace.rating_rev = self.workspace.rating_rev.wrapping_add(1);
        let newest = |(photo, change): &(String, XmpChange)| !metadata.has_newer_write(photo, change);
        let saved = saved.filter(newest);
        let written = written.filter(newest);
        // Rust-only (L5): a written value counts until a reload reads the file again; after an undo it is read now.
        if let Some((photo, change)) = saved {
            if reread {
                self.forget_after_write(in_batch, photo, change);
            } else {
                self.library.settle_change(&photo, &change);
            }
        }
        // Rust-only (L5): the index reads the written text from the file instead of guessing it.
        if let Some((photo, change)) = written {
            self.forget_after_write(in_batch, photo, change);
        }
        let mut result = ChangeSet {
            metadata: before != shown.as_deref().map(|photo| self.metadata_value(photo)),
            ..ChangeSet::default()
        };
        // A photo without any value reads as before, yet its rows of the Info panel unlock (or say why not).
        if self.workspace_layout_on() && read_before != shown.as_deref().map(|photo| self.photo_info_read(photo)) {
            result.merge(self.note_panel_data(PanelKind::PhotoInfo));
        }
        // A batch recounts once, at its end.
        if !in_batch {
            if recount || not_saved.is_some() {
                self.note_library_values(&mut result);
            } else if wrote {
                result.workspace |= self.workspace_layout_on();
            }
        }
        if reread || dropped {
            self.metadata_requested = None;
            self.refresh_metadata_read();
        }
        if let Some((file, value)) = undone
            && !in_batch
        {
            let text = self.with_ctx(|ctx| text_for(ctx.texts.code(), FeatureText::Undone { value, file: &file }));
            result.merge(self.set_status_text(&text));
        }
        // Before anything that waited for this write starts: it must see the new stat.
        if let Some(rewritten) = &rewritten {
            if in_batch {
                let (changes, listed) = self.rekey_rewritten(rewritten);
                result.merge(changes);
                self.note_batch_rewrite(listed);
            } else {
                result.merge(self.after_rewrite(rewritten));
            }
        }
        if let Some((photo, stamp)) = &taken_back
            && not_saved.is_none()
            && logged.is_none()
        {
            let (paths, keywords) = self.analysis_clear_marks(*stamp, std::slice::from_ref(photo));
            match self.rating_batch.as_mut().filter(|_| in_batch) {
                Some(run) => run.unmarked.extend(paths),
                None => self.analysis_store_unmark(paths, keywords),
            }
        }
        // Its failures are counted, not told one by one, and they cancel no Ctrl+Z.
        let not_saved = match not_saved {
            Some(not_saved) if logged.is_some() => {
                result.merge(self.assistant_write_not_saved(&not_saved));
                None
            }
            other => other,
        };
        if let Some(not_saved) = not_saved {
            // An Undo that waited for this write would now revert something older than what was asked for.
            if matches!(self.after_writes, Some(AfterWrites::Undo { .. })) {
                self.after_writes = None;
                self.release_active_turn();
            }
            // The sidecar holds something else than what is shown: read it again.
            if not_saved.undo {
                self.metadata_requested = None;
                self.refresh_metadata_read();
            }
            // Another window switched rating off: follow the file.
            if matches!(not_saved.failure, MetadataFailure::SwitchedOff) && self.rating_switch.saves == 0 {
                result.merge(self.set_rating_enabled(false));
            }
            // Likewise for the JPEG switch.
            if jpeg_switched_off(&not_saved.failure) && self.jpeg_switch.saves == 0 {
                result.merge(self.set_jpeg_xmp(false));
            }
            // A newer key of this value may wait behind a failed undo: what it noted stays.
            if !self
                .metadata
                .as_ref()
                .is_some_and(|metadata| metadata.has_newer_write(&not_saved.photo, &not_saved.change))
            {
                self.forget_after_write(in_batch, not_saved.photo.clone(), not_saved.change.clone());
            }
            if !not_saved.undo && !matches!(not_saved.failure, MetadataFailure::Partly { .. }) {
                result.merge(self.analysis_not_applied(&not_saved.photo, &not_saved.change));
            }
            // Kept by a condition of the change: nothing went wrong.
            if !not_saved.undo && not_saved.held_back() {
                if !(reread || dropped) && shown.as_deref() == Some(not_saved.photo.as_str()) {
                    self.metadata_requested = None;
                    self.refresh_metadata_read();
                }
                if in_batch {
                    self.note_batch_kept(&not_saved.photo);
                } else {
                    let text = self.with_ctx(|ctx| analysis_texts::text_kept(ctx.texts.code()));
                    result.merge(self.set_status_text(&text));
                }
            } else {
                let text = self.with_ctx(|ctx| not_saved.message(ctx.texts.code()));
                self.log.error(&text, None);
                if self.close_deferred.get() {
                    self.close_failures.push(text.clone());
                }
                if in_batch {
                    self.note_batch_failure(&not_saved.photo, text);
                } else {
                    result.merge(self.set_failure_status(&text));
                }
            }
        }
        result.merge(self.finish_rating_batch_when_written());
        if let Some((at, outcome)) = logged {
            result.merge(self.assistant_write_done(stamp, at, outcome));
        }
        // Ahead of what waited for these writes: the export reads the sidecar first thing.
        self.start_held_export();
        // Before anything can release a gate: a waiting close must not run under the dialog.
        self.show_close_failures();
        result.merge(self.resume_after_writes());
        // The keys held behind a file command that waited.
        result.merge(self.run_parked());
        self.release_idle_waiters();
        result
    }

    /// Forgets a noted value now, or for a batch with all its others at its end.
    fn forget_after_write(&mut self, in_batch: bool, photo: String, change: XmpChange) {
        match self.rating_batch.as_mut().filter(|_| in_batch) {
            Some(run) => run.forget.push((photo, change)),
            None => self.forget_noted_change(&photo, &change),
        }
    }

    /// The status line goes with the window, so what failed during a deferred close is also shown in a dialog, once
    /// nothing is left to write.
    pub(super) fn show_close_failures(&mut self) {
        if self.close_failures.is_empty()
            || self.metadata_outstanding()
            || self.collections_outstanding()
            || self.edit_outstanding()
            || self.features_writes_pending()
        {
            return;
        }
        let failures = std::mem::take(&mut self.close_failures);
        // Cut to a height a dialog can show; the log has every line.
        let message = self.with_ctx(|ctx| batch_texts::listed(ctx.texts.code(), &failures));
        let title = self.with_ctx(|ctx| text_for(ctx.texts.code(), FeatureText::NotSavedTitle));
        self.dialog_service.show_error(&title, &message);
    }

    /// Hands the waiters of a window close to the gate once nothing is left to write.
    pub(super) fn release_idle_waiters(&mut self) {
        self.release_collection_waiters();
        if self.metadata_outstanding()
            || self.collections_outstanding()
            || self.edit_outstanding()
            || self.workspace_outstanding()
            || self.analysis_outstanding()
        {
            return;
        }
        if let Some(metadata) = self.metadata.as_mut() {
            for waiter in metadata.take_idle_waiters() {
                self.file_action_gate.when_released(waiter);
            }
        }
        for waiter in self.take_edit_waiters() {
            self.file_action_gate.when_released(waiter);
        }
        // Rust-only (W4): asked again, an export may have started meanwhile.
        for waiter in self.take_workspace_waiters() {
            self.when_file_action_idle(waiter);
        }
    }

    /// A file command of the folder on screen waits for writes: the parked commands behind it must not overtake it.
    pub(super) fn file_turn_waiting(&self) -> bool {
        matches!(
            &self.after_writes,
            Some(AfterWrites::FileTurn { ticket, .. })
                if self
                    .queued_file_commands
                    .get(ticket)
                    .is_some_and(|record| record.epoch == self.folder_load_epoch)
        )
    }

    /// A file command pressed before the key with `pressed_at` has not run yet: it waits for the gate.
    pub(super) fn file_command_queued_before(&self, pressed_at: u64) -> bool {
        self.queued_file_commands
            .iter()
            .any(|(ticket, record)| *ticket < pressed_at && record.epoch == self.folder_load_epoch)
    }

    /// A queued file command of the folder on screen takes the live selection when its turn comes. A survey command
    /// keeps its cell (C7), and a running command already has its path.
    fn file_command_follows_selection(&self) -> bool {
        self.queued_file_commands
            .values()
            .any(|record| record.epoch == self.folder_load_epoch && record.survey.is_none())
    }

    /// The value was accepted, but the view stays for the file command that waits for this photo.
    fn show_advance_held(&mut self) -> ChangeSet {
        let text = self.with_ctx(|ctx| text_for(ctx.texts.code(), FeatureText::AdvanceHeld));
        self.set_status_text(&text)
    }

    /// A file command of a folder that was left is dropped, and with it the keys held since before the current load;
    /// newer keys belong to the folder on screen and stay.
    pub(super) fn drop_keys_of_left_folder(&mut self) -> ChangeSet {
        let held = self.deferred.len();
        let first = self.load_first_ticket;
        self.deferred.retain(|(pressed_at, _)| *pressed_at >= first);
        if self.deferred.len() == held {
            ChangeSet::default()
        } else {
            self.show_action_not_run()
        }
    }

    /// A file command ended without doing its work: the keys held behind it were meant for what it would have shown,
    /// so none of them runs.
    pub(super) fn drop_held_keys(&mut self) -> ChangeSet {
        if self.deferred.is_empty() {
            return ChangeSet::default();
        }
        self.deferred.clear();
        self.show_action_not_run()
    }

    pub(super) fn show_action_not_run(&mut self) -> ChangeSet {
        let text = self.with_ctx(|ctx| text_for(ctx.texts.code(), FeatureText::ActionNotRun));
        self.set_failure_status(&text)
    }

    /// Starts what waits for writes, once its writes are done.
    pub(super) fn resume_after_writes(&mut self) -> ChangeSet {
        let Some(waiting) = self.after_writes.take() else {
            return ChangeSet::default();
        };
        match waiting {
            AfterWrites::FileTurn { ticket, source } => {
                if self.collections.toggle_running()
                    || self.versions_writing()
                    || self
                        .metadata
                        .as_ref()
                        .is_some_and(|metadata| metadata.has_writes_for(&source))
                {
                    self.after_writes = Some(AfterWrites::FileTurn { ticket, source });
                    return ChangeSet::default();
                }
                let same_folder = self
                    .queued_file_commands
                    .get(&ticket)
                    .is_some_and(|record| record.epoch == self.folder_load_epoch);
                // Never act on another photo than the one the command was about to act on.
                // A survey command keeps its cell (C7), wherever the selection went meanwhile.
                if same_folder && self.queued_source(ticket).path() != Some(source.as_str()) {
                    if let Some(turn) = self.queued_file_commands.remove(&ticket).and_then(|record| record.turn) {
                        turn.finish();
                    }
                    // The keys behind it were meant to follow it: on this photo they would change the wrong one.
                    self.deferred.clear();
                    return self.show_action_not_run();
                }
                self.resume_file_turn(ticket)
            }
            AfterWrites::Batch { ticket, targets } => {
                // A writer may end while the player still holds a file.
                if self.video_holds(&[]) {
                    self.after_writes = Some(AfterWrites::Batch { ticket, targets });
                    return ChangeSet::default();
                }
                self.start_batch_plan(ticket, targets)
            }
            AfterWrites::Undo { undo_epoch } => self.undo_after_writes(undo_epoch),
            AfterWrites::Duplicates {
                remove_numbered,
                epoch,
                cancelled,
            } => {
                // Never offer to delete the files of a folder the cleanup was not asked for.
                let key = if epoch != self.folder_load_epoch {
                    "status.duplicateCheckCanceledFolderChanged"
                } else if cancelled.get() {
                    "status.duplicateCheckCanceled"
                } else {
                    // Waits again while writes are left; nothing it remembers has changed.
                    return self.remove_duplicates_after_writes(remove_numbered);
                };
                if let Some(turn) = self.duplicate_gate_turn.take() {
                    turn.finish();
                }
                let text = self.with_ctx(|ctx| ctx.texts.get(key));
                self.set_status_text(&text)
            }
        }
    }

    /// A file action is over: the writes it held back may run.
    pub(super) fn release_metadata_hold(&mut self) {
        if let Some(metadata) = self.metadata.as_mut() {
            metadata.release();
        }
    }

    /// Writes that wait for a rename or an undo follow the files to their new names, whether or not their folder is
    /// still shown.
    pub(super) fn retarget_metadata_for(&mut self, event: &FileActionEvent) {
        let outcome = match event {
            FileActionEvent::Renamed { outcome, .. } => outcome,
            FileActionEvent::Undone {
                outcome: UndoOutcome::Result(result),
                ..
            } => {
                let restored = self.file_action_controller.undone_paths(result);
                self.forget_thumbnails(&restored);
                if let Some(metadata) = self.metadata.as_mut() {
                    metadata.retarget(&restored);
                }
                self.library.retarget(&restored);
                self.collections.retarget(&restored);
                self.retarget_list(&restored);
                self.retarget_pasted_undo(&restored);
                self.retarget_analysis(&restored);
                return;
            }
            FileActionEvent::Executed { outcome, .. } => {
                let moved = moved_paths(outcome);
                self.collections.retarget(&moved);
                self.retarget_list(&moved);
                self.retarget_analysis(&moved);
                return self.forget_removed_by(outcome);
            }
            _ => return,
        };
        let mut renames = PathKeyMap::new();
        match outcome {
            ExecOutcome::Single(result) => {
                let on_disk = if result.succeeded {
                    !result.no_change
                } else {
                    result.source_removed
                };
                if on_disk && let Some(destination) = result.destination_path.as_ref() {
                    renames.insert(result.source.clone(), destination.clone());
                }
            }
            ExecOutcome::Group(result) => {
                for member in result.members.iter().filter(|member| member.completed) {
                    if let Some(destination) = member.member.destination.as_ref() {
                        renames.insert(member.member.source.clone(), destination.clone());
                    }
                }
            }
            ExecOutcome::Canceled | ExecOutcome::Panicked(_) => {}
        }
        self.forget_thumbnails(&renames);
        if let Some(metadata) = self.metadata.as_mut() {
            metadata.retarget(&renames);
        }
        self.library.retarget(&renames);
        self.collections.retarget(&renames);
        self.retarget_list(&renames);
        // The sink callback does not run once another folder is open.
        self.retarget_pasted_undo(&renames);
        self.retarget_analysis(&renames);
    }

    /// Rust-only (L5): the files a Move or Delete took out of their folder. An Undo that brings one back reads it anew.
    fn forget_removed_by(&mut self, outcome: &ExecOutcome) {
        match outcome {
            ExecOutcome::Single(result) => {
                let left = result.succeeded && !result.no_change && result.operation != FileOperationType::Copy;
                if left || result.source_removed {
                    self.forget_removed_photo(&result.source);
                }
            }
            ExecOutcome::Group(result) if result.operation != FileOperationType::Copy => {
                for member in result.members.iter().filter(|member| member.completed) {
                    self.forget_removed_photo(&member.member.source);
                }
            }
            ExecOutcome::Group(_) | ExecOutcome::Canceled | ExecOutcome::Panicked(_) => {}
        }
    }

    /// `photo` is gone from its folder.
    pub(super) fn forget_removed_photo(&mut self, photo: &str) {
        // A key pressed while the action ran is for a file that stays under the same base name.
        let waiting = self
            .metadata
            .as_ref()
            .is_some_and(|metadata| metadata.has_writes_for(photo));
        self.library.forget_removed(photo, waiting);
        self.forget_thumbnail(photo);
        if let Some(metadata) = self.metadata.as_mut() {
            metadata.forget_removed(photo);
        }
        // What was last asked for under this key is gone: ask again when it, or the other file of its sidecar, shows.
        let key = metadata_key(photo);
        if self
            .metadata_requested
            .as_ref()
            .is_some_and(|(_, asked)| metadata_key(asked) == key)
        {
            self.metadata_requested = None;
            if self.action_source().is_some_and(|shown| !eq_ignore_case(&shown, photo)) {
                self.refresh_metadata_read();
            }
        }
    }
}
