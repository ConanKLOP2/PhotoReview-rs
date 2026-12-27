//! Rust-only, no C# counterpart: `set_marks` and `edit_keywords`, and the writing that `set_text` shares with them. They
//! write .xmp sidecars and nothing else: no photo is changed, moved or deleted.

use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::Arc;

use pr_app::coordinators::folder_load::FolderListing;
use pr_app::coordinators::metadata::{MetadataFailure, SidecarOnlyFailure};
use pr_core::library::assistant_log::{
    AssistantLog, ChangeRecord, CollectionRecord, Entry, EntryState, PhotoRecord, PhotoState,
};
use pr_core::library::json_store::StoreError;
use pr_core::metadata::{
    Flag, KeywordEdit, Label, LabelNames, MAX_KEYWORD_CHARS, MAX_KEYWORDS_PER_ENTRY, Rating, Replaced, SidecarError,
    TextField, XmpChange, parse_keywords, sidecar_target,
};
use pr_core::settings::app_settings::AppSettings;
use pr_core::settings::metadata_settings::{MetadataSettings, MetadataSettingsFile};
use pr_core::text::untrusted::clean_text;
use pr_core::text::{eq_ignore_case, ignore_case_key};
use pr_core::time::DateTimeUtc;
use serde::Deserialize;
use serde_json::{Map, Value, json};

use super::{Refusal, Stop, ToolReply, ToolSpec, parse_arguments, texts};
use crate::access::{Access, require_unpackaged};
use crate::guard::{Guard, GuardError, MAX_PATH_CHARS};
use crate::limits::Limits;
use crate::server::Services;
use crate::values::{KEYWORD_CHARS, PhotoValues, app_settings, is_jpeg, jpeg_beside, list};

pub(super) const SET_NAME: &str = "set_marks";
pub(super) const KEYWORDS_NAME: &str = "edit_keywords";
pub(super) const MAX_PATHS: usize = 50;

const NOTE: &str = "PhotoReview shows these changes when it reads the photo again. The old values are recorded on \
this PC: the user can undo them in PhotoReview (workspace layout, panel Assistant access), Ctrl+Z does not. The old \
.xmp files are kept in its backup folder.";
/// [`NOTE`] for a call that changed something it could not record.
const NOTE_UNRECORDED: &str = "PhotoReview shows these changes when it reads the photo again. Not every old value \
could be recorded, so not every change can be undone in PhotoReview, and Ctrl+Z does not take them back; the old \
.xmp files are kept in its backup folder.";
pub(super) const UNRECORDED: &str = "The change was made, but what it replaced could not be recorded.";
const LOG_UNAVAILABLE: &str = "log_unavailable";
const WARNING: &str = "The photo was moved or renamed at the same time; an .xmp file may be left behind.";
const BAD_WORD: &str = "each keyword must be one word or phrase of at most 64 plain characters, without , ; or |";

/// Why one photo, or one change of it, was not saved. The texts are fixed: nothing of the system or a file is repeated.
#[derive(Debug, Clone, Copy)]
pub(super) struct Failure {
    code: &'static str,
    message: &'static str,
    retry: bool,
}

impl Failure {
    const fn new(code: &'static str, message: &'static str) -> Self {
        Self {
            code,
            message,
            retry: false,
        }
    }

    pub(super) fn json(self) -> Value {
        json!({"code": self.code, "message": self.message, "retry": self.retry})
    }
}

impl From<GuardError> for Failure {
    fn from(error: GuardError) -> Self {
        Self::new(error.code(), error.message())
    }
}

