//! Rust-only: which photos of the open folder are visible, and in which order.
//!
//! * Groups (camera, lens, ISO, day, missing EXIF, rating, flag, label, keyword) combine with AND; the values selected
//!   inside one group combine with OR. An empty group is off.
//! * A photo whose needed metadata is not read yet is "pending", not "no match". A group that already fails decides
//!   the result without waiting.
//! * Sorting: a missing value (also unrated, and a value not read yet) sorts last in both directions; ties use the
//!   natural file name ascending, then the input order.

use std::borrow::Borrow;
use std::cmp::Ordering;
use std::collections::{BTreeMap, HashMap};

use crate::catalog::natural_cmp::{build_natural_key, compare_natural};
use crate::catalog::types::CatalogEntry;
use crate::text::dotnet_path::get_file_name;
use crate::text::{cmp_ignore_case, eq_ignore_case, ignore_case_key};

use super::meta::{CaptureDay, ExifMeta, FlagValue, Loaded, PhotoMeta, Stars, XmpMeta};

/// The selected values of every facet. The default selects nothing, so every photo is visible.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Filter {
    /// Compared OrdinalIgnoreCase, like `lenses` and `labels`.
    pub cameras: Vec<String>,
    pub lenses: Vec<String>,
    pub isos: Vec<i32>,
    pub days: Vec<CaptureDay>,
    /// Only photos without any EXIF.
    pub missing_exif: bool,
    pub ratings: Vec<Stars>,
    pub flags: Vec<FlagValue>,
    /// `None` selects the photos without a label.
    pub labels: Vec<Option<String>>,
    /// A photo needs one of them; `None` selects the photos without a keyword.
    pub keywords: Vec<Option<String>>,
    /// A file of the photo needs one of these in its name (OrdinalIgnoreCase). Needs no metadata.
    pub names: Vec<String>,
}

/// Outcome of a filter for one photo.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MatchState {
    Match,
    NoMatch,
    Pending,
}

impl Filter {
    pub fn is_empty(&self) -> bool {
        !self.needs_exif() && !self.needs_xmp() && self.names.is_empty()
    }

    /// True when a selected group needs EXIF values.
    pub fn needs_exif(&self) -> bool {
        !self.cameras.is_empty()
            || !self.lenses.is_empty()
            || !self.isos.is_empty()
            || !self.days.is_empty()
            || self.missing_exif
    }

    /// True when a selected group needs XMP values.
    pub fn needs_xmp(&self) -> bool {
        !self.ratings.is_empty() || !self.flags.is_empty() || !self.labels.is_empty() || !self.keywords.is_empty()
    }

    /// [`Self::matches`] and the file names of `entry`, either file of a RAW+JPEG pair.
    pub fn matches_entry(&self, entry: &CatalogEntry, meta: Option<&PhotoMeta>) -> MatchState {
        if !self.matches_name(entry) {
            return MatchState::NoMatch;
        }
        self.matches(meta)
    }

    fn matches_name(&self, entry: &CatalogEntry) -> bool {
        if self.names.is_empty() {
            return true;
        }
        let raw = entry
            .capture_group
            .as_ref()
            .map(crate::catalog::types::CaptureGroup::raw_path);
        let files: Vec<String> = std::iter::once(entry.path())
            .chain(raw)
            .map(|path| ignore_case_key(get_file_name(path)))
            .collect();
        self.names.iter().any(|part| {
            let part = ignore_case_key(part);
            files.iter().any(|file| file.contains(&part))
        })
    }

    /// The metadata facets only; see [`Self::matches_entry`] for the names.
    pub fn matches(&self, meta: Option<&PhotoMeta>) -> MatchState {
        let mut pending = false;
        if self.needs_exif() {
            match meta.and_then(|m| m.exif.ready()) {
                None => pending = true,
                Some(exif) if !self.matches_exif(exif.as_ref()) => return MatchState::NoMatch,
                Some(_) => {}
            }
        }
        if self.needs_xmp() {
            match meta.and_then(|m| m.xmp.ready()) {
                None => pending = true,
                Some(xmp) if !self.matches_xmp(xmp) => return MatchState::NoMatch,
                Some(_) => {}
            }
        }
        if pending {
            MatchState::Pending
        } else {
            MatchState::Match
        }
    }

