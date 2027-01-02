//! Rust-only, no C# counterpart: the saved filters of the view model and the small rule editor. The store is
//! `pr_core::library::searches`; nothing here touches it on the UI thread.
//!
//! - One job at a time, in order. The list is read when the panel is first shown for a folder load, and again after
//!   every write.
//! - A saved filter is one more condition of the view (`library`), never a part of `Filter`. Only photos it surely
//!   matches are shown: a value that cannot be read hides the photo.
//! - A filter over other folders or the whole library runs over the folder index (`library_roots`) and shows its
//!   result as a list, when a library is connected.
//! - A filter this build cannot evaluate here (made by a newer version, the "edited" rule over the open folder, other
//!   folders without a library) is listed and never run.
//! - A window close waits until nothing is left to write.

use std::borrow::Cow;
use std::cell::RefCell;
use std::collections::VecDeque;
use std::sync::Arc;

use pr_core::abstractions::UiAction;
use pr_core::catalog::types::CatalogEntry;
use pr_core::library::collections::QUICK_COLLECTION;
use pr_core::library::json_store::StoreError;
use pr_core::library::meta::{CaptureDay, FlagValue, PhotoMeta, Stars, TextSearch};
use pr_core::library::query::{
    CapturedRule, CollectionIndex, IsoRule, LastDays, MatchMode, PhotoFacts, PhotoKind, Query, RatingRule, Rule,
};
use pr_core::library::searches::{
    MAX_RULES, MAX_VALUES, RenameOutcome, SaveOutcome, SavedSearch, Scope, SearchEntry, SearchStore, search_name,
};
use pr_core::library::view::{MatchState, SortSpec};
use pr_core::text::eq_ignore_case;
use pr_core::time::DateTimeUtc;

use super::collections::is_quick_name;
use super::library_roots::FoundView;
use super::list_view::ListOf;
use super::state::{ChangeSet, MainEvent, MainViewModel};
use crate::coordinators::zoom_detail::catch_job;
use crate::localization::search_texts::{self, SearchText};
use crate::workspace::panels::PanelKind;

/// The stars, ISO and days of a new rule.
const NEW_STARS: i64 = 3;
const NEW_ISO: i32 = 800;
const NEW_LAST_DAYS: u16 = 30;
/// Photo and filter pairs the counts of the list may cost; the filters after that show no count.
const COUNT_BUDGET: usize = 200_000;

/// The saved filter the view shows.
#[derive(Debug, Clone)]
pub(super) struct ActiveSearch {
    pub(super) name: String,
    pub(super) query: Query,
}

/// What the rule editor offers to add.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RuleField {
    Rating,
    Flag,
    Label,
    Keyword,
    Title,
    Caption,
    Creator,
    Camera,
    Lens,
    Iso,
    Captured,
    MissingExif,
    Name,
    Folder,
    Kind,
    Collection,
}

impl RuleField {
    pub const ALL: [RuleField; 16] = [
        Self::Rating,
        Self::Flag,
        Self::Label,
        Self::Keyword,
        Self::Title,
        Self::Caption,
        Self::Creator,
        Self::Camera,
        Self::Lens,
        Self::Iso,
        Self::Captured,
        Self::MissingExif,
        Self::Name,
        Self::Folder,
        Self::Kind,
        Self::Collection,
    ];

    /// The field of `rule`; `None` for a rule the editor does not have.
    pub fn of(rule: &Rule) -> Option<RuleField> {
        Some(match rule {
            Rule::Rating(_) => Self::Rating,
            Rule::Flag(_) => Self::Flag,
            Rule::Label(_) => Self::Label,
            Rule::Keyword(_) => Self::Keyword,
            Rule::Camera(_) => Self::Camera,
            Rule::Lens(_) => Self::Lens,
            Rule::Iso(_) => Self::Iso,
            Rule::Captured(_) => Self::Captured,
            Rule::MissingExif => Self::MissingExif,
            Rule::NameContains(_) => Self::Name,
            Rule::Text(TextSearch::Title, _) => Self::Title,
            Rule::Text(TextSearch::Caption, _) => Self::Caption,
            Rule::Text(TextSearch::Creator, _) => Self::Creator,
            Rule::FolderUnder(_) => Self::Folder,
            Rule::Kind(_) => Self::Kind,
            Rule::Collection(_) => Self::Collection,
            Rule::Edited(_) => return None,
        })
    }
}

/// A click in the saved filters panel.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SearchAction {
    /// `None` leaves the shown filter.
    Show(Option<String>),
    SaveCurrent,
    Rename(String),
    Delete(String),
    Edit(String),
    New,
    ToggleMatch,
    /// Opens or closes the list of fields.
    ChooseField,
    Add(RuleField),
    NextOperator(usize),
    ChangeValue(usize),
    Remove(usize),
    SaveDraft,
    CancelDraft,
    /// Runs the search of the result list on screen once more.
    RunAgain,
    /// From the result list back to the folder.
    LeaveList,
    /// The open folder, the whole library, then chosen folders of it.
    CycleScope,
    AddScopeFolder,
    RemoveScopeFolder(usize),
}

