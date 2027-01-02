//! Rust-only, no C# counterpart (ADR-D-2026-12-24, multi-select): a rating, flag or label on the selected photos, and
//! its Undo.
//!
//! A batch never queues: with anything else under way it is refused. It asks once, then hands one change per sidecar to
//! the metadata writer in one pass, without the file-action gate: browsing goes on, and a file batch is refused until the
//! writes are done. Failures are collected and reported together at the end, and preload and Compare are refreshed then,
//! once. Esc drops the changes that still wait; a window close waits for them. Every count told is in selected photos.

use std::collections::{HashMap, HashSet};

use pr_core::catalog::types::{JPEG_EXTENSIONS, extension_in, get_extension};
use pr_core::metadata::{XmpChange, metadata_key};
use pr_core::text::dotnet_path::get_file_name;
use pr_core::text::ignore_case_key;
use pr_core::text::untrusted::clean_text;

use super::notify_move::SinkAction;
use super::rating::NamedApply;
use super::state::{ChangeSet, MainEvent, MainViewModel};
use crate::coordinators::metadata::{BatchChange, MetadataCoordinator, UndoRecord, field};
use crate::localization::feature_texts::{FeatureText, text_for};
use crate::localization::{batch_rating_texts, batch_texts, cull_action_texts};

/// What [`MainViewModel::apply_to_each`] asks about; changes of the other kinds are left out.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EachQuestion {
    Keywords,
    Ratings,
    Texts,
    /// Pick and reject flags.
    Flags,
}

impl EachQuestion {
    fn asks(self, change: &XmpChange) -> bool {
        matches!(
            (self, change),
            (Self::Keywords, XmpChange::Keywords(_))
                | (Self::Ratings, XmpChange::Rating(_))
                | (Self::Texts, XmpChange::Text(_))
                | (Self::Flags, XmpChange::Flag(_))
        )
    }
}

/// Per photo, the `ignore_case_key` of every photo and JPEG that is written for it.
pub(super) type Covers = Vec<Vec<String>>;

/// One batch, or one Undo of a batch, from its writes being accepted to its report.
#[derive(Debug)]
pub(super) struct RatingRun {
    /// The ticket of the key that started the batch, kept in its writes, its records and the writes of its Undo.
    stamp: u64,
    /// The folder load it was started in.
    epoch: i64,
    undo: bool,
    /// The change asked for, or what one record of an Undo wrote: it names the dialog of the failures.
    change: XmpChange,
    /// The selected photos at the key, or the named ones; empty for an Undo.
    selected: Vec<String>,
    /// One entry per photo counted; for a batch in the order of `selected`.
    covers: Covers,
    /// What was noted for the filter, by photo, to be forgotten for a change that is dropped.
    noted: HashMap<String, XmpChange>,
    /// Noted values to forget, all in one pass at the end.
    pub(super) forget: Vec<(String, XmpChange)>,
    /// Undone photos whose analysis result lost its mark, to be stored all in one write at the end.
    pub(super) unmarked: Vec<String>,
    failures: Vec<String>,
    /// `ignore_case_key` of the photos whose write failed, and of those whose write was dropped.
    failed: HashSet<String>,
    dropped: HashSet<String>,
    /// Of those whose write kept the text the photo holds.
    kept: HashSet<String>,
    /// `Some` once a file was rewritten; true when the list got a new stat.
    rewritten: Option<bool>,
}

fn hit(names: &[String], set: &HashSet<String>) -> bool {
    names.iter().any(|name| set.contains(name))
}

/// Each word `writes` adds with the number of writes that add it, the most frequent first.
fn added_words(writes: &[(BatchChange, XmpChange)]) -> Vec<(String, usize)> {
    let mut words: Vec<(String, usize)> = Vec::new();
    let mut places: HashMap<String, usize> = HashMap::new();
    for (_, change) in writes {
        let XmpChange::Keywords(edit) = change else {
            continue;
        };
        for word in &edit.add {
            match places.get(&ignore_case_key(word)) {
                Some(&place) => {
                    if let Some((_, count)) = words.get_mut(place) {
                        *count = count.saturating_add(1);
                    }
                }
                None => {
                    places.insert(ignore_case_key(word), words.len());
                    words.push((clean_text(word, usize::MAX), 1));
                }
            }
        }
    }
    // Stable: words of one count stay in the order they came.
    words.sort_by_key(|(_, count)| std::cmp::Reverse(*count));
    words
}

