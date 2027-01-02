//! The keys of edit mode in `input::shortcut_router` and the pure state behind them (`docs/LIGHTROOM-PLAN.md`, E4).
//! No C# counterpart.

use pr_app::coordinators::develop::EditHandle;
use pr_app::input::key_id::KeyId;
use pr_app::input::primitives::KeyModifiers;
use pr_app::input::review_command::ReviewCommand;
use pr_app::input::shortcut_router::{RouteState, ShortcutRouter, SurveyKeys};
use pr_app::viewmodels::edit::{
    CROP_RATIOS, EditParam, GradeAxis, GradeRange, KeyValue, LookField, MixAxis, MixBand, PendingSave, SaveQueue,
};
use pr_core::edit::recipe::{ColorMix, CropRecipe, Detail, EditRecipe, Vignette};
use pr_core::edit::store::Fingerprint;
use pr_core::file_actions::rename::PathKeyMap;
use pr_core::settings::app_settings::AppSettings;

fn router(change: impl FnOnce(&mut AppSettings)) -> ShortcutRouter {
    let mut settings = AppSettings::default();
    change(&mut settings);
    ShortcutRouter::from_settings(&settings.shortcuts, &settings.actions)
}

fn viewing() -> RouteState {
    RouteState::new(false, true)
}

fn editing() -> RouteState {
    RouteState {
        is_edit_mode: true,
        ..viewing()
    }
}

fn route(key: KeyId, modifiers: KeyModifiers, state: RouteState) -> Option<ReviewCommand> {
    router(|_| {}).try_resolve(key, KeyId::NONE, modifiers, state)
}

fn bare(key: KeyId, state: RouteState) -> Option<ReviewCommand> {
    route(key, KeyModifiers::NONE, state)
}

#[test]
fn e_opens_edit_mode_only_in_the_single_view_with_a_photo() {
    assert_eq!(bare(KeyId::E, viewing()), Some(ReviewCommand::TOGGLE_EDIT));
    assert_eq!(bare(KeyId::E, editing()), Some(ReviewCommand::TOGGLE_EDIT));
    let compare = RouteState {
        is_compare_visible: true,
        ..viewing()
    };
    assert_eq!(bare(KeyId::E, compare), None);
    assert_eq!(bare(KeyId::E, RouteState::new(false, false)), None);
}

#[test]
fn survey_and_collection_keys_are_off_in_edit_mode_and_ctrl_e_exports() {
    let connected = |state| RouteState {
        survey: SurveyKeys::Closed,
        collections_enabled: true,
        ..state
    };
    for key in [KeyId::S, KeyId::N, KeyId::B] {
        assert!(bare(key, connected(viewing())).is_some(), "{key:?}");
        assert_eq!(bare(key, connected(editing())), None, "{key:?}");
    }
    assert_eq!(
        route(KeyId::E, KeyModifiers::CONTROL, connected(editing())),
        Some(ReviewCommand::EXPORT_JPEG)
    );
}

#[test]
fn the_edit_column_chooses_changes_and_resets() {
    let table = [
        (KeyId::UP, false, ReviewCommand::edit_select(-1)),
        (KeyId::DOWN, false, ReviewCommand::edit_select(1)),
        (KeyId::UP, true, ReviewCommand::edit_select_group(-1)),
        (KeyId::DOWN, true, ReviewCommand::edit_select_group(1)),
        (KeyId::OEM_OPEN_BRACKETS, false, ReviewCommand::edit_adjust(-1, false)),
        (KeyId::OEM_CLOSE_BRACKETS, false, ReviewCommand::edit_adjust(1, false)),
        (KeyId::OEM_OPEN_BRACKETS, true, ReviewCommand::edit_adjust(-1, true)),
        (KeyId::OEM_CLOSE_BRACKETS, true, ReviewCommand::edit_adjust(1, true)),
        (KeyId::BACK, false, ReviewCommand::edit_reset(false)),
        (KeyId::BACK, true, ReviewCommand::edit_reset(true)),
    ];
    for (key, shift, expected) in table {
        let modifiers = if shift { KeyModifiers::SHIFT } else { KeyModifiers::NONE };
        assert_eq!(route(key, modifiers, editing()), Some(expected), "{key:?} {shift}");
        assert_eq!(route(key, modifiers, viewing()), None, "{key:?} outside edit mode");
    }
}

