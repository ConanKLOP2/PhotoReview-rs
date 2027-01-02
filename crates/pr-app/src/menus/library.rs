//! Rust-only, no C# counterpart (`docs/LIGHTROOM-PLAN.md`, L6): the "Filter and sort" submenu of the right-click
//! menu. It is appended after the C# items and the rating submenu, so the C# menu stays as it is.
//!
//! Values are listed only as far as they were read: nothing is read by opening the menu. "Read photo information"
//! (or applying a filter or sort) reads them; the menu then shows the counts and, while reading, the progress.

use pr_core::library::meta::{CaptureDay, FlagValue, Stars};
use pr_core::library::view::{FacetCounts, Filter, SortKey, SortSpec};
use pr_core::text::eq_ignore_case;

use crate::localization::feature_texts::{FeatureText, text_for};
use crate::localization::find_texts;
use crate::menus::builder::separator;
use crate::menus::model::{MenuItemKind, MenuItemModel};

/// Id of the submenu; every id inside it starts with this and a dot.
pub const SUBMENU_ID: &str = "Library";

/// Most values one facet lists; the ticked ones are listed even above it.
pub const MAX_VALUES: usize = 100;

/// Longest value text in the menu (values come from files).
const MAX_VALUE_CHARS: usize = 60;

/// What the menu is built from, taken when it opens.
#[derive(Debug, Clone, Default)]
pub struct LibraryMenuState {
    /// Photos of the folder, hidden ones included.
    pub total: usize,
    pub shown: usize,
    /// Photos whose values are being read now.
    pub reading: usize,
    /// The filter and sort that are applied or waiting.
    pub filter: Filter,
    pub sort: Option<SortSpec>,
    /// Over the values read so far.
    pub counts: FacetCounts,
    /// Rating is switched on: the rating, flag and label facets and the rating sort are offered.
    pub rating: bool,
    pub language: String,
    /// The folder load the menu was made for: a choice after another folder is opened does nothing.
    pub folder_epoch: i64,
    /// Only the photos of a collection are asked for (L8): "Clear" takes that back too.
    pub collection_active: bool,
    /// The switch "keep for every folder"; `None`: no entry.
    pub keep: Option<bool>,
    /// Ctrl+L shows only the picks: it is named beside that value.
    pub pick_key: bool,
}

/// One value of one facet.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FacetValue {
    Camera(String),
    Lens(String),
    Iso(i32),
    Day(CaptureDay),
    MissingExif,
    Rating(Stars),
    Flag(FlagValue),
    Label(Option<String>),
    /// `None`: photos without a keyword.
    Keyword(Option<String>),
}

fn toggle<T: Clone>(list: &mut Vec<T>, value: &T, same: impl Fn(&T, &T) -> bool) {
    let before = list.len();
    list.retain(|other| !same(other, value));
    if list.len() == before {
        list.push(value.clone());
    }
}

fn same_label(a: &Option<String>, b: &Option<String>) -> bool {
    match (a, b) {
        (None, None) => true,
        (Some(a), Some(b)) => eq_ignore_case(a, b),
        _ => false,
    }
}

impl FacetValue {
    /// Ticks or unticks this value in `filter`.
    pub fn toggle(&self, filter: &mut Filter) {
        match self {
            FacetValue::Camera(value) => toggle(&mut filter.cameras, value, |a, b| eq_ignore_case(a, b)),
            FacetValue::Lens(value) => toggle(&mut filter.lenses, value, |a, b| eq_ignore_case(a, b)),
            FacetValue::Iso(value) => toggle(&mut filter.isos, value, |a, b| a == b),
            FacetValue::Day(value) => toggle(&mut filter.days, value, |a, b| a == b),
            FacetValue::MissingExif => filter.missing_exif = !filter.missing_exif,
            FacetValue::Rating(value) => toggle(&mut filter.ratings, value, |a, b| a == b),
            FacetValue::Flag(value) => toggle(&mut filter.flags, value, |a, b| a == b),
            FacetValue::Label(value) => toggle(&mut filter.labels, value, same_label),
            FacetValue::Keyword(value) => toggle(&mut filter.keywords, value, same_label),
        }
    }
}

