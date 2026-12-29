//! Rust-only (no C# counterpart): the History panel of Develop (step D12): the edit steps of the photo in this session,
//! the newest on top and the current one marked. A click jumps there; that is no new step.

use std::cell::OnceCell;

use pr_core::edit::recipe::{EditRecipe, Geometry, LensRecipe, RawRecipe};

use crate::input::primitives::RectD;
use crate::localization::ai_texts::{self, AiText};
use crate::localization::feature_texts::{self, FeatureText};
use crate::localization::look_texts::{self, LookText};
use crate::localization::proof_texts;
use crate::localization::workspace_texts::{self, WorkspaceText};
use crate::viewmodels::edit::{EditParam, LookField, RawField, perspective_moves};
use crate::viewmodels::main::{ChangeSet, MainViewModel, Revisions};
use crate::workspace::builder::{PanelBuilder, ROW, hashed_index};
use crate::workspace::interact::Outcome;
use crate::workspace::panels::{PanelKind, ShellSnapshot, edit_rows};
use crate::workspace::scene::ItemKind;

/// One state of the history.
#[derive(Debug, Clone)]
pub struct Row {
    /// Its place in the history, 0 the oldest.
    pub state: usize,
    pub recipe: EditRecipe,
    /// What led to it.
    pub text: String,
    pub current: bool,
    /// The item index, once [`Snapshot::row_index`] was asked for it: printing a recipe with many spots or brush points
    /// is too slow for every frame.
    id: OnceCell<u32>,
}

impl Row {
    /// For the tests: whether the item index is worked out.
    #[doc(hidden)]
    pub fn id_known(&self) -> bool {
        self.id.get().is_some()
    }
}

/// Without the item index, which follows from the other values and the photo.
impl PartialEq for Row {
    fn eq(&self, other: &Self) -> bool {
        // No `..`: a new field has to be placed here.
        let Self {
            state,
            recipe,
            text,
            current,
            id: _,
        } = self;
        *state == other.state && *recipe == other.recipe && *text == other.text && *current == other.current
    }
}

impl Eq for Row {}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Snapshot {
    /// The newest first; empty without a step.
    pub rows: Vec<Row>,
    pub photo: String,
    pub folder_epoch: i64,
}