#[test]
fn ctrl_shift_and_a_bracket_is_the_fine_step_in_edit_mode_only() {
    let both = KeyModifiers::CONTROL | KeyModifiers::SHIFT;
    for (key, delta) in [(KeyId::OEM_OPEN_BRACKETS, -1), (KeyId::OEM_CLOSE_BRACKETS, 1)] {
        assert_eq!(
            route(key, both, editing()),
            Some(ReviewCommand::edit_adjust_fine(delta))
        );
        assert_eq!(route(key, both, viewing()), None);
        assert_eq!(route(key, KeyModifiers::CONTROL | KeyModifiers::ALT, editing()), None);
    }
}

#[test]
fn the_fine_step_is_two_hundredths_of_an_ev_and_one_unit_elsewhere() {
    let recipe = EditRecipe::default();
    assert_eq!(EditParam::Exposure.fine_stepped(recipe.clone(), 1).exposure, 2);
    assert_eq!(EditParam::Tint.fine_stepped(recipe.clone(), -1).tint, -1);
    let straightened = EditParam::Straighten.fine_stepped(recipe, 1);
    assert_eq!(straightened.geometry.straighten, 1);
}

#[test]
fn ctrl_and_alt_chords_are_not_edit_keys() {
    for modifiers in [KeyModifiers::CONTROL, KeyModifiers::ALT, KeyModifiers::WINDOWS] {
        for key in [KeyId::E, KeyId::UP, KeyId::OEM_CLOSE_BRACKETS, KeyId::BACK] {
            // Ctrl+E is the export (E6), Ctrl+] a quarter turn (D14).
            let expected = match key {
                KeyId::E if modifiers == KeyModifiers::CONTROL => Some(ReviewCommand::EXPORT_JPEG),
                KeyId::OEM_CLOSE_BRACKETS if modifiers == KeyModifiers::CONTROL => Some(ReviewCommand::edit_turn(1)),
                _ => None,
            };
            assert_eq!(route(key, modifiers, editing()), expected, "{key:?} {modifiers:?}");
        }
    }
}

#[test]
fn ctrl_and_a_bracket_turns_the_photo_in_edit_mode_only() {
    for (key, turns) in [(KeyId::OEM_OPEN_BRACKETS, -1), (KeyId::OEM_CLOSE_BRACKETS, 1)] {
        assert_eq!(
            route(key, KeyModifiers::CONTROL, editing()),
            Some(ReviewCommand::edit_turn(turns))
        );
        assert_eq!(route(key, KeyModifiers::CONTROL, viewing()), None);
    }
}

#[test]
fn escape_closes_edit_mode_before_it_leaves_full_screen_or_closes() {
    for is_fullscreen in [false, true] {
        let state = RouteState {
            is_fullscreen,
            ..editing()
        };
        assert_eq!(bare(KeyId::ESCAPE, state), Some(ReviewCommand::TOGGLE_EDIT));
    }
}

#[test]
fn a_user_binding_wins_over_an_edit_key() {
    let router = router(|settings| settings.shortcuts.skip = "E".to_owned());

    assert_eq!(
        router.try_resolve(KeyId::E, KeyId::NONE, KeyModifiers::NONE, editing()),
        Some(ReviewCommand::SKIP)
    );
}

#[test]
fn rating_keys_do_nothing_in_edit_mode_and_d1_still_zooms_with_rating_off() {
    let rating = RouteState {
        rating_enabled: true,
        ..editing()
    };
    for key in [KeyId::D1, KeyId::D5, KeyId::P, KeyId::X] {
        assert_eq!(bare(key, rating), None, "{key:?}");
    }
    assert_eq!(bare(KeyId::D1, editing()), Some(ReviewCommand::ZOOM_ACTUAL_SIZE));
}

#[test]
fn left_and_right_still_navigate_in_edit_mode() {
    assert_eq!(bare(KeyId::LEFT, editing()), Some(ReviewCommand::PREVIOUS));
    assert_eq!(bare(KeyId::RIGHT, editing()), Some(ReviewCommand::NEXT));
}

fn mix(axis: MixAxis, band: MixBand) -> EditParam {
    EditParam::Mix(axis, band)
}

/// The 24 colour mix values in their order: by axis, then by colour.
fn mix_params() -> impl Iterator<Item = EditParam> {
    MixAxis::ALL
        .into_iter()
        .flat_map(|axis| MixBand::ALL.into_iter().map(move |band| mix(axis, band)))
}