    fn matches_exif(&self, exif: Option<&ExifMeta>) -> bool {
        let text = |selected: &[String], value: Option<&str>| {
            selected.is_empty() || value.is_some_and(|v| selected.iter().any(|s| eq_ignore_case(s, v)))
        };
        (!self.missing_exif || exif.is_none())
            && text(&self.cameras, exif.and_then(|e| e.camera.as_deref()))
            && text(&self.lenses, exif.and_then(|e| e.lens.as_deref()))
            && (self.isos.is_empty() || exif.and_then(|e| e.iso).is_some_and(|iso| self.isos.contains(&iso)))
            && (self.days.is_empty()
                || exif
                    .and_then(|e| e.captured)
                    .is_some_and(|at| self.days.contains(&CaptureDay::of(at))))
    }

    fn matches_xmp(&self, xmp: &XmpMeta) -> bool {
        (self.ratings.is_empty() || self.ratings.contains(&xmp.rating))
            && (self.flags.is_empty() || self.flags.contains(&xmp.flag))
            && (self.labels.is_empty()
                || self.labels.iter().any(|selected| match (selected, &xmp.label) {
                    (None, None) => true,
                    (Some(a), Some(b)) => eq_ignore_case(a, b),
                    _ => false,
                }))
            && (self.keywords.is_empty()
                || self.keywords.iter().any(|selected| match selected {
                    None => xmp.keywords.is_empty(),
                    Some(word) => xmp.keywords.iter().any(|other| eq_ignore_case(word, other)),
                }))
    }
}

/// What to sort by.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SortKey {
    Name,
    CaptureDate,
    Rating,
    Iso,
    Camera,
    Lens,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SortSpec {
    pub key: SortKey,
    pub descending: bool,
}

/// The result of [`plan_view`]: indices into the input entries. Each entry is in exactly one of the three lists, and
/// each list is in view order.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ViewPlan {
    pub visible: Vec<usize>,
    pub hidden: Vec<usize>,
    /// Not enough metadata read to decide.
    pub pending: Vec<usize>,
    /// Visible or pending entries whose sort value is not read yet (they are placed with the missing values).
    pub sort_pending: usize,
}

/// A sort value; all values of one sort have the same variant.
enum SortValue {
    Number(i64),
    /// Natural key.
    Text(String),
}

impl SortValue {
    /// Text is compared like `compare_natural` (OrdinalIgnoreCase), so it agrees with the facet lists.
    fn compare(&self, other: &SortValue) -> Ordering {
        match (self, other) {
            (SortValue::Number(a), SortValue::Number(b)) => a.cmp(b),
            (SortValue::Text(a), SortValue::Text(b)) => cmp_ignore_case(a, b),
            (SortValue::Number(_), SortValue::Text(_)) => Ordering::Less,
            (SortValue::Text(_), SortValue::Number(_)) => Ordering::Greater,
        }
    }
}

/// The sort value of one photo and whether it is still unread.
fn sort_value(key: SortKey, meta: Option<&PhotoMeta>) -> (Option<SortValue>, bool) {
    let exif = meta.map(|m| &m.exif).unwrap_or(&Loaded::Pending);
    let xmp = meta.map(|m| &m.xmp).unwrap_or(&Loaded::Pending);
    let from_exif = |get: &dyn Fn(&ExifMeta) -> Option<SortValue>| match exif {
        Loaded::Pending => (None, true),
        Loaded::Ready(value) => (value.as_ref().and_then(get), false),
    };
    let text = |value: &Option<String>| value.as_deref().map(|t| SortValue::Text(build_natural_key(t)));
    match key {
        SortKey::Name => (None, false),
        SortKey::Rating => match xmp {
            Loaded::Pending => (None, true),
            Loaded::Ready(xmp) => (
                (xmp.rating != Stars::UNRATED).then(|| SortValue::Number(i64::from(xmp.rating.value()))),
                false,
            ),
        },
        SortKey::CaptureDate => from_exif(&|e| e.captured.map(|at| SortValue::Number(at.ticks()))),
        SortKey::Iso => from_exif(&|e| e.iso.map(|iso| SortValue::Number(i64::from(iso)))),
        SortKey::Camera => from_exif(&|e| text(&e.camera)),
        SortKey::Lens => from_exif(&|e| text(&e.lens)),
    }
}