const RATINGS_OFF: Failure = Failure::new(
    "ratings_off",
    "Ratings are off. The user can turn them on in PhotoReview.",
);
const SETTINGS_UNREADABLE: Failure = Failure::new(
    "settings_unreadable",
    "The rating settings of PhotoReview cannot be read.",
);
const NO_SIDECAR: Failure = Failure::new(
    "no_sidecar",
    "This file type keeps no .xmp file. Use a collection instead.",
);
const SIDECAR_OUTSIDE: Failure = Failure::new(
    "sidecar_outside",
    "The .xmp file of this photo leads outside its folder.",
);
const VALUE_IN_JPEG: Failure = Failure::new(
    "value_in_jpeg",
    "The value is inside the JPEG, which this server never changes. The user can change it in PhotoReview.",
);
const UNREADABLE: Failure = Failure::new("unreadable", "The values inside the JPEG cannot be read.");
const OFFLINE: Failure = Failure::new(
    "offline",
    "A file of this photo is only in the cloud. Open it on this PC first.",
);
const BUSY: Failure = Failure {
    code: "busy",
    message: "Another program is changing the file. Try again.",
    retry: true,
};
const READ_ONLY: Failure = Failure::new("read_only", "The .xmp file is read-only.");
const GONE: Failure = Failure::new("not_found", "There is nothing to open at this path.");
const TEXT_THERE: Failure = Failure::new(
    "text_there",
    "The photo has another text here, or its JPEG cannot be checked (unreadable or only in the cloud). Read it with \
get_photo_info and send it as expected_title or expected_caption to replace it; when none is given there, the user can \
change it in PhotoReview.",
);
pub(super) const SAME_SIDECAR: Failure = Failure::new(
    "same_sidecar",
    "Another photo of this call uses the same .xmp file. Give the file one title and caption.",
);
const WRITE_FAILED: Failure = Failure::new("write_failed", "The change could not be saved.");
/// The writer could not finish: the sidecar may be missing, so another write would start a new one without its content.
const STRANDED: Failure = Failure::new(
    "stranded",
    "The .xmp file was not saved safely; a copy may be left under a temporary name beside the photo. Ask the user to \
check the folder before trying again.",
);

impl From<SidecarOnlyFailure> for Failure {
    fn from(failure: SidecarOnlyFailure) -> Self {
        match failure {
            SidecarOnlyFailure::ValueInJpeg => VALUE_IN_JPEG,
            SidecarOnlyFailure::JpegUnreadable(_) => UNREADABLE,
            SidecarOnlyFailure::Metadata(failure) => match failure {
                MetadataFailure::SettingsNotUnderstood => SETTINGS_UNREADABLE,
                MetadataFailure::SwitchedOff => RATINGS_OFF,
                MetadataFailure::Refused(_) => NO_SIDECAR,
                MetadataFailure::Sidecar(SidecarError::Changed) => BUSY,
                MetadataFailure::Sidecar(SidecarError::ReadOnly) => READ_ONLY,
                MetadataFailure::Sidecar(SidecarError::HeldBack) => TEXT_THERE,
                MetadataFailure::Sidecar(SidecarError::ImageMissing) => GONE,
                MetadataFailure::Sidecar(SidecarError::Stranded { .. }) => STRANDED,
                _ => WRITE_FAILED,
            },
        }
    }
}

/// The paths of one call, each once, ignoring case and the kind of slash.
pub(super) fn distinct(paths: &[String]) -> Result<Vec<&str>, Stop> {
    if !(1..=MAX_PATHS).contains(&paths.len()) {
        return Err(Stop::Arguments("paths must hold 1 to 50 paths"));
    }
    let mut seen = HashSet::new();
    Ok(paths
        .iter()
        .map(String::as_str)
        .filter(|path| seen.insert(path_key(path)))
        .collect())
}

/// Equal for two spellings of one path that differ in case or the kind of slash.
pub(super) fn path_key(path: &str) -> String {
    ignore_case_key(path.replace('/', "\\").trim_end_matches('\\'))
}

/// Which files make up a photo, with each folder listed once per call.
pub(super) struct Listings<'a> {
    services: &'a Services,
    settings: AppSettings,
    folders: HashMap<String, Option<FolderListing>>,
}

impl<'a> Listings<'a> {
    pub(super) fn new(services: &'a Services) -> Self {
        Self {
            services,
            settings: app_settings(services),
            folders: HashMap::new(),
        }
    }