/// One saved filter of the list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SearchRow {
    pub name: String,
    pub shown: bool,
    /// Made by a newer version: it can only be renamed and deleted.
    pub newer: bool,
    /// Can be applied and edited here.
    pub runnable: bool,
    /// A collection rule names a collection that is not there any more.
    pub missing_collection: bool,
    /// Photos of the folder it matches; `None` while a value it needs is not in memory.
    pub count: Option<usize>,
}

/// The rule editor as it is now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DraftView {
    /// The saved filter being changed; `None` for a new one.
    pub name: Option<String>,
    pub match_mode: MatchMode,
    pub rules: Vec<Rule>,
    /// The list of fields is open.
    pub choosing: bool,
    /// Where the filter looks; `None` without a library.
    pub scope: Option<Scope>,
}

/// The result list on screen, under its filter.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FoundRow {
    pub view: FoundView,
    /// Photos of the list that do not match any more; they stay until the search runs again.
    pub changed: usize,
}

/// What the panel shows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SearchesView {
    pub folder_epoch: i64,
    pub rows: Vec<SearchRow>,
    /// The file of saved filters cannot be read.
    pub unreadable: bool,
    /// Something is filtered that can be saved.
    pub can_save: bool,
    pub draft: Option<DraftView>,
    /// `Some` while the result list of a search over the library is on screen.
    pub found: Option<FoundRow>,
}

struct Draft {
    original: Option<SavedSearch>,
    match_mode: MatchMode,
    rules: Vec<Rule>,
    choosing: bool,
    scope: Scope,
}

#[derive(Debug, Clone)]
enum SearchJob {
    Load,
    Save {
        search: SavedSearch,
        /// Boxed to keep the job small.
        replacing: Option<Box<SavedSearch>>,
        /// The editor closes when it is stored.
        from_draft: bool,
    },
    Rename {
        from: String,
        to: String,
    },
    Delete {
        name: String,
    },
    FollowCollection {
        from: String,
        to: String,
    },
}

/// What a finished job did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SearchDone {
    Nothing,
    Saved(SaveOutcome),
    Renamed(RenameOutcome),
}

/// Rust-only: what a saved filter job reports.
#[derive(Debug)]
pub enum SearchesEvent {
    /// The running job is over. `list` is the file as it is now, when it could be read.
    Done {
        outcome: Result<SearchDone, String>,
        list: Option<Vec<SearchEntry>>,
    },
}

/// The saved filters of one window.
#[derive(Default)]
pub(super) struct SearchesState {
    store: Option<Arc<SearchStore>>,
    list: Vec<SearchEntry>,
    unreadable: bool,
    queue: VecDeque<SearchJob>,
    running: Option<SearchJob>,
    /// The folder load the list was asked for.
    asked: Option<i64>,
    draft: Option<Draft>,
    /// Window-close waiters kept until the writes are done.
    idle_waiters: RefCell<Vec<UiAction>>,
}

impl SearchesState {
    pub(super) fn idle(&self) -> bool {
        self.running.is_none() && self.queue.is_empty()
    }

    fn writing(&self) -> bool {
        self.running
            .iter()
            .chain(&self.queue)
            .any(|job| !matches!(job, SearchJob::Load))
    }

    fn entry(&self, name: &str) -> Option<&SearchEntry> {
        self.list.iter().find(|entry| eq_ignore_case(entry.name(), name))
    }
}

/// Whether this build can apply `search` to the open folder.
fn runs_on_view(search: &SavedSearch) -> bool {
    search.scope == Scope::View && !search.query.needs().edits
}

/// Whether `query` matches `entry`, by the values in memory.
pub(super) fn match_entry(
    query: &Query,
    entry: &CatalogEntry,
    meta: Option<&PhotoMeta>,
    collections: Option<&CollectionIndex>,
    today: CaptureDay,
) -> MatchState {
    let members: Vec<&str> = match entry.capture_group.as_ref() {
        Some(group) => group.image_paths().iter().map(String::as_str).collect(),
        None => vec![entry.path()],
    };
    let facts = PhotoFacts {
        members: &members,
        meta,
        edits: None,
        collections,
    };
    query.matches(&facts, today)
}

fn run(store: &SearchStore, job: &SearchJob) -> (Result<SearchDone, String>, Option<Vec<SearchEntry>>) {
    let outcome: Result<SearchDone, StoreError> = match job {
        SearchJob::Load => Ok(SearchDone::Nothing),
        SearchJob::Save { search, replacing, .. } => store.save_as(search, replacing.as_deref()).map(SearchDone::Saved),
        SearchJob::Rename { from, to } => store.rename(from, to).map(SearchDone::Renamed),
        SearchJob::Delete { name } => store.delete(name).map(|_| SearchDone::Nothing),
        SearchJob::FollowCollection { from, to } => store.rename_collection(from, to).map(|_| SearchDone::Nothing),
    };
    match store.load() {
        Err(error) if matches!(job, SearchJob::Load) => (Err(error.to_string()), None),
        list => (outcome.map_err(|error| error.to_string()), list.ok()),
    }
}

/// The comma separated parts of `typed`, `1..=MAX_VALUES` of them.
fn parts(typed: &str) -> Option<Vec<&str>> {
    let parts: Vec<&str> = typed
        .split(',')
        .map(str::trim)
        .filter(|part| !part.is_empty())
        .collect();
    (1..=MAX_VALUES).contains(&parts.len()).then_some(parts)
}

