//! Rust-only (no C# counterpart): the rows of the sliders that are no edit parameters ([`LookField`]), shared by the
//! panels that hold them. A new slider of that kind goes here.

use pr_core::edit::recipe::EditRecipe;

use crate::input::primitives::RectD;
use crate::localization::look_texts::{self, LookText};
use crate::viewmodels::edit::{LookField, TypedValue};
use crate::viewmodels::main::{ChangeSet, MainViewModel};
use crate::workspace::builder::{GROUP_RIGHT, PanelBuilder, PanelUi};
use crate::workspace::interact::Outcome;
use crate::workspace::panels::develop::Target;
use crate::workspace::panels::edit_rows;
use crate::workspace::scene::ItemKind;

/// The sliders and their texts have these codes plus the place of the value in [`LookField::ALL`], above the codes of
/// the rows and buttons of the panels.
const SLIDER_CODE: u32 = 160;
const LABEL_CODE: u32 = 192;
const _: () = assert!(LookField::ALL.len() <= (LABEL_CODE - SLIDER_CODE) as usize);

/// Heights of one value's row, as those of the other sliders.
const LABEL_HEIGHT: f64 = 18.0;
const SLIDER_HEIGHT: f64 = 14.0;

/// One slider as it is shown.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LookRow {
    pub field: LookField,
    pub text: String,
    pub value: i32,
    /// Size and roughness have nothing to change without grain, an offset nothing without a moved picture.
    pub enabled: bool,
    /// The keys change it.
    pub chosen: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Command {
    /// A click on a slider.
    Set(LookField, i32),
    /// The slider is dragged to the value.
    Drag(LookField, i32),
    /// The drag ended at the value; `None` when there is no release position.
    DragEnd(Option<(LookField, i32)>),
    /// A double click on a slider.
    Clear(LookField),
    /// A double click on the value text: asks for the value.
    Type(LookField),
}

/// The rows of `fields` with the values of `recipe`.
pub(super) fn rows(vm: &MainViewModel, recipe: &EditRecipe, fields: &[LookField]) -> Vec<LookRow> {
    let chosen = vm.chosen_look();
    vm.with_ctx(|ctx| {
        fields
            .iter()
            .map(|&field| {
                let value = field.value(recipe);
                LookRow {
                    field,
                    text: look_texts::text_for(ctx.texts.code(), LookText::Row { field, value }),
                    value,
                    enabled: field.enabled(recipe),
                    chosen: chosen == Some(field),
                }
            })
            .collect()
    })
}

fn place(field: LookField) -> u32 {
    (0..)
        .zip(LookField::ALL)
        .find_map(|(at, other)| (other == field).then_some(at))
        .unwrap_or(0)
}

/// The slider with `code`.
fn field_of(code: u32) -> Option<LookField> {
    let at = usize::try_from(code.checked_sub(SLIDER_CODE)?).ok()?;
    LookField::ALL.get(at).copied()
}

/// Adds the value text and the slider of `row`.
pub(super) fn push(out: &mut PanelBuilder<'_>, target: &Target, row: &LookRow) {
    let at = place(row.field);
    let area = out.row(LABEL_HEIGHT + SLIDER_HEIGHT);
    out.push(
        target.index(LABEL_CODE + at),
        RectD {
            height: LABEL_HEIGHT,
            ..area
        },
        ItemKind::Label {
            text: if row.chosen {
                format!("▸ {}", row.text)
            } else {
                row.text.clone()
            },
        },
        true,
    );
    if row.enabled {
        out.entry(target.index(LABEL_CODE + at));
    }
    let (min, max) = row.field.range();
    out.push(
        target.index(SLIDER_CODE + at),
        RectD {
            y: area.y + LABEL_HEIGHT,
            height: SLIDER_HEIGHT,
            ..area
        },
        ItemKind::Slider {
            value: f64::from(row.value),
            min: f64::from(min),
            max: f64::from(max),
        },
        row.enabled,
    );
    if row.chosen {
        out.reveal(area, reveal_key(row.field));
    }
}

/// The key under which the column brings the row of the chosen `field` into view.
fn reveal_key(field: LookField) -> String {
    format!("look{}", place(field))
}

/// What `outcome` on the item with `code` (`item`: its rectangle) means; `None` when it is no slider of these rows.
pub(super) fn command(code: u32, outcome: Outcome, item: Option<RectD>) -> Option<Command> {
    let Some(field) = field_of(code) else {
        let at = usize::try_from(code.checked_sub(LABEL_CODE)?).ok()?;
        let field = *LookField::ALL.get(at)?;
        return matches!(outcome, Outcome::DoubleClick(_)).then_some(Command::Type(field));
    };
    Some(match outcome {
        Outcome::Click { at, .. } => Command::Set(field, edit_rows::value_at(item?, at, field.range())?),
        Outcome::Drag { at, .. } => Command::Drag(field, edit_rows::value_at(item?, at, field.range())?),
        // Without the item the drag still ends.
        Outcome::DragEnd { at, .. } => Command::DragEnd(
            item.and_then(|item| edit_rows::value_at(item, at, field.range()))
                .map(|value| (field, value)),
        ),
        Outcome::DragCancel(_) => Command::DragEnd(None),
        Outcome::DoubleClick(_) => Command::Clear(field),
        _ => return None,
    })
}

pub(super) fn apply(vm: &mut MainViewModel, target: &Target, command: Command) -> ChangeSet {
    let Some((photo, epoch)) = target.live(vm) else {
        return ChangeSet::default();
    };
    match command {
        Command::Set(field, value) => vm.look_set(photo, epoch, field, value),
        Command::Drag(field, value) => vm.look_drag(photo, epoch, field, value),
        Command::DragEnd(last) => {
            let mut changes = last
                .map(|(field, value)| vm.look_drag(photo, epoch, field, value))
                .unwrap_or_default();
            changes.merge(vm.edit_drag_end());
            changes
        }
        Command::Clear(field) => vm.look_clear(photo, epoch, field),
        Command::Type(field) => vm.edit_type(photo, epoch, TypedValue::Look(field)),
    }
}

/// Call after a command on these rows: the column does not move under the pointer, neither when the history below gets
/// shorter nor to the row the pointer has chosen.
pub fn keep_scroll(ui: &mut PanelUi, vm: &MainViewModel) {
    ui.hold_scroll(GROUP_RIGHT);
    if let Some(field) = vm.chosen_look() {
        ui.keep_scroll(GROUP_RIGHT, reveal_key(field));
    }
}