    /// Both files of the pair `path` is in, as listed; else `path` alone.
    pub(super) fn files(&mut self, path: &str) -> Vec<String> {
        let alone = || vec![path.to_owned()];
        let Some(parent) = Path::new(path).parent().and_then(Path::to_str) else {
            return alone();
        };
        let services = self.services;
        let settings = &self.settings;
        let listing = self
            .folders
            .entry(ignore_case_key(parent))
            .or_insert_with(|| list(services, parent, settings).ok());
        listing
            .as_ref()
            .and_then(|listing| {
                listing.entries.iter().find_map(|entry| {
                    let files = entry.capture_group.as_ref()?.image_paths();
                    files
                        .iter()
                        .any(|file| eq_ignore_case(file, path))
                        .then(|| files.to_vec())
                })
            })
            .unwrap_or_else(alone)
    }
}

/// A photo that may be written.
pub(super) struct Photo {
    path: String,
    /// Key of the .xmp file, which other photos of the call may share.
    pub(super) sidecar: String,
    /// The JPEG whose values a new sidecar starts with.
    jpeg: Option<String>,
}

/// A photo that may be written, else its result item.
pub(super) type Checked = Result<Photo, Value>;

/// Everything that is checked of one photo before anything is written.
fn check(
    services: &Services,
    guard: &Guard<'_>,
    settings: &MetadataSettings,
    listings: &mut Listings<'_>,
    asked: &str,
) -> Result<Photo, Failure> {
    let guarded = guard.photo(asked)?;
    let path = guarded.as_path().to_string_lossy().into_owned();
    let files = listings.files(&path);
    let file_system = services.file_system.as_ref();
    let target = sidecar_target(file_system, &path)
        .map_err(|_| WRITE_FAILED)?
        .map_err(|_| NO_SIDECAR)?;
    let folder = guarded.as_path().parent().ok_or(WRITE_FAILED)?;
    let folder = file_system.resolve_real_path(folder).map_err(|_| WRITE_FAILED)?;
    let sidecar = file_system
        .resolve_real_path(&target.sidecar)
        .map_err(|_| WRITE_FAILED)?;
    let beside = sidecar
        .parent()
        .is_some_and(|parent| eq_ignore_case(&parent.to_string_lossy(), &folder.to_string_lossy()));
    if !beside {
        return Err(SIDECAR_OUTSIDE);
    }
    if (services.offline)(&target.sidecar) {
        return Err(OFFLINE);
    }
    // The writer opens a JPEG only to start a new sidecar with its values.
    let jpeg = if !settings.jpeg_xmp || file_system.file_exists(&target.sidecar) {
        None
    } else if is_jpeg(&path) {
        Some(path.clone())
    } else if let Some(paired) = files.into_iter().find(|file| is_jpeg(file)) {
        Some(paired)
    } else {
        jpeg_beside(file_system, &path).map_err(|_| WRITE_FAILED)?
    };
    if let Some(jpeg) = &jpeg {
        guard.photo(jpeg)?;
        if (services.offline)(Path::new(jpeg)) {
            return Err(OFFLINE);
        }
    }
    let sidecar = ignore_case_key(&target.sidecar.to_string_lossy());
    Ok(Photo { path, sidecar, jpeg })
}

/// The result item of a photo that is not tried.
pub(super) fn refused_item(asked: &str, failure: Failure) -> Value {
    json!({
        "path": clean_text(asked, MAX_PATH_CHARS),
        "ok": false,
        "changes": [],
        "error": failure.json(),
    })
}

pub(super) fn check_all(
    services: &Services,
    guard: &Guard<'_>,
    settings: &MetadataSettings,
    paths: &[&str],
) -> Vec<Checked> {
    let mut listings = Listings::new(services);
    paths
        .iter()
        .map(|asked| {
            check(services, guard, settings, &mut listings, asked).map_err(|failure| refused_item(asked, failure))
        })
        .collect()
}

pub(super) fn metadata_settings(services: &Services) -> MetadataSettings {
    MetadataSettingsFile::load(services.file_system.as_ref(), &services.paths.metadata_settings_file()).settings
}