/// What an entry of the submenu does.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LibraryAction {
    Toggle(FacetValue),
    /// `None`: folder order.
    Sort(Option<SortKey>),
    Descending,
    Clear,
    /// Read the values of every photo.
    Read,
    /// Ask for parts of file names.
    FindName,
    /// Keep the sort and filter for every folder, or not.
    KeepView,
}

/// The entries to append to the right-click menu, and what each command id of them does.
#[derive(Debug, Default)]
pub struct LibraryMenu {
    pub items: Vec<MenuItemModel>,
    pub actions: Vec<(String, LibraryAction)>,
}

impl LibraryMenu {
    pub fn action(&self, id: &str) -> Option<&LibraryAction> {
        self.actions
            .iter()
            .find_map(|(other, action)| (other == id).then_some(action))
    }
}

struct Builder<'a> {
    language: &'a str,
    actions: Vec<(String, LibraryAction)>,
    separators: usize,
}

impl Builder<'_> {
    fn text(&self, text: FeatureText<'_>) -> String {
        text_for(self.language, text)
    }

    fn item(&self, id: String, kind: MenuItemKind, text: String, enabled: bool, checked: bool) -> MenuItemModel {
        MenuItemModel {
            id,
            kind,
            text: text.clone(),
            shortcut_text: None,
            is_enabled: enabled,
            is_checked: checked,
            children: Vec::new(),
            automation_name: Some(text),
        }
    }

    /// A line that only informs.
    fn note(&self, name: &str, text: FeatureText<'_>) -> MenuItemModel {
        let id = format!("{SUBMENU_ID}.{name}");
        self.item(id, MenuItemKind::Command, self.text(text), false, false)
    }

    fn command(&mut self, name: &str, kind: MenuItemKind, text: String, action: LibraryAction) -> MenuItemModel {
        let id = format!("{SUBMENU_ID}.{name}");
        self.actions.push((id.clone(), action));
        self.item(id, kind, text, true, false)
    }

    fn separator(&mut self) -> MenuItemModel {
        self.separators += 1;
        separator(format!("Separator.{SUBMENU_ID}.{}", self.separators))
    }

    fn submenu(&self, name: &str, text: FeatureText<'_>, children: Vec<MenuItemModel>) -> MenuItemModel {
        let id = format!("{SUBMENU_ID}.{name}");
        let checked = children.iter().any(|child| child.is_checked);
        let mut item = self.item(id, MenuItemKind::Submenu, self.text(text), true, checked);
        item.children = children;
        item
    }

    /// The submenu of one facet from `(text, count, ticked, value)`; `None` when it has no value.
    fn facet(
        &mut self,
        name: &str,
        title: FeatureText<'_>,
        values: Vec<(String, usize, bool, FacetValue)>,
    ) -> Option<MenuItemModel> {
        if values.is_empty() {
            return None;
        }
        let mut children = Vec::new();
        let mut left_out = 0;
        for (position, (text, count, ticked, value)) in values.into_iter().enumerate() {
            if position >= MAX_VALUES && !ticked {
                left_out += 1;
                continue;
            }
            let mut item = self.command(
                &format!("{name}.{position}"),
                MenuItemKind::Toggle,
                format!("{} ({count})", shorten(&text)),
                LibraryAction::Toggle(value),
            );
            item.is_checked = ticked;
            children.push(item);
        }
        if left_out > 0 {
            children.push(self.note(&format!("{name}.More"), FeatureText::MoreValues { count: left_out }));
        }
        Some(self.submenu(name, title, children))
    }
}

/// One line, at most [`MAX_VALUE_CHARS`] characters.
pub(crate) fn shorten(text: &str) -> String {
    let mut chars = text.chars().map(|c| if c.is_control() { ' ' } else { c });
    let mut short: String = chars.by_ref().take(MAX_VALUE_CHARS).collect();
    if chars.next().is_some() {
        short.push('…');
    }
    short
}

/// The counted values plus the ticked ones that no photo has (so that they can be unticked).
fn merged<T: Clone>(counted: &[(T, usize)], ticked: &[T], same: impl Fn(&T, &T) -> bool) -> Vec<(T, usize, bool)> {
    let mut values: Vec<(T, usize, bool)> = counted
        .iter()
        .map(|(value, count)| (value.clone(), *count, ticked.iter().any(|t| same(t, value))))
        .collect();
    for value in ticked {
        if !counted.iter().any(|(other, _)| same(other, value)) {
            values.push((value.clone(), 0, true));
        }
    }
    values
}

