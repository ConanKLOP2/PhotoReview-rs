//! Rust-only (no C# counterpart): the filter bar above the grid (step W11): stars, pick and reject, and "Clear
//! filters". The other filters are in the left panel. Reading the bar walks nothing.

use pr_core::library::meta::{FlagValue, Stars};

use crate::input::primitives::RectD;
use crate::localization::feature_texts::{self, FeatureText};
use crate::localization::workspace_texts::WorkspaceText;
use crate::menus::library::{FacetValue, LibraryAction};
use crate::viewmodels::main::{ChangeSet, MainViewModel, Revisions};
use crate::workspace::builder::{GAP, PAD, PanelBuilder};
use crate::workspace::interact::Outcome;
use crate::workspace::panels::{ShellSnapshot, filters};
use crate::workspace::scene::ItemKind;

/// Plus the number of stars, 1 to 5.
pub const STARS: u32 = 10;
pub const PICKED: u32 = 20;
pub const REJECTED: u32 = 21;
pub const CLEAR: u32 = 30;

const HEIGHT: f64 = 24.0;
const STAR_WIDTH: f64 = 32.0;
const FLAG_WIDTH: f64 = 28.0;
const CLEAR_WIDTH: f64 = 110.0;
/// A narrow grid shortens "Clear filters" down to this.
const CLEAR_MIN_WIDTH: f64 = 60.0;

#[derive(Debug, Clone, PartialEq)]
pub struct Bar {
    pub folder_epoch: i64,
    /// The ticked values.
    pub ratings: Vec<Stars>,
    pub flags: Vec<FlagValue>,
    pub rating_on: bool,
    pub can_clear: bool,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Snapshot {
    /// `None` while the bar is closed, or without a metadata index or a photo.
    pub bar: Option<Bar>,
}

pub type Action = filters::Action;

pub fn key(_revisions: &Revisions) -> Option<Revisions> {
    None
}

/// The bar takes its room above the cells.
pub fn is_open(vm: &MainViewModel) -> bool {
    vm.library_filter_bar_open() && vm.library_available()
}

pub fn read(vm: &MainViewModel, _shell: &ShellSnapshot) -> Snapshot {
    if !is_open(vm) {
        return Snapshot::default();
    }
    let (filter, sort) = vm
        .library_view()
        .map(|(filter, sort)| (filter.clone(), sort))
        .unwrap_or_default();
    let can_clear =
        !filter.is_empty() || sort.is_some() || vm.library_collection().is_some() || vm.library_search().is_some();
    Snapshot {
        bar: Some(Bar {
            folder_epoch: vm.folder_load_epoch(),
            ratings: filter.ratings,
            flags: filter.flags,
            rating_on: vm.rating_enabled(),
            can_clear,
        }),
    }
}

/// The next button from `x`; false when it would pass the right edge.
fn button(out: &mut PanelBuilder<'_>, index: u32, x: &mut f64, width: f64, text: String, active: bool) -> bool {
    let area = out.area();
    let height = HEIGHT.min(area.height);
    let rect = RectD {
        x: *x,
        y: area.y + (area.height - height) / 2.0,
        width,
        height,
    };
    if rect.right() > area.right() {
        return false;
    }
    out.push(index, rect, ItemKind::Button { text, active }, true);
    *x = rect.right();
    true
}

pub fn build(snapshot: &Snapshot, out: &mut PanelBuilder<'_>) {
    let Some(bar) = &snapshot.bar else {
        return;
    };
    let mut x = out.area().x + PAD;
    if bar.rating_on || !bar.ratings.is_empty() {
        for number in 1..=5_u8 {
            let ticked = bar.ratings.contains(&Stars::from_value(i64::from(number)));
            let index = STARS + u32::from(number);
            button(out, index, &mut x, STAR_WIDTH, format!("{number}\u{2605}"), ticked);
        }
        x += PAD;
    }
    if bar.rating_on || !bar.flags.is_empty() {
        for (index, glyph, flag, tip) in [
            (PICKED, "\u{2691}", FlagValue::Pick, FeatureText::Picked),
            (REJECTED, "\u{2715}", FlagValue::Reject, FeatureText::Rejected),
        ] {
            let ticked = bar.flags.contains(&flag);
            if button(out, index, &mut x, FLAG_WIDTH, glyph.to_owned(), ticked) {
                out.tooltip(index, feature_texts::text_for(out.language(), tip));
            }
            x += GAP;
        }
        x += GAP;
    }
    let area = out.area();
    let width = CLEAR_WIDTH.min(area.right() - x);
    if width < CLEAR_MIN_WIDTH {
        return;
    }
    let text = out.text(WorkspaceText::ClearFilters);
    let height = HEIGHT.min(area.height);
    let rect = RectD {
        x,
        y: area.y + (area.height - height) / 2.0,
        width,
        height,
    };
    let kind = ItemKind::Button {
        text: text.clone(),
        active: false,
    };
    out.push(CLEAR, rect, kind, bar.can_clear);
    out.tooltip(CLEAR, text);
}

pub fn action(outcome: &Outcome, _item: Option<RectD>, snapshot: &Snapshot) -> Option<Action> {
    let Outcome::Click { id, .. } = *outcome else {
        return None;
    };
    let bar = snapshot.bar.as_ref()?;
    let action = match id.index {
        PICKED => LibraryAction::Toggle(FacetValue::Flag(FlagValue::Pick)),
        REJECTED => LibraryAction::Toggle(FacetValue::Flag(FlagValue::Reject)),
        CLEAR if bar.can_clear => LibraryAction::Clear,
        index => {
            let number = index.checked_sub(STARS).filter(|number| (1..=5).contains(number))?;
            LibraryAction::Toggle(FacetValue::Rating(Stars::from_value(i64::from(number))))
        }
    };
    Some(Action {
        folder_epoch: bar.folder_epoch,
        action,
    })
}

pub fn apply(vm: &mut MainViewModel, action: &Action) -> ChangeSet {
    filters::apply(vm, action)
}