/// The value of a change as a reply shows it; for keywords, the words it adds.
fn shown(change: &XmpChange, names: &LabelNames) -> Value {
    match change {
        XmpChange::Rating(rating) => json!(rating.stars()),
        XmpChange::Flag(Flag::Picked) => json!("pick"),
        XmpChange::Flag(Flag::Rejected) => json!("reject"),
        XmpChange::Flag(Flag::Unflagged) | XmpChange::Label(None) | XmpChange::Text(_) => json!("none"),
        XmpChange::Label(Some(label)) => match names.label_of(names.text_of(label)) {
            Some(Label::Red) => json!("red"),
            Some(Label::Yellow) => json!("yellow"),
            Some(Label::Green) => json!("green"),
            Some(Label::Blue) => json!("blue"),
            Some(Label::Custom(text)) => json!(clean_text(&text, KEYWORD_CHARS)),
            None => json!("none"),
        },
        XmpChange::Keywords(edit) => json!(added(edit)),
    }
}

/// The words `edit` adds, then its hierarchical entries: for the previous value, those that went with a removed word.
fn added(edit: &KeywordEdit) -> Vec<String> {
    let mut entries: Vec<String> = edit.add.iter().map(|word| clean_text(word, KEYWORD_CHARS)).collect();
    let mut seen: HashSet<String> = entries.iter().map(|word| ignore_case_key(word)).collect();
    entries.extend(
        edit.add_paths
            .iter()
            .map(|path| clean_text(path, MAX_PATH_CHARS))
            .filter(|path| seen.insert(ignore_case_key(path))),
    );
    entries
}

fn field(change: &XmpChange) -> &'static str {
    match change {
        XmpChange::Rating(_) => "rating",
        XmpChange::Flag(_) => "flag",
        XmpChange::Label(_) => "label",
        XmpChange::Keywords(_) => "keywords",
        XmpChange::Text(edit) => match edit.set.first() {
            Some((TextField::Title, _)) => "title",
            Some((TextField::Caption, _)) => "caption",
            _ => "text",
        },
    }
}

/// The entry of one call in the log of changes.
pub(super) struct Recording {
    log: AssistantLog,
    pub(super) entry: Entry,
}

impl Recording {
    /// # Errors
    /// `log_unavailable`: nothing may be changed then.
    pub(super) fn begin(
        services: &Services,
        tool: &str,
        photos: Vec<PhotoRecord>,
        collection: Option<CollectionRecord>,
    ) -> Result<Self, Refusal> {
        let log = AssistantLog::new(
            Arc::clone(&services.file_system),
            services.paths.assistant_changes_dir(),
        );
        let mut entry = Entry {
            id: String::new(),
            time: DateTimeUtc::now(),
            tool: tool.to_owned(),
            state: EntryState::Writing,
            photos,
            collection,
        };
        log.begin(&mut entry).map_err(|error| match error {
            StoreError::Busy => Refusal::retry(
                LOG_UNAVAILABLE,
                "PhotoReview is using the record of changes, so nothing was changed. Try again.",
            ),
            _ => Refusal::new(
                LOG_UNAVAILABLE,
                "What a change replaces cannot be recorded, so nothing was changed.",
            ),
        })?;
        Ok(Self { log, entry })
    }

    /// Saves what is known of the photo at `at`.
    fn photo(
        &mut self,
        at: usize,
        state: PhotoState,
        changes: Vec<ChangeRecord>,
        unknown: bool,
    ) -> Result<(), StoreError> {
        if let Some(photo) = self.entry.photos.get_mut(at) {
            photo.state = state;
            photo.changes = changes;
            photo.unknown = unknown;
        }
        self.log.update(&self.entry)
    }

    fn holds_a_change(&self) -> bool {
        let members = self
            .entry
            .collection
            .as_ref()
            .is_some_and(|record| record.created || !record.added.is_empty() || !record.removed.is_empty());
        members
            || self
                .entry
                .photos
                .iter()
                .any(|photo| !photo.changes.is_empty() || photo.unknown)
    }

    /// Best effort: an entry that stays says that its result is not known.
    pub(super) fn discard(&self) {
        let _ = self.log.remove(std::slice::from_ref(&self.entry.id));
    }