#[test]
fn every_value_is_listed_once_in_the_order_of_the_panels() {
    let before = [
        EditParam::Exposure,
        EditParam::Temperature,
        EditParam::Tint,
        EditParam::Contrast,
        EditParam::Highlights,
        EditParam::Shadows,
        EditParam::Whites,
        EditParam::Blacks,
        EditParam::Vibrance,
        EditParam::Saturation,
        EditParam::Clarity,
        EditParam::Texture,
        EditParam::Dehaze,
        EditParam::CurveLow,
        EditParam::CurveMiddle,
        EditParam::CurveHigh,
    ];
    let after = [
        EditParam::Sharpen,
        EditParam::SharpenRadius,
        EditParam::SharpenThreshold,
        EditParam::NoiseLuminance,
        EditParam::NoiseColor,
        EditParam::VignetteAmount,
        EditParam::VignetteMidpoint,
        EditParam::VignetteFeather,
        EditParam::Distortion,
        EditParam::RedFringe,
        EditParam::BlueFringe,
        EditParam::CornerLight,
        EditParam::CornerMidpoint,
        EditParam::Defringe,
        EditParam::CropRatio,
        EditParam::CropSize,
        EditParam::CropX,
        EditParam::CropY,
        EditParam::Straighten,
    ];
    let expected: Vec<EditParam> = before.into_iter().chain(mix_params()).chain(after).collect();
    assert_eq!(expected.len(), 59);
    assert_eq!(EditParam::ALL.to_vec(), expected);

    // Every group is one run: group steps from the first value visit each start once, in the order of the list.
    let mut starts = vec![EditParam::Exposure];
    let mut param = EditParam::Exposure;
    while param.neighbour_group(1) != param {
        param = param.neighbour_group(1);
        starts.push(param);
    }
    assert_eq!(
        starts,
        [
            EditParam::Exposure,
            EditParam::Highlights,
            EditParam::Vibrance,
            EditParam::Clarity,
            EditParam::CurveLow,
            mix(MixAxis::Hue, MixBand::Red),
            mix(MixAxis::Saturation, MixBand::Red),
            mix(MixAxis::Luminance, MixBand::Red),
            EditParam::Sharpen,
            EditParam::VignetteAmount,
            EditParam::Distortion,
            EditParam::CropRatio,
        ]
    );
    let mut group = 0;
    for param in EditParam::ALL {
        if starts.get(group + 1) == Some(&param) {
            group += 1;
        }
        assert_eq!(
            param.neighbour_group(1),
            starts.get(group + 1).copied().unwrap_or(param),
            "{param:?}"
        );
    }
}

#[test]
fn the_selection_stops_at_both_ends() {
    assert_eq!(EditParam::Exposure.neighbour(-1), EditParam::Exposure);
    assert_eq!(EditParam::Exposure.neighbour(1), EditParam::Temperature);
    assert_eq!(EditParam::Contrast.neighbour(-1), EditParam::Tint);
    // Light, colour, the tone curve, the colour mix, sharpness and noise, the vignette, then the geometry: crop ratio, size, the two
    // offsets and the straighten angle.
    let after_contrast = [
        EditParam::Highlights,
        EditParam::Shadows,
        EditParam::Whites,
        EditParam::Blacks,
        EditParam::Vibrance,
        EditParam::Saturation,
        EditParam::Clarity,
        EditParam::Texture,
        EditParam::Dehaze,
        EditParam::CurveLow,
        EditParam::CurveMiddle,
        EditParam::CurveHigh,
    ]
    .into_iter()
    .chain(mix_params())
    .chain([
        EditParam::Sharpen,
        EditParam::SharpenRadius,
        EditParam::SharpenThreshold,
        EditParam::NoiseLuminance,
        EditParam::NoiseColor,
        EditParam::VignetteAmount,
        EditParam::VignetteMidpoint,
        EditParam::VignetteFeather,
        EditParam::Distortion,
        EditParam::RedFringe,
        EditParam::BlueFringe,
        EditParam::CornerLight,
        EditParam::CornerMidpoint,
        EditParam::Defringe,
        EditParam::CropRatio,
    ]);
    let mut param = EditParam::Contrast;
    for next in after_contrast {
        param = param.neighbour(1);
        assert_eq!(param, next);
    }
    assert_eq!(EditParam::CropRatio.neighbour(1), EditParam::CropSize);
    assert_eq!(EditParam::CropSize.neighbour(1), EditParam::CropX);
    assert_eq!(EditParam::CropX.neighbour(1), EditParam::CropY);
    assert_eq!(EditParam::CropY.neighbour(1), EditParam::Straighten);
    assert_eq!(EditParam::Straighten.neighbour(1), EditParam::Straighten);
}

