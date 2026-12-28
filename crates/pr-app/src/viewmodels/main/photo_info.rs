//! Rust-only, no C# counterpart: changing the texts of a photo or of the selection from the Info panel. Every write
//! goes through [`MainViewModel::apply_metadata`], so a selection gets its one question and one Undo there.

use std::sync::Arc;

use pr_core::abstractions::FileSystem;
use pr_core::metadata::{TextEdit, TextField, XmpChange, parse_text};

use super::keywords::KeywordTarget;
use super::state::{ChangeSet, MainViewModel};
use crate::localization::photo_info_texts;
use crate::workspace::panels::PanelKind;
use crate::workspace::panels::photo_info as panel;

/// The photos the Info panel was drawn for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PhotoInfoTarget {
    /// The one photo; `None` for a selection.
    pub photo: Option<String>,
    /// How many photos are selected, 0 without a selection.
    pub selected: usize,
    pub folder_epoch: i64,
}

/// Whether the values of a photo are known.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PhotoInfoRead {
    Known,
    Pending,
    /// The read gave nothing, for example because the file is locked.
    Failed,
}

/// What the box of one field was opened for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PhotoInfoPrompt {
    pub target: PhotoInfoTarget,
    pub field: TextField,
    /// What the box is filled with.
    pub initial: String,
    /// The values of the one photo when the box opened.
    old: Vec<String>,
    photos: KeywordTarget,
    folder: i64,
    list: i32,
}

impl MainViewModel {
    /// The selection, else the photo a rating key acts on.
    pub fn photo_info_target(&self) -> Option<PhotoInfoTarget> {
        let selected = self.selected_count();
        let photo = if selected > 0 {
            None
        } else {
            Some(self.action_source()?)
        };
        Some(PhotoInfoTarget {
            photo,
            selected,
            folder_epoch: self.folder_load_epoch,
        })
    }

    /// Where the read of the values of `photo` stands.
    pub fn photo_info_read(&self, photo: &str) -> PhotoInfoRead {
        let Some(metadata) = self.metadata.as_ref() else {
            return PhotoInfoRead::Pending;
        };
        if metadata.is_known(photo) {
            return PhotoInfoRead::Known;
        }
        let asked = self
            .metadata_requested
            .as_ref()
            .is_some_and(|(epoch, asked)| *epoch == self.folder_load_epoch && asked == photo);
        if asked && !metadata.is_reading() {
            PhotoInfoRead::Failed
        } else {
            PhotoInfoRead::Pending
        }
    }

    /// For the read of the XMP inside a JPEG.
    pub(crate) fn photo_info_files(&self) -> Arc<dyn FileSystem> {
        Arc::clone(&self.file_system)
    }

    /// Asks for the new value of `field` and writes it.
    pub fn prompt_photo_text(&mut self, target: &PhotoInfoTarget, field: TextField) -> ChangeSet {
        let (refused, asked) = self.begin_photo_text_prompt(target, field);
        let Some(asked) = asked else {
            return refused;
        };
        let line_breaks = asked.old.iter().any(|value| value.contains(['\r', '\n']));
        let (title, label) = self.with_ctx(|ctx| {
            let code = ctx.texts.code();
            (
                photo_info_texts::field_label(code, field),
                photo_info_texts::prompt_label(code, field, line_breaks),
            )
        });
        // Rust-only: a slideshow ends before the box covers it.
        let mut changes = self.slideshow_interrupt();
        let typed = self
            .dialog_service
            .prompt_text_allow_empty(&title, &label, &asked.initial);
        changes.merge(self.finish_photo_text_prompt(&asked, typed.as_deref()));
        changes
    }

    /// The first half of [`prompt_photo_text`](Self::prompt_photo_text): what the box is for, or `None` and what was
    /// told.
    pub fn begin_photo_text_prompt(
        &mut self,
        target: &PhotoInfoTarget,
        field: TextField,
    ) -> (ChangeSet, Option<PhotoInfoPrompt>) {
        // A click on a panel drawn for other photos does nothing.
        if self.is_closed || !self.rating_enabled() || self.photo_info_target().as_ref() != Some(target) {
            return (ChangeSet::default(), None);
        }
        // The text would go to the photo the waiting keys lead to.
        if !self.deferred.is_empty() {
            return (self.show_action_not_run(), None);
        }
        if self.batch_running() || (target.photo.is_none() && self.batch_refused_now()) {
            return (self.show_operation_busy(), None);
        }
        let mut old = Vec::new();
        if let Some(photo) = &target.photo {
            let row = panel::row(self, photo, field);
            if self.photo_info_read(photo) != PhotoInfoRead::Known || !row.editable() {
                return (ChangeSet::default(), None);
            }
            old = row.values;
        }
        let Some(photos) = self.keyword_target() else {
            return (ChangeSet::default(), None);
        };
        let asked = PhotoInfoPrompt {
            target: target.clone(),
            field,
            initial: panel::one_line(&panel::joined(&old)),
            old,
            photos,
            folder: self.clock.current_folder(),
            list: self.catalog.structural_version(),
        };
        (ChangeSet::default(), Some(asked))
    }

