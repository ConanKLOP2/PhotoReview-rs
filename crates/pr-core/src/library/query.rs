//! Rust-only, no C# counterpart: the query model of saved filters. Pure: the caller reads the files and passes what it
//! knows about one photo as [`PhotoFacts`].
//!
//! A value that is not known yet (metadata not read, `edits.json` or `collections.json` not loaded or unreadable) makes
//! its rule [`MatchState::Pending`], never "no" and never "not edited".

use std::collections::{HashMap, HashSet};

use super::collections::Collection;
use super::meta::{CaptureDay, FlagValue, PhotoMeta, Stars, TextSearch};
use super::view::{Filter, MatchState};
use crate::catalog::types::{JPEG_EXTENSIONS, extension_in, get_extension, is_raw_path};
use crate::edit::store::EditBook;
use crate::text::dotnet_path::get_file_name;
use crate::text::{eq_ignore_case, ignore_case_key};
use crate::time::{DateTimeUtc, TICKS_PER_SECOND};

const TICKS_PER_DAY: i64 = 86_400 * TICKS_PER_SECOND;

/// How the rules of a [`Query`] combine.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum MatchMode {
    /// Every rule; a query without rules matches every photo.
    #[default]
    All,
    /// At least one rule; a query without rules matches no photo.
    Any,
}

/// One level of rules, combined by `match_mode`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Query {
    pub match_mode: MatchMode,
    pub rules: Vec<Rule>,
}

/// One condition. Texts are compared OrdinalIgnoreCase. A list holds alternatives, so an empty list matches nothing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Rule {
    Rating(RatingRule),
    Flag(Vec<FlagValue>),
    /// `None` selects the photos without a label.
    Label(Vec<Option<String>>),
    /// The photo has one of the words; `None` selects the photos without a keyword.
    Keyword(Vec<Option<String>>),
    Camera(Vec<String>),
    Lens(Vec<String>),
    Iso(IsoRule),
    Captured(CapturedRule),
    /// The photo has no EXIF at all.
    MissingExif,
    /// Part of the file name, extension included.
    NameContains(String),
    /// Part of the title, the caption or one creator name. Pending while the texts are not known.
    Text(TextSearch, String),
    /// The photo is in this folder or below it.
    FolderUnder(String),
    /// Either file of a RAW+JPEG pair counts.
    Kind(PhotoKind),
    /// Has an edit (`true`) or has none (`false`), by the entries of `edits.json` at the paths of the photo. Pending
    /// when only an entry marked `gone` or one this build cannot read says it might have one.
    Edited(bool),
    /// The photo, or either file of a pair, is in the collection of this name.
    Collection(String),
}

/// Unrated photos have 0 stars.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RatingRule {
    AtLeast(Stars),
    AtMost(Stars),
    Equals(Stars),
    In(Vec<Stars>),
}

/// A photo without an ISO value matches none of these.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum IsoRule {
    AtLeast(i32),
    AtMost(i32),
    /// Both ends included.
    Between(i32, i32),
    In(Vec<i32>),
}

/// Days of camera wall-clock time. A photo without a capture time matches none of these.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CapturedRule {
    /// Both days included.
    Between(CaptureDay, CaptureDay),
    Days(Vec<CaptureDay>),
    LastDays(LastDays),
}

/// A number of days that ends with today, `1..=3650`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LastDays(u16);

impl LastDays {
    pub const MAX: u16 = 3650;

    /// `None` outside `1..=3650`.
    pub fn new(days: u16) -> Option<LastDays> {
        (1..=Self::MAX).contains(&days).then_some(LastDays(days))
    }

    pub fn get(self) -> u16 {
        self.0
    }

    /// Whether `captured` is one of these days; a day after `today` is not.
    fn includes(self, captured: DateTimeUtc, today: CaptureDay) -> bool {
        let span = i64::from(self.0).saturating_sub(1).saturating_mul(TICKS_PER_DAY);
        // The photo moved forward by the span reaches today.
        let shifted = captured.checked_add_ticks(span).unwrap_or(DateTimeUtc::MAX);
        CaptureDay::of(captured) <= today && CaptureDay::of(shifted) >= today
    }
}

/// The kind of one file, by its extension.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PhotoKind {
    Jpeg,
    Raw,
    Other,
}

impl PhotoKind {
    pub fn of(path: &str) -> PhotoKind {
        if extension_in(JPEG_EXTENSIONS, get_extension(path)) {
            PhotoKind::Jpeg
        } else if is_raw_path(path) {
            PhotoKind::Raw
        } else {
            PhotoKind::Other
        }
    }
}

/// The members of every collection, looked up without a scan per photo.
#[derive(Debug, Clone, Default)]
pub struct CollectionIndex {
    /// Name key to the path keys of its members.
    members: HashMap<String, HashSet<String>>,
}