#[test]
fn up_and_down_walk_through_the_detail_and_vignette_values_both_ways() {
    for (above, below) in [
        (EditParam::CurveHigh, mix(MixAxis::Hue, MixBand::Red)),
        (
            mix(MixAxis::Hue, MixBand::Magenta),
            mix(MixAxis::Saturation, MixBand::Red),
        ),
        (mix(MixAxis::Luminance, MixBand::Magenta), EditParam::Sharpen),
        (EditParam::NoiseColor, EditParam::VignetteAmount),
        (EditParam::VignetteFeather, EditParam::Distortion),
        (EditParam::Defringe, EditParam::CropRatio),
    ] {
        assert_eq!((above.neighbour(1), below.neighbour(-1)), (below, above));
    }
}

#[test]
fn a_group_step_goes_to_the_first_value_of_the_next_group_and_stops_at_both_ends() {
    for (from, up, down) in [
        (EditParam::Exposure, EditParam::Exposure, EditParam::Highlights),
        (EditParam::Contrast, EditParam::Contrast, EditParam::Highlights),
        (EditParam::Whites, EditParam::Exposure, EditParam::Vibrance),
        (EditParam::Saturation, EditParam::Highlights, EditParam::Clarity),
        (EditParam::Clarity, EditParam::Vibrance, EditParam::CurveLow),
        (EditParam::Dehaze, EditParam::Vibrance, EditParam::CurveLow),
        (
            EditParam::CurveHigh,
            EditParam::Clarity,
            mix(MixAxis::Hue, MixBand::Red),
        ),
        (
            mix(MixAxis::Hue, MixBand::Green),
            EditParam::CurveLow,
            mix(MixAxis::Saturation, MixBand::Red),
        ),
        (
            mix(MixAxis::Saturation, MixBand::Red),
            mix(MixAxis::Hue, MixBand::Red),
            mix(MixAxis::Luminance, MixBand::Red),
        ),
        (
            mix(MixAxis::Luminance, MixBand::Magenta),
            mix(MixAxis::Saturation, MixBand::Red),
            EditParam::Sharpen,
        ),
        (
            EditParam::Sharpen,
            mix(MixAxis::Luminance, MixBand::Red),
            EditParam::VignetteAmount,
        ),
        (
            EditParam::NoiseColor,
            mix(MixAxis::Luminance, MixBand::Red),
            EditParam::VignetteAmount,
        ),
        (EditParam::VignetteFeather, EditParam::Sharpen, EditParam::Distortion),
        (EditParam::Defringe, EditParam::VignetteAmount, EditParam::CropRatio),
        (EditParam::CropY, EditParam::Distortion, EditParam::CropY),
    ] {
        assert_eq!(
            (from.neighbour_group(-1), from.neighbour_group(1)),
            (up, down),
            "{from:?}"
        );
    }
}

#[test]
fn every_light_and_colour_value_has_its_own_field_steps_and_range() {
    let values = [
        EditParam::Highlights,
        EditParam::Shadows,
        EditParam::Whites,
        EditParam::Blacks,
        EditParam::Vibrance,
        EditParam::Saturation,
    ];
    let mut recipe = EditRecipe::default();
    for (value, param) in (1..).zip(values) {
        assert_eq!(param.range(), (-100, 100));
        recipe = param.set_to(recipe, value);
    }
    let tone = &recipe.develop;
    assert_eq!(
        [
            tone.highlights,
            tone.shadows,
            tone.whites,
            tone.blacks,
            tone.vibrance,
            tone.saturation
        ],
        [1, 2, 3, 4, 5, 6]
    );
    for (value, param) in (1..).zip(values) {
        assert_eq!(param.value(&recipe), value, "{param:?}");
        assert_eq!(param.value(&param.stepped(recipe.clone(), 1, false)), value + 5);
        assert_eq!(param.value(&param.stepped(recipe.clone(), -1, true)), value - 20);
        assert_eq!(param.value(&param.set_to(recipe.clone(), 999)), 100);
        assert_eq!(param.value(&param.cleared(recipe.clone())), 0);
    }
}