    /// Ends the call: an entry that changed nothing goes. `false`: the end could not be saved.
    pub(super) fn finish(mut self) -> bool {
        if !self.holds_a_change() {
            self.discard();
            return true;
        }
        // Photos without a change stay: a change is named by its place in this list.
        self.entry.state = EntryState::Done;
        self.log.update(&self.entry).is_ok()
    }
}

/// What the log keeps of one write.
struct Noted {
    record: Option<ChangeRecord>,
    /// What is on disk is not known.
    stranded: bool,
}

fn note(change: &XmpChange, done: &Result<Replaced, SidecarOnlyFailure>, names: &LabelNames) -> Noted {
    let kept = match done {
        Ok(Replaced::Value { previous, written }) => Some((Some(previous.clone()), written.clone())),
        // A label by its exact text: the names may change before an undo.
        Ok(Replaced::Unknown) => Some((
            None,
            match change {
                XmpChange::Label(Some(label)) => XmpChange::Label(Some(Label::Custom(names.text_of(label).to_owned()))),
                other => other.clone(),
            },
        )),
        Ok(Replaced::Nothing) | Err(_) => None,
    };
    // A new sidecar that only took what the JPEG holds: nothing to take back.
    let record = kept
        .filter(|(_, written)| match written {
            XmpChange::Keywords(edit) => {
                !(edit.add.is_empty()
                    && edit.remove.is_empty()
                    && edit.add_paths.is_empty()
                    && edit.remove_paths.is_empty())
            }
            XmpChange::Text(edit) => !edit.set.is_empty(),
            _ => true,
        })
        .map(|(previous, written)| ChangeRecord {
            previous,
            written,
            undone: false,
        });
    let stranded = matches!(
        done,
        Err(SidecarOnlyFailure::Metadata(MetadataFailure::Sidecar(
            SidecarError::Stranded { .. }
        )))
    );
    Noted { record, stranded }
}

/// Writes one change and says what became of it.
fn apply(services: &Services, photo: &Photo, change: &XmpChange, names: &LabelNames) -> (Value, Noted) {
    let field = field(change);
    let done = services
        .writer
        .write_sidecar_only(&photo.path, change, photo.jpeg.as_deref());
    let noted = note(change, &done, names);
    let result = match done {
        Ok(Replaced::Nothing) => json!({"field": field, "ok": true, "unchanged": true}),
        // A text is never given out through `shown`.
        Ok(Replaced::Unknown) if matches!(change, XmpChange::Text(_)) => json!({"field": field, "ok": true}),
        Ok(Replaced::Unknown) => {
            json!({"field": field, "ok": true, "previous": "unknown", "current": shown(change, names)})
        }
        Ok(Replaced::Value {
            previous: XmpChange::Text(previous),
            written: XmpChange::Text(written),
        }) => texts::replaced(field, &previous, &written),
        // The words an undo would add back are the words that were removed.
        Ok(Replaced::Value { previous, written }) => json!({
            "field": field,
            "ok": true,
            "previous": shown(&previous, names),
            "current": shown(&written, names),
        }),
        Err(failure) => json!({"field": field, "ok": false, "error": Failure::from(failure).json()}),
    };
    (result, noted)
}

