//! Rust-only (no C# counterpart): stars, flags, colour labels and the Quick Collection mark of the photo on screen
//! (step W9). A click on the value that is set takes it off again. With rating off there is one button that turns it
//! on; nothing else does. The Quick Collection check is here because this panel is read at every refresh.

use pr_core::library::collections::QUICK_COLLECTION;
use pr_core::metadata::{Flag, Label, Rating, XmpChange, XmpMetadata};

use crate::input::primitives::RectD;
use crate::localization::cull_texts;
use crate::localization::feature_texts::{self, FeatureText};
use crate::localization::workspace_texts::WorkspaceText;
use crate::menus::collections::CollectionAction;
use crate::viewmodels::main::{ChangeSet, MainViewModel, Revisions};
use crate::workspace::builder::{GAP, PanelBuilder, ROW};
use crate::workspace::interact::Outcome;
use crate::workspace::panels::ShellSnapshot;
use crate::workspace::scene::ItemKind;

/// The item indexes. The toolbar segment uses the same ones.
const TURN_ON: u32 = 0;
/// Plus the number of stars, 1 to 5.
const STARS: u32 = 10;
pub(crate) const PICKED: u32 = 20;
pub(crate) const REJECTED: u32 = 21;
/// Plus the place in [`LABELS`].
const LABEL: u32 = 30;
const QUICK: u32 = 40;
const AUTO: u32 = 41;

/// Side of a star and of a colour button, DIP.
const STAR_SIDE: f64 = 22.0;
const SWATCH_WIDTH: f64 = 22.0;
const SWATCH_HEIGHT: f64 = 18.0;