fn record_names(record: &UndoRecord) -> Vec<String> {
    std::iter::once(record.photo.as_str())
        .chain(record.jpeg_path())
        .map(ignore_case_key)
        .collect()
}

fn is_jpeg(path: &str) -> bool {
    extension_in(JPEG_EXTENSIONS, get_extension(path))
}

fn add_new(into: &mut Vec<String>, more: &[String], key: fn(&str) -> String) {
    let mut held: HashSet<String> = into.iter().map(|one| key(one)).collect();
    into.extend(more.iter().filter(|one| held.insert(key(one))).cloned());
}

/// The one change of a file that two named photos share: keywords add up, texts add up by field with `next` counting
/// for a field both name, of any other value `next` counts.
fn merge_change(into: &mut XmpChange, next: &XmpChange) {
    match (into, next) {
        (XmpChange::Keywords(all), XmpChange::Keywords(more)) => {
            add_new(&mut all.add, &more.add, ignore_case_key);
            add_new(&mut all.remove, &more.remove, ignore_case_key);
            add_new(&mut all.add_paths, &more.add_paths, str::to_owned);
            add_new(&mut all.remove_paths, &more.remove_paths, str::to_owned);
            all.exact &= more.exact;
        }
        (XmpChange::Text(all), XmpChange::Text(more)) => {
            for (field, values) in &more.set {
                all.set.retain(|(held, _)| held != field);
                all.only_if.retain(|(named, _)| named != field);
                all.set.push((*field, values.clone()));
                all.only_if
                    .extend(more.only_if.iter().filter(|(named, _)| named == field).cloned());
            }
            all.set.sort_by_key(|(field, _)| field.index());
        }
        (into, next) => *into = next.clone(),
    }
}

impl MainViewModel {
    fn rating_text(&self, text: impl FnOnce(&str) -> String) -> String {
        self.with_ctx(|ctx| text(ctx.texts.code()))
    }

    /// A batch that writes without the file-action gate never queues either.
    pub(super) fn batch_refused_now(&self) -> bool {
        self.batch_running()
            || self.rating_batch.is_some()
            || self.selection_export_waits()
            || self.is_exporting()
            || self.is_merging()
            || self.features_heavy()
    }

    /// One change per JPEG to write, and one for a sidecar that no such change writes. Two JPEGs of one base name
    /// hold their own XMP each, so both are kept.
    fn rating_targets(&self, selected: &[String]) -> Vec<BatchChange> {
        let all: Vec<BatchChange> = selected
            .iter()
            .map(|photo| BatchChange {
                photo: photo.clone(),
                jpeg: self.jpeg_target(photo),
            })
            .collect();
        let with_jpeg: HashSet<String> = all
            .iter()
            .filter(|one| one.jpeg.is_some())
            .map(|one| metadata_key(&one.photo))
            .collect();
        let mut jpegs = HashSet::new();
        let mut sidecars = HashSet::new();
        all.into_iter()
            .filter(|one| match &one.jpeg {
                Some(jpeg) => jpegs.insert(ignore_case_key(jpeg)),
                None => {
                    let key = metadata_key(&one.photo);
                    !with_jpeg.contains(&key) && sidecars.insert(key)
                }
            })
            .collect()
    }