#[test]
fn local_contrast_has_its_own_field_steps_and_range() {
    let param = EditParam::Clarity;
    assert_eq!(param.range(), (-100, 100));
    let recipe = param.set_to(EditRecipe::default(), 30);
    let mut expected = EditRecipe::default();
    expected.develop.presence.clarity = 30;
    assert_eq!(recipe, expected);
    assert_eq!(param.value(&recipe), 30);
    assert_eq!(param.value(&param.stepped(recipe.clone(), 1, false)), 35);
    assert_eq!(param.value(&param.stepped(recipe.clone(), -1, true)), 10);
    assert_eq!(param.value(&param.set_to(recipe.clone(), 999)), 100);
    assert_eq!(param.cleared(recipe), EditRecipe::default());
}

#[test]
fn haze_removal_and_surface_detail_have_their_own_fields_steps_and_range() {
    let mut recipe = EditRecipe::default();
    for (value, param) in [(30, EditParam::Texture), (40, EditParam::Dehaze)] {
        assert_eq!(param.range(), (-100, 100));
        recipe = param.set_to(recipe, value);
    }
    let mut expected = EditRecipe::default();
    expected.develop.presence.texture = 30;
    expected.develop.presence.dehaze = 40;
    assert_eq!(recipe, expected);
    for (value, param) in [(30, EditParam::Texture), (40, EditParam::Dehaze)] {
        assert_eq!(param.value(&recipe), value, "{param:?}");
        assert_eq!(param.value(&param.stepped(recipe.clone(), 1, false)), value + 5);
        assert_eq!(param.value(&param.stepped(recipe.clone(), -1, true)), value - 20);
        assert_eq!(param.value(&param.set_to(recipe.clone(), 999)), 100);
        assert_eq!(param.value(&param.cleared(recipe.clone())), 0);
    }
}

#[test]
fn every_curve_point_has_its_own_field_steps_and_range() {
    let points = [EditParam::CurveLow, EditParam::CurveMiddle, EditParam::CurveHigh];
    let mut recipe = EditRecipe::default();
    for (value, param) in (1..).zip(points) {
        assert_eq!(param.range(), (-100, 100));
        recipe = param.set_to(recipe, value);
    }
    assert_eq!(recipe.develop.curve, [1, 2, 3]);
    for (value, param) in (1..).zip(points) {
        assert_eq!(param.value(&recipe), value, "{param:?}");
        assert_eq!(param.value(&param.stepped(recipe.clone(), 1, false)), value + 5);
        assert_eq!(param.value(&param.stepped(recipe.clone(), -1, true)), value - 20);
        assert_eq!(param.value(&param.set_to(recipe.clone(), 999)), 100);
        assert_eq!(param.value(&param.cleared(recipe.clone())), 0);
    }
}

/// The parameter, its range, its small and large step, the value it is given.
type ValueCase = (EditParam, (i32, i32), (i32, i32), i32);

#[test]
fn every_detail_mix_and_vignette_value_has_its_own_field_steps_and_range() {
    let mut values: Vec<ValueCase> = (1..)
        .zip(mix_params())
        .map(|(value, param)| (param, (-100, 100), (5, 20), value))
        .collect();
    values.extend([
        (EditParam::Sharpen, (0, 150), (5, 20), 25),
        (EditParam::SharpenRadius, (-5, 20), (1, 5), 6),
        (EditParam::SharpenThreshold, (0, 100), (5, 20), 26),
        (EditParam::NoiseLuminance, (0, 100), (5, 20), 27),
        (EditParam::NoiseColor, (0, 100), (5, 20), 28),
        (EditParam::VignetteAmount, (-100, 100), (5, 20), 29),
        (EditParam::VignetteMidpoint, (-100, 100), (5, 20), 30),
        (EditParam::VignetteFeather, (-100, 100), (5, 20), 31),
    ]);

    let mut recipe = EditRecipe::default();
    for &(param, range, _, value) in &values {
        assert_eq!(param.range(), range, "{param:?}");
        recipe = param.set_to(recipe, value);
    }

    let mut expected = EditRecipe::default();
    expected.develop.mix = ColorMix {
        hue: [1, 2, 3, 4, 5, 6, 7, 8],
        saturation: [9, 10, 11, 12, 13, 14, 15, 16],
        luminance: [17, 18, 19, 20, 21, 22, 23, 24],
    };
    expected.develop.detail = Detail {
        sharpen: 25,
        radius: 6,
        threshold: 26,
        noise_luminance: 27,
        noise_color: 28,
    };
    expected.develop.vignette = Vignette {
        amount: 29,
        midpoint: 30,
        feather: 31,
    };
    assert_eq!(recipe, expected);
    for &(param, (min, max), (small, large), value) in &values {
        assert_eq!(param.value(&recipe), value, "{param:?}");
        let up = (value + small).min(max);
        let down = (value - large).max(min);
        assert_eq!(param.value(&param.stepped(recipe.clone(), 1, false)), up, "{param:?}");
        assert_eq!(param.value(&param.stepped(recipe.clone(), -1, true)), down, "{param:?}");
        assert_eq!(param.value(&param.set_to(recipe.clone(), 999)), max, "{param:?}");
        assert_eq!(param.value(&param.set_to(recipe.clone(), -999)), min, "{param:?}");
        assert_eq!(param.value(&param.cleared(recipe.clone())), 0, "{param:?}");
        assert_eq!(
            param.cleared(param.set_to(EditRecipe::default(), max)),
            EditRecipe::default()
        );
    }
}

