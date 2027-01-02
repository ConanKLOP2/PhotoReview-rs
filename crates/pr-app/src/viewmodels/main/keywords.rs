//! Rust-only, no C# counterpart: adding and removing keywords, from Ctrl+K and from the Keywords panel. Every write goes
//! through [`MainViewModel::apply_metadata`], so a selection gets its one question and one Undo there.

use pr_core::metadata::{KeywordEdit, KeywordError, XmpChange, parse_keywords};
use pr_core::text::eq_ignore_case;

use super::state::{ChangeSet, MainViewModel};
use crate::localization::keyword_texts;
use crate::menus::keywords::{KeywordMenuState, MAX_SUGGESTIONS};

/// The photos a keyword is added to or removed from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeywordTarget {
    pub photos: Vec<String>,
    pub folder_epoch: i64,
}

/// What the "Add keywords" box was opened for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeywordPrompt {
    pub target: KeywordTarget,
    folder: i64,
    list: i32,
}

impl MainViewModel {
    /// The photos keywords are shown for: the selection, else the photo a rating key acts on.
    pub fn keyword_target(&self) -> Option<KeywordTarget> {
        let mut photos = self.selected_photos();
        if photos.is_empty() {
            photos.extend(self.action_source());
        }
        (!photos.is_empty()).then_some(KeywordTarget {
            photos,
            folder_epoch: self.folder_load_epoch,
        })
    }

    /// The photo of [`keyword_target`](Self::keyword_target) without a selection; `None` with one. Another cell of
    /// Compare changes it and no revision.
    pub(crate) fn lone_keyword_photo(&self) -> Option<String> {
        if self.selected_count() > 0 {
            None
        } else {
            self.action_source()
        }
    }

    /// Asks for words and adds them to the photo on screen, or to the selection.
    pub fn prompt_keywords(&mut self) -> ChangeSet {
        let (refused, asked) = self.begin_keyword_prompt();
        let Some(asked) = asked else {
            return refused;
        };
        let (title, label) = self.with_ctx(|ctx| {
            let code = ctx.texts.code();
            (keyword_texts::dialog_title(code), keyword_texts::dialog_label(code))
        });
        // Rust-only: a slideshow ends before the box covers it.
        let mut changes = self.slideshow_interrupt();
        // Never filled in: the box selects all of its text, so typing would replace a list.
        let typed = self.dialog_service.prompt_text(&title, &label, "");
        changes.merge(self.finish_keyword_prompt(&asked, typed.as_deref()));
        changes
    }

    /// The first half of [`prompt_keywords`](Self::prompt_keywords): what the box is for, or `None` and what was told.
    pub fn begin_keyword_prompt(&mut self) -> (ChangeSet, Option<KeywordPrompt>) {
        if self.is_closed || !self.rating_enabled() {
            return (ChangeSet::default(), None);
        }
        let Some(target) = self.keyword_target() else {
            return (ChangeSet::default(), None);
        };
        // The words would go to the photo the waiting keys lead to.
        if !self.deferred.is_empty() {
            return (self.show_action_not_run(), None);
        }
        if self.selected_count() > 0 && self.batch_refused_now() {
            return (self.show_operation_busy(), None);
        }
        let asked = KeywordPrompt {
            target,
            folder: self.clock.current_folder(),
            list: self.catalog.structural_version(),
        };
        (ChangeSet::default(), Some(asked))
    }

    /// The box closed with `typed` (`None`: cancelled). It ran a nested message loop, so everything is checked again.
    pub fn finish_keyword_prompt(&mut self, asked: &KeywordPrompt, typed: Option<&str>) -> ChangeSet {
        let Some(typed) = typed else {
            return ChangeSet::default();
        };
        if !self.deferred.is_empty() {
            return self.show_action_not_run();
        }
        if self.is_closed
            || self.clock.current_folder() != asked.folder
            || self.catalog.structural_version() != asked.list
            || self.keyword_target().as_ref() != Some(&asked.target)
            || !self.rating_enabled()
        {
            let text = self.with_ctx(|ctx| keyword_texts::photo_changed(ctx.texts.code()));
            return self.set_failure_status(&text);
        }
        let mut words = match parse_keywords(typed) {
            Ok(words) => words,
            Err(KeywordError::Empty) => return ChangeSet::default(),
            Err(error) => {
                let text = self.with_ctx(|ctx| keyword_texts::refused(ctx.texts.code(), &error));
                return self.set_failure_status(&text);
            }
        };
        // The spelling the folder already uses wins.
        let used = self.folder_keywords();
        for word in &mut words {
            if let Some((spelling, _)) = used.iter().find(|(spelling, _)| eq_ignore_case(spelling, word)) {
                word.clone_from(spelling);
            }
        }
        self.apply_metadata(XmpChange::Keywords(KeywordEdit::adding(words)), false)
    }

    /// What the "Keywords" submenu of the right-click menu shows; `None` with rating off, without a photo or with a
    /// selection. Reads no file: a word is listed only as far as it was read.
    pub fn keyword_menu_state(&self) -> Option<KeywordMenuState> {
        if !self.rating_enabled() || self.selected_count() > 0 {
            return None;
        }
        let target = self.keyword_target()?;
        let photo = target.photos.first()?;
        let mut current: Vec<String> = self.metadata_value(photo).keywords.to_vec();
        if current.is_empty()
            && let Some(indexed) = self.indexed_keywords(photo)
        {
            current = indexed.to_vec();
        }
        let read = !current.is_empty()
            || self.metadata.as_ref().is_some_and(|metadata| metadata.is_read(photo))
            || self.indexed_keywords(photo).is_some();
        let mut used = self.folder_keywords();
        used.retain(|(word, _)| !current.iter().any(|own| eq_ignore_case(own, word)));
        // The most used first; equal counts stay in natural order.
        used.sort_by_key(|(_, count)| std::cmp::Reverse(*count));
        Some(KeywordMenuState {
            language: self.language_code(),
            current: read.then_some(current),
            suggestions: used.into_iter().take(MAX_SUGGESTIONS).map(|(word, _)| word).collect(),
            target,
        })
    }

    /// A click in the panel. Does nothing when the photos on screen are not `target` any more.
    pub fn set_keyword(&mut self, target: &KeywordTarget, word: &str, on: bool) -> ChangeSet {
        if !self.rating_enabled() {
            return ChangeSet::default();
        }
        if !self.deferred.is_empty() {
            return self.show_action_not_run();
        }
        if self.keyword_target().as_ref() != Some(target) {
            return ChangeSet::default();
        }
        let words = vec![word.to_owned()];
        let edit = if on {
            KeywordEdit::adding(words)
        } else {
            KeywordEdit::removing(words)
        };
        self.apply_metadata(XmpChange::Keywords(edit), false)
    }
}