    /// What of `targets` is written for each of the `selected` photos.
    fn rating_covers(&self, selected: &[String], targets: &[BatchChange]) -> Covers {
        let mut by_jpeg: HashMap<String, Vec<String>> = HashMap::new();
        let mut by_key: HashMap<String, Vec<String>> = HashMap::new();
        for one in targets {
            let mut names = vec![ignore_case_key(&one.photo)];
            if let Some(jpeg) = &one.jpeg {
                names.push(ignore_case_key(jpeg));
                by_jpeg.insert(ignore_case_key(jpeg), names.clone());
            }
            by_key.entry(metadata_key(&one.photo)).or_default().extend(names);
        }
        selected
            .iter()
            .map(|photo| {
                let held = match self.jpeg_target(photo) {
                    Some(jpeg) => by_jpeg.get(&ignore_case_key(&jpeg)),
                    None => by_key.get(&metadata_key(photo)),
                };
                held.cloned().unwrap_or_default()
            })
            .collect()
    }

    /// One write per target, with the changes of every named photo that [`rating_covers`](Self::rating_covers) counts
    /// as saved by it, merged in the order named.
    fn each_writes(&self, named: &[(String, XmpChange)], targets: &[BatchChange]) -> Vec<(BatchChange, XmpChange)> {
        let mut by_jpeg: HashMap<String, Vec<usize>> = HashMap::new();
        let mut by_key: HashMap<String, Vec<usize>> = HashMap::new();
        for (index, (photo, _)) in named.iter().enumerate() {
            match self.jpeg_target(photo) {
                Some(jpeg) => by_jpeg.entry(ignore_case_key(&jpeg)).or_default().push(index),
                None => by_key.entry(metadata_key(photo)).or_default().push(index),
            }
        }
        targets
            .iter()
            .filter_map(|one| {
                let own_jpeg = one.jpeg.as_ref().and_then(|jpeg| by_jpeg.get(&ignore_case_key(jpeg)));
                let sidecar_only = by_key.get(&metadata_key(&one.photo));
                let mut held: Vec<usize> = own_jpeg.into_iter().chain(sidecar_only).flatten().copied().collect();
                held.sort_unstable();
                let mut changes = held
                    .iter()
                    .filter_map(|&index| named.get(index))
                    .map(|(_, change)| change);
                let mut merged = changes.next()?.clone();
                for next in changes {
                    merge_change(&mut merged, next);
                }
                Some((one.clone(), merged))
            })
            .collect()
    }

    /// The photos the Undo of `records` takes back: those of the batch with `stamp` that one of them was written for.
    fn undo_covers(&self, stamp: u64, records: &[UndoRecord]) -> Covers {
        let names: Covers = records.iter().map(record_names).collect();
        let written: HashSet<String> = names.iter().flatten().cloned().collect();
        let mut covers: Covers = match &self.rating_covers {
            Some((held, covers)) if *held == stamp => covers.iter().filter(|one| hit(one, &written)).cloned().collect(),
            _ => Covers::new(),
        };
        // A file renamed since the batch is counted by itself.
        let known: HashSet<String> = covers.iter().flatten().cloned().collect();
        covers.extend(names.into_iter().filter(|one| !hit(one, &known)));
        covers
    }

    /// A selected JPEG that neither its entry nor the selection shows a RAW for.
    fn holds_jpeg_without_raw(&self, selected: &[String]) -> bool {
        let others: HashSet<String> = selected
            .iter()
            .filter(|path| !is_jpeg(path))
            .map(|path| metadata_key(path))
            .collect();
        selected.iter().any(|path| {
            is_jpeg(path)
                && !others.contains(&metadata_key(path))
                && self
                    .catalog
                    .find(path)
                    .is_none_or(|entry| entry.capture_group.is_none())
        })
    }