impl CollectionIndex {
    pub fn new(collections: &[Collection]) -> CollectionIndex {
        let mut members: HashMap<String, HashSet<String>> = HashMap::new();
        for collection in collections {
            members
                .entry(ignore_case_key(&collection.name))
                .or_default()
                .extend(collection.members.iter().map(|member| ignore_case_key(member)));
        }
        CollectionIndex { members }
    }

    /// Whether any of `paths` is in the collection `name`; `false` when there is no such collection.
    pub fn contains(&self, name: &str, paths: &[&str]) -> bool {
        self.members
            .get(&ignore_case_key(name))
            .is_some_and(|members| paths.iter().any(|path| members.contains(&ignore_case_key(path))))
    }
}

/// What is known about one photo.
#[derive(Debug, Clone, Copy)]
pub struct PhotoFacts<'a> {
    /// The full paths of the photo: its file, or both images of a RAW+JPEG pair.
    pub members: &'a [&'a str],
    /// `None` = nothing read yet.
    pub meta: Option<&'a PhotoMeta>,
    /// `None` when `edits.json` is not loaded or cannot be read.
    pub edits: Option<&'a EditBook>,
    /// `None` when `collections.json` is not loaded or cannot be read.
    pub collections: Option<&'a CollectionIndex>,
}

/// What the rules of a query need in [`PhotoFacts`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Needs {
    pub exif: bool,
    pub xmp: bool,
    pub edits: bool,
    pub collections: bool,
}

/// Whether a live entry at one of `paths` changes the picture; `None` when that cannot be told: an entry this build
/// cannot read, or only a `gone` one that changes it. [`EditBook::find`] still applies a `gone` entry to its picture
/// when that was moved back, and only the file's content tells that from another picture at the path.
fn edited(book: &EditBook, paths: &[&str]) -> Option<bool> {
    let mut unknown = false;
    for entry in paths.iter().filter_map(|path| book.entry(path)) {
        if !entry.readable || (entry.gone && entry.changes_picture()) {
            unknown = true;
        } else if entry.changes_picture() {
            return Some(true);
        }
    }
    (!unknown).then_some(false)
}

/// The path with `\` separators, for comparing ignoring case.
fn folder_key(path: &str) -> String {
    ignore_case_key(path).replace('/', "\\")
}

fn any_text(selected: &[String], value: Option<&str>) -> bool {
    value.is_some_and(|value| selected.iter().any(|text| eq_ignore_case(text, value)))
}

impl Rule {
    /// `None` when a value the rule needs is not known.
    fn test(&self, facts: &PhotoFacts<'_>, today: CaptureDay) -> Option<bool> {
        // Outer `None`: not read yet. Inner `None`: the photo has no EXIF.
        let exif = || facts.meta.and_then(|meta| meta.exif.ready()).map(Option::as_ref);
        let xmp = || facts.meta.and_then(|meta| meta.xmp.ready());
        let members = facts.members;
        match self {
            Rule::Rating(rule) => xmp().map(|xmp| match rule {
                RatingRule::AtLeast(stars) => xmp.rating >= *stars,
                RatingRule::AtMost(stars) => xmp.rating <= *stars,
                RatingRule::Equals(stars) => xmp.rating == *stars,
                RatingRule::In(stars) => stars.contains(&xmp.rating),
            }),
            Rule::Flag(flags) => xmp().map(|xmp| flags.contains(&xmp.flag)),
            Rule::Label(labels) => xmp().map(|xmp| {
                labels.iter().any(|selected| match (selected, &xmp.label) {
                    (None, None) => true,
                    (Some(a), Some(b)) => eq_ignore_case(a, b),
                    _ => false,
                })
            }),
            Rule::Keyword(words) => xmp().map(|xmp| {
                words.iter().any(|selected| match selected {
                    None => xmp.keywords.is_empty(),
                    Some(word) => xmp.keywords.iter().any(|other| eq_ignore_case(word, other)),
                })
            }),
            Rule::Camera(cameras) => exif().map(|exif| any_text(cameras, exif.and_then(|e| e.camera.as_deref()))),
            Rule::Lens(lenses) => exif().map(|exif| any_text(lenses, exif.and_then(|e| e.lens.as_deref()))),
            Rule::Iso(rule) => exif().map(|exif| {
                exif.and_then(|e| e.iso).is_some_and(|iso| match rule {
                    IsoRule::AtLeast(low) => iso >= *low,
                    IsoRule::AtMost(high) => iso <= *high,
                    IsoRule::Between(low, high) => (*low..=*high).contains(&iso),
                    IsoRule::In(isos) => isos.contains(&iso),
                })
            }),
            Rule::Captured(rule) => exif().map(|exif| {
                exif.and_then(|e| e.captured).is_some_and(|at| match rule {
                    CapturedRule::Between(first, last) => (*first..=*last).contains(&CaptureDay::of(at)),
                    CapturedRule::Days(days) => days.contains(&CaptureDay::of(at)),
                    CapturedRule::LastDays(days) => days.includes(at, today),
                })
            }),
            Rule::MissingExif => exif().map(|exif| exif.is_none()),
            Rule::NameContains(part) => {
                let part = ignore_case_key(part);
                Some(
                    members
                        .iter()
                        .any(|path| ignore_case_key(get_file_name(path)).contains(&part)),
                )
            }
            Rule::Text(field, part) => xmp().and_then(|xmp| xmp.texts.contains(*field, part)),
            Rule::FolderUnder(folder) => {
                let folder = folder_key(folder);
                let folder = folder.trim_end_matches('\\');
                let prefix = format!("{folder}\\");
                // An empty folder is not "everything".
                Some(!folder.is_empty() && members.iter().any(|path| folder_key(path).starts_with(&prefix)))
            }
            Rule::Kind(kind) => Some(members.iter().any(|path| PhotoKind::of(path) == *kind)),
            Rule::Edited(wanted) => facts
                .edits
                .and_then(|book| edited(book, members))
                .map(|found| found == *wanted),
            Rule::Collection(name) => facts.collections.map(|index| index.contains(name, members)),
        }
    }
}

