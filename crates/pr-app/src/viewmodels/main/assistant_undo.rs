//! Rust-only, no C# counterpart: the changes of the assistant as the panel lists them
//! (`pr_core::library::assistant_log`), and taking one back.
//!
//! An Undo is the user's own command. Marks go through the metadata queue as sidecar writes that are made only while
//! the file still holds what the assistant left there, and are never offered to Ctrl+Z. Members go through the
//! collection store. The list is read afresh and judged again right before anything is written.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use pr_core::library::assistant_log::{
    ChangeRecord, CollectionRecord, Entry, EntryState, Listed, OPEN_CALL_TICKS, PhotoRecord, PhotoState,
};
use pr_core::library::collections::CollectionStore;
use pr_core::metadata::{Flag, KeywordEdit, Label, TextEdit, TextField, XmpChange, metadata_key};
use pr_core::text::dotnet_path::get_directory_name;
use pr_core::text::ignore_case_key;
use pr_core::text::untrusted::clean_text;
use pr_core::time::DateTimeUtc;

use super::assistant::AssistantEvent;
use super::collections::CollectionOp;
use super::rating::AfterWrites;
use super::state::{ChangeSet, MainEvent, MainViewModel};
use crate::coordinators::metadata::{LogUndo, LogUndoResult, MetadataFailure, NotSaved};
use crate::coordinators::zoom_detail::catch_job;
use crate::localization::assistant_texts::{self, AssistantText};
use crate::workspace::panels::PanelKind;

const LIST_THREAD: &str = "PhotoReviewRs.AssistantLog";
const CHECK_THREAD: &str = "PhotoReviewRs.AssistantCheck";
const SETTLE_THREAD: &str = "PhotoReviewRs.AssistantSettle";
const CLEAR_THREAD: &str = "PhotoReviewRs.AssistantClear";

/// The newest entries the panel lists.
const SHOWN_ENTRIES: usize = 20;
/// The most characters of one value, word or name.
const VALUE_CHARS: usize = 200;
const SHOWN_WORDS: usize = 10;