    /// A rating, flag or label key with photos selected: one question, then all the writes at once. No auto-advance.
    pub(super) fn rate_selection(&mut self, change: XmpChange) -> ChangeSet {
        if self.is_closed {
            return ChangeSet::default();
        }
        if self.batch_refused_now() {
            return self.show_operation_busy();
        }
        let epoch = self.folder_load_epoch;
        let list = self.catalog.structural_version();
        let selected = self.selected_photos();
        let targets = self.rating_targets(&selected);
        if targets.is_empty() {
            return ChangeSet::default();
        }
        let rewrites = targets.iter().filter(|one| one.jpeg.is_some()).count();
        let lone_jpeg = !self.jpeg_xmp && self.holds_jpeg_without_raw(&selected);
        let title = self.rating_text(|code| batch_rating_texts::title(code, &change));
        let question =
            self.rating_text(|code| batch_rating_texts::confirm(code, &change, selected.len(), rewrites, lone_jpeg));
        let folder_before = self.clock.current_folder();
        if !self.dialog_service.show_confirmation(&title, &question) {
            return self.set_status_text("");
        }
        // The dialog ran a nested loop.
        if self.is_closed
            || self.clock.current_folder() != folder_before
            || !self.batch_set_unchanged(epoch, list, &selected)
            || !self.rating_enabled()
            || self.batch_refused_now()
            || self.rating_targets(&selected) != targets
        {
            let text = self.rating_text(batch_rating_texts::list_changed);
            return self.set_failure_status(&text);
        }

        let writes = targets.into_iter().map(|one| (one, change.clone())).collect();
        self.stacks_action_done(self.stacks_left(&selected));
        self.start_rating_run(writes, selected, change)
    }

    /// A batch like that of a key on the selection, for the named photos, each with its own value, whatever is
    /// selected or on screen: one question, one Undo. Photos that are not in the list are left out, and of a photo
    /// named twice the last change counts. Photos that share one file to write get one write: their keywords are added
    /// up, their texts field by field, and of their ratings the last named counts.
    pub fn apply_to_each(&mut self, changes: Vec<(String, XmpChange)>, question: EachQuestion) -> NamedApply {
        if self.is_closed {
            return NamedApply::Refused(self.show_operation_busy());
        }
        if !self.rating_enabled() {
            return NamedApply::Refused(self.show_rating_off());
        }
        if self.batch_refused_now() {
            return NamedApply::Refused(self.show_operation_busy());
        }
        let mut seen = HashSet::new();
        let mut named: Vec<(String, XmpChange)> = changes
            .into_iter()
            .rev()
            .filter(|(photo, change)| {
                question.asks(change) && self.catalog.find(photo).is_some() && seen.insert(ignore_case_key(photo))
            })
            .collect();
        named.reverse();
        let photos: Vec<String> = named.iter().map(|(photo, _)| photo.clone()).collect();
        let targets = self.rating_targets(&photos);
        let writes = self.each_writes(&named, &targets);
        let Some(first) = writes.first().map(|(_, change)| change.clone()) else {
            return NamedApply::Refused(ChangeSet::default());
        };
        let epoch = self.folder_load_epoch;
        let list = self.catalog.structural_version();
        let selected = self.selected_photos();
        let rewrites = targets.iter().filter(|one| one.jpeg.is_some()).count();
        let lone_jpeg = !self.jpeg_xmp && self.holds_jpeg_without_raw(&photos);
        let title = self.rating_text(|code| batch_rating_texts::title(code, &first));
        let text = self.rating_text(|code| match question {
            EachQuestion::Keywords => {
                let words = added_words(&writes);
                batch_rating_texts::confirm_suggested_keywords(code, &first, &words, photos.len(), rewrites, lone_jpeg)
            }
            EachQuestion::Ratings => {
                batch_rating_texts::confirm_suggested_ratings(code, &first, photos.len(), rewrites, lone_jpeg)
            }
            EachQuestion::Texts => {
                batch_rating_texts::confirm_suggested_texts(code, &first, photos.len(), rewrites, lone_jpeg)
            }
            EachQuestion::Flags => {
                cull_action_texts::confirm_keep_one(code, photos.len().saturating_sub(1), rewrites, lone_jpeg)
            }
        });
        let folder_before = self.clock.current_folder();
        if !self.dialog_service.show_confirmation(&title, &text) {
            return NamedApply::Refused(self.set_status_text(""));
        }
        // The dialog ran a nested loop.
        if self.is_closed
            || self.clock.current_folder() != folder_before
            || !self.batch_set_unchanged(epoch, list, &selected)
            || !self.rating_enabled()
            || self.batch_refused_now()
            || self.rating_targets(&photos) != targets
        {
            let text = self.rating_text(batch_rating_texts::list_changed);
            return NamedApply::Refused(self.set_failure_status(&text));
        }
        NamedApply::Started(self.start_rating_run(writes, photos, first))
    }