impl Query {
    /// The query that decides every photo like `filter` does. Several name parts cannot be said in one query (they are
    /// alternatives): only a single one is taken over, and the caller refuses more.
    pub fn from_filter(filter: &Filter) -> Query {
        let mut rules = Vec::new();
        if !filter.cameras.is_empty() {
            rules.push(Rule::Camera(filter.cameras.clone()));
        }
        if !filter.lenses.is_empty() {
            rules.push(Rule::Lens(filter.lenses.clone()));
        }
        if !filter.isos.is_empty() {
            rules.push(Rule::Iso(IsoRule::In(filter.isos.clone())));
        }
        if !filter.days.is_empty() {
            rules.push(Rule::Captured(CapturedRule::Days(filter.days.clone())));
        }
        if filter.missing_exif {
            rules.push(Rule::MissingExif);
        }
        if !filter.ratings.is_empty() {
            rules.push(Rule::Rating(RatingRule::In(filter.ratings.clone())));
        }
        if !filter.flags.is_empty() {
            rules.push(Rule::Flag(filter.flags.clone()));
        }
        if !filter.labels.is_empty() {
            rules.push(Rule::Label(filter.labels.clone()));
        }
        if !filter.keywords.is_empty() {
            rules.push(Rule::Keyword(filter.keywords.clone()));
        }
        if let [part] = filter.names.as_slice() {
            rules.push(Rule::NameContains(part.clone()));
        }
        Query {
            match_mode: MatchMode::All,
            rules,
        }
    }

    /// `today` is the local calendar day, which [`CapturedRule::LastDays`] ends with. A rule that already decides the
    /// result does so without waiting for the pending ones.
    pub fn matches(&self, facts: &PhotoFacts<'_>, today: CaptureDay) -> MatchState {
        // The outcome of one rule that decides the whole query.
        let deciding = self.match_mode == MatchMode::Any;
        let mut pending = false;
        for rule in &self.rules {
            match rule.test(facts, today) {
                None => pending = true,
                Some(found) if found == deciding => return state(deciding),
                Some(_) => {}
            }
        }
        if pending { MatchState::Pending } else { state(!deciding) }
    }

    /// Whether a rule searches the texts, which an older index does not hold.
    pub fn searches_texts(&self) -> bool {
        self.rules.iter().any(|rule| matches!(rule, Rule::Text(..)))
    }

    pub fn needs(&self) -> Needs {
        let mut needs = Needs::default();
        for rule in &self.rules {
            match rule {
                Rule::Camera(_) | Rule::Lens(_) | Rule::Iso(_) | Rule::Captured(_) | Rule::MissingExif => {
                    needs.exif = true;
                }
                Rule::Rating(_) | Rule::Flag(_) | Rule::Label(_) | Rule::Keyword(_) | Rule::Text(..) => {
                    needs.xmp = true;
                }
                Rule::Edited(_) => needs.edits = true,
                Rule::Collection(_) => needs.collections = true,
                Rule::NameContains(_) | Rule::FolderUnder(_) | Rule::Kind(_) => {}
            }
        }
        needs
    }
}

fn state(matched: bool) -> MatchState {
    if matched {
        MatchState::Match
    } else {
        MatchState::NoMatch
    }
}