fn facets(build: &mut Builder<'_>, state: &LibraryMenuState) -> Vec<MenuItemModel> {
    let (filter, counts) = (&state.filter, &state.counts);
    let text_values = |counted: &[(String, usize)], ticked: &[String], value: fn(String) -> FacetValue| {
        merged(counted, ticked, |a, b| eq_ignore_case(a, b))
            .into_iter()
            .map(|(text, count, ticked)| (text.clone(), count, ticked, value(text)))
            .collect::<Vec<_>>()
    };
    let mut items = Vec::new();

    let cameras = text_values(&counts.cameras, &filter.cameras, FacetValue::Camera);
    items.extend(build.facet("Camera", FeatureText::Camera, cameras));
    let lenses = text_values(&counts.lenses, &filter.lenses, FacetValue::Lens);
    items.extend(build.facet("Lens", FeatureText::Lens, lenses));
    let isos = merged(&counts.isos, &filter.isos, |a, b| a == b)
        .into_iter()
        .map(|(iso, count, ticked)| (iso.to_string(), count, ticked, FacetValue::Iso(iso)))
        .collect();
    items.extend(build.facet("Iso", FeatureText::Iso, isos));
    let days = merged(&counts.days, &filter.days, |a, b| a == b)
        .into_iter()
        .map(|(day, count, ticked)| {
            let (year, month, date) = day.date();
            let text = format!("{year:04}-{month:02}-{date:02}");
            (text, count, ticked, FacetValue::Day(day))
        })
        .collect();
    items.extend(build.facet("Day", FeatureText::CaptureDate, days));
    if counts.missing_exif > 0 || filter.missing_exif {
        let text = format!("{} ({})", build.text(FeatureText::MissingExif), counts.missing_exif);
        let action = LibraryAction::Toggle(FacetValue::MissingExif);
        let mut item = build.command("MissingExif", MenuItemKind::Toggle, text, action);
        item.is_checked = filter.missing_exif;
        items.push(item);
    }

    if state.rating || !filter.ratings.is_empty() {
        let mut ratings = Vec::new();
        for (stars, &count) in counts.ratings.iter().enumerate() {
            let value = Stars::from_value(i64::try_from(stars).unwrap_or(0));
            let ticked = filter.ratings.contains(&value);
            if count > 0 || ticked {
                let text = match value.value() {
                    0 => FeatureText::Unrated,
                    stars => FeatureText::Stars(stars),
                };
                ratings.push((build.text(text), count, ticked, FacetValue::Rating(value)));
            }
        }
        items.extend(build.facet("Rating", FeatureText::RatingMenu, ratings));
    }
    if state.rating || !filter.flags.is_empty() {
        let mut flags = Vec::new();
        for (value, &count) in FlagValue::ALL.into_iter().zip(&counts.flags) {
            let ticked = filter.flags.contains(&value);
            if count > 0 || ticked {
                let text = match value {
                    FlagValue::Pick => FeatureText::Picked,
                    FlagValue::Reject => FeatureText::Rejected,
                    FlagValue::Unflagged => FeatureText::NotFlagged,
                    FlagValue::Unknown => FeatureText::FlagNotRecorded,
                };
                flags.push((build.text(text), count, ticked, FacetValue::Flag(value)));
            }
        }
        let picked = build.text(FeatureText::Picked);
        let mut facet = build.facet("Flag", FeatureText::Flag, flags);
        if state.pick_key
            && let Some(entry) = facet
                .iter_mut()
                .flat_map(|menu| menu.children.iter_mut())
                .find(|child| child.text.starts_with(&picked))
        {
            entry.shortcut_text = Some("Ctrl+L".to_owned());
        }
        items.extend(facet);
    }
    if state.rating || !filter.labels.is_empty() {
        let labels = merged(&counts.labels, &filter.labels, same_label)
            .into_iter()
            .map(|(label, count, ticked)| {
                let text = label.clone().unwrap_or_else(|| build.text(FeatureText::NotLabeled));
                (text, count, ticked, FacetValue::Label(label))
            })
            .collect();
        items.extend(build.facet("Label", FeatureText::ColourLabel, labels));
    }
    if state.rating || !filter.keywords.is_empty() {
        let keywords = merged(&counts.keywords, &filter.keywords, same_label)
            .into_iter()
            .map(|(word, count, ticked)| {
                let text = word.clone().unwrap_or_else(|| build.text(FeatureText::NoKeywords));
                (text, count, ticked, FacetValue::Keyword(word))
            })
            .collect();
        items.extend(build.facet("Keyword", FeatureText::KeywordFacet, keywords));
    }
    items
}