#[test]
fn the_crop_ratio_walks_the_list_and_stops_at_both_ends() {
    let mut recipe = EditRecipe::default();
    assert_eq!(EditParam::CropRatio.stepped(recipe.clone(), -1, false), recipe);
    for (at, &(width, height)) in CROP_RATIOS.iter().enumerate().skip(1) {
        recipe = EditParam::CropRatio.stepped(recipe, 1, at > 4);
        let crop = recipe.crop.expect("a ratio is a crop");
        assert_eq!((crop.ratio_width, crop.ratio_height), (width, height));
    }
    assert_eq!(EditParam::CropRatio.stepped(recipe.clone(), 1, false), recipe);
    assert_eq!(EditParam::CropRatio.cleared(recipe), EditRecipe::default());

    // A ratio only a file edited by hand holds: the keys lead back to the list.
    let custom = EditRecipe {
        crop: Some(CropRecipe {
            ratio_width: 7,
            ratio_height: 5,
            ..CropRecipe::default()
        }),
        ..EditRecipe::default()
    };
    assert_eq!(EditParam::CropRatio.value(&custom), -1);
    assert_eq!(EditParam::CropRatio.stepped(custom, 1, false), EditRecipe::default());
}

#[test]
fn crop_size_and_offsets_step_and_clamp() {
    let full = EditRecipe::default();
    assert_eq!(EditParam::CropSize.value(&full), 1000);
    assert_eq!(EditParam::CropSize.stepped(full.clone(), 1, false), full);
    let mut recipe = EditParam::CropSize.stepped(full, -1, false);
    assert_eq!(EditParam::CropSize.value(&recipe), 990);
    recipe = EditParam::CropSize.stepped(recipe, -1, true);
    assert_eq!(EditParam::CropSize.value(&recipe), 890);
    recipe = EditParam::CropX.stepped(recipe, 1, false);
    recipe = EditParam::CropY.stepped(recipe, -1, true);
    assert_eq!(
        (EditParam::CropX.value(&recipe), EditParam::CropY.value(&recipe)),
        (50, -250)
    );
    for _ in 0..20 {
        recipe = EditParam::CropSize.stepped(recipe, -1, true);
        recipe = EditParam::CropX.stepped(recipe, 1, true);
        recipe = EditParam::CropY.stepped(recipe, -1, true);
    }
    let crop = recipe.crop.expect("cropped");
    assert_eq!((crop.size, crop.offset_x, crop.offset_y), (1, 1000, -1000));
    assert_eq!(
        EditParam::CropX.cleared(recipe.clone()).crop.expect("cropped").offset_x,
        0
    );
    assert_eq!(
        EditParam::CropY.cleared(recipe.clone()).crop.expect("cropped").offset_y,
        0
    );
    assert_eq!(EditParam::CropSize.cleared(recipe).crop, None);
}

#[test]
fn the_straighten_angle_steps_a_tenth_or_one_degree_and_clamps_at_fifteen() {
    let flat = EditRecipe::default();
    let angle = |recipe: &EditRecipe| recipe.geometry.straighten;
    assert_eq!(angle(&EditParam::Straighten.stepped(flat.clone(), 1, false)), 10);
    assert_eq!(angle(&EditParam::Straighten.stepped(flat.clone(), -1, true)), -100);
    assert_eq!(EditParam::Straighten.range(), (-1500, 1500));
    let most = EditParam::Straighten.set_to(flat.clone(), 9000);
    assert_eq!(angle(&most), 1500);
    assert_eq!(EditParam::Straighten.value(&most), 1500);
    assert_eq!(EditParam::Straighten.stepped(most.clone(), 1, true), most);
    assert_eq!(EditParam::Straighten.cleared(most), flat);
}