    /// Queues one write per target of a batch that was confirmed. `change` names its dialogs.
    fn start_rating_run(
        &mut self,
        writes: Vec<(BatchChange, XmpChange)>,
        selected: Vec<String>,
        change: XmpChange,
    ) -> ChangeSet {
        // Its own ticket: no other write carries it, and R6 orders the batch against file actions by it.
        let stamp = self.next_ticket;
        self.next_ticket += 1;
        let targets: Vec<BatchChange> = writes.iter().map(|(one, _)| one.clone()).collect();
        let covers = self.rating_covers(&selected, &targets);
        self.rating_covers = Some((stamp, covers.clone()));
        let photos = covers.len();
        let Some(metadata) = self.metadata.as_mut() else {
            return ChangeSet::default();
        };
        let mut noted = HashMap::new();
        for (one, own) in &writes {
            if let Some(jpeg) = &one.jpeg {
                self.presenter.note_rewriting(jpeg);
            }
            self.library.note_change(&one.photo, own);
            noted.insert(one.photo.clone(), own.clone());
        }
        metadata.submit_batch_each(&writes, stamp);
        self.rating_batch = Some(RatingRun {
            stamp,
            epoch: self.folder_load_epoch,
            undo: false,
            change,
            selected,
            covers,
            noted,
            forget: Vec::new(),
            unmarked: Vec::new(),
            failures: Vec::new(),
            failed: HashSet::new(),
            dropped: HashSet::new(),
            kept: HashSet::new(),
            rewritten: None,
        });
        let mut result = self.rating_values_changed();
        let text = self.rating_text(|code| batch_rating_texts::writing(code, photos));
        result.merge(self.set_status_text(&text));
        result
    }

    fn rating_values_changed(&mut self) -> ChangeSet {
        self.workspace.rating_rev = self.workspace.rating_rev.wrapping_add(1);
        self.workspace.library_rev = self.workspace.library_rev.wrapping_add(1);
        ChangeSet {
            metadata: true,
            workspace: self.workspace_layout_on(),
            ..ChangeSet::default()
        }
    }

    /// The write of `record` cannot be taken back: its old value is not known.
    pub(super) fn old_value_unknown_text(&self, record: &UndoRecord) -> String {
        self.rating_text(|code| {
            let reason = text_for(code, FeatureText::OldValueUnknown);
            text_for(
                code,
                FeatureText::NotUndone {
                    value: field(&record.written),
                    file: get_file_name(&record.photo),
                    reason: &reason,
                },
            )
        })
    }