/// One entry as the panel lists it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LogRow {
    pub id: String,
    /// `None`: the file cannot be read.
    pub what: Option<LogSummary>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LogSummary {
    /// Local time in a row.
    pub time: DateTimeUtc,
    pub place: LogPlace,
    pub detail: LogDetail,
    pub status: LogStatus,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LogPlace {
    Folder(String),
    SeveralFolders,
    Collection(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LogDetail {
    Photos { count: usize, fields: Vec<LogFieldLine> },
    Members { added: usize, removed: usize },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LogFieldLine {
    pub field: LogField,
    /// `None`: the photos differ.
    pub values: Option<LogValues>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LogValues {
    /// `None` for keywords, whose new value says what was added and removed.
    pub old: Option<LogValue>,
    pub new: LogValue,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LogField {
    Rating,
    Flag,
    Label,
    Keywords,
    Text(TextField),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LogValue {
    Unknown,
    Rating(u8),
    Flag(Flag),
    Label(Option<Label>),
    /// `more`: the words that are not named.
    Words {
        add: Vec<String>,
        remove: Vec<String>,
        more: usize,
    },
    Text(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LogStatus {
    Undoable,
    Undone,
    /// The call did not tell how it ended.
    Unknown {
        undoable: bool,
    },
    /// Nothing that could be taken back, such as a collection that was only created.
    Nothing,
}

/// The values of a finished Undo.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct LogTally {
    pub done: usize,
    pub kept: usize,
    pub failed: usize,
    pub missing: usize,
    /// The collection is gone or was renamed.
    pub gone: bool,
}

/// What the worker that ends an Undo reports.
#[derive(Debug)]
pub struct LogSettled {
    tally: LogTally,
    /// Members were changed: the collections are read again.
    collection: bool,
    /// Why the entry could not be marked.
    unmarked: Option<String>,
    entries: Option<Vec<Listed>>,
}

/// The Undo that runs.
pub(super) struct LogRun {
    id: String,
    stage: Stage,
}

enum Stage {
    /// The list is read again; holds the entry the question named.
    Checking(Box<Entry>),
    Writing {
        stamp: u64,
        /// `(photo, change)` of each submitted write, and its photo.
        places: Vec<((usize, usize), String)>,
        /// Those to mark as taken back.
        settled: Vec<(usize, usize)>,
        tally: LogTally,
    },
    Settling,
}

fn is_young(entry: &Entry, now: DateTimeUtc) -> bool {
    entry.state == EntryState::Writing && now.ticks().saturating_sub(entry.time.ticks()) < OPEN_CALL_TICKS
}

fn status(entry: &Entry, now: DateTimeUtc) -> LogStatus {
    if is_young(entry, now) {
        return LogStatus::Unknown { undoable: false };
    }
    let changes = || entry.photos.iter().flat_map(|photo| &photo.changes);
    let photos = changes().any(|change| !change.undone);
    // The members of a call that did not end are what it asked for, not what it did.
    if entry.state == EntryState::Writing {
        return LogStatus::Unknown { undoable: photos };
    }
    let members = entry
        .collection
        .as_ref()
        .is_some_and(|record| !record.undone && !(record.added.is_empty() && record.removed.is_empty()));
    let taken_back =
        changes().any(|change| change.undone) || entry.collection.as_ref().is_some_and(|record| record.undone);
    if photos || members {
        LogStatus::Undoable
    } else if taken_back {
        LogStatus::Undone
    } else {
        LogStatus::Nothing
    }
}

fn can_undo(status: LogStatus) -> bool {
    matches!(status, LogStatus::Undoable | LogStatus::Unknown { undoable: true })
}

fn fields_of(change: &XmpChange) -> Vec<LogField> {
    match change {
        XmpChange::Rating(_) => vec![LogField::Rating],
        XmpChange::Flag(_) => vec![LogField::Flag],
        XmpChange::Label(_) => vec![LogField::Label],
        XmpChange::Keywords(_) => vec![LogField::Keywords],
        XmpChange::Text(edit) => edit.set.iter().map(|&(field, _)| LogField::Text(field)).collect(),
    }
}

fn member_keys(record: &CollectionRecord) -> impl Iterator<Item = String> {
    record
        .added
        .iter()
        .chain(&record.removed)
        .map(|path| ignore_case_key(path))
}

/// What an Undo of an entry would write.
struct Reach {
    /// By sidecar: a RAW and its JPEG share it.
    values: HashMap<String, Vec<LogField>>,
    collection: Option<(String, HashSet<String>)>,
}

/// The reach of `target` over the photos that `counts`.
fn reach(target: &Entry, counts: impl Fn(&str) -> bool) -> Reach {
    let mut values: HashMap<String, Vec<LogField>> = HashMap::new();
    for photo in target.photos.iter().filter(|photo| counts(&photo.path)) {
        for change in photo.changes.iter().filter(|change| !change.undone) {
            values
                .entry(metadata_key(&photo.path))
                .or_default()
                .extend(fields_of(&change.written));
        }
    }
    // The members of a call that did not end are never taken back.
    let collection = target
        .collection
        .as_ref()
        .filter(|record| !record.undone && target.state == EntryState::Done)
        .map(|record| {
            (
                ignore_case_key(&record.name),
                member_keys(record).collect::<HashSet<_>>(),
            )
        });
    Reach { values, collection }
}

/// The call ended or died without recording what it left in the photo: it may be any field.
fn is_unrecorded(entry: &Entry, photo: &PhotoRecord) -> bool {
    photo.unknown || (entry.state == EntryState::Writing && photo.state == PhotoState::Trying)
}

/// The sidecars that an ended call newer than `entries[at]` left unrecorded. No Undo of an older record can write them,
/// now or later.
fn unrecorded(entries: &[Listed], at: usize, now: DateTimeUtc) -> HashSet<String> {
    entries
        .iter()
        .take(at)
        .filter_map(|listed| listed.entry.as_ref())
        .filter(|newer| !is_young(newer, now))
        .flat_map(|newer| newer.photos.iter().filter(move |photo| is_unrecorded(newer, photo)))
        .map(|photo| metadata_key(&photo.path))
        .collect()
}

/// Whether `newer` touched a value of `reach`. Comparing values is not enough: the assistant may have written the same
/// value again over one of the user.
fn holds(newer: &Entry, reach: &Reach, now: DateTimeUtc) -> bool {
    let young = is_young(newer, now);
    let photos = newer.photos.iter().any(|photo| {
        let Some(held) = reach.values.get(&metadata_key(&photo.path)) else {
            return false;
        };
        // A photo of a running call may get any field.
        is_unrecorded(newer, photo)
            || (young && photo.state != PhotoState::Done)
            || photo
                .changes
                .iter()
                .filter(|change| !change.undone)
                .any(|change| fields_of(&change.written).iter().any(|field| held.contains(field)))
    });
    photos
        || reach.collection.as_ref().is_some_and(|(name, keys)| {
            newer.collection.as_ref().is_some_and(|record| {
                !record.undone
                    && (young || newer.state == EntryState::Done)
                    && ignore_case_key(&record.name) == *name
                    && member_keys(record).any(|key| keys.contains(&key))
            })
        })
}

/// Whether a newer entry holds back an Undo of the photos that `counts` of `entries[at]`.
fn is_held(entries: &[Listed], at: usize, now: DateTimeUtc, counts: impl Fn(&str) -> bool) -> bool {
    let Some(target) = entries.get(at).and_then(|listed| listed.entry.as_ref()) else {
        return false;
    };
    let reach = reach(target, counts);
    // The list has the newest first.
    entries
        .iter()
        .take(at)
        .filter_map(|listed| listed.entry.as_ref())
        .any(|newer| holds(newer, &reach, now))
}

/// The entries "Clear list" may remove: the ended ones, but not those that hold back the Undo of one that stays. Without
/// them that Undo would write over what was set in between.
fn removable(entries: &[Listed], now: DateTimeUtc) -> Vec<String> {
    let mut stay: Vec<Reach> = Vec::new();
    let mut ids = Vec::new();
    // The oldest first, so that what holds back an entry that stays for this reason stays too.
    for listed in entries.iter().rev() {
        let Some(entry) = &listed.entry else {
            continue;
        };
        if entry.state == EntryState::Writing || stay.iter().any(|held| holds(entry, held, now)) {
            stay.push(reach(entry, |_| true));
        } else {
            ids.push(listed.id.clone());
        }
    }
    ids
}

fn shown_value(text: &str) -> String {
    clean_text(text, VALUE_CHARS)
}

fn shown_words(edit: &KeywordEdit) -> LogValue {
    let words = |plain: &[String], paths: &[String]| -> Vec<String> {
        plain
            .iter()
            .chain(paths)
            .take(SHOWN_WORDS)
            .map(|word| shown_value(word))
            .collect()
    };
    let add = words(&edit.add, &edit.add_paths);
    let remove = words(&edit.remove, &edit.remove_paths);
    let all = [&edit.add, &edit.add_paths, &edit.remove, &edit.remove_paths]
        .iter()
        .fold(0_usize, |sum, list| sum.saturating_add(list.len()));
    let more = all.saturating_sub(add.len().saturating_add(remove.len()));
    LogValue::Words { add, remove, more }
}

fn value_of(change: &XmpChange, field: LogField) -> LogValue {
    match change {
        XmpChange::Rating(rating) => LogValue::Rating(rating.stars()),
        XmpChange::Flag(flag) => LogValue::Flag(*flag),
        XmpChange::Label(label) => LogValue::Label(label.as_ref().map(|label| match label {
            Label::Custom(text) => Label::Custom(shown_value(text)),
            other => other.clone(),
        })),
        XmpChange::Keywords(edit) => shown_words(edit),
        XmpChange::Text(edit) => edit
            .set
            .iter()
            .find(|(held, _)| LogField::Text(*held) == field)
            .map_or(LogValue::Unknown, |(_, values)| {
                LogValue::Text(shown_value(&values.join(", ")))
            }),
    }
}

fn text_values(edit: &TextEdit, field: LogField) -> Option<&Vec<String>> {
    edit.set
        .iter()
        .find(|(held, _)| LogField::Text(*held) == field)
        .map(|(_, values)| values)
}

fn same_value(one: &XmpChange, other: &XmpChange, field: LogField) -> bool {
    match (one, other) {
        (XmpChange::Text(one), XmpChange::Text(other)) => text_values(one, field) == text_values(other, field),
        _ => one == other,
    }
}

/// Judged on the recorded values: what is shown of them is cut.
fn same_change(one: &ChangeRecord, other: &ChangeRecord, field: LogField) -> bool {
    let old = field == LogField::Keywords
        || match (&one.previous, &other.previous) {
            (Some(one), Some(other)) => same_value(one, other, field),
            (None, None) => true,
            _ => false,
        };
    old && same_value(&one.written, &other.written, field)
}

fn field_lines(photos: &[&PhotoRecord]) -> Vec<LogFieldLine> {
    let mut lines: Vec<LogFieldLine> = Vec::new();
    // The change that began each line.
    let mut firsts: Vec<&ChangeRecord> = Vec::new();
    for change in photos.iter().flat_map(|photo| &photo.changes) {
        for field in fields_of(&change.written) {
            match lines.iter().position(|line| line.field == field) {
                Some(at) => {
                    if !firsts.get(at).is_some_and(|first| same_change(first, change, field))
                        && let Some(line) = lines.get_mut(at)
                    {
                        line.values = None;
                    }
                }
                None => {
                    let old = (field != LogField::Keywords).then(|| {
                        change
                            .previous
                            .as_ref()
                            .map_or(LogValue::Unknown, |previous| value_of(previous, field))
                    });
                    lines.push(LogFieldLine {
                        field,
                        values: Some(LogValues {
                            old,
                            new: value_of(&change.written, field),
                        }),
                    });
                    firsts.push(change);
                }
            }
        }
    }
    lines
}

fn summary(entry: &Entry, now: DateTimeUtc) -> LogSummary {
    // Of an ended call only the photos it changed count.
    let photos: Vec<&PhotoRecord> = entry
        .photos
        .iter()
        .filter(|photo| entry.state == EntryState::Writing || photo.unknown || !photo.changes.is_empty())
        .collect();
    let (place, detail) = match &entry.collection {
        Some(record) => (
            LogPlace::Collection(shown_value(&record.name)),
            LogDetail::Members {
                added: record.added.len(),
                removed: record.removed.len(),
            },
        ),
        None => {
            let mut folders = photos
                .iter()
                .map(|photo| get_directory_name(&photo.path).unwrap_or_default());
            let first = folders.next().unwrap_or_default();
            let key = ignore_case_key(&first);
            let place = if folders.all(|folder| ignore_case_key(&folder) == key) {
                LogPlace::Folder(clean_text(&first, usize::MAX))
            } else {
                LogPlace::SeveralFolders
            };
            (
                place,
                LogDetail::Photos {
                    count: photos.len(),
                    fields: field_lines(&photos),
                },
            )
        }
    };
    LogSummary {
        time: entry.time,
        place,
        detail,
        status: status(entry, now),
    }
}

/// `entry` with only what an Undo would still take back, for its question.
fn open_part(entry: &Entry) -> Entry {
    let mut open = entry.clone();
    for photo in &mut open.photos {
        photo.changes.retain(|change| !change.undone);
        photo.unknown = false;
    }
    open.state = EntryState::Done;
    open
}

/// What the view model keeps of the log.
#[derive(Default)]
pub(super) struct LogState {
    entries: Vec<Listed>,
    pub(super) rows: Arc<[LogRow]>,
    /// Counts the lists asked for and brought; an older answer is dropped.
    request: u64,
    run: Option<LogRun>,
    /// A question is open.
    asking: bool,
    pub(super) clearing: bool,
    pub(super) problem: Option<String>,
    /// The entries "Clear list" may remove.
    ended: Vec<String>,
    /// The photos an Undo did not find. A newer change of such a photo holds nothing back: it cannot be taken back
    /// while the photo is gone.
    gone: HashSet<String>,
}

impl LogState {
    pub(super) fn is_idle(&self) -> bool {
        self.run.is_none() && !self.clearing
    }

    /// An Undo is being checked or written: a window close waits for it.
    pub(super) fn undo_running(&self) -> bool {
        self.run.is_some()
    }

    fn entry(&self, id: &str) -> Option<(usize, &Entry)> {
        self.entries
            .iter()
            .enumerate()
            .find(|(_, listed)| listed.id == id)
            .and_then(|(at, listed)| Some((at, listed.entry.as_ref()?)))
    }

    pub(super) fn clearable(&self) -> bool {
        !self.ended.is_empty()
    }

    /// Why an Undo of entry `at` is refused as a whole. A photo a newer call left unrecorded holds back only itself.
    fn held_by(&self, at: usize, now: DateTimeUtc) -> Option<AssistantText> {
        let target = self.entries.get(at)?.entry.as_ref()?;
        let unrecorded = unrecorded(&self.entries, at, now);
        let newer = is_held(&self.entries, at, now, |photo| {
            !self.gone.contains(&ignore_case_key(photo)) && !unrecorded.contains(&metadata_key(photo))
        });
        if newer {
            return Some(AssistantText::UndoFirst);
        }
        let mut open = target
            .photos
            .iter()
            .filter(|photo| photo.changes.iter().any(|change| !change.undone))
            .peekable();
        let nothing_to_write =
            open.peek().is_some() && open.all(|photo| unrecorded.contains(&metadata_key(&photo.path)));
        nothing_to_write.then_some(AssistantText::UndoUnknown)
    }

    /// The photos of `entry` that were not found and have a newer change. They are not written, so that one that came
    /// back keeps what was set between the two changes.
    fn left_alone(&self, id: &str, entry: &Entry, now: DateTimeUtc) -> HashSet<String> {
        let Some((at, _)) = self.entry(id) else {
            return HashSet::new();
        };
        entry
            .photos
            .iter()
            .map(|photo| ignore_case_key(&photo.path))
            .filter(|key| {
                self.gone.contains(key) && is_held(&self.entries, at, now, |photo| ignore_case_key(photo) == *key)
            })
            .collect()
    }
}

impl MainViewModel {
    fn set_assistant_log(&mut self, entries: Vec<Listed>) {
        let now = DateTimeUtc::now();
        let rows: Vec<LogRow> = entries
            .iter()
            .take(SHOWN_ENTRIES)
            .map(|listed| LogRow {
                id: listed.id.clone(),
                what: listed.entry.as_ref().map(|entry| {
                    let mut summary = summary(entry, now);
                    summary.time = self.format.to_local_time(entry.time);
                    summary
                }),
            })
            .collect();
        let log = &mut self.assistant.log;
        log.ended = removable(&entries, now);
        log.request = log.request.wrapping_add(1);
        log.rows = rows.into();
        log.entries = entries;
    }

    /// Reads the list on a worker; an Undo or a Clear brings it by itself.
    pub(super) fn load_assistant_log(&mut self) {
        let Some(deps) = &self.assistant.deps else {
            return;
        };
        if !self.assistant.log.is_idle() {
            return;
        }
        let log = Arc::clone(&deps.log);
        self.assistant.log.request = self.assistant.log.request.wrapping_add(1);
        let request = self.assistant.log.request;
        let inbox = self.inbox.clone();
        self.runner.run(
            LIST_THREAD,
            Box::new(move || {
                let entries = catch_job(|| log.list().map_err(|error| error.to_string()), Err);
                inbox.send(MainEvent::Assistant(AssistantEvent::Listed { request, entries }));
            }),
        );
    }

    pub(super) fn assistant_listed(&mut self, request: u64, entries: Result<Vec<Listed>, String>) -> ChangeSet {
        if request != self.assistant.log.request {
            return ChangeSet::default();
        }
        match entries {
            Ok(entries) => {
                // What was said about an older list does not hold for this one.
                self.assistant.log.problem = None;
                self.set_assistant_log(entries);
            }
            Err(detail) => self.assistant_log_unreadable(&detail),
        }
        self.note_panel_data(PanelKind::Assistant)
    }

    fn assistant_log_text(&self, text: AssistantText) -> String {
        assistant_texts::text(&self.with_ctx(|ctx| ctx.texts.code().to_owned()), text)
    }

    fn assistant_log_unreadable(&mut self, detail: &str) {
        self.log.warn(&format!(
            "Could not read the record of the assistant's changes: {detail}"
        ));
        self.assistant.log.problem = Some(self.assistant_log_text(AssistantText::ListUnreadable));
    }

    fn assistant_log_problem(&mut self, text: AssistantText) -> ChangeSet {
        self.assistant.log.problem = Some(self.assistant_log_text(text));
        self.note_panel_data(PanelKind::Assistant)
    }

    /// Why an Undo cannot run now, already told in the status line. The same as for a batch.
    fn assistant_undo_refused(&mut self, marks: bool) -> Option<ChangeSet> {
        if marks && !self.rating_enabled() {
            return Some(self.show_rating_off());
        }
        let busy = self.batch_refused_now()
            || self.is_file_action_in_progress()
            || !self.queued_file_commands.is_empty()
            || !self.deferred.is_empty()
            || matches!(self.after_writes, Some(AfterWrites::Undo { .. }));
        busy.then(|| self.show_operation_busy())
    }

    /// "Undo…" of the entry `id`: asks, then reads the list again.
    pub(super) fn ask_assistant_undo(&mut self, id: &str) -> ChangeSet {
        if self.is_closed || self.assistant.log.asking || !self.assistant.log.is_idle() {
            return ChangeSet::default();
        }
        let now = DateTimeUtc::now();
        let Some((at, entry)) = self.assistant.log.entry(id) else {
            return ChangeSet::default();
        };
        let entry = entry.clone();
        if !can_undo(status(&entry, now)) {
            return ChangeSet::default();
        }
        self.assistant.log.problem = None;
        let marks = entry.collection.is_none();
        if let Some(refused) = self.assistant_undo_refused(marks) {
            return refused;
        }
        if let Some(text) = self.assistant.log.held_by(at, now) {
            return self.assistant_log_problem(text);
        }
        let code = self.with_ctx(|ctx| ctx.texts.code().to_owned());
        let title = assistant_texts::text(&code, AssistantText::UndoTitle);
        let question = assistant_texts::undo_question(&code, &summary(&open_part(&entry), now));
        self.assistant.log.asking = true;
        let yes = self.dialog_service.show_confirmation(&title, &question);
        self.assistant.log.asking = false;
        // The dialog ran a nested loop.
        if !yes || self.is_closed || self.close_deferred.get() || !self.assistant.log.is_idle() {
            return ChangeSet::default();
        }
        if self.assistant.log.entry(id).map(|(_, held)| held) != Some(&entry) {
            return self.assistant_log_problem(AssistantText::ListChanged);
        }
        if let Some(refused) = self.assistant_undo_refused(marks) {
            return refused;
        }
        let Some(deps) = &self.assistant.deps else {
            return ChangeSet::default();
        };
        let log = Arc::clone(&deps.log);
        self.assistant.log.run = Some(LogRun {
            id: id.to_owned(),
            stage: Stage::Checking(Box::new(entry)),
        });
        let inbox = self.inbox.clone();
        self.runner.run(
            CHECK_THREAD,
            Box::new(move || {
                let entries = catch_job(|| log.list().map_err(|error| error.to_string()), Err);
                inbox.send(MainEvent::Assistant(AssistantEvent::Checked(entries)));
            }),
        );
        self.note_panel_data(PanelKind::Assistant)
    }

    /// The fresh list is here: judge again, then write.
    pub(super) fn assistant_checked(&mut self, entries: Result<Vec<Listed>, String>) -> ChangeSet {
        let Some(LogRun {
            id,
            stage: Stage::Checking(asked),
        }) = self.assistant.log.run.take()
        else {
            return ChangeSet::default();
        };
        let mut result = if self.is_closed {
            ChangeSet::default()
        } else {
            self.start_assistant_undo(id, &asked, entries)
        };
        result.merge(self.note_panel_data(PanelKind::Assistant));
        if !self.assistant.log.undo_running() {
            self.show_close_failures();
            self.release_idle_waiters();
        }
        result
    }

    fn start_assistant_undo(&mut self, id: String, asked: &Entry, entries: Result<Vec<Listed>, String>) -> ChangeSet {
        let entries = match entries {
            Ok(entries) => entries,
            Err(detail) => {
                self.assistant_log_unreadable(&detail);
                return ChangeSet::default();
            }
        };
        self.set_assistant_log(entries);
        let at = match self.assistant.log.entry(&id) {
            Some((at, held)) if held == asked => at,
            _ => return self.assistant_log_problem(AssistantText::ListChanged),
        };
        if let Some(text) = self.assistant.log.held_by(at, DateTimeUtc::now()) {
            return self.assistant_log_problem(text);
        }
        if let Some(refused) = self.assistant_undo_refused(asked.collection.is_none()) {
            return refused;
        }
        match &asked.collection {
            Some(record) => {
                self.undo_assistant_members(id, record.clone());
                ChangeSet::default()
            }
            None => self.undo_assistant_marks(id, asked),
        }
    }

    fn undo_assistant_marks(&mut self, id: String, entry: &Entry) -> ChangeSet {
        let mut undos = Vec::new();
        let mut places = Vec::new();
        let mut settled = Vec::new();
        let mut tally = LogTally::default();
        let now = DateTimeUtc::now();
        let left_alone = self.assistant.log.left_alone(&id, entry, now);
        let unrecorded = self
            .assistant
            .log
            .entry(&id)
            .map(|(at, _)| unrecorded(&self.assistant.log.entries, at, now))
            .unwrap_or_default();
        for (photo_at, photo) in entry.photos.iter().enumerate() {
            let open = photo.changes.iter().filter(|change| !change.undone).count();
            if left_alone.contains(&ignore_case_key(&photo.path)) {
                tally.missing = tally.missing.saturating_add(open);
                continue;
            }
            if unrecorded.contains(&metadata_key(&photo.path)) {
                tally.kept = tally.kept.saturating_add(open);
                continue;
            }
            for (change_at, change) in photo.changes.iter().enumerate().filter(|(_, change)| !change.undone) {
                match &change.previous {
                    Some(previous) => {
                        undos.push(LogUndo {
                            photo: photo.path.clone(),
                            written: change.written.clone(),
                            previous: previous.clone(),
                        });
                        places.push(((photo_at, change_at), photo.path.clone()));
                    }
                    // Nothing to write back: it stays, and no longer holds up older entries.
                    None => {
                        settled.push((photo_at, change_at));
                        tally.kept = tally.kept.saturating_add(1);
                    }
                }
            }
        }
        // A ticket of its own, so that no batch or cancel takes these writes for theirs.
        let stamp = self.next_ticket;
        self.next_ticket = self.next_ticket.saturating_add(1);
        for undo in &undos {
            self.library.note_change(&undo.photo, &undo.previous);
        }
        let Some(metadata) = self.metadata.as_mut() else {
            return ChangeSet::default();
        };
        metadata.submit_log_undo(&undos, stamp);
        self.workspace.rating_rev = self.workspace.rating_rev.wrapping_add(1);
        self.workspace.library_rev = self.workspace.library_rev.wrapping_add(1);
        self.library.note_counted();
        self.assistant.log.run = Some(LogRun {
            id,
            stage: Stage::Writing {
                stamp,
                places,
                settled,
                tally,
            },
        });
        let mut result = ChangeSet {
            metadata: true,
            ..ChangeSet::default()
        };
        // Nothing to write when no old value is known.
        result.merge(self.settle_assistant_when_written());
        result
    }

    /// One write of the Undo reported.
    pub(super) fn assistant_write_done(&mut self, stamp: Option<u64>, at: usize, outcome: LogUndoResult) -> ChangeSet {
        if let Some(LogRun {
            stage:
                Stage::Writing {
                    stamp: running,
                    places,
                    settled,
                    tally,
                },
            ..
        }) = self.assistant.log.run.as_mut()
            && stamp == Some(*running)
        {
            let count = match outcome {
                LogUndoResult::Undone => &mut tally.done,
                LogUndoResult::Kept => &mut tally.kept,
                LogUndoResult::Missing => &mut tally.missing,
                LogUndoResult::Failed => &mut tally.failed,
            };
            *count = count.saturating_add(1);
            if let Some((place, photo)) = places.get(at) {
                match outcome {
                    LogUndoResult::Undone | LogUndoResult::Kept => {
                        settled.push(*place);
                        self.assistant.log.gone.remove(&ignore_case_key(photo));
                    }
                    LogUndoResult::Missing => {
                        self.assistant.log.gone.insert(ignore_case_key(photo));
                    }
                    LogUndoResult::Failed => {}
                }
            }
        }
        self.settle_assistant_when_written()
    }

    /// A write of the Undo failed or kept the value: what was noted goes, and the status line waits for the summary.
    pub(super) fn assistant_write_not_saved(&mut self, not_saved: &NotSaved) -> ChangeSet {
        let mut result = ChangeSet::default();
        let newer = self
            .metadata
            .as_ref()
            .is_some_and(|metadata| metadata.has_newer_write(&not_saved.photo, &not_saved.change));
        if !newer {
            self.forget_noted_change(&not_saved.photo, &not_saved.change);
        }
        self.metadata_requested = None;
        self.refresh_metadata_read();
        let code = self.with_ctx(|ctx| ctx.texts.code().to_owned());
        self.log.warn(&not_saved.message(&code));
        // Another window switched rating off: follow the file.
        if matches!(not_saved.failure, MetadataFailure::SwitchedOff) {
            result.merge(self.set_rating_enabled(false));
        }
        result
    }

    fn settle_assistant_when_written(&mut self) -> ChangeSet {
        let written = matches!(
            &self.assistant.log.run,
            Some(LogRun { stage: Stage::Writing { stamp, .. }, .. })
                if self.metadata.as_ref().is_none_or(|metadata| !metadata.has_writes_stamped(*stamp))
        );
        if !written {
            return ChangeSet::default();
        }
        let Some(LogRun {
            id,
            stage: Stage::Writing { settled, tally, .. },
        }) = self.assistant.log.run.take()
        else {
            return ChangeSet::default();
        };
        self.flush_library_follow();
        let mut result = ChangeSet::default();
        self.note_library_values(&mut result);
        let Some(deps) = &self.assistant.deps else {
            return result;
        };
        let log = Arc::clone(&deps.log);
        self.assistant.log.run = Some(LogRun {
            id: id.clone(),
            stage: Stage::Settling,
        });
        let inbox = self.inbox.clone();
        self.runner.run(
            SETTLE_THREAD,
            Box::new(move || {
                let unmarked = catch_job(
                    || {
                        log.mark_undone(&id, &settled, false)
                            .err()
                            .map(|error| error.to_string())
                    },
                    Some,
                );
                let entries = catch_job(|| log.list().ok(), |_| None);
                inbox.send(MainEvent::Assistant(AssistantEvent::Settled(LogSettled {
                    tally,
                    collection: false,
                    unmarked,
                    entries,
                })));
            }),
        );
        result
    }

    /// Takes the added members out and puts the removed ones back; a collection that is gone is not made again.
    fn undo_assistant_members(&mut self, id: String, record: CollectionRecord) {
        let Some(deps) = &self.assistant.deps else {
            return;
        };
        let log = Arc::clone(&deps.log);
        let store = self.collections.store();
        self.assistant.log.run = Some(LogRun {
            id: id.clone(),
            stage: Stage::Settling,
        });
        let inbox = self.inbox.clone();
        self.runner.run(
            SETTLE_THREAD,
            Box::new(move || {
                let asked = record.added.len().saturating_add(record.removed.len());
                let failed = LogTally {
                    failed: asked,
                    ..LogTally::default()
                };
                let (tally, unmarked) = match catch_job(|| take_members_back(store.as_deref(), &record, asked), Err) {
                    Ok(tally) => {
                        let unmarked = (!tally.gone)
                            .then(|| {
                                catch_job(
                                    || log.mark_undone(&id, &[], true).err().map(|error| error.to_string()),
                                    Some,
                                )
                            })
                            .flatten();
                        (tally, unmarked)
                    }
                    Err(detail) => (failed, Some(detail)),
                };
                let entries = catch_job(|| log.list().ok(), |_| None);
                inbox.send(MainEvent::Assistant(AssistantEvent::Settled(LogSettled {
                    tally,
                    collection: true,
                    unmarked,
                    entries,
                })));
            }),
        );
    }

    pub(super) fn assistant_settled(&mut self, settled: LogSettled) -> ChangeSet {
        let LogSettled {
            tally,
            collection,
            unmarked,
            entries,
        } = settled;
        self.assistant.log.run = None;
        if let Some(entries) = entries {
            self.set_assistant_log(entries);
        }
        if let Some(detail) = unmarked {
            self.log.warn(&format!(
                "The Undo of the assistant's change was not completed or marked: {detail}"
            ));
        }
        if self.is_closed {
            return ChangeSet::default();
        }
        if collection {
            self.queue_collection_op(CollectionOp::Load);
        }
        let code = self.with_ctx(|ctx| ctx.texts.code().to_owned());
        let summary = assistant_texts::undo_result(&code, &tally);
        let failed = tally.failed > 0 || tally.missing > 0;
        let mut result = if failed {
            if self.close_deferred.get() {
                self.close_failures.push(summary.clone());
            }
            self.set_failure_status(&summary)
        } else {
            self.set_status_text(&summary)
        };
        result.merge(self.note_panel_data(PanelKind::Assistant));
        self.show_close_failures();
        self.release_idle_waiters();
        result
    }

    /// "Clear list…": removes the ended entries; photos and collections stay as they are.
    pub(super) fn ask_assistant_clear(&mut self) -> ChangeSet {
        if self.is_closed || self.assistant.log.asking || !self.assistant.log.is_idle() {
            return ChangeSet::default();
        }
        let ended = self.assistant.log.ended.clone();
        if ended.is_empty() {
            return ChangeSet::default();
        }
        let title = self.assistant_log_text(AssistantText::Section);
        let question = self.assistant_log_text(AssistantText::ClearQuestion);
        self.assistant.log.asking = true;
        let yes = self.dialog_service.show_confirmation(&title, &question);
        self.assistant.log.asking = false;
        if !yes || self.is_closed || !self.assistant.log.is_idle() {
            return ChangeSet::default();
        }
        let Some(deps) = &self.assistant.deps else {
            return ChangeSet::default();
        };
        let log = Arc::clone(&deps.log);
        self.assistant.log.problem = None;
        self.assistant.log.clearing = true;
        let inbox = self.inbox.clone();
        self.runner.run(
            CLEAR_THREAD,
            Box::new(move || {
                let cleared = catch_job(
                    || -> Result<(), String> {
                        // Only what the question was about, and only what may still go.
                        let entries = log.list().map_err(|error| error.to_string())?;
                        let mut ids = removable(&entries, DateTimeUtc::now());
                        ids.retain(|id| ended.contains(id));
                        log.remove(&ids).map_err(|error| error.to_string())
                    },
                    Err,
                );
                let entries = catch_job(|| log.list().ok(), |_| None);
                inbox.send(MainEvent::Assistant(AssistantEvent::Cleared { cleared, entries }));
            }),
        );
        self.note_panel_data(PanelKind::Assistant)
    }

    pub(super) fn assistant_cleared(&mut self, cleared: Result<(), String>, entries: Option<Vec<Listed>>) -> ChangeSet {
        self.assistant.log.clearing = false;
        if let Some(entries) = entries {
            self.set_assistant_log(entries);
        }
        if let Err(detail) = cleared {
            self.log.warn(&format!(
                "Could not clear the record of the assistant's changes: {detail}"
            ));
            self.assistant.log.problem = Some(self.assistant_log_text(AssistantText::NotCleared));
        }
        self.note_panel_data(PanelKind::Assistant)
    }
}

fn take_members_back(
    store: Option<&CollectionStore>,
    record: &CollectionRecord,
    asked: usize,
) -> Result<LogTally, String> {
    let store = store.ok_or_else(|| "there is no collection store".to_owned())?;
    let done = store
        .change_members(&record.name, &record.removed, &record.added, false)
        .map_err(|error| error.to_string())?;
    Ok(match done {
        Some(done) => {
            let changed = done.added.len().saturating_add(done.removed.len());
            LogTally {
                done: changed,
                kept: asked.saturating_sub(changed),
                ..LogTally::default()
            }
        }
        None => LogTally {
            gone: true,
            ..LogTally::default()
        },
    })
}