impl Snapshot {
    /// The item index of `row`, one of [`Self::rows`]: a press on a row is never released as another state that took
    /// its place.
    pub fn row_index(&self, row: &Row) -> u32 {
        *row.id
            .get_or_init(|| hashed_index(&format!("{}\n{}\n{:?}", self.photo, row.state, row.recipe), 1 << 31))
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Action {
    pub photo: String,
    pub folder_epoch: i64,
    pub state: usize,
    /// The recipe the row showed.
    pub expected: EditRecipe,
}

/// Up to a hundred recipes are copied and named by a read: not for a drag step or another change of the values.
pub fn key(revisions: &Revisions) -> Option<Revisions> {
    Some(Revisions {
        folder: revisions.folder,
        language: revisions.language,
        history: revisions.history,
        ..Revisions::default()
    })
}

pub fn read(vm: &MainViewModel, _shell: &ShellSnapshot) -> Snapshot {
    let (Some((states, at)), Some(photo)) = (vm.edit_history(), vm.edit_photo()) else {
        return Snapshot::default();
    };
    let rows: Vec<Row> = vm.with_ctx(|ctx| {
        let language = ctx.texts.code();
        states
            .iter()
            .enumerate()
            .rev()
            .map(|(state, recipe)| Row {
                state,
                recipe: recipe.clone(),
                text: label(
                    language,
                    state.checked_sub(1).and_then(|before| states.get(before)),
                    recipe,
                ),
                current: state == at,
                id: OnceCell::new(),
            })
            .collect()
    });
    Snapshot {
        rows,
        photo: photo.to_owned(),
        folder_epoch: vm.workspace_revisions().folder,
    }
}

/// What led from `before` to `after`: the one value that changed, else what kind of change it was; "Reset all" only when
/// more than one went back to neutral. `None` = the oldest state.
fn label(language: &str, before: Option<&EditRecipe>, after: &EditRecipe) -> String {
    let text = |text| workspace_texts::text_for(language, text);
    let Some(before) = before else {
        return text(WorkspaceText::HistoryStart);
    };
    // The AI noise reduction, which may turn on development from sensor data with it, or switch off the camera profile.
    let sensor_on = !before.raw.is_on() && after.raw.is_on();
    let only_noise = EditRecipe {
        ai_noise: after.ai_noise.clone(),
        raw: if sensor_on {
            after.raw
        } else if after.ai_noise.is_some() {
            RawRecipe {
                camera_profile: after.raw.camera_profile,
                ..before.raw
            }
        } else {
            before.raw
        },
        ..before.clone()
    };
    if before.ai_noise != after.ai_noise && only_noise == *after {
        return match (&before.ai_noise, &after.ai_noise) {
            (Some(old), Some(new)) if old.base == new.base => ai_texts::noise_strength(language, new.strength),
            _ => ai_texts::text_for(language, AiText::NoiseReduce),
        };
    }
    let only_locals = EditRecipe {
        locals: after.locals.clone(),
        ..before.clone()
    };
    if before.locals != after.locals && only_locals == *after {
        let masks = |recipe: &EditRecipe| {
            recipe
                .locals
                .as_deref()
                .map(|locals| locals.masks.clone())
                .unwrap_or_default()
        };
        let removals = |recipe: &EditRecipe| {
            recipe
                .locals
                .as_deref()
                .map(|locals| locals.removals.clone())
                .unwrap_or_default()
        };
        if removals(before) != removals(after) {
            return ai_texts::text_for(language, AiText::RemoveTool);
        }
        return text(if masks(before) == masks(after) {
            WorkspaceText::SpotRemoval
        } else {
            WorkspaceText::LocalEdit
        });
    }
    // A camera profile takes the AI noise reduction with it.
    if before.raw.camera_profile != after.raw.camera_profile
        && *after
            == (EditRecipe {
                raw: after.raw,
                ai_noise: after.ai_noise.clone(),
                ..before.clone()
            })
    {
        return proof_texts::camera_history(language, after.raw.camera_profile.is_some());
    }
    // The switch of the lens database, alone or with the profile of the file that it switched off (or was switched off
    // by).
    let switched = EditRecipe {
        lens: LensRecipe {
            database: after.lens.database,
            ..before.lens
        },
        raw: RawRecipe {
            profile: after.raw.profile,
            ..before.raw
        },
        ..before.clone()
    };
    if before.lens.database != after.lens.database && switched == *after {
        let file = after.raw.profile > before.raw.profile;
        return feature_texts::text_for(
            language,
            if file {
                FeatureText::LensProfileSwitch
            } else {
                FeatureText::LensDatabaseSwitch
            },
        );
    }
    // The sensor development has values of its own.
    if before.raw != after.raw
        && *after
            == (EditRecipe {
                raw: after.raw,
                ..before.clone()
            })
    {
        let changed: Vec<RawField> = RawField::ALL
            .into_iter()
            .filter(|field| field.value(&before.raw) != field.value(&after.raw))
            .collect();
        return match changed.as_slice() {
            // No sensor value changed: the lens profile of the file was switched.
            [] if before.raw.source == after.raw.source => {
                feature_texts::text_for(language, FeatureText::LensProfileSwitch)
            }
            &[field] if before.raw.source == after.raw.source => feature_texts::text_for(
                language,
                FeatureText::RawRow {
                    field,
                    value: field.value(&after.raw),
                },
            ),
            _ => feature_texts::text_for(language, FeatureText::RawSwitch),
        };
    }
    // A turn is named as one: the crop values are those of the screen, so it changes them too.
    let turned = EditRecipe {
        geometry: Geometry {
            turns: after.geometry.turns,
            ..before.geometry
        },
        ..before.clone()
    };
    if turned == *after {
        match (after.geometry.turns - before.geometry.turns).rem_euclid(4) {
            1 => return text(WorkspaceText::RotateRight),
            2 => return text(WorkspaceText::Rotate180),
            3 => return text(WorkspaceText::RotateLeft),
            _ => {}
        }
    }
    // Drawn points are no parameter.
    let mut only_curve = before.clone();
    only_curve.develop.curve = after.develop.curve;
    only_curve.develop.curves.clone_from(&after.develop.curves);
    if before.develop.curves != after.develop.curves && only_curve == *after {
        return text(WorkspaceText::PanelCurve);
    }
    // Colour grading, grain and calibration have sliders of their own, which are no parameters.
    let mut only_grading = before.clone();
    only_grading.develop.grading = after.develop.grading;
    if before.develop.grading != after.develop.grading && only_grading == *after {
        return look_label(language, before, after, LookText::PanelGrading);
    }
    let mut only_grain = before.clone();
    only_grain.develop.grain = after.develop.grain;
    if before.develop.grain != after.develop.grain && only_grain == *after {
        return look_label(language, before, after, LookText::Grain);
    }
    let mut only_calibration = before.clone();
    only_calibration.develop.calibration = after.develop.calibration;
    if before.develop.calibration != after.develop.calibration && only_calibration == *after {
        return look_label(language, before, after, LookText::PanelCalibration);
    }
    let mut only_perspective = before.clone();
    only_perspective.geometry.perspective = after.geometry.perspective;
    if before.geometry.perspective != after.geometry.perspective && only_perspective == *after {
        return look_label(language, before, after, LookText::PanelPerspective);
    }
    // Without corner light there is no midpoint: taking the light away is one change.
    let midpoint_dropped = before.lens.falloff != 0 && after.lens.falloff == 0;
    let (crop, values): (Vec<EditParam>, Vec<EditParam>) = EditParam::ALL
        .into_iter()
        .filter(|param| param.value(before) != param.value(after))
        .filter(|&param| !(midpoint_dropped && param == EditParam::CornerMidpoint))
        .partition(|param| {
            matches!(
                param,
                EditParam::CropRatio | EditParam::CropSize | EditParam::CropX | EditParam::CropY
            )
        });
    let crop_changed = before.crop != after.crop;
    // A turn, the switch of the lens database, grading, grain, calibration and perspective have no parameter of their own.
    let other = before.geometry.turns != after.geometry.turns
        || before.lens.database != after.lens.database
        || LookField::ALL
            .into_iter()
            .any(|field| field.value(before) != field.value(after));
    let curve_only = !values.is_empty()
        && values
            .iter()
            .all(|&param| edit_rows::panel_of(param) == PanelKind::Curve);
    let one = match (values.as_slice(), crop.as_slice()) {
        _ if other => None,
        (&[param], _) if !crop_changed => Some(param),
        ([], &[param]) => Some(param),
        ([], _) if crop_changed => return text(WorkspaceText::Crop),
        // Several points at once, as a preset sets them.
        _ if curve_only && !crop_changed && *after != EditRecipe::default() => return text(WorkspaceText::PanelCurve),
        _ => None,
    };
    match one {
        Some(param) => feature_texts::text_for(
            language,
            FeatureText::EditPanelRow {
                param,
                value: param.value(after),
            },
        ),
        None if *after == EditRecipe::default() => text(WorkspaceText::ResetAll),
        None => text(WorkspaceText::HistorySeveral),
    }
}

/// A change of colour grading, grain, calibration or perspective only: the one value that changed, else `name`.
fn look_label(language: &str, before: &EditRecipe, after: &EditRecipe, name: LookText) -> String {
    // Without an amount there is no size or roughness: taking the grain away is one change.
    let grain_dropped = before.develop.grain.amount != 0 && after.develop.grain.amount == 0;
    // Nor an offset without a moved picture.
    let offset_dropped =
        perspective_moves(before.geometry.perspective) && !perspective_moves(after.geometry.perspective);
    let changed: Vec<LookField> = LookField::ALL
        .into_iter()
        .filter(|field| field.value(before) != field.value(after))
        .filter(|field| !(grain_dropped && matches!(field, LookField::GrainSize | LookField::GrainRoughness)))
        .filter(|field| !(offset_dropped && matches!(field, LookField::PerspOffsetX | LookField::PerspOffsetY)))
        .collect();
    match changed.as_slice() {
        &[field] => look_texts::text_for(
            language,
            LookText::Named {
                field,
                value: field.value(after),
            },
        ),
        _ if *after == EditRecipe::default() => workspace_texts::text_for(language, WorkspaceText::ResetAll),
        _ => look_texts::text_for(language, name),
    }
}

pub fn build(snapshot: &Snapshot, out: &mut PanelBuilder<'_>) {
    out.section(out.text(WorkspaceText::PanelHistory));
    for row in &snapshot.rows {
        let area = out.row(ROW);
        out.push(
            snapshot.row_index(row),
            area,
            ItemKind::Button {
                text: row.text.clone(),
                active: row.current,
            },
            true,
        );
    }
}

pub fn action(outcome: &Outcome, _item: Option<RectD>, snapshot: &Snapshot) -> Option<Action> {
    let Outcome::Click { id, .. } = *outcome else {
        return None;
    };
    let row = snapshot.rows.iter().find(|row| snapshot.row_index(row) == id.index)?;
    Some(Action {
        photo: snapshot.photo.clone(),
        folder_epoch: snapshot.folder_epoch,
        state: row.state,
        expected: row.recipe.clone(),
    })
}

pub fn apply(vm: &mut MainViewModel, action: &Action) -> ChangeSet {
    vm.edit_jump(
        &action.photo,
        action.folder_epoch,
        action.state,
        action.expected.clone(),
    )
}