fn parse_stars(text: &str) -> Option<Stars> {
    let number: u8 = text.trim().parse().ok()?;
    (number <= Stars::MAX.value()).then(|| Stars::from_value(i64::from(number)))
}

fn parse_iso(text: &str) -> Option<i32> {
    text.trim().parse().ok().filter(|iso| *iso >= 0)
}

/// `yyyy-MM-dd` and nothing else.
fn parse_day(text: &str) -> Option<CaptureDay> {
    let text = text.trim();
    if text.len() != 10 {
        return None;
    }
    DateTimeUtc::parse_json(text).map(|(at, _)| CaptureDay::of(at))
}

/// Texts of which one must match; empty means "without one". The box cannot show "without one" next to names, so a
/// rule that has both keeps it until the box is emptied.
fn optional_texts(typed: &str, old: &[Option<String>]) -> Option<Vec<Option<String>>> {
    if typed.trim().is_empty() {
        return Some(vec![None]);
    }
    let mut values: Vec<Option<String>> = parts(typed)?.into_iter().map(|part| Some(part.to_owned())).collect();
    if old.iter().any(Option::is_none) && old.iter().any(Option::is_some) {
        values.insert(0, None);
    }
    (values.len() <= MAX_VALUES).then_some(values)
}

fn texts(typed: &str) -> Option<Vec<String>> {
    Some(parts(typed)?.into_iter().map(str::to_owned).collect())
}

fn single_text(typed: &str) -> Option<String> {
    let text = typed.trim();
    (!text.is_empty()).then(|| text.to_owned())
}

/// `rule` with the value `typed`, keeping its operator; `None` when the text is no such value.
fn with_value(rule: &Rule, typed: &str) -> Option<Rule> {
    Some(match rule {
        Rule::Rating(rule) => Rule::Rating(match rule {
            RatingRule::AtLeast(_) => RatingRule::AtLeast(parse_stars(typed)?),
            RatingRule::AtMost(_) => RatingRule::AtMost(parse_stars(typed)?),
            RatingRule::Equals(_) => RatingRule::Equals(parse_stars(typed)?),
            RatingRule::In(_) => RatingRule::In(parts(typed)?.into_iter().map(parse_stars).collect::<Option<_>>()?),
        }),
        Rule::Label(old) => Rule::Label(optional_texts(typed, old)?),
        Rule::Keyword(old) => Rule::Keyword(optional_texts(typed, old)?),
        Rule::Camera(_) => Rule::Camera(texts(typed)?),
        Rule::Lens(_) => Rule::Lens(texts(typed)?),
        Rule::Iso(rule) => Rule::Iso(match rule {
            IsoRule::AtLeast(_) => IsoRule::AtLeast(parse_iso(typed)?),
            IsoRule::AtMost(_) => IsoRule::AtMost(parse_iso(typed)?),
            IsoRule::Between(..) => match parts(typed)?.as_slice() {
                [low, high] => IsoRule::Between(parse_iso(low)?, parse_iso(high)?),
                _ => return None,
            },
            IsoRule::In(_) => IsoRule::In(parts(typed)?.into_iter().map(parse_iso).collect::<Option<_>>()?),
        }),
        Rule::Captured(rule) => Rule::Captured(match rule {
            CapturedRule::Between(..) => match parts(typed)?.as_slice() {
                [first, last] => CapturedRule::Between(parse_day(first)?, parse_day(last)?),
                _ => return None,
            },
            CapturedRule::Days(_) => {
                CapturedRule::Days(parts(typed)?.into_iter().map(parse_day).collect::<Option<_>>()?)
            }
            CapturedRule::LastDays(_) => CapturedRule::LastDays(LastDays::new(typed.trim().parse().ok()?)?),
        }),
        Rule::NameContains(_) => Rule::NameContains(single_text(typed)?),
        Rule::Text(field, _) => Rule::Text(*field, single_text(typed)?),
        Rule::FolderUnder(_) => Rule::FolderUnder(single_text(typed)?),
        Rule::Collection(_) => {
            let name = single_text(typed)?;
            Rule::Collection(if is_quick_name(&name) {
                QUICK_COLLECTION.to_owned()
            } else {
                name
            })
        }
        Rule::Flag(_) | Rule::Kind(_) | Rule::Edited(_) | Rule::MissingExif => return None,
    })
}

/// The rule after a click on its value, for the values that are picked and not typed.
fn next_choice(rule: &Rule) -> Option<Rule> {
    Some(match rule {
        Rule::Flag(flags) => {
            let at = flags
                .first()
                .and_then(|flag| FlagValue::ALL.iter().position(|other| other == flag));
            let next = at.map_or(0, |at| (at + 1) % FlagValue::ALL.len());
            Rule::Flag(vec![*FlagValue::ALL.get(next)?])
        }
        Rule::Kind(kind) => Rule::Kind(match kind {
            PhotoKind::Jpeg => PhotoKind::Raw,
            PhotoKind::Raw => PhotoKind::Other,
            PhotoKind::Other => PhotoKind::Jpeg,
        }),
        _ => return None,
    })
}