/// Counts the writes of the whole call, then makes them photo by photo. A failed change stops no other one. `changes`
/// gets the position of the photo in `photos`. What is replaced is recorded photo by photo; once that fails, no further
/// photo is written.
pub(super) fn write_all(
    services: &Services,
    limits: &mut Limits,
    tool: &str,
    names: &LabelNames,
    photos: Vec<Checked>,
    changes: impl Fn(usize, &Photo) -> Vec<XmpChange>,
) -> Result<ToolReply, Stop> {
    let waiting: Vec<PhotoRecord> = photos
        .iter()
        .filter_map(|photo| photo.as_ref().ok())
        .map(|photo| PhotoRecord::waiting(photo.path.clone()))
        .collect();
    limits.photo_writes(waiting.len())?;
    let mut recording = if waiting.is_empty() {
        None
    } else {
        Some(Recording::begin(services, tool, waiting, None)?)
    };
    let mut changed = 0_usize;
    let mut failed = 0_usize;
    let mut tried = 0_usize;
    let mut next = 0_usize;
    let mut lost: Option<Failure> = None;
    let mut gap = false;
    let mut items = Vec::with_capacity(photos.len());
    let mut stranded: HashSet<String> = HashSet::new();
    for (at, photo) in photos.into_iter().enumerate() {
        let photo = match photo {
            Ok(photo) => photo,
            Err(item) => {
                failed = failed.saturating_add(1);
                items.push(item);
                continue;
            }
        };
        let slot = next;
        next = next.saturating_add(1);
        if lost.is_none()
            && let Some(recording) = recording.as_mut()
            && let Err(error) = recording.photo(slot, PhotoState::Trying, Vec::new(), false)
        {
            lost = Some(unlogged(&error));
        }
        if let Some(failure) = lost {
            failed = failed.saturating_add(1);
            items.push(refused_item(&photo.path, failure));
            continue;
        }
        tried = tried.saturating_add(1);
        let mut done = Vec::new();
        let mut records = Vec::new();
        let mut unknown = false;
        for change in changes(at, &photo) {
            let result = if stranded.contains(&photo.sidecar) {
                json!({"field": field(&change), "ok": false, "error": STRANDED.json()})
            } else {
                let (result, noted) = apply(services, &photo, &change, names);
                records.extend(noted.record);
                unknown |= noted.stranded;
                result
            };
            if result["error"]["code"] == STRANDED.code {
                stranded.insert(photo.sidecar.clone());
            }
            done.push(result);
        }
        let mut unrecorded = false;
        if let Some(recording) = recording.as_mut()
            && let Err(error) = recording.photo(slot, PhotoState::Done, records, unknown)
        {
            lost = Some(unlogged(&error));
            unrecorded = true;
        }
        let ok = done.iter().all(|change| change["ok"] == true);
        let saved = done
            .iter()
            .any(|change| change["ok"] == true && change.get("unchanged").is_none());
        changed = changed.saturating_add(usize::from(saved));
        failed = failed.saturating_add(usize::from(!ok));
        gap |= unrecorded && (saved || unknown);
        let mut item = json!({"path": photo.path, "ok": ok, "changes": done});
        let mut warnings = Vec::new();
        if saved && unrecorded {
            warnings.push(UNRECORDED);
        }
        if saved && !services.file_system.file_exists(Path::new(&photo.path)) {
            warnings.push(WARNING);
        }
        if !warnings.is_empty() {
            item["warning"] = json!(warnings.join(" "));
        }
        items.push(item);
    }
    if let Some(recording) = recording {
        if lost.is_none() {
            // Every photo is on record already: a failure here leaves only the entry open.
            recording.finish();
        } else if !recording.holds_a_change() {
            recording.discard();
        }
    }
    let note = if gap { NOTE_UNRECORDED } else { NOTE };
    let reply = json!({"photos": items, "changed": changed, "failed": failed, "note": note});
    Ok(if tried == 0 {
        ToolReply::Untried(reply)
    } else {
        ToolReply::Json(reply)
    })
}

/// Why a photo is not written after the record of the call failed.
fn unlogged(error: &StoreError) -> Failure {
    Failure {
        code: LOG_UNAVAILABLE,
        message: "Changes can no longer be recorded, so this photo was not changed.",
        retry: matches!(error, StoreError::Busy),
    }
}

fn paths_schema() -> Value {
    json!({"type": "array", "items": {"type": "string"}, "minItems": 1, "maxItems": MAX_PATHS})
}

pub(super) fn error_schema() -> Value {
    json!({
        "type": "object",
        "properties": {"code": {"type": "string"}, "message": {"type": "string"}, "retry": {"type": "boolean"}},
        "required": ["code", "message", "retry"],
        "additionalProperties": false,
    })
}