/// Order of all entries (indices), and which of them have an unread sort value.
fn order<'m>(
    entries: &[CatalogEntry],
    meta_of: &impl Fn(&CatalogEntry) -> Option<&'m PhotoMeta>,
    sort: SortSpec,
) -> (Vec<usize>, Vec<bool>) {
    let names: Vec<&str> = entries.iter().map(|e| get_file_name(e.path())).collect();
    let keys: Vec<String> = names.iter().map(|n| build_natural_key(n)).collect();
    let (values, unread): (Vec<_>, Vec<_>) = entries.iter().map(|e| sort_value(sort.key, meta_of(e))).unzip();
    let by_name = |a: usize, b: usize| {
        cmp_ignore_case(&keys[a], &keys[b])
            .then_with(|| cmp_ignore_case(names[a], names[b]))
            .then_with(|| names[a].cmp(names[b]))
    };
    let directed = |ordering: Ordering| if sort.descending { ordering.reverse() } else { ordering };
    let mut indices: Vec<usize> = (0..entries.len()).collect();
    // Stable: equal names keep the input order.
    indices.sort_by(|&a, &b| {
        if sort.key == SortKey::Name {
            return directed(by_name(a, b));
        }
        match (&values[a], &values[b]) {
            (Some(x), Some(y)) => directed(x.compare(y)),
            (Some(_), None) => Ordering::Less,
            (None, Some(_)) => Ordering::Greater,
            (None, None) => Ordering::Equal,
        }
        .then_with(|| by_name(a, b))
    });
    (indices, unread)
}

/// Plans a view. `meta_of` returns what has been read for an entry (`None` = nothing yet). `sort` `None` keeps the
/// input order.
pub fn plan_view<'m>(
    entries: &[CatalogEntry],
    meta_of: impl Fn(&CatalogEntry) -> Option<&'m PhotoMeta>,
    filter: &Filter,
    sort: Option<SortSpec>,
) -> ViewPlan {
    let (indices, unread) = match sort {
        Some(sort) => order(entries, &meta_of, sort),
        None => ((0..entries.len()).collect(), vec![false; entries.len()]),
    };
    let mut plan = ViewPlan::default();
    for index in indices {
        let state = filter.matches_entry(&entries[index], meta_of(&entries[index]));
        if state != MatchState::NoMatch && unread[index] {
            plan.sort_pending += 1;
        }
        match state {
            MatchState::Match => plan.visible.push(index),
            MatchState::NoMatch => plan.hidden.push(index),
            MatchState::Pending => plan.pending.push(index),
        }
    }
    plan
}

/// How many photos have each value, over all entries (not narrowed by the current filter). Text values that differ
/// only in case are one value (the first spelling seen is kept) and are listed in natural order.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FacetCounts {
    pub cameras: Vec<(String, usize)>,
    pub lenses: Vec<(String, usize)>,
    pub isos: Vec<(i32, usize)>,
    pub days: Vec<(CaptureDay, usize)>,
    pub missing_exif: usize,
    /// Indexed by star value.
    pub ratings: [usize; 6],
    /// In [`FlagValue::ALL`] order.
    pub flags: [usize; 4],
    /// `None` (no label) first.
    pub labels: Vec<(Option<String>, usize)>,
    /// `None` (no keyword) first. A photo counts once for each of its words.
    pub keywords: Vec<(Option<String>, usize)>,
    pub exif_pending: usize,
    pub xmp_pending: usize,
}

/// Counts text values that differ only in case as one. A spelling already seen is counted without an allocation.
#[derive(Default)]
struct TextCounts {
    /// Exact spelling to its slot.
    by_raw: HashMap<String, usize>,
    /// [`ignore_case_key`] to the slot.
    by_key: BTreeMap<String, usize>,
    /// The first spelling seen and the count.
    slots: Vec<(String, usize)>,
}

impl TextCounts {
    fn add(&mut self, value: &str) {
        let slot = match self.by_raw.get(value) {
            Some(&slot) => slot,
            None => {
                let next = self.slots.len();
                let slot = *self.by_key.entry(ignore_case_key(value)).or_insert(next);
                if slot == next {
                    self.slots.push((value.to_owned(), 0));
                }
                self.by_raw.insert(value.to_owned(), slot);
                slot
            }
        };
        self.slots[slot].1 += 1;
    }