/// The rule with its next operator; `None` for a field with only one.
fn next_operator(rule: &Rule, today: CaptureDay) -> Option<Rule> {
    Some(match rule {
        Rule::Rating(rule) => Rule::Rating(match rule {
            RatingRule::AtLeast(stars) => RatingRule::AtMost(*stars),
            RatingRule::AtMost(stars) => RatingRule::Equals(*stars),
            RatingRule::Equals(stars) => RatingRule::In(vec![*stars]),
            RatingRule::In(stars) => RatingRule::AtLeast(stars.first().copied().unwrap_or_default()),
        }),
        Rule::Iso(rule) => Rule::Iso(match rule {
            IsoRule::AtLeast(iso) => IsoRule::AtMost(*iso),
            IsoRule::AtMost(iso) => IsoRule::Between(*iso, *iso),
            IsoRule::Between(low, _) => IsoRule::In(vec![*low]),
            IsoRule::In(isos) => IsoRule::AtLeast(isos.first().copied().unwrap_or(NEW_ISO)),
        }),
        Rule::Captured(rule) => Rule::Captured(match rule {
            CapturedRule::LastDays(_) => CapturedRule::Between(today, today),
            CapturedRule::Between(first, last) if first == last => CapturedRule::Days(vec![*first]),
            CapturedRule::Between(first, last) => CapturedRule::Days(vec![*first, *last]),
            CapturedRule::Days(_) => CapturedRule::LastDays(LastDays::new(NEW_LAST_DAYS)?),
        }),
        _ => return None,
    })
}

/// A new rule of `field` and whether its value has to be asked for.
fn new_rule(field: RuleField) -> Option<(Rule, bool)> {
    Some(match field {
        RuleField::Rating => (Rule::Rating(RatingRule::AtLeast(Stars::from_value(NEW_STARS))), false),
        RuleField::Flag => (Rule::Flag(vec![FlagValue::Pick]), false),
        RuleField::Label => (Rule::Label(vec![None]), true),
        RuleField::Keyword => (Rule::Keyword(vec![None]), true),
        RuleField::Camera => (Rule::Camera(Vec::new()), true),
        RuleField::Lens => (Rule::Lens(Vec::new()), true),
        RuleField::Iso => (Rule::Iso(IsoRule::AtLeast(NEW_ISO)), false),
        RuleField::Captured => (
            Rule::Captured(CapturedRule::LastDays(LastDays::new(NEW_LAST_DAYS)?)),
            false,
        ),
        RuleField::MissingExif => (Rule::MissingExif, false),
        RuleField::Name => (Rule::NameContains(String::new()), true),
        RuleField::Title => (Rule::Text(TextSearch::Title, String::new()), true),
        RuleField::Caption => (Rule::Text(TextSearch::Caption, String::new()), true),
        RuleField::Creator => (Rule::Text(TextSearch::Creator, String::new()), true),
        RuleField::Folder => (Rule::FolderUnder(String::new()), true),
        RuleField::Kind => (Rule::Kind(PhotoKind::Raw), false),
        RuleField::Collection => (Rule::Collection(String::new()), true),
    })
}

impl MainViewModel {
    /// Connect the store of saved filters. Once, before the first key.
    pub fn set_search_store(&mut self, store: Arc<SearchStore>) {
        self.searches.store = Some(store);
    }

    /// Whether `search` can be run: on the open folder, or over the library when one is connected.
    fn can_run(&self, search: &SavedSearch) -> bool {
        runs_on_view(search) || (search.scope != Scope::View && self.library_connected())
    }

    /// Reads the list once for every folder load, for the open panel and in the workspace's Library also for the
    /// closed one: whether there is a header depends on the list, as a filter over the library needs no open folder.
    pub(crate) fn want_saved_searches(&mut self, visible: bool) {
        if !visible && !(self.workspace_layout_on() && !self.is_edit_mode()) {
            return;
        }
        // The scope of a filter is checked against the library folders.
        if self.searches.store.is_some() {
            self.want_library_roots();
        }
        if self.searches.store.is_some() && self.searches.asked != Some(self.folder_load_epoch) {
            self.searches.asked = Some(self.folder_load_epoch);
            self.queue_search_job(SearchJob::Load);
        }
    }

    pub(super) fn today(&self) -> CaptureDay {
        CaptureDay::of(self.format.to_local_time(DateTimeUtc::now()))
    }

