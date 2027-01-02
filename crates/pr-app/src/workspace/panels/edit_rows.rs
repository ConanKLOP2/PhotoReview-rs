//! Rust-only (no C# counterpart): the row of one edit parameter (its value text and its mouse slider), shared by the
//! panels that hold parameters, and which panel holds which.

use pr_core::edit::recipe::EditRecipe;

use crate::input::primitives::{PointD, RectD};
use crate::localization::feature_texts::{self, FeatureText};
use crate::viewmodels::edit::{EditParam, LookField};
use crate::viewmodels::main::MainViewModel;
use crate::workspace::builder::PanelBuilder;
use crate::workspace::panels::PanelKind;
use crate::workspace::panels::develop::Target;
use crate::workspace::scene::{ItemKind, SLIDER_KNOB_WIDTH};

/// Heights of one parameter's row: its value text, and its slider under it.
const LABEL_HEIGHT: f64 = 18.0;
const SLIDER_HEIGHT: f64 = 14.0;

/// The sliders have the codes 0 to 63, the index of their parameter in [`EditParam::ALL`]; their texts have the same
/// index above this code. Buttons start at 128.
pub(super) const LABEL_CODE: u32 = 64;
const _: () = assert!(EditParam::ALL.len() <= LABEL_CODE as usize);
/// The bits of an item id that hold the code.
pub(super) const CODE_BITS: u32 = 8;

/// How near (DIP) the knob's neutral position a pointer still means 0 on a slider with values both ways. Without it no
/// physical pixel gives 0 at some display scales (150%); from 100% up the nearest one is never further than this.
const NEUTRAL_SNAP: f64 = 0.5;

/// One slider as it is shown.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SliderRow {
    pub value: i32,
    /// An offset has nothing to move without a crop, the midpoint nothing without corner light.
    pub enabled: bool,
}

/// The panel that holds the row of `param`.
pub fn panel_of(param: EditParam) -> PanelKind {
    match param {
        EditParam::Exposure
        | EditParam::Temperature
        | EditParam::Tint
        | EditParam::Contrast
        | EditParam::Highlights
        | EditParam::Shadows
        | EditParam::Whites
        | EditParam::Blacks
        | EditParam::Vibrance
        | EditParam::Saturation
        | EditParam::Clarity
        | EditParam::Texture
        | EditParam::Dehaze => PanelKind::Develop,
        EditParam::Mix(..) => PanelKind::ColourMix,
        EditParam::CurveLow | EditParam::CurveMiddle | EditParam::CurveHigh => PanelKind::Curve,
        EditParam::Sharpen
        | EditParam::SharpenRadius
        | EditParam::SharpenThreshold
        | EditParam::NoiseLuminance
        | EditParam::NoiseColor => PanelKind::Sharpness,
        EditParam::VignetteAmount | EditParam::VignetteMidpoint | EditParam::VignetteFeather => PanelKind::Effects,
        EditParam::Distortion
        | EditParam::RedFringe
        | EditParam::BlueFringe
        | EditParam::CornerLight
        | EditParam::CornerMidpoint
        | EditParam::Defringe => PanelKind::Lens,
        EditParam::CropRatio | EditParam::CropSize | EditParam::CropX | EditParam::CropY | EditParam::Straighten => {
            PanelKind::Geometry
        }
    }
}

/// The parameters of the panel `kind`, in the order of its rows.
pub fn params_of(kind: PanelKind) -> impl Iterator<Item = EditParam> {
    EditParam::ALL.into_iter().filter(move |&param| panel_of(param) == kind)
}

/// The value texts (the chosen one marked) and the sliders of the panel `kind`.
pub(super) fn rows(vm: &MainViewModel, recipe: &EditRecipe, kind: PanelKind) -> (Vec<String>, Vec<SliderRow>) {
    rows_of(vm, recipe, params_of(kind))
}

/// [`rows`] for the parameters `params`.
pub(super) fn rows_of(
    vm: &MainViewModel,
    recipe: &EditRecipe,
    params: impl Iterator<Item = EditParam>,
) -> (Vec<String>, Vec<SliderRow>) {
    let chosen = vm.chosen_param();
    vm.with_ctx(|ctx| {
        params
            .map(|param| {
                let value = param.value(recipe);
                let row = feature_texts::text_for(ctx.texts.code(), FeatureText::EditPanelRow { param, value });
                let text = if chosen == Some(param) {
                    format!("▸ {row}")
                } else {
                    row
                };
                let enabled = match param {
                    EditParam::CropX | EditParam::CropY => recipe.crop.is_some(),
                    EditParam::CornerMidpoint => recipe.lens.falloff != 0,
                    _ => true,
                };
                (text, SliderRow { value, enabled })
            })
            .unzip()
    })
}