#[test]
fn an_offset_of_an_uncropped_photo_changes_nothing() {
    let recipe = EditRecipe::default();
    assert_eq!(EditParam::CropX.stepped(recipe.clone(), 1, true), recipe);
    assert_eq!(EditParam::CropY.stepped(recipe.clone(), -1, false), recipe);
}

#[test]
fn steps_clamp_at_the_limits_and_keep_the_crop() {
    let crop = Some(CropRecipe {
        size: 500,
        ..CropRecipe::default()
    });
    let mut recipe = EditRecipe {
        crop,
        ..EditRecipe::default()
    };
    assert_eq!(EditParam::Exposure.stepped(recipe.clone(), 1, false).exposure, 10);
    assert_eq!(EditParam::Exposure.stepped(recipe.clone(), -1, true).exposure, -50);
    assert_eq!(EditParam::Tint.stepped(recipe.clone(), 1, false).tint, 5);
    assert_eq!(EditParam::Tint.stepped(recipe.clone(), -1, true).tint, -20);
    for _ in 0..10 {
        recipe = EditParam::Exposure.stepped(recipe, 1, true);
        recipe = EditParam::Contrast.stepped(recipe, -1, true);
    }
    assert_eq!((recipe.exposure, recipe.contrast), (200, -100));
    let cleared = EditParam::Exposure.cleared(recipe);
    assert_eq!((cleared.exposure, cleared.contrast, cleared.crop), (0, -100, crop));
}

fn save_of(photo: &str, exposure: i32) -> PendingSave {
    PendingSave {
        photo: photo.to_owned(),
        handle: EditHandle {
            recipe: EditRecipe {
                exposure,
                ..EditRecipe::default()
            },
            fingerprint: Fingerprint {
                hash: [0; 32],
                length: 1,
            },
        },
    }
}

#[test]
fn the_save_queue_runs_one_at_a_time_and_keeps_the_latest_recipe_of_a_photo() {
    let mut queue = SaveQueue::default();
    queue.push(save_of("a.jpg", 10));
    assert_eq!(queue.start(), Some(save_of("a.jpg", 10)));
    queue.push(save_of("a.jpg", 20));
    queue.push(save_of("A.JPG", 30));
    queue.push(save_of("b.jpg", 40));

    assert_eq!(queue.start(), None, "one runs");
    assert_eq!(queue.latest("a.jpg").map(|handle| handle.recipe.exposure), Some(30));
    assert_eq!(queue.finish(), Some(save_of("a.jpg", 10)));
    assert_eq!(queue.start(), Some(save_of("A.JPG", 30)));
    queue.finish();
    assert_eq!(queue.start(), Some(save_of("b.jpg", 40)));
    queue.finish();
    assert!(queue.is_empty());
}

#[test]
fn a_rename_moves_the_waiting_and_the_running_save() {
    let mut queue = SaveQueue::default();
    queue.push(save_of("a.jpg", 10));
    queue.start();
    queue.push(save_of("b.jpg", 20));
    let mut renames = PathKeyMap::new();
    renames.insert("a.jpg".to_owned(), "c.jpg".to_owned());
    renames.insert("b.jpg".to_owned(), "d.jpg".to_owned());

    queue.rename(&renames);

    assert!(queue.has("c.jpg") && queue.has("d.jpg"));
    assert!(!queue.has("a.jpg") && !queue.has("b.jpg"));
}

#[test]
fn the_lens_values_step_by_one_and_ten_and_stay_in_their_ranges() {
    for (param, range) in [
        (EditParam::Distortion, (-100, 100)),
        (EditParam::RedFringe, (-100, 100)),
        (EditParam::BlueFringe, (-100, 100)),
        (EditParam::CornerLight, (-100, 100)),
        (EditParam::CornerMidpoint, (-50, 50)),
        (EditParam::Defringe, (0, 100)),
    ] {
        // Corner light is set, so that the midpoint has something to move.
        let mut start = EditRecipe::default();
        start.lens.falloff = 20;
        let at = param.value(&start);
        assert_eq!(param.range(), range, "{param:?}");
        assert_eq!(
            param.value(&param.stepped(start.clone(), 1, false)),
            at + 1,
            "{param:?}"
        );
        assert_eq!(
            param.value(&param.stepped(start.clone(), 1, true)),
            at + 10,
            "{param:?}"
        );
        assert_eq!(param.value(&param.set_to(start.clone(), 1000)), range.1, "{param:?}");
        assert_eq!(param.value(&param.set_to(start.clone(), -1000)), range.0, "{param:?}");
        assert_eq!(param.value(&param.cleared(param.set_to(start, 1000))), 0, "{param:?}");
    }
    let flat = EditRecipe::default();
    assert_eq!(
        EditParam::CornerMidpoint.set_to(flat.clone(), 30),
        flat,
        "no corner light"
    );
}