    /// What the panel shows; `None` without a store, a metadata index or a folder. Reads no file.
    pub fn saved_searches_view(&self) -> Option<SearchesView> {
        self.searches.store.as_ref()?;
        // A filter over the library needs no open photo.
        let smart = self.library_connected()
            && self
                .searches
                .list
                .iter()
                .any(|entry| matches!(entry, SearchEntry::Ready(search) if search.scope != Scope::View));
        let nothing_open = !self.has_images() && self.library_search().is_none() && !self.is_list_view();
        if !self.library.has_index() || (nothing_open && !smart) {
            return None;
        }
        let queries: Vec<Option<&Query>> = self
            .searches
            .list
            .iter()
            .map(|entry| match entry {
                SearchEntry::Ready(search) if runs_on_view(search) => Some(&search.query),
                _ => None,
            })
            .collect();
        let needs_collections = queries.iter().flatten().any(|query| query.needs().collections);
        let collections = needs_collections.then(|| self.collections.index()).flatten();
        // One list for the counts of the rows and of the result list; none when nothing is counted.
        let counted = queries.iter().any(Option::is_some) || self.found_view().is_some();
        let photos = counted.then(|| self.counted_photos()).flatten().unwrap_or_default();
        let counts = self.count_matches(&photos, &queries, collections.as_ref(), COUNT_BUDGET);
        let shown = self.library_search();
        let found_name = self.found_search_name();
        let rows = self
            .searches
            .list
            .iter()
            .zip(counts)
            .map(|(entry, count)| {
                let (newer, runnable, missing_collection) = match entry {
                    SearchEntry::Ready(search) => (false, self.can_run(search), self.misses_collection(&search.query)),
                    SearchEntry::Newer { .. } => (true, false, false),
                };
                SearchRow {
                    name: entry.name().to_owned(),
                    shown: shown
                        .into_iter()
                        .chain(found_name)
                        .any(|shown| eq_ignore_case(shown, entry.name())),
                    newer,
                    runnable,
                    missing_collection,
                    count,
                }
            })
            .collect();
        Some(SearchesView {
            folder_epoch: self.folder_load_epoch,
            rows,
            unreadable: self.searches.unreadable,
            can_save: self.current_query().is_some(),
            draft: self.searches.draft.as_ref().map(|draft| DraftView {
                name: draft.original.as_ref().map(|original| original.name.clone()),
                match_mode: draft.match_mode,
                rules: draft.rules.clone(),
                choosing: draft.choosing,
                scope: self.library_connected().then(|| draft.scope.clone()),
            }),
            found: self.found_view().map(|view| FoundRow {
                view: view.clone(),
                changed: self.found_changed(&photos),
            }),
        })
    }