    /// The box closed with `typed` (`None`: cancelled). It ran a nested message loop, so everything is checked again.
    pub fn finish_photo_text_prompt(&mut self, asked: &PhotoInfoPrompt, typed: Option<&str>) -> ChangeSet {
        let Some(typed) = typed else {
            return ChangeSet::default();
        };
        let field = asked.field;
        if self.is_closed
            || !self.deferred.is_empty()
            || self.clock.current_folder() != asked.folder
            || self.catalog.structural_version() != asked.list
            || self.photo_info_target().as_ref() != Some(&asked.target)
            || self.keyword_target().as_ref() != Some(&asked.photos)
            || !self.rating_enabled()
            || asked
                .target
                .photo
                .as_ref()
                .is_some_and(|photo| panel::row(self, photo, field).values != asked.old)
        {
            return self.show_action_not_run();
        }
        let typed = typed.trim();
        let selection = asked.target.photo.is_none();
        // Untouched text is not written back: the box holds one line, the file may hold more.
        if !selection && typed == asked.initial.trim() {
            return ChangeSet::default();
        }
        let values = match parse_text(field, typed) {
            Ok(values) => values,
            Err(error) => {
                let text = self.with_ctx(|ctx| photo_info_texts::refused(ctx.texts.code(), &error));
                return self.set_failure_status(&text);
            }
        };
        let unchanged = if selection {
            values.is_empty()
        } else {
            values == asked.old
        };
        if unchanged {
            return ChangeSet::default();
        }
        self.apply_metadata(
            XmpChange::Text(TextEdit {
                set: vec![(field, values)],
                only_if: Vec::new(),
            }),
            false,
        )
    }

    /// Asks for the text of `field` in the template; an empty answer takes the field out.
    pub fn prompt_template_text(&mut self, field: TextField) -> ChangeSet {
        if self.is_closed || !self.rating_enabled() || !self.metadata_template_loaded() {
            return ChangeSet::default();
        }
        let old = self.metadata_template().values(field);
        let line_breaks = old.iter().any(|value| value.contains(['\r', '\n']));
        let initial = panel::one_line(&panel::joined(&old));
        let (title, label) = self.with_ctx(|ctx| {
            let code = ctx.texts.code();
            (
                photo_info_texts::template_box_title(code, field),
                photo_info_texts::prompt_label(code, field, line_breaks),
            )
        });
        // Rust-only: a slideshow ends before the box covers it.
        let mut changes = self.slideshow_stop_for_dialog();
        if let Some(typed) = self.dialog_service.prompt_text_allow_empty(&title, &label, &initial) {
            changes.merge(self.finish_template_text(field, &old, &initial, &typed));
        }
        changes
    }

    /// The box of [`prompt_template_text`](Self::prompt_template_text) closed with `typed`.
    fn finish_template_text(&mut self, field: TextField, old: &[String], initial: &str, typed: &str) -> ChangeSet {
        // The box ran a nested message loop.
        if self.is_closed || !self.rating_enabled() {
            return self.show_action_not_run();
        }
        let typed = typed.trim();
        // Untouched text is not taken over: the box holds one line, the template may hold more.
        if typed == initial.trim() {
            return ChangeSet::default();
        }
        let values = match parse_text(field, typed) {
            Ok(values) => values,
            Err(error) => {
                let text = self.with_ctx(|ctx| photo_info_texts::refused(ctx.texts.code(), &error));
                return self.set_failure_status(&text);
            }
        };
        if values.as_slice() == old {
            return ChangeSet::default();
        }
        self.set_metadata_template(field, values);
        self.note_panel_data(PanelKind::PhotoInfo)
    }

    /// The button of the Info panel: [`apply_template`](Self::apply_template) for the photos it was drawn for.
    pub fn apply_template_to(&mut self, target: &PhotoInfoTarget) -> ChangeSet {
        // A click on a panel drawn for other photos does nothing; with keys waiting, the other call says so.
        if self.deferred.is_empty() && self.photo_info_target().as_ref() != Some(target) {
            return ChangeSet::default();
        }
        self.apply_template()
    }

    /// Sets the texts of the template on the photo on screen, or on the selection (one question, one Undo).
    pub fn apply_template(&mut self) -> ChangeSet {
        if !self.rating_enabled() || self.metadata_template().is_empty() {
            return ChangeSet::default();
        }
        // The texts would go to the photo the waiting keys lead to.
        if !self.deferred.is_empty() {
            return self.show_action_not_run();
        }
        let edit = self.metadata_template().edit();
        self.apply_metadata(XmpChange::Text(edit), false)
    }
}
