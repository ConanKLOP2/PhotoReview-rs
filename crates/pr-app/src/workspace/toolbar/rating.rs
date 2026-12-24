//! Rust-only (no C# counterpart): stars and flags in the toolbar (step W9). The values, the clicks and what they do are
//! those of the rating panel; with rating off the segment is empty and the panel holds the button that turns it on.

use pr_core::metadata::{Flag, XmpMetadata};

use crate::input::primitives::RectD;
use crate::localization::feature_texts::{self, FeatureText};
use crate::viewmodels::main::{ChangeSet, MainViewModel, Revisions};
use crate::workspace::builder::PanelBuilder;
use crate::workspace::interact::Outcome;
use crate::workspace::panels::ShellSnapshot;
use crate::workspace::panels::rating::{self, PICKED, REJECTED, Target};
use crate::workspace::scene::ItemKind;

const STAR_WIDTH: f64 = 20.0;
const FLAG_WIDTH: f64 = 24.0;
/// Between the stars and the flags.
const SPACE: f64 = 8.0;
const HEIGHT: f64 = 28.0;

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Snapshot {
    /// `None` with rating off or without a photo.
    pub on: Option<(XmpMetadata, Target)>,
}

pub type Action = rating::Action;

pub fn key(_revisions: &Revisions) -> Option<Revisions> {
    None
}

pub fn read(vm: &MainViewModel, _shell: &ShellSnapshot) -> Snapshot {
    let folder_epoch = vm.folder_load_epoch();
    Snapshot {
        on: vm
            .rating_menu_state()
            .map(|(values, _, photo)| (values, Target { photo, folder_epoch })),
    }
}

pub fn build(snapshot: &Snapshot, out: &mut PanelBuilder<'_>) {
    let Some((values, _)) = &snapshot.on else {
        return;
    };
    let area = out.area();
    let y = area.y + (area.height - HEIGHT) / 2.0;
    rating::push_stars(out, values, area.x, y, STAR_WIDTH, HEIGHT);
    let flags = area.x + 5.0 * STAR_WIDTH + SPACE;
    for (index, x, glyph, name, flag) in [
        (PICKED, flags, "\u{2691}", FeatureText::Picked, Flag::Picked),
        (
            REJECTED,
            flags + FLAG_WIDTH,
            "\u{2715}",
            FeatureText::Rejected,
            Flag::Rejected,
        ),
    ] {
        let rect = RectD {
            x,
            y,
            width: FLAG_WIDTH,
            height: HEIGHT,
        };
        let kind = ItemKind::Button {
            text: glyph.to_owned(),
            active: values.flag == Some(flag),
        };
        out.push(index, rect, kind, true);
        out.tooltip(index, feature_texts::text_for(out.language(), name));
    }
}

pub fn action(outcome: &Outcome, _item: Option<RectD>, snapshot: &Snapshot) -> Option<Action> {
    let Outcome::Click { id, .. } = *outcome else {
        return None;
    };
    let (values, target) = snapshot.on.as_ref()?;
    rating::change_for(id.index, values).map(|change| Action::Set {
        target: target.clone(),
        change,
    })
}

pub fn apply(vm: &mut MainViewModel, action: &Action) -> ChangeSet {
    rating::apply(vm, action)
}

/// The room the segment takes in the toolbar; 0 while it shows nothing.
pub fn width(snapshot: &Snapshot) -> f64 {
    if snapshot.on.is_some() {
        5.0 * STAR_WIDTH + SPACE + 2.0 * FLAG_WIDTH
    } else {
        0.0
    }
}