pub(super) fn reply_schema() -> Value {
    let value = json!({"type": ["integer", "string", "array"], "items": {"type": "string"}});
    json!({
        "type": "object",
        "properties": {
            "photos": {"type": "array", "items": {
                "type": "object",
                "properties": {
                    "path": {"type": "string"},
                    "ok": {"type": "boolean"},
                    "changes": {"type": "array", "items": {
                        "type": "object",
                        "properties": {
                            "field": {"type": "string"},
                            "ok": {"type": "boolean"},
                            "unchanged": {"type": "boolean"},
                            "previous": value,
                            "current": value,
                            "error": error_schema(),
                        },
                        "required": ["field", "ok"],
                        "additionalProperties": false,
                    }},
                    "error": error_schema(),
                    "warning": {"type": "string"},
                },
                "required": ["path", "ok", "changes"],
                "additionalProperties": false,
            }},
            "changed": {"type": "integer"},
            "failed": {"type": "integer"},
            "note": {"type": "string"},
        },
        "required": ["photos", "changed", "failed", "note"],
        "additionalProperties": false,
    })
}

pub(super) fn set_spec() -> ToolSpec {
    ToolSpec::writing(
        SET_NAME,
        "Set rating, flag or label",
        "Sets rating, flag or colour label of up to 50 photos. Replaces what is there. Ask the user before changing \
many photos.",
        true,
        json!({
            "type": "object",
            "properties": {
                "paths": paths_schema(),
                "rating": {"type": "integer", "minimum": 0, "maximum": 5},
                "flag": {"type": "string", "enum": ["pick", "reject", "none"]},
                "label": {"type": "string", "enum": ["red", "yellow", "green", "blue", "none"]},
            },
            "required": ["paths"],
            "additionalProperties": false,
        }),
        reply_schema(),
    )
}