fn sort_menu(build: &mut Builder<'_>, state: &LibraryMenuState) -> MenuItemModel {
    let current = state.sort.map(|sort| sort.key);
    let keys = [
        ("Folder", FeatureText::FolderOrder, None),
        ("Name", FeatureText::FileName, Some(SortKey::Name)),
        ("Date", FeatureText::CaptureDate, Some(SortKey::CaptureDate)),
        ("Rating", FeatureText::RatingMenu, Some(SortKey::Rating)),
        ("Iso", FeatureText::Iso, Some(SortKey::Iso)),
        ("Camera", FeatureText::Camera, Some(SortKey::Camera)),
        ("Lens", FeatureText::Lens, Some(SortKey::Lens)),
    ];
    let mut children = Vec::new();
    for (name, text, key) in keys {
        if key == Some(SortKey::Rating) && !state.rating && current != key {
            continue;
        }
        let text = build.text(text);
        let action = LibraryAction::Sort(key);
        let mut item = build.command(&format!("Sort.{name}"), MenuItemKind::Toggle, text, action);
        item.is_checked = current == key;
        children.push(item);
    }
    children.push(build.separator());
    let text = build.text(FeatureText::Descending);
    let mut descending = build.command("Sort.Descending", MenuItemKind::Toggle, text, LibraryAction::Descending);
    descending.is_enabled = state.sort.is_some();
    descending.is_checked = state.sort.is_some_and(|sort| sort.descending);
    children.push(descending);
    let mut menu = build.submenu("Sort", FeatureText::SortMenu, children);
    menu.is_checked = state.sort.is_some();
    menu
}

/// A separator and the submenu.
pub fn entries(state: &LibraryMenuState) -> LibraryMenu {
    let mut build = Builder {
        language: &state.language,
        actions: Vec::new(),
        separators: 0,
    };
    let mut children = vec![build.note(
        "Shown",
        FeatureText::Shown {
            shown: state.shown,
            total: state.total,
        },
    )];
    let unread = state.counts.exif_pending > 0 || (state.rating && state.counts.xmp_pending > 0);
    if state.reading > 0 {
        children.push(build.note(
            "Reading",
            FeatureText::Reading {
                read: state.total.saturating_sub(state.reading),
                total: state.total,
            },
        ));
    } else if unread {
        let text = build.text(FeatureText::ReadValues);
        children.push(build.command("Read", MenuItemKind::Command, text, LibraryAction::Read));
    }
    let text = build.text(FeatureText::ClearFilter);
    let mut clear = build.command("Clear", MenuItemKind::Command, text, LibraryAction::Clear);
    clear.is_enabled = !state.filter.is_empty() || state.sort.is_some() || state.collection_active;
    children.push(clear);
    let text = find_texts::menu(&state.language);
    let mut find = build.command("FindName", MenuItemKind::Toggle, text, LibraryAction::FindName);
    find.is_checked = !state.filter.names.is_empty();
    children.push(find);

    let values = facets(&mut build, state);
    if !values.is_empty() {
        children.push(build.separator());
        children.extend(values);
    }
    children.push(build.separator());
    let sort = sort_menu(&mut build, state);
    children.push(sort);
    if let Some(on) = state.keep {
        let text = find_texts::keep_view(&state.language);
        let mut keep = build.command("KeepView", MenuItemKind::Toggle, text, LibraryAction::KeepView);
        keep.is_checked = on;
        children.push(keep);
    }

    let mut menu = build.submenu("", FeatureText::LibraryMenu, children);
    menu.id = SUBMENU_ID.to_owned();
    menu.is_checked = !state.filter.is_empty() || state.sort.is_some() || state.collection_active;
    LibraryMenu {
        items: vec![separator(format!("Separator.{SUBMENU_ID}")), menu],
        actions: build.actions,
    }
}