/// The parameter whose slider has `code`.
pub(super) fn param_of(code: u32) -> Option<EditParam> {
    usize::try_from(code)
        .ok()
        .and_then(|at| EditParam::ALL.get(at).copied())
}

/// `recipe` with every slider of the panel `kind` back where it changes nothing: its parameters (all three axes of the
/// colour mix) and its look sliders. Switches and everything of other panels stay.
#[must_use]
pub fn cleared_section(recipe: EditRecipe, kind: PanelKind) -> EditRecipe {
    let cleared = params_of(kind).fold(recipe, |recipe, param| param.cleared(recipe));
    LookField::ALL
        .into_iter()
        .filter(|field| field.panel() == kind)
        .fold(cleared, |recipe, field| field.set_to(recipe, field.neutral()))
}

/// The parameter whose value text has `code`.
pub(super) fn label_param_of(code: u32) -> Option<EditParam> {
    param_of(code.checked_sub(LABEL_CODE)?)
}

fn code_of(param: EditParam) -> u32 {
    (0..)
        .zip(EditParam::ALL)
        .find_map(|(code, other)| (other == param).then_some(code))
        .unwrap_or(0)
}

/// Adds the row of `param`; the column brings the chosen one into view.
pub(super) fn push(
    out: &mut PanelBuilder<'_>,
    target: &Target,
    param: EditParam,
    text: &str,
    slider: SliderRow,
    chosen: bool,
) {
    let code = code_of(param);
    let area = out.row(LABEL_HEIGHT + SLIDER_HEIGHT);
    out.push(
        target.index(LABEL_CODE + code),
        RectD {
            height: LABEL_HEIGHT,
            ..area
        },
        ItemKind::Label { text: text.to_owned() },
        true,
    );
    // A crop ratio is a list, not a number.
    if slider.enabled && param != EditParam::CropRatio {
        out.entry(target.index(LABEL_CODE + code));
    }
    let (min, max) = param.range();
    out.push(
        target.index(code),
        RectD {
            y: area.y + LABEL_HEIGHT,
            height: SLIDER_HEIGHT,
            ..area
        },
        ItemKind::Slider {
            value: f64::from(slider.value),
            min: f64::from(min),
            max: f64::from(max),
        },
        slider.enabled,
    );
    if chosen {
        out.reveal(area, reveal_key(param));
    }
}

/// The key under which the column brings the row of the chosen `param` into view.
pub(super) fn reveal_key(param: EditParam) -> String {
    format!("edit{}", code_of(param))
}

/// The value of a slider of `range` at `at`: the inverse of where the painter puts the knob's middle, with 0 held
/// within [`NEUTRAL_SNAP`]. `None` for a slider too narrow to move.
pub(super) fn value_at(item: RectD, at: PointD, (min, max): (i32, i32)) -> Option<i32> {
    let span = item.width - SLIDER_KNOB_WIDTH;
    if !span.is_finite() || span <= 0.0 || !at.x.is_finite() {
        return None;
    }
    let along = at.x - item.x - SLIDER_KNOB_WIDTH / 2.0;
    if min < 0 && max > 0 && (along - span * f64::from(-min) / f64::from(max - min)).abs() <= NEUTRAL_SNAP {
        return Some(0);
    }
    let share = (along / span).clamp(0.0, 1.0);
    // `share` is in 0..=1, so the result is within `min..=max`.
    Some((f64::from(min) + (share * f64::from(max - min)).round()) as i32)
}

#[cfg(test)]
mod section_tests {
    use super::*;

    #[test]
    fn a_section_reset_leaves_the_other_sections_alone() {
        let mut recipe = EditRecipe {
            exposure: 40,
            ..EditRecipe::default()
        };
        recipe.develop.mix.hue[1] = 10;
        recipe.develop.mix.saturation[2] = -20;
        recipe.develop.mix.luminance[3] = 30;
        recipe.develop.detail.sharpen = 50;
        recipe.develop.grading.saturation[0] = 25;
        recipe.develop.grain.amount = 30;
        recipe.lens.distortion = 5;

        let mix = cleared_section(recipe.clone(), PanelKind::ColourMix);
        assert_eq!(mix.develop.mix, Default::default());
        assert_eq!((mix.exposure, mix.develop.detail.sharpen), (40, 50));
        assert_eq!(mix.develop.grading, recipe.develop.grading);

        let grading = cleared_section(recipe.clone(), PanelKind::Grading);
        assert_eq!(grading.develop.grading, Default::default());
        assert_eq!(grading.develop.mix, recipe.develop.mix);

        let effects = cleared_section(recipe.clone(), PanelKind::Effects);
        assert_eq!(effects.develop.grain.amount, 0);
        assert_eq!(effects.lens, recipe.lens);

        let lens = cleared_section(recipe.clone(), PanelKind::Lens);
        assert_eq!(lens.lens, Default::default());
        assert_eq!(lens.develop, recipe.develop);
    }
}