pub(super) fn keywords_spec() -> ToolSpec {
    let words = json!({"type": "array", "items": {"type": "string"}, "maxItems": MAX_KEYWORDS_PER_ENTRY});
    ToolSpec::writing(
        KEYWORDS_NAME,
        "Edit keywords",
        "Adds and removes keywords of up to 50 photos; the other keywords stay. Ask the user before changing many \
photos.",
        true,
        json!({
            "type": "object",
            "properties": {"paths": paths_schema(), "add": words, "remove": words},
            "required": ["paths"],
            "additionalProperties": false,
        }),
        reply_schema(),
    )
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SetArguments {
    paths: Vec<String>,
    rating: Option<i64>,
    flag: Option<FlagArgument>,
    label: Option<LabelArgument>,
}

#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "lowercase")]
enum FlagArgument {
    Pick,
    Reject,
    None,
}

#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "lowercase")]
enum LabelArgument {
    Red,
    Yellow,
    Green,
    Blue,
    None,
}

pub(super) fn set_marks(
    services: &Services,
    limits: &mut Limits,
    arguments: &Map<String, Value>,
) -> Result<ToolReply, Stop> {
    let file_system = services.file_system.as_ref();
    let access = Access::load(file_system, &services.paths);
    access.require_writes()?;
    require_unpackaged(services.packaged)?;
    let arguments: SetArguments = parse_arguments(
        arguments,
        "params.arguments takes paths and at least one of rating (0 to 5), flag (pick, reject, none) and label (red, \
         yellow, green, blue, none)",
    )?;
    let paths = distinct(&arguments.paths)?;
    let rating = arguments
        .rating
        .map(|stars| {
            u8::try_from(stars)
                .ok()
                .and_then(Rating::new)
                .ok_or(Stop::Arguments("rating must be 0 to 5"))
        })
        .transpose()?;
    let flag = arguments.flag.map(|flag| match flag {
        FlagArgument::Pick => Flag::Picked,
        FlagArgument::Reject => Flag::Rejected,
        FlagArgument::None => Flag::Unflagged,
    });
    let label = arguments.label.map(|label| match label {
        LabelArgument::Red => Some(Label::Red),
        LabelArgument::Yellow => Some(Label::Yellow),
        LabelArgument::Green => Some(Label::Green),
        LabelArgument::Blue => Some(Label::Blue),
        LabelArgument::None => None,
    });
    let changes: Vec<XmpChange> = [
        rating.map(XmpChange::Rating),
        flag.map(XmpChange::Flag),
        label.map(XmpChange::Label),
    ]
    .into_iter()
    .flatten()
    .collect();
    if changes.is_empty() {
        return Err(Stop::Params("params.arguments needs rating, flag or label"));
    }
    let settings = metadata_settings(services);
    let guard = access.guard(file_system);
    let photos = check_all(services, &guard, &settings, &paths);
    write_all(services, limits, SET_NAME, &settings.label_names, photos, |_, _| {
        changes.clone()
    })
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct KeywordArguments {
    paths: Vec<String>,
    #[serde(default)]
    add: Vec<String>,
    #[serde(default)]
    remove: Vec<String>,
}

/// The words of one list, each once. A word that would have to be changed to be written is refused, not repaired.
fn words(typed: &[String]) -> Result<Vec<String>, Stop> {
    if typed.len() > MAX_KEYWORDS_PER_ENTRY {
        return Err(Stop::Arguments("add and remove take at most 32 keywords each"));
    }
    let mut seen = HashSet::new();
    let mut words = Vec::new();
    for text in typed {
        if clean_text(text, MAX_KEYWORD_CHARS) != *text {
            return Err(Stop::Arguments(BAD_WORD));
        }
        let parsed = parse_keywords(text).map_err(|_| Stop::Arguments(BAD_WORD))?;
        let [word] = parsed.as_slice() else {
            return Err(Stop::Arguments(BAD_WORD));
        };
        if seen.insert(ignore_case_key(word)) {
            words.push(word.clone());
        }
    }
    Ok(words)
}

fn folder_key(path: &str) -> String {
    Path::new(path)
        .parent()
        .map(|folder| ignore_case_key(&folder.to_string_lossy()))
        .unwrap_or_default()
}

/// The keywords the photos of this call hold, by folder.
fn used_words(
    services: &Services,
    guard: &Guard<'_>,
    settings: &MetadataSettings,
    photos: &[Checked],
) -> HashMap<String, Vec<String>> {
    let mut used: HashMap<String, Vec<String>> = HashMap::new();
    for photo in photos.iter().filter_map(|photo| photo.as_ref().ok()) {
        let values = PhotoValues::read(services, guard, settings, &photo.path);
        used.entry(folder_key(&photo.path)).or_default().extend(values.keywords);
    }
    used
}

/// `word` as `used` spells it, when it is there in another case only.
fn spelled(word: &str, used: &[String]) -> String {
    if used.iter().any(|held| held == word) {
        return word.to_owned();
    }
    used.iter()
        .find(|held| eq_ignore_case(held, word))
        .map_or_else(|| word.to_owned(), Clone::clone)
}

pub(super) fn edit_keywords(
    services: &Services,
    limits: &mut Limits,
    arguments: &Map<String, Value>,
) -> Result<ToolReply, Stop> {
    let file_system = services.file_system.as_ref();
    let access = Access::load(file_system, &services.paths);
    access.require_writes()?;
    require_unpackaged(services.packaged)?;
    let arguments: KeywordArguments = parse_arguments(
        arguments,
        "params.arguments takes paths and add and remove, lists of keywords",
    )?;
    let paths = distinct(&arguments.paths)?;
    let add = words(&arguments.add)?;
    let remove = words(&arguments.remove)?;
    if add.is_empty() && remove.is_empty() {
        return Err(Stop::Params("params.arguments needs a keyword in add or remove"));
    }
    let removed: HashSet<String> = remove.iter().map(|word| ignore_case_key(word)).collect();
    if add.iter().any(|word| removed.contains(&ignore_case_key(word))) {
        return Err(Stop::Params("params.arguments has a keyword in both add and remove"));
    }
    let settings = metadata_settings(services);
    let guard = access.guard(file_system);
    let photos = check_all(services, &guard, &settings, &paths);
    let used = if add.is_empty() {
        HashMap::new()
    } else {
        used_words(services, &guard, &settings, &photos)
    };
    write_all(
        services,
        limits,
        KEYWORDS_NAME,
        &settings.label_names,
        photos,
        |_, photo| {
            let held = used.get(&folder_key(&photo.path)).map_or(&[][..], Vec::as_slice);
            vec![XmpChange::Keywords(KeywordEdit {
                add: add.iter().map(|word| spelled(word, held)).collect(),
                remove: remove.clone(),
                ..KeywordEdit::default()
            })]
        },
    )
}