    /// Ctrl+Z with a batch of changes on offer, the writes done and the gate turn held: one question, then every write.
    /// A No leaves the batch on offer.
    pub(super) fn undo_rating_batch(&mut self, stamp: u64) -> ChangeSet {
        let Some(records) = self.metadata.as_ref().and_then(MetadataCoordinator::undo_batch) else {
            return ChangeSet::default();
        };
        let covers = self.undo_covers(stamp, records);
        let photos = covers.len();
        let rewrites = records
            .iter()
            .map(|record| record.clone().restorable())
            .filter(|record| record.previous.is_some() && record.jpeg_path().is_some())
            .count();
        // A batch wrote one kind of value: any record names it.
        let Some(written) = records.first().map(|record| record.written.clone()) else {
            return ChangeSet::default();
        };
        let title = self.rating_text(|code| batch_rating_texts::undo_title(code, &written));
        let question = self.rating_text(|code| batch_rating_texts::confirm_undo(code, photos, rewrites));
        if self.is_closed
            || !self.dialog_service.show_confirmation(&title, &question)
            || self.metadata.as_ref().and_then(MetadataCoordinator::undo_stamp) != Some(stamp)
        {
            return ChangeSet::default();
        }
        let Some(records) = self.metadata.as_mut().and_then(MetadataCoordinator::take_undo_batch) else {
            return ChangeSet::default();
        };
        let mut noted = HashMap::new();
        let mut failures = Vec::new();
        let mut failed = HashSet::new();
        for record in &records {
            let Some(previous) = &record.previous else {
                failures.push(self.old_value_unknown_text(record));
                failed.insert(ignore_case_key(&record.photo));
                continue;
            };
            if let Some(jpeg) = record.jpeg_path() {
                self.presenter.note_rewriting(jpeg);
            }
            self.library.note_change(&record.photo, previous);
            noted.insert(record.photo.clone(), previous.clone());
        }
        if let Some(metadata) = self.metadata.as_mut() {
            metadata.submit_undo_batch(&records);
        }
        let waiting = covers.iter().filter(|one| !hit(one, &failed)).count();
        self.rating_batch = Some(RatingRun {
            stamp,
            epoch: self.folder_load_epoch,
            undo: true,
            change: written,
            selected: Vec::new(),
            covers,
            noted,
            forget: Vec::new(),
            unmarked: Vec::new(),
            failures,
            failed,
            dropped: HashSet::new(),
            kept: HashSet::new(),
            rewritten: None,
        });
        let mut result = self.rating_values_changed();
        let text = self.rating_text(|code| batch_rating_texts::writing(code, waiting));
        result.merge(self.set_status_text(&text));
        // Nothing to write when no old value is known.
        result.merge(self.finish_rating_batch_when_written());
        result
    }

    pub(super) fn is_rating_batch(&self, stamp: u64) -> bool {
        self.rating_batch.as_ref().is_some_and(|run| run.stamp == stamp)
    }

    pub(super) fn note_batch_failure(&mut self, photo: &str, text: String) {
        if let Some(run) = self.rating_batch.as_mut() {
            run.failed.insert(ignore_case_key(photo));
            run.failures.push(text);
        }
    }

    pub(super) fn note_batch_kept(&mut self, photo: &str) {
        if let Some(run) = self.rating_batch.as_mut() {
            run.kept.insert(ignore_case_key(photo));
        }
    }

    pub(super) fn note_batch_rewrite(&mut self, listed: bool) {
        if let Some(run) = self.rating_batch.as_mut() {
            run.rewritten = Some(listed || run.rewritten == Some(true));
        }
    }

    /// Esc: the changes the writer has not taken are dropped. False when there are none.
    pub(super) fn cancel_rating_batch(&mut self) -> bool {
        let (Some(run), Some(metadata)) = (self.rating_batch.as_mut(), self.metadata.as_mut()) else {
            return false;
        };
        let photos = metadata.cancel_waiting(run.stamp);
        if photos.is_empty() {
            return false;
        }
        for photo in &photos {
            run.dropped.insert(ignore_case_key(photo));
            if let Some(change) = run.noted.get(photo) {
                run.forget.push((photo.clone(), change.clone()));
            }
        }
        let writing = metadata.has_writes_stamped(run.stamp);
        let (stamp, undo) = (run.stamp, run.undo);
        // Dropped writes of an apply send no report: what the analysis marked for them goes now.
        if !undo {
            self.analysis_taken_back(stamp, &photos);
        }
        // With a write on its way, its report ends the batch.
        if !writing {
            self.inbox.send(MainEvent::RatingBatchStopped);
        }
        true
    }

    /// No write is left that would report: what a last report does.
    pub(super) fn on_rating_batch_stopped(&mut self) -> ChangeSet {
        let mut result = self.finish_rating_batch_when_written();
        // The dropped writes send no report that would start a kept export.
        self.start_held_export();
        self.show_close_failures();
        result.merge(self.resume_after_writes());
        result.merge(self.run_parked());
        self.release_idle_waiters();
        result
    }

