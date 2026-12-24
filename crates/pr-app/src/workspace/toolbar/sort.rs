//! Rust-only (no C# counterpart): sort key and direction in the toolbar (step W11). One button goes through the keys,
//! one turns the direction. Reading the segment walks nothing.

use pr_core::library::view::{SortKey, SortSpec};

use crate::input::primitives::RectD;
use crate::localization::feature_texts::{self, FeatureText};
use crate::localization::workspace_texts::WorkspaceText;
use crate::menus::library::LibraryAction;
use crate::viewmodels::main::{ChangeSet, MainViewModel, Revisions};
use crate::workspace::builder::{GAP, PanelBuilder};
use crate::workspace::interact::Outcome;
use crate::workspace::panels::{ShellSnapshot, filters};
use crate::workspace::scene::ItemKind;

/// The item indexes.
pub const KEY: u32 = 0;
pub const DIRECTION: u32 = 1;

const KEY_WIDTH: f64 = 120.0;
const DIRECTION_WIDTH: f64 = 28.0;
const HEIGHT: f64 = 28.0;

/// The keys in the order of the menu; `None` is the folder order.
const KEYS: [Option<SortKey>; 7] = [
    None,
    Some(SortKey::Name),
    Some(SortKey::CaptureDate),
    Some(SortKey::Rating),
    Some(SortKey::Iso),
    Some(SortKey::Camera),
    Some(SortKey::Lens),
];

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct View {
    /// What is applied or waiting.
    pub sort: Option<SortSpec>,
    pub rating: bool,
    pub folder_epoch: i64,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Snapshot {
    /// `None` without a metadata index or a photo.
    pub view: Option<View>,
}

pub type Action = filters::Action;

/// The key after `current`; the rating key only with rating on.
pub fn next_key(current: Option<SortKey>, rating: bool) -> Option<SortKey> {
    let at = KEYS.iter().position(|key| *key == current).unwrap_or(0);
    KEYS.iter()
        .copied()
        .cycle()
        .skip(at + 1)
        .take(KEYS.len())
        .find(|key| rating || *key != Some(SortKey::Rating))
        .flatten()
}

fn name(key: Option<SortKey>) -> FeatureText<'static> {
    match key {
        None => FeatureText::FolderOrder,
        Some(SortKey::Name) => FeatureText::FileName,
        Some(SortKey::CaptureDate) => FeatureText::CaptureDate,
        Some(SortKey::Rating) => FeatureText::RatingMenu,
        Some(SortKey::Iso) => FeatureText::Iso,
        Some(SortKey::Camera) => FeatureText::Camera,
        Some(SortKey::Lens) => FeatureText::Lens,
    }
}

pub fn key(_revisions: &Revisions) -> Option<Revisions> {
    None
}

pub fn read(vm: &MainViewModel, _shell: &ShellSnapshot) -> Snapshot {
    Snapshot {
        view: vm.library_available().then(|| View {
            sort: vm.library_view().and_then(|(_, sort)| sort),
            rating: vm.rating_enabled(),
            folder_epoch: vm.folder_load_epoch(),
        }),
    }
}

pub fn build(snapshot: &Snapshot, out: &mut PanelBuilder<'_>) {
    let Some(view) = snapshot.view else {
        return;
    };
    let area = out.area();
    let height = HEIGHT.min(area.height);
    let rect = RectD {
        x: area.x,
        y: area.y + (area.height - height) / 2.0,
        width: KEY_WIDTH,
        height,
    };
    let text = feature_texts::text_for(out.language(), name(view.sort.map(|sort| sort.key)));
    let tip = format!("{}: {text}", out.text(WorkspaceText::SortBy));
    out.push(KEY, rect, ItemKind::Button { text, active: false }, true);
    out.tooltip(KEY, tip);

    let descending = view.sort.is_some_and(|sort| sort.descending);
    let (arrow, direction) = if descending {
        ("\u{2193}", WorkspaceText::SortDescending)
    } else {
        ("\u{2191}", WorkspaceText::SortAscending)
    };
    let rect = RectD {
        x: rect.right() + GAP,
        width: DIRECTION_WIDTH,
        ..rect
    };
    let kind = ItemKind::Button {
        text: arrow.to_owned(),
        active: false,
    };
    out.push(DIRECTION, rect, kind, view.sort.is_some());
    out.tooltip(DIRECTION, out.text(direction));
}

pub fn action(outcome: &Outcome, _item: Option<RectD>, snapshot: &Snapshot) -> Option<Action> {
    let Outcome::Click { id, .. } = *outcome else {
        return None;
    };
    let view = snapshot.view?;
    let action = match id.index {
        KEY => LibraryAction::Sort(next_key(view.sort.map(|sort| sort.key), view.rating)),
        DIRECTION if view.sort.is_some() => LibraryAction::Descending,
        _ => return None,
    };
    Some(Action {
        folder_epoch: view.folder_epoch,
        action,
    })
}

pub fn apply(vm: &mut MainViewModel, action: &Action) -> ChangeSet {
    filters::apply(vm, action)
}

/// The room the segment takes in the toolbar; 0 while it shows nothing.
pub fn width(snapshot: &Snapshot) -> f64 {
    if snapshot.view.is_some() {
        KEY_WIDTH + GAP + DIRECTION_WIDTH
    } else {
        0.0
    }
}