    /// Photos of the result list that its filter does not match any more, by the values in memory.
    fn found_changed(&self, photos: &[(&CatalogEntry, Cow<'_, PhotoMeta>)]) -> usize {
        let Some(SearchEntry::Ready(search)) = self.found_search_name().and_then(|name| self.searches.entry(name))
        else {
            return 0;
        };
        let needs = search.query.needs();
        if needs.edits {
            return 0;
        }
        let collections = needs.collections.then(|| self.collections.index()).flatten();
        let matched = self.count_matches(photos, &[Some(&search.query)], collections.as_ref(), COUNT_BUDGET);
        let total = photos.len();
        matched
            .first()
            .copied()
            .flatten()
            .map_or(0, |matched| total.saturating_sub(matched))
    }

    fn misses_collection(&self, query: &Query) -> bool {
        query.rules.iter().any(|rule| match rule {
            Rule::Collection(name) => !is_quick_name(name) && self.collections.known(name) == Some(false),
            _ => false,
        })
    }

    /// What the view filters by now, as one query; `None` when nothing is filtered or one query cannot say it.
    fn current_query(&self) -> Option<Query> {
        let (filter, _) = self.library_view()?;
        // Several names are alternatives: one query cannot say it.
        if filter.names.len() > 1 {
            return None;
        }
        let mut query = Query::from_filter(filter);
        if let Some(name) = self.library_collection() {
            query.rules.push(Rule::Collection(name.to_owned()));
        }
        if let Some(search) = self.active_search() {
            if query.rules.is_empty() {
                return Some(search.query.clone());
            }
            // "Any of these, and also the filter" needs a second level.
            if search.query.match_mode == MatchMode::Any && search.query.rules.len() > 1 {
                return None;
            }
            query.rules.extend(search.query.rules.iter().cloned());
        }
        (!query.rules.is_empty()).then_some(query)
    }

    /// Shows the photos of the saved filter `name` (`None`: leaves the shown one). Nothing happens for a filter this
    /// build cannot run.
    pub fn apply_saved_search(&mut self, name: Option<&str>) -> ChangeSet {
        let Some(name) = name else {
            if self.library_search().is_none() && self.search_list_asked() {
                return self.leave_list_view();
            }
            return self.show_search(None);
        };
        let Some(SearchEntry::Ready(search)) = self.searches.entry(name) else {
            return ChangeSet::default();
        };
        if !self.can_run(search) {
            return ChangeSet::default();
        }
        if search.scope != Scope::View {
            let search = search.clone();
            return self.run_library_search(&search);
        }
        let active = ActiveSearch {
            name: search.name.clone(),
            query: search.query.clone(),
        };
        let sort: Option<SortSpec> = search.sort;
        self.show_search(Some((active, sort)))
    }

    /// The search of the shown list once more.
    pub(super) fn run_search_again(&mut self, name: &str) -> ChangeSet {
        if self.searches.entry(name).is_none() {
            return self.tell_search(SearchText::Gone);
        }
        self.apply_saved_search(Some(name))
    }

    /// A click in the panel built for `folder_epoch`: after another folder nothing happens.
    pub fn apply_search_action(&mut self, folder_epoch: i64, action: &SearchAction) -> ChangeSet {
        if folder_epoch != self.folder_load_epoch || self.is_closed || self.searches.store.is_none() {
            return ChangeSet::default();
        }
        match action {
            SearchAction::Show(name) => self.apply_saved_search(name.as_deref()),
            SearchAction::SaveCurrent => self.save_current_filter(),
            SearchAction::Rename(from) => {
                let Some(to) = self.ask_search_name(SearchText::RenameTitle, from) else {
                    return ChangeSet::default();
                };
                if to != *from {
                    self.queue_search_job(SearchJob::Rename { from: from.clone(), to });
                }
                ChangeSet::default()
            }
            SearchAction::Delete(name) => {
                let (title, question) = self.with_ctx(|ctx| {
                    let code = ctx.texts.code();
                    (
                        search_texts::text(code, SearchText::DeleteTitle),
                        search_texts::text(code, SearchText::DeleteQuestion { name }),
                    )
                });
                if self.dialog_service.show_confirmation(&title, &question) {
                    self.queue_search_job(SearchJob::Delete { name: name.clone() });
                }
                ChangeSet::default()
            }
            SearchAction::Edit(name) => {
                let Some(SearchEntry::Ready(search)) = self.searches.entry(name) else {
                    return ChangeSet::default();
                };
                if !self.can_run(search) {
                    return ChangeSet::default();
                }
                self.searches.draft = Some(Draft {
                    original: Some(search.clone()),
                    match_mode: search.query.match_mode,
                    rules: search.query.rules.clone(),
                    choosing: false,
                    scope: search.scope.clone(),
                });
                self.note_searches()
            }
            SearchAction::New => {
                self.searches.draft = Some(Draft {
                    original: None,
                    match_mode: MatchMode::All,
                    rules: Vec::new(),
                    choosing: true,
                    scope: Scope::View,
                });
                self.note_searches()
            }
            SearchAction::ToggleMatch => {
                if let Some(draft) = self.searches.draft.as_mut() {
                    draft.match_mode = match draft.match_mode {
                        MatchMode::All => MatchMode::Any,
                        MatchMode::Any => MatchMode::All,
                    };
                }
                self.note_searches()
            }
            SearchAction::ChooseField => {
                if let Some(draft) = self.searches.draft.as_mut() {
                    draft.choosing = !draft.choosing;
                }
                self.note_searches()
            }
            SearchAction::Add(field) => self.add_rule(*field),
            SearchAction::NextOperator(at) => {
                let today = self.today();
                if let Some(rule) = self.draft_rule(*at)
                    && let Some(next) = next_operator(rule, today)
                {
                    *rule = next;
                }
                self.note_searches()
            }
            SearchAction::ChangeValue(at) => self.change_value(*at),
            SearchAction::Remove(at) => {
                if let Some(draft) = self.searches.draft.as_mut()
                    && *at < draft.rules.len()
                {
                    draft.rules.remove(*at);
                }
                self.note_searches()
            }
            SearchAction::SaveDraft => self.save_draft(),
            SearchAction::CancelDraft => {
                self.searches.draft = None;
                self.note_searches()
            }
            SearchAction::RunAgain => self.run_list_again(),
            SearchAction::LeaveList => self.leave_list_view(),
            SearchAction::CycleScope => self.cycle_scope(),
            SearchAction::AddScopeFolder => self.add_scope_folder(),
            SearchAction::RemoveScopeFolder(at) => {
                if let Some(draft) = self.searches.draft.as_mut()
                    && let Scope::Folders(folders) = &mut draft.scope
                    && *at < folders.len()
                {
                    folders.remove(*at);
                    if folders.is_empty() {
                        draft.scope = Scope::View;
                    }
                }
                self.note_searches()
            }
        }
    }

    fn cycle_scope(&mut self) -> ChangeSet {
        let Some(draft) = self.searches.draft.as_mut() else {
            return ChangeSet::default();
        };
        let was_library = draft.scope == Scope::Library;
        draft.scope = if draft.scope == Scope::View {
            Scope::Library
        } else {
            Scope::View
        };
        // Chosen folders start with one; without one it stays the open folder.
        if was_library {
            self.add_scope_folder()
        } else {
            self.note_searches()
        }
    }

    /// Asks for a folder of the library and adds it to the folders of the draft.
    fn add_scope_folder(&mut self) -> ChangeSet {
        let mut result = self.note_searches();
        let Some(folder) = self.pick_library_folder() else {
            return result;
        };
        if !self.in_library(&folder) {
            result.merge(self.tell_search(SearchText::OutsideLibrary));
            return result;
        }
        if let Some(draft) = self.searches.draft.as_mut() {
            match &mut draft.scope {
                Scope::Folders(folders) => {
                    if folders.len() < MAX_VALUES && !folders.iter().any(|other| eq_ignore_case(other, &folder)) {
                        folders.push(folder);
                    }
                }
                Scope::View | Scope::Library => draft.scope = Scope::Folders(vec![folder]),
            }
        }
        result.merge(self.note_searches());
        result
    }

    fn draft_rule(&mut self, at: usize) -> Option<&mut Rule> {
        self.searches.draft.as_mut()?.rules.get_mut(at)
    }

    /// The typed value for `rule`; `None` when the box was cancelled or the text is no value (which is told).
    fn ask_value(&mut self, rule: &Rule, initial: &str) -> (ChangeSet, Option<Rule>) {
        let Some(field) = RuleField::of(rule) else {
            return (ChangeSet::default(), None);
        };
        let (title, label) = self.with_ctx(|ctx| {
            let code = ctx.texts.code();
            (search_texts::field(code, field), search_texts::value_prompt(code, rule))
        });
        let Some(typed) = self.dialog_service.prompt_text(&title, &label, initial) else {
            return (ChangeSet::default(), None);
        };
        match with_value(rule, &typed) {
            Some(rule) => (ChangeSet::default(), Some(rule)),
            None => (self.tell_search(SearchText::BadValue), None),
        }
    }

    fn add_rule(&mut self, field: RuleField) -> ChangeSet {
        let Some((mut rule, ask)) = new_rule(field) else {
            return ChangeSet::default();
        };
        if self
            .searches
            .draft
            .as_ref()
            .is_none_or(|draft| draft.rules.len() >= MAX_RULES)
        {
            return ChangeSet::default();
        }
        if ask {
            let (told, typed) = self.ask_value(&rule, "");
            let Some(typed) = typed else {
                return told;
            };
            rule = typed;
        }
        if let Some(draft) = self.searches.draft.as_mut() {
            draft.rules.push(rule);
            draft.choosing = false;
        }
        self.note_searches()
    }

    fn change_value(&mut self, at: usize) -> ChangeSet {
        let Some(rule) = self.draft_rule(at).cloned() else {
            return ChangeSet::default();
        };
        let next = match next_choice(&rule) {
            Some(next) => next,
            None => {
                let initial = search_texts::typed_value(&rule);
                let (told, typed) = self.ask_value(&rule, &initial);
                let Some(typed) = typed else {
                    return told;
                };
                typed
            }
        };
        if let Some(rule) = self.draft_rule(at) {
            *rule = next;
        }
        self.note_searches()
    }

    fn ask_search_name(&mut self, title: SearchText<'_>, initial: &str) -> Option<String> {
        let (title, label) = self.with_ctx(|ctx| {
            let code = ctx.texts.code();
            (
                search_texts::text(code, title),
                search_texts::text(code, SearchText::NameLabel),
            )
        });
        let typed = self.dialog_service.prompt_text(&title, &label, initial)?;
        let visible: String = typed.chars().filter(|c| !c.is_control()).collect();
        let name = search_name(&visible);
        if name.is_none() {
            self.tell_search(SearchText::BadName);
        }
        name
    }

    fn save_current_filter(&mut self) -> ChangeSet {
        let Some(query) = self.current_query() else {
            return ChangeSet::default();
        };
        let sort = self.library_view().and_then(|(_, sort)| sort);
        let Some(name) = self.ask_search_name(SearchText::SaveTitle, "") else {
            return ChangeSet::default();
        };
        self.queue_search_job(SearchJob::Save {
            search: SavedSearch {
                name,
                scope: Scope::View,
                query,
                sort,
            },
            replacing: None,
            from_draft: false,
        });
        ChangeSet::default()
    }

    fn save_draft(&mut self) -> ChangeSet {
        let Some(draft) = self.searches.draft.as_ref() else {
            return ChangeSet::default();
        };
        if draft.rules.is_empty() {
            return self.tell_search(SearchText::NoRules);
        }
        let query = Query {
            match_mode: draft.match_mode,
            rules: draft.rules.clone(),
        };
        let original = draft.original.clone();
        let scope = draft.scope.clone();
        // A folder may have been removed from the library since it was chosen.
        if let Scope::Folders(folders) = &scope
            && self.library_connected()
            && !folders.iter().all(|folder| self.in_library(folder))
        {
            return self.tell_search(SearchText::OutsideLibrary);
        }
        let search = match &original {
            Some(original) => SavedSearch {
                query,
                scope,
                ..original.clone()
            },
            None => {
                let sort = self.library_view().and_then(|(_, sort)| sort);
                let Some(name) = self.ask_search_name(SearchText::SaveTitle, "") else {
                    return ChangeSet::default();
                };
                SavedSearch {
                    name,
                    scope,
                    query,
                    sort,
                }
            }
        };
        self.queue_search_job(SearchJob::Save {
            search,
            replacing: original.map(Box::new),
            from_draft: true,
        });
        ChangeSet::default()
    }

    /// A collection was renamed: the saved filters that name it follow, and the open editor with them.
    pub(super) fn follow_collection_in_searches(&mut self, from: &str, to: &str) {
        if let Some(draft) = self.searches.draft.as_mut() {
            let original = draft.original.iter_mut().flat_map(|search| &mut search.query.rules);
            for rule in draft.rules.iter_mut().chain(original) {
                if let Rule::Collection(name) = rule
                    && eq_ignore_case(name, from)
                {
                    to.clone_into(name);
                }
            }
        }
        self.queue_search_job(SearchJob::FollowCollection {
            from: from.to_owned(),
            to: to.to_owned(),
        });
    }

    fn queue_search_job(&mut self, job: SearchJob) {
        if self.searches.store.is_none() {
            return;
        }
        self.searches.queue.push_back(job);
        self.start_search_job();
    }

    fn start_search_job(&mut self) {
        if self.searches.running.is_some() {
            return;
        }
        let Some(store) = self.searches.store.clone() else {
            return;
        };
        let Some(job) = self.searches.queue.pop_front() else {
            return;
        };
        self.searches.running = Some(job.clone());
        let inbox = self.inbox.clone();
        self.runner.run(
            "searches",
            Box::new(move || {
                let (outcome, list) = catch_job(|| run(&store, &job), |message| (Err(message), None));
                inbox.send(MainEvent::Searches(SearchesEvent::Done { outcome, list }));
            }),
        );
    }

    /// The file of saved filters was changed elsewhere in the app.
    pub(super) fn reload_saved_searches(&mut self) {
        self.queue_search_job(SearchJob::Load);
    }

    pub(super) fn note_searches(&mut self) -> ChangeSet {
        let mut result = self.note_panel_data(PanelKind::Searches);
        result.workspace &= self.workspace_layout_on();
        result
    }

    pub(super) fn tell_search(&mut self, sentence: SearchText<'_>) -> ChangeSet {
        let text = self.with_ctx(|ctx| search_texts::text(ctx.texts.code(), sentence));
        self.set_failure_status(&text)
    }

    pub(super) fn handle_searches_event(&mut self, event: SearchesEvent) -> ChangeSet {
        let SearchesEvent::Done { outcome, list } = event;
        let Some(job) = self.searches.running.take() else {
            return ChangeSet::default();
        };
        if let Some(list) = list {
            self.searches.list = list;
            self.searches.unreadable = false;
        }
        let mut result = self.note_searches();
        match outcome {
            Ok(done) => result.merge(self.search_done(job, done)),
            Err(detail) if matches!(job, SearchJob::Load) => {
                self.searches.list.clear();
                self.searches.unreadable = true;
                self.log
                    .error(&format!("Saved filters could not be read: {detail}"), None);
            }
            Err(detail) => {
                let shown = self.store_detail(&detail, "searches.json");
                let text =
                    self.with_ctx(|ctx| search_texts::text(ctx.texts.code(), SearchText::NotSaved { detail: &shown }));
                self.log.error(&format!("{text} [{detail}]"), None);
                if self.close_deferred.get() {
                    self.close_failures.push(text.clone());
                }
                result.merge(self.set_failure_status(&text));
            }
        }
        self.start_search_job();
        // Before anything can release a waiter: a waiting close must not run under the dialog.
        self.show_close_failures();
        self.release_search_waiters();
        result
    }

    fn search_done(&mut self, job: SearchJob, done: SearchDone) -> ChangeSet {
        match (job, done) {
            (
                SearchJob::Save { search, from_draft, .. },
                SearchDone::Saved(SaveOutcome::Saved | SaveOutcome::Unchanged),
            ) => {
                if from_draft {
                    self.searches.draft = None;
                }
                let mut result = self.note_searches();
                // A search that still runs looks for the old definition: its result must not arrive.
                let running = self.search_is_running(&search.name);
                if running {
                    result.merge(self.cancel_library_search());
                }
                if running
                    || self
                        .library_search()
                        .is_some_and(|shown| eq_ignore_case(shown, &search.name))
                    || self.list_is_of(ListOf::Search, &search.name)
                {
                    result.merge(self.apply_saved_search(Some(&search.name)));
                }
                result
            }
            (SearchJob::Save { search, from_draft, .. }, SearchDone::Saved(SaveOutcome::NameTaken(old))) => {
                let (title, question) = self.with_ctx(|ctx| {
                    let code = ctx.texts.code();
                    (
                        search_texts::text(code, SearchText::ReplaceTitle),
                        search_texts::text(code, SearchText::ReplaceQuestion { name: &old.name }),
                    )
                });
                if self.dialog_service.show_confirmation(&title, &question) {
                    self.queue_search_job(SearchJob::Save {
                        search,
                        replacing: Some(Box::new(old)),
                        from_draft,
                    });
                }
                ChangeSet::default()
            }
            (_, SearchDone::Saved(SaveOutcome::HeldByNewer)) => self.tell_search(SearchText::HeldByNewer),
            (_, SearchDone::Saved(SaveOutcome::Full)) => self.tell_search(SearchText::Full),
            (_, SearchDone::Saved(SaveOutcome::Invalid(_))) => self.tell_search(SearchText::BadValue),
            (SearchJob::Rename { from, to }, SearchDone::Renamed(RenameOutcome::Renamed)) => {
                self.library.rename_shown_search(&from, &to);
                self.rename_running_search(&from, &to);
                let mut result = self.follow_list_rename(ListOf::Search, &from, &to);
                if let Some(original) = self.searches.draft.as_mut().and_then(|draft| draft.original.as_mut())
                    && eq_ignore_case(&original.name, &from)
                {
                    original.name = to;
                }
                result.merge(self.note_searches());
                result
            }
            (_, SearchDone::Renamed(RenameOutcome::NameTaken)) => self.tell_search(SearchText::NameTaken),
            (_, SearchDone::Renamed(RenameOutcome::NotFound)) => self.tell_search(SearchText::Gone),
            (SearchJob::Delete { name }, _) => {
                let mut result = self.cancel_search_named(&name);
                if self.library_search().is_some_and(|shown| eq_ignore_case(shown, &name)) {
                    result.merge(self.apply_saved_search(None));
                } else if self.list_is_of(ListOf::Search, &name) {
                    result.merge(self.leave_list_view());
                }
                result
            }
            _ => ChangeSet::default(),
        }
    }

    /// A change of the saved filters is not written yet.
    pub(super) fn searches_outstanding(&self) -> bool {
        self.searches.writing()
    }

    /// Keeps a window-close waiter until the writes are done.
    pub(super) fn hold_for_searches(&self, waiter: UiAction) {
        self.searches.idle_waiters.borrow_mut().push(waiter);
    }

    fn release_search_waiters(&mut self) {
        if self.searches_outstanding() {
            return;
        }
        let waiters = std::mem::take(&mut *self.searches.idle_waiters.borrow_mut());
        for waiter in waiters {
            self.when_file_action_idle(waiter);
        }
    }
}