    /// Ends the batch once none of its writes is left: one refresh, one report.
    pub(super) fn finish_rating_batch_when_written(&mut self) -> ChangeSet {
        let written = self.rating_batch.as_ref().is_some_and(|run| {
            self.metadata
                .as_ref()
                .is_none_or(|metadata| !metadata.has_writes_stamped(run.stamp))
        });
        if !written {
            return ChangeSet::default();
        }
        let Some(mut run) = self.rating_batch.take() else {
            return ChangeSet::default();
        };
        self.flush_library_follow();
        let unmarked = std::mem::take(&mut run.unmarked);
        self.analysis_store_unmark(unmarked, matches!(run.change, XmpChange::Keywords(_)));
        // Nothing held the value already, every write failed or Esc dropped them all.
        if !run.undo
            && !self
                .metadata
                .as_ref()
                .is_some_and(|metadata| metadata.batch_offered(run.stamp))
        {
            self.note_nothing_to_undo(run.stamp);
        }
        let mut forget = std::mem::take(&mut run.forget);
        // A key pressed since holds the newer value.
        if let Some(metadata) = self.metadata.as_ref() {
            forget.retain(|(photo, change)| !metadata.has_newer_write(photo, change));
        }
        self.forget_noted_changes(&forget);
        let mut result = self.rating_values_changed();
        if let Some(listed) = run.rewritten {
            result.merge(self.refresh_after_rewrites(listed));
        }
        if self.is_closed {
            return result;
        }
        let same_folder = run.epoch == self.folder_load_epoch;
        // A closing window shows what failed in its own dialog.
        let closing = self.close_deferred.get();
        if same_folder && !closing {
            result.merge(self.select_unsaved(&run));
        }
        let failed = run.covers.iter().filter(|one| hit(one, &run.failed)).count();
        let dropped = run
            .covers
            .iter()
            .filter(|one| !hit(one, &run.failed) && hit(one, &run.dropped))
            .count();
        let kept = run
            .covers
            .iter()
            .filter(|one| !hit(one, &run.failed) && !hit(one, &run.dropped) && hit(one, &run.kept))
            .count();
        let done = run.covers.len().saturating_sub(failed + dropped + kept);
        let any_failed = !run.failures.is_empty();
        let summary = self.rating_text(|code| {
            if run.undo {
                return batch_rating_texts::undo_summary(code, done, failed, dropped);
            }
            let mut text = batch_rating_texts::summary(code, done, failed, dropped);
            if kept > 0 {
                text.push(' ');
                text.push_str(&batch_rating_texts::kept(code, kept));
            }
            text
        });
        result.merge(match (same_folder, any_failed) {
            (true, true) => self.set_failure_status(&summary),
            (true, false) => self.set_status_text(&summary),
            // Never over what the folder opened since shows.
            (false, true) => self.apply_sink_action(SinkAction::LateFailure(summary.clone())),
            (false, false) => self.apply_sink_action(SinkAction::LateStatus(summary.clone())),
        });
        if any_failed && !closing {
            let title = self.rating_text(|code| {
                if run.undo {
                    batch_rating_texts::undo_title(code, &run.change)
                } else {
                    batch_rating_texts::title(code, &run.change)
                }
            });
            let message = self.rating_text(|code| format!("{summary}\n\n{}", batch_texts::listed(code, &run.failures)));
            self.dialog_service.show_error(&title, &message);
        }
        result
    }

    /// D5: what failed or was not written is selected again, while the set of the key is still the selection.
    fn select_unsaved(&mut self, run: &RatingRun) -> ChangeSet {
        let unsaved: Vec<String> = run
            .selected
            .iter()
            .zip(&run.covers)
            .filter(|(_, names)| hit(names, &run.failed) || hit(names, &run.dropped))
            .map(|(path, _)| path.clone())
            .collect();
        if unsaved.is_empty() || unsaved.len() == run.selected.len() || self.selected_photos() != run.selected {
            return ChangeSet::default();
        }
        self.select_after_batch(&unsaved)
    }
}