/// The colour labels with their colour (`0xRRGGBB`) and name.
const LABELS: [(Label, u32, FeatureText<'static>); 4] = [
    (Label::Red, 0x00D6_4545, FeatureText::Red),
    (Label::Yellow, 0x00E0_C040, FeatureText::Yellow),
    (Label::Green, 0x004C_AF50, FeatureText::Green),
    (Label::Blue, 0x004A_7FD6, FeatureText::Blue),
];

/// The photo a click acts on: the one the items were drawn for.
#[derive(Debug, Clone, PartialEq)]
pub struct Target {
    pub photo: String,
    pub folder_epoch: i64,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub enum Ratings {
    /// No writer, or no photo.
    #[default]
    Absent,
    /// The rating switch is off.
    Off,
    On {
        values: XmpMetadata,
        target: Target,
    },
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Snapshot {
    pub ratings: Ratings,
    /// The photo and whether it is in the Quick Collection; `None` without a collection store or a photo.
    pub quick: Option<(Target, bool)>,
    /// A rating key shows the next photo.
    pub auto_advance: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Action {
    TurnOn,
    Set { target: Target, change: XmpChange },
    Quick(Target),
    AutoAdvance,
}

pub fn key(_revisions: &Revisions) -> Option<Revisions> {
    None
}

pub fn read(vm: &MainViewModel, _shell: &ShellSnapshot) -> Snapshot {
    let folder_epoch = vm.folder_load_epoch();
    let ratings = match vm.rating_switch_state() {
        None => Ratings::Absent,
        Some((false, _)) => Ratings::Off,
        Some((true, _)) => vm
            .rating_menu_state()
            .map_or(Ratings::Absent, |(values, _, photo)| Ratings::On {
                values,
                target: Target { photo, folder_epoch },
            }),
    };
    Snapshot {
        ratings,
        quick: vm
            .quick_collection_mark()
            .map(|(photo, member)| (Target { photo, folder_epoch }, member)),
        auto_advance: vm.auto_advance(),
    }
}

/// Five stars from `x`, each `side` wide.
pub(crate) fn push_stars(out: &mut PanelBuilder<'_>, values: &XmpMetadata, x: f64, y: f64, side: f64, height: f64) {
    let stars = values.rating.map_or(0, Rating::stars);
    for (number, place) in (1..=5_u8).zip(0_u8..) {
        let rect = RectD {
            x: x + f64::from(place) * side,
            y,
            width: side,
            height,
        };
        let filled = number <= stars;
        out.push(STARS + u32::from(number), rect, ItemKind::Star { filled }, true);
    }
}

/// What a click on the item `index` changes, given what the photo has: the value that is set is taken off.
pub(crate) fn change_for(index: u32, values: &XmpMetadata) -> Option<XmpChange> {
    let flag = |flag: Flag| {
        XmpChange::Flag(if values.flag == Some(flag) {
            Flag::Unflagged
        } else {
            flag
        })
    };
    match index {
        PICKED => Some(flag(Flag::Picked)),
        REJECTED => Some(flag(Flag::Rejected)),
        _ => {
            if let Some(number) = index.checked_sub(STARS).filter(|number| (1..=5).contains(number)) {
                let number = u8::try_from(number).ok()?;
                let set = values.rating.map_or(0, Rating::stars) == number;
                return Rating::new(if set { 0 } else { number }).map(XmpChange::Rating);
            }
            let place = usize::try_from(index.checked_sub(LABEL)?).ok()?;
            let (label, _, _) = LABELS.into_iter().nth(place)?;
            let set = values.label.as_ref() == Some(&label);
            Some(XmpChange::Label((!set).then_some(label)))
        }
    }
}

pub fn build(snapshot: &Snapshot, out: &mut PanelBuilder<'_>) {
    out.section(out.text(WorkspaceText::PanelRating));
    match &snapshot.ratings {
        Ratings::Absent => {}
        Ratings::Off => {
            let row = out.row(ROW);
            let text = out.text(WorkspaceText::TurnOnRatings);
            out.push(TURN_ON, row, ItemKind::Button { text, active: false }, true);
        }
        Ratings::On { values, .. } => {
            let row = out.row(ROW);
            push_stars(out, values, row.x, row.y, STAR_SIDE, row.height);

            let row = out.row(ROW);
            let half = ((row.width - GAP) / 2.0).max(0.0);
            for (index, x, name, flag) in [
                (PICKED, row.x, FeatureText::Picked, Flag::Picked),
                (REJECTED, row.x + half + GAP, FeatureText::Rejected, Flag::Rejected),
            ] {
                let kind = ItemKind::Button {
                    text: feature_texts::text_for(out.language(), name),
                    active: values.flag == Some(flag),
                };
                out.push(index, RectD { x, width: half, ..row }, kind, true);
            }

            let row = out.row(SWATCH_HEIGHT);
            for (place, (label, rgb, name)) in (0_u8..).zip(LABELS) {
                let index = LABEL + u32::from(place);
                let rect = RectD {
                    x: row.x + f64::from(place) * (SWATCH_WIDTH + GAP),
                    width: SWATCH_WIDTH,
                    ..row
                };
                let active = values.label.as_ref() == Some(&label);
                out.push(index, rect, ItemKind::Swatch { rgb, active }, true);
                out.tooltip(index, feature_texts::text_for(out.language(), name));
            }
        }
    }
    if let Some((_, checked)) = &snapshot.quick {
        let row = out.row(ROW);
        let text = out.text(WorkspaceText::QuickCollection);
        let kind = ItemKind::Check {
            text,
            checked: *checked,
        };
        out.push(QUICK, row, kind, true);
    }
    if matches!(snapshot.ratings, Ratings::On { .. }) {
        let row = out.row(ROW);
        let kind = ItemKind::Check {
            text: cull_texts::auto_advance(out.language()),
            checked: snapshot.auto_advance,
        };
        out.push(AUTO, row, kind, true);
    }
}

pub fn action(outcome: &Outcome, _item: Option<RectD>, snapshot: &Snapshot) -> Option<Action> {
    let Outcome::Click { id, .. } = *outcome else {
        return None;
    };
    match (id.index, &snapshot.ratings) {
        (AUTO, Ratings::On { .. }) => Some(Action::AutoAdvance),
        (QUICK, _) => snapshot.quick.as_ref().map(|(target, _)| Action::Quick(target.clone())),
        (TURN_ON, Ratings::Off) => Some(Action::TurnOn),
        (index, Ratings::On { values, target }) => change_for(index, values).map(|change| Action::Set {
            target: target.clone(),
            change,
        }),
        _ => None,
    }
}

pub fn apply(vm: &mut MainViewModel, action: &Action) -> ChangeSet {
    match action {
        // The button of a switch that is on by now must not turn it off.
        Action::TurnOn if vm.rating_enabled() => ChangeSet::default(),
        Action::TurnOn => vm.toggle_rating(),
        Action::Set { target, change } if target.folder_epoch == vm.folder_load_epoch() => {
            vm.apply_metadata_from_menu(&target.photo, change.clone())
        }
        Action::Set { .. } => ChangeSet::default(),
        Action::AutoAdvance => vm.toggle_auto_advance(),
        Action::Quick(target) => vm.apply_collection_action(
            &target.photo,
            target.folder_epoch,
            &CollectionAction::Toggle(QUICK_COLLECTION.to_owned()),
        ),
    }
}