#[test]
fn the_classic_walk_passes_the_lens_values() {
    let walk = |classic| {
        let mut value = KeyValue::Param(EditParam::Exposure);
        let mut seen = vec![value];
        while value.neighbour(1, classic) != value {
            value = value.neighbour(1, classic);
            seen.push(value);
        }
        assert_eq!(seen, KeyValue::walk(classic));
        seen
    };
    let listed: Vec<KeyValue> = EditParam::ALL
        .into_iter()
        .filter(|param| param.in_classic())
        .map(KeyValue::Param)
        .collect();
    assert_eq!(listed.len(), 53);
    assert_eq!(walk(true), listed);
    // The workspace draws the tone curve instead of listing its three values.
    let curve = [EditParam::CurveLow, EditParam::CurveMiddle, EditParam::CurveHigh];
    let drawn: Vec<EditParam> = walk(false)
        .into_iter()
        .filter_map(|value| match value {
            KeyValue::Param(param) => Some(param),
            KeyValue::Look(_) => None,
        })
        .collect();
    assert_eq!(drawn.len(), 56);
    let expected: Vec<EditParam> = EditParam::ALL
        .into_iter()
        .filter(|param| !curve.contains(param))
        .collect();
    assert_eq!(drawn, expected);
    let dehaze = KeyValue::Param(EditParam::Dehaze);
    let red = KeyValue::Param(mix(MixAxis::Hue, MixBand::Red));
    assert_eq!(dehaze.neighbour(1, false), red);
    assert_eq!(red.neighbour(-1, false), dehaze);
    assert_eq!(dehaze.neighbour_group(1, false), red);
    assert_eq!(red.neighbour_group(-1, false), KeyValue::Param(EditParam::Clarity));
}

#[test]
fn the_workspace_walks_grading_grain_and_perspective_where_their_panels_are() {
    let walk = KeyValue::walk(false);
    assert_eq!(walk.len(), 56 + 23);
    let grade = |range, axis| KeyValue::Look(LookField::Grade(range, axis));
    let at = |value| walk.iter().position(|&other| other == value).expect("listed");
    let luminance = KeyValue::Param(mix(MixAxis::Luminance, MixBand::Magenta));
    let shadows = grade(GradeRange::Shadows, GradeAxis::Hue);
    assert_eq!(at(shadows), at(luminance) + 1);
    let sharpen = KeyValue::Param(EditParam::Sharpen);
    assert_eq!(at(sharpen), at(KeyValue::Look(LookField::GradeBalance)) + 1);
    let feather = KeyValue::Param(EditParam::VignetteFeather);
    assert_eq!(at(KeyValue::Look(LookField::GrainAmount)), at(feather) + 1);
    assert_eq!(
        at(KeyValue::Param(EditParam::Distortion)),
        at(KeyValue::Look(LookField::GrainRoughness)) + 1
    );
    let straighten = KeyValue::Param(EditParam::Straighten);
    assert_eq!(at(KeyValue::Look(LookField::PerspVertical)), at(straighten) + 1);
    assert_eq!(walk.last(), Some(&KeyValue::Look(LookField::PerspOffsetY)));
    assert!(!walk.contains(&KeyValue::Look(LookField::ShadowTint)));

    // Shift steps: each grading tab, blending with balance, then the next panel.
    let mut group = shadows;
    for expected in [
        grade(GradeRange::Midtones, GradeAxis::Hue),
        grade(GradeRange::Highlights, GradeAxis::Hue),
        grade(GradeRange::Global, GradeAxis::Hue),
        KeyValue::Look(LookField::GradeBlending),
        sharpen,
    ] {
        group = group.neighbour_group(1, false);
        assert_eq!(group, expected);
    }
    assert_eq!(
        shadows.neighbour_group(-1, false),
        KeyValue::Param(mix(MixAxis::Luminance, MixBand::Red))
    );
    let vertical = KeyValue::Look(LookField::PerspVertical);
    assert_eq!(vertical.neighbour_group(1, false), vertical);
    assert_eq!(
        KeyValue::Look(LookField::PerspScale).neighbour_group(-1, false),
        KeyValue::Param(EditParam::CropRatio)
    );
}