    fn into_sorted(self) -> Vec<(String, usize)> {
        let mut slots = self.slots;
        // Key order first: the stable sort keeps it for names that compare equal.
        let mut values: Vec<_> = self
            .by_key
            .into_values()
            .map(|slot| std::mem::take(&mut slots[slot]))
            .collect();
        values.sort_by(|a, b| compare_natural(&a.0, &b.0));
        values
    }
}

/// The [`FacetCounts`] of `entries`. Their order decides which spelling of a camera, lens, label or keyword is kept.
pub fn facet_counts<'e, 'm>(
    entries: impl IntoIterator<Item = &'e CatalogEntry>,
    meta_of: impl Fn(&CatalogEntry) -> Option<&'m PhotoMeta>,
) -> FacetCounts {
    facet_counts_of(entries.into_iter().map(meta_of))
}

/// [`facet_counts`] from what was read for each photo (`None` = nothing yet), in the order that decides the spelling.
pub fn facet_counts_of<M: Borrow<PhotoMeta>>(metas: impl IntoIterator<Item = Option<M>>) -> FacetCounts {
    let mut counts = FacetCounts::default();
    let (mut cameras, mut lenses, mut labels) = (TextCounts::default(), TextCounts::default(), TextCounts::default());
    let mut isos = BTreeMap::<i32, usize>::new();
    let mut days = BTreeMap::<CaptureDay, usize>::new();
    let mut unlabeled = 0;
    let mut keywords = TextCounts::default();
    let mut without_keyword = 0;
    for meta in metas {
        let meta = meta.as_ref().map(Borrow::<PhotoMeta>::borrow);
        match meta.and_then(|m| m.exif.ready()) {
            None => counts.exif_pending += 1,
            Some(None) => counts.missing_exif += 1,
            Some(Some(exif)) => {
                if let Some(camera) = &exif.camera {
                    cameras.add(camera);
                }
                if let Some(lens) = &exif.lens {
                    lenses.add(lens);
                }
                if let Some(iso) = exif.iso {
                    *isos.entry(iso).or_default() += 1;
                }
                if let Some(at) = exif.captured {
                    *days.entry(CaptureDay::of(at)).or_default() += 1;
                }
            }
        }
        match meta.and_then(|m| m.xmp.ready()) {
            None => counts.xmp_pending += 1,
            Some(xmp) => {
                if let Some(slot) = counts.ratings.get_mut(usize::from(xmp.rating.value())) {
                    *slot += 1;
                }
                for (slot, flag) in counts.flags.iter_mut().zip(FlagValue::ALL) {
                    *slot += usize::from(xmp.flag == flag);
                }
                match &xmp.label {
                    Some(label) => labels.add(label),
                    None => unlabeled += 1,
                }
                for word in xmp.keywords.iter() {
                    keywords.add(word);
                }
                without_keyword += usize::from(xmp.keywords.is_empty());
            }
        }
    }
    counts.cameras = cameras.into_sorted();
    counts.lenses = lenses.into_sorted();
    counts.isos = isos.into_iter().collect();
    counts.days = days.into_iter().collect();
    if unlabeled > 0 {
        counts.labels.push((None, unlabeled));
    }
    counts
        .labels
        .extend(labels.into_sorted().into_iter().map(|(label, n)| (Some(label), n)));
    if without_keyword > 0 {
        counts.keywords.push((None, without_keyword));
    }
    counts
        .keywords
        .extend(keywords.into_sorted().into_iter().map(|(word, n)| (Some(word), n)));
    counts
}

#[cfg(test)]
mod name_tests {
    use super::*;

    #[test]
    fn a_name_part_selects_without_any_metadata() {
        let entries = [
            CatalogEntry::new("C:\\p\\IMG_4512.jpg").expect("entry"),
            CatalogEntry::new("C:\\p\\IMG_0001.jpg").expect("entry"),
        ];
        let filter = Filter {
            names: vec!["4512".to_owned(), "nothing".to_owned()],
            ..Filter::default()
        };
        assert!(!filter.is_empty());
        let plan = plan_view(&entries, |_| None, &filter, None);
        assert_eq!(plan.visible, [0]);
        assert_eq!(plan.hidden, [1]);
    }
}
