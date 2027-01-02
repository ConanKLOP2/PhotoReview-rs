//! The "Colour mix" panel of Develop. Rust-only, no C# counterpart. Fake edit source and renderer; the save delay is a
//! job the test runs.

use crate::support;

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use pr_app::coordinators::develop::{EditAnswer, EditHandle, EditLook, EditSource, ToneRenderer};
use pr_app::input::primitives::{PointD, RectD};
use pr_app::menus::edit::EditAction;
use pr_app::viewmodels::edit::{EditParam, MixAxis, MixBand};
use pr_app::viewmodels::main::WorkspaceStore;
use pr_app::workspace::builder::PanelBuilder;
use pr_app::workspace::interact::Outcome;
use pr_app::workspace::layout::{PANEL_WIDTH, WorkspaceModule};
use pr_app::workspace::panels::{self, PanelKind, PanelSnapshot, ShellSnapshot};
use pr_app::workspace::scene::{ItemKind, SLIDER_KNOB_WIDTH, SceneItem};
use pr_core::edit::preset::PresetValues;
use pr_core::edit::recipe::{ColorMix, EditRecipe};
use pr_core::edit::store::Fingerprint;
use pr_core::library::json_store::StoreError;
use pr_core::settings::workspace_settings::{LayoutChoice, WorkspaceSettings};
use pr_core::sync::CancelToken;
use pr_imaging::decode_types::PlatformImage;
use pr_imaging::develop::RenderScale;
use pr_imaging::develop::render::LookError;
use support::main_env::MainEnv;
use support::preview_fakes::lock;

const DELAY: &str = "PhotoReviewRs.EditDelay";
const COLOURS: [&str; 8] = ["Red", "Orange", "Yellow", "Green", "Aqua", "Blue", "Purple", "Magenta"];
const MAU: [&str; 8] = [
    "đỏ",
    "cam",
    "vàng",
    "xanh lá",
    "xanh lơ",
    "xanh dương",
    "tím",
    "hồng sen",
];

/// The edits in memory, by file name, and how often one was saved.
#[derive(Default)]
struct FakeStore {
    recipes: Mutex<HashMap<String, EditRecipe>>,
    saves: Mutex<usize>,
}

impl EditSource for FakeStore {
    fn lookup(&self, _photo: &str) -> EditAnswer {
        EditAnswer::Unchanged
    }

    fn reset(&self) {}

    fn open(&self, photo: &str) -> Result<EditHandle, String> {
        Ok(EditHandle {
            recipe: lock(&self.recipes)
                .get(&MainEnv::leaf(photo))
                .cloned()
                .unwrap_or_default(),
            fingerprint: Fingerprint {
                hash: [0; 32],
                length: 1,
            },
        })
    }

    fn save(&self, photo: &str, handle: &EditHandle) -> Result<(), StoreError> {
        *lock(&self.saves) += 1;
        lock(&self.recipes).insert(MainEnv::leaf(photo), handle.recipe.clone());
        Ok(())
    }
}

struct NoWorkspaceFile;

impl WorkspaceStore for NoWorkspaceFile {
    fn save(&self, _value: &WorkspaceSettings) -> std::io::Result<()> {
        Ok(())
    }
}

fn settle(env: &mut MainEnv) {
    env.settle();
    env.settle_until("the edit renders", |env| {
        !env.vm.presenter().is_developing() && env.vm.is_idle()
    });
}

/// Develop open on the first of two photos in the workspace layout; `recipe` is stored for it.
fn editing_with(recipe: EditRecipe) -> (MainEnv, Arc<FakeStore>) {
    let mut env = MainEnv::new();
    let store = Arc::new(FakeStore::default());
    lock(&store.recipes).insert("a.jpg".to_owned(), recipe);
    let renderer: ToneRenderer = Arc::new(|_: &PlatformImage, look: &EditLook, _: RenderScale, _: &CancelToken| {
        Ok::<_, LookError>(Some(PlatformImage::Opaque(Arc::new(look.clone()))))
    });
    env.vm.set_develop(Arc::clone(&store) as Arc<dyn EditSource>, renderer);
    env.vm
        .set_edit_delay(Arc::new(|_: Duration, cancel: &CancelToken| !cancel.is_canceled()));
    env.vm.set_workspace_store(
        Arc::new(NoWorkspaceFile),
        WorkspaceSettings {
            layout: LayoutChoice::Workspace,
            ..WorkspaceSettings::default()
        },
    );
    let (folder, _) = env.images("album", &["a.jpg", "b.jpg"]);
    env.open(&folder);
    env.vm.show_module(WorkspaceModule::Develop);
    settle(&mut env);
    assert!(env.vm.edit_recipe().is_some());
    (env, store)
}

fn mix(axis: MixAxis, band: MixBand) -> EditParam {
    EditParam::Mix(axis, band)
}

fn bands(mix: &mut ColorMix, axis: MixAxis) -> &mut [i8; 8] {
    match axis {
        MixAxis::Hue => &mut mix.hue,
        MixAxis::Saturation => &mut mix.saturation,
        MixAxis::Luminance => &mut mix.luminance,
    }
}

/// All 24 values, each another one.
fn mixed() -> EditRecipe {
    let mut recipe = EditRecipe::default();
    recipe.develop.mix = ColorMix {
        hue: [1, 2, 3, 4, 5, 6, 7, 8],
        saturation: [-9, -10, -11, -12, -13, -14, -15, -16],
        luminance: [17, 18, 19, 20, 21, 22, 23, 24],
    };
    recipe
}

fn choose(env: &mut MainEnv, param: EditParam) {
    let photo = env.vm.edit_photo().expect("edit mode").to_owned();
    let folder = env.vm.workspace_revisions().folder;
    env.vm.edit_choose(&photo, folder, param);
    assert_eq!(env.vm.edit_param(), Some(param));
}

fn snapshot(env: &MainEnv) -> PanelSnapshot {
    panels::read(PanelKind::ColourMix, &env.vm, &ShellSnapshot::default())
}

fn items(snapshot: &PanelSnapshot, language: &str) -> Vec<SceneItem> {
    let area = RectD {
        x: 0.0,
        y: 0.0,
        width: PANEL_WIDTH,
        height: 600.0,
    };
    let mut builder = PanelBuilder::new(PanelKind::ColourMix.owner(), area, language);
    panels::build(snapshot, &mut builder);
    builder.finish(false).items
}

/// The section title and the rows, top to bottom.
fn texts(env: &MainEnv, language: &str) -> Vec<String> {
    items(&snapshot(env), language)
        .into_iter()
        .filter_map(|item| match item.kind {
            ItemKind::Header { text, .. } | ItemKind::Label { text } => Some(text),
            _ => None,
        })
        .collect()
}

/// The three tabs from left to right.
fn tabs(snapshot: &PanelSnapshot, language: &str) -> Vec<SceneItem> {
    items(snapshot, language)
        .into_iter()
        .filter(|item| matches!(item.kind, ItemKind::Button { .. }))
        // The tabs, not "Reset section".
        .filter(|item| (136..139).contains(&(item.id.index & 0xFF)))
        .collect()
}

/// The text of each tab and whether it is the shown one.
fn tab_states(env: &MainEnv, language: &str) -> Vec<(String, bool)> {
    tabs(&snapshot(env), language)
        .into_iter()
        .filter_map(|item| match item.kind {
            ItemKind::Button { text, active } => Some((text, active)),
            _ => None,
        })
        .collect()
}

fn slider(snapshot: &PanelSnapshot, at: usize) -> SceneItem {
    items(snapshot, "en")
        .into_iter()
        .filter(|item| matches!(item.kind, ItemKind::Slider { .. }))
        .nth(at)
        .expect("a slider")
}

/// A point of the slider where its knob stands for `share` of the range.
fn point(item: &SceneItem, share: f64) -> PointD {
    PointD {
        x: item.rect.x + SLIDER_KNOB_WIDTH / 2.0 + share * (item.rect.width - SLIDER_KNOB_WIDTH),
        y: item.rect.y + 1.0,
    }
}

fn click(item: &SceneItem, share: f64) -> Outcome {
    Outcome::Click {
        id: item.id,
        at: point(item, share),
        ctrl: false,
        shift: false,
    }
}

/// Runs what `outcome` on the scene of `snapshot` means; false when it means nothing.
fn send(env: &mut MainEnv, snapshot: &PanelSnapshot, outcome: Outcome, rect: RectD) -> bool {
    let Some(action) = panels::action(&outcome, Some(rect), snapshot) else {
        return false;
    };
    panels::apply(&mut env.vm, &action);
    true
}

/// Clicks the tab at `at` of the panel as it is now.
fn click_tab(env: &mut MainEnv, at: usize) -> bool {
    let shown = snapshot(env);
    let tab = tabs(&shown, "en").swap_remove(at);
    send(env, &shown, click(&tab, 0.5), tab.rect)
}

fn steps(env: &MainEnv) -> Option<(usize, usize)> {
    env.vm.edit_history().map(|(states, at)| (states.len(), at))
}

#[test]
fn each_tab_shows_its_eight_colours_in_both_languages() {
    let (mut env, _) = editing_with(EditRecipe::default());
    let cases = [
        (MixAxis::Hue, "hue", "Tông màu"),
        (MixAxis::Saturation, "saturation", "Bão hoà"),
        (MixAxis::Luminance, "luminance", "Độ sáng"),
    ];
    for (axis, english, vietnamese) in cases {
        choose(&mut env, mix(axis, MixBand::Red));
        for (language, title, names) in [
            (
                "en",
                "Colour mix",
                COLOURS.map(|colour| format!("{colour} {english} 0")),
            ),
            ("vi", "Trộn màu", MAU.map(|colour| format!("{vietnamese} {colour} 0"))),
        ] {
            env.format.use_language(language == "vi");
            let mut expected = vec![title.to_owned()];
            expected.extend(names);
            expected[1] = format!("▸ {}", expected[1]);
            assert_eq!(texts(&env, language), expected, "{axis:?} {language}");
        }
    }
}

#[test]
fn the_three_tabs_are_equal_and_inside_the_column() {
    let (env, _) = editing_with(mixed());
    for (language, names) in [
        ("en", ["Hue •", "Saturation •", "Luminance •"]),
        ("vi", ["Tông màu •", "Bão hoà •", "Độ sáng •"]),
    ] {
        env.format.use_language(language == "vi");
        let found: Vec<String> = tab_states(&env, language).into_iter().map(|(text, _)| text).collect();
        assert_eq!(found, names);
        let found = tabs(&snapshot(&env), language);
        for pair in found.windows(2) {
            assert!((pair[0].rect.width - pair[1].rect.width).abs() < 1e-9);
            assert!(pair[0].rect.right() <= pair[1].rect.x, "{language}");
        }
        assert!(found[0].rect.x >= 0.0 && found[2].rect.right() <= PANEL_WIDTH + 1e-9);
        // An estimate of 6 DIP a character; real fonts are not measured here.
        for (tab, name) in found.iter().zip(names) {
            let needed = f64::from(u32::try_from(name.chars().count()).expect("short")) * 6.0;
            assert!(needed <= tab.rect.width, "{name}");
        }
    }
}

#[test]
fn a_tab_click_chooses_the_same_colour_and_changes_nothing() {
    let (mut env, store) = editing_with(mixed());
    // Without a mix value chosen the tab chooses red.
    assert_eq!(env.vm.edit_param(), Some(EditParam::Exposure));
    assert!(click_tab(&mut env, 0));
    assert_eq!(env.vm.edit_param(), Some(mix(MixAxis::Hue, MixBand::Red)));

    choose(&mut env, mix(MixAxis::Hue, MixBand::Blue));
    let before = steps(&env);
    for (at, axis) in [(2, MixAxis::Luminance), (1, MixAxis::Saturation), (0, MixAxis::Hue)] {
        assert!(click_tab(&mut env, at));
        assert_eq!(env.vm.edit_param(), Some(mix(axis, MixBand::Blue)));
        assert_eq!(env.vm.mix_axis(), axis);
        let active: Vec<bool> = tab_states(&env, "en").into_iter().map(|(_, active)| active).collect();
        assert_eq!(active, [at == 0, at == 1, at == 2]);
        assert!(!click_tab(&mut env, at), "the shown tab does nothing");
    }

    assert_eq!(env.vm.edit_recipe(), Some(mixed()));
    assert_eq!(steps(&env), before);
    assert_eq!(env.runner.count_of(DELAY), 0);
    env.vm.next();
    settle(&mut env);
    assert_eq!(*lock(&store.saves), 0);
}

#[test]
fn a_choice_for_another_photo_is_refused() {
    let (mut env, _) = editing_with(EditRecipe::default());
    let folder = env.vm.workspace_revisions().folder;

    env.vm
        .edit_choose("other.jpg", folder, mix(MixAxis::Luminance, MixBand::Red));

    assert_eq!(env.vm.edit_param(), Some(EditParam::Exposure));
    assert_eq!(env.vm.mix_axis(), MixAxis::Hue);
}

#[test]
fn up_and_down_turn_the_tab_by_themselves() {
    let (mut env, _) = editing_with(EditRecipe::default());
    choose(&mut env, mix(MixAxis::Hue, MixBand::Magenta));
    env.vm.edit_select(1);
    assert_eq!(env.vm.edit_param(), Some(mix(MixAxis::Saturation, MixBand::Red)));
    assert_eq!(texts(&env, "en")[1], "▸ Red saturation 0");

    // Down from the last colour comes colour grading, which is no parameter.
    choose(&mut env, mix(MixAxis::Luminance, MixBand::Magenta));
    env.vm.edit_select(1);
    assert_eq!(env.vm.chosen_param(), None);
    env.vm.edit_select(-1);
    assert_eq!(env.vm.edit_param(), Some(mix(MixAxis::Luminance, MixBand::Magenta)));
    assert_eq!(texts(&env, "en")[8], "▸ Magenta luminance 0");

    choose(&mut env, mix(MixAxis::Hue, MixBand::Red));
    for (param, axis) in [
        (mix(MixAxis::Saturation, MixBand::Red), MixAxis::Saturation),
        (mix(MixAxis::Luminance, MixBand::Red), MixAxis::Luminance),
    ] {
        env.vm.edit_select_group(1);
        assert_eq!((env.vm.edit_param(), env.vm.mix_axis()), (Some(param), axis));
    }
    // Past the four grading tabs and blending with balance. The tab stays when the keys leave the mix.
    for _ in 0..6 {
        env.vm.edit_select_group(1);
    }
    assert_eq!(
        (env.vm.chosen_param(), env.vm.mix_axis()),
        (Some(EditParam::Sharpen), MixAxis::Luminance)
    );
}

#[test]
fn each_slider_changes_its_own_axis_and_colour_and_marks_the_tab() {
    for (tab, axis) in MixAxis::ALL.into_iter().enumerate() {
        let (mut env, _) = editing_with(EditRecipe::default());
        choose(&mut env, mix(axis, MixBand::Red));
        for (at, band) in MixBand::ALL.into_iter().enumerate() {
            let shown = snapshot(&env);
            let item = slider(&shown, at);
            assert!(send(&mut env, &shown, click(&item, 1.0), item.rect));
            let mut expected = EditRecipe::default();
            bands(&mut expected.develop.mix, axis)[at] = 100;
            assert_eq!(env.vm.edit_recipe(), Some(expected), "{axis:?} {band:?}");
            assert_eq!(env.vm.edit_param(), Some(mix(axis, band)));
            let marked: Vec<bool> = tab_states(&env, "en")
                .into_iter()
                .map(|(text, _)| text.ends_with(" •"))
                .collect();
            assert_eq!(marked, [tab == 0, tab == 1, tab == 2]);

            let shown = snapshot(&env);
            let item = slider(&shown, at);
            assert!(send(&mut env, &shown, Outcome::DoubleClick(item.id), item.rect));
            assert_eq!(env.vm.edit_recipe(), Some(EditRecipe::default()));
            assert!(tab_states(&env, "en").iter().all(|(text, _)| !text.ends_with(" •")));
        }
    }
}

#[test]
fn a_tab_change_by_key_or_click_ends_a_drag_as_one_step() {
    for by_key in [true, false] {
        let (mut env, _) = editing_with(EditRecipe::default());
        choose(&mut env, mix(MixAxis::Hue, MixBand::Magenta));
        let held = snapshot(&env);
        let item = slider(&held, 7);
        for share in [0.75, 1.0] {
            let drag = Outcome::Drag {
                id: item.id,
                from: point(&item, 0.5),
                at: point(&item, share),
            };
            assert!(send(&mut env, &held, drag, item.rect));
        }
        assert_eq!(env.runner.count_of(DELAY), 0, "held");

        if by_key {
            env.vm.edit_select(1);
        } else {
            assert!(click_tab(&mut env, 1));
        }

        assert_eq!(env.vm.mix_axis(), MixAxis::Saturation, "{by_key}");
        assert_eq!(steps(&env), Some((2, 1)), "{by_key}");
        assert_eq!(env.runner.count_of(DELAY), 1, "{by_key}");
        // The release of the press still held changes nothing.
        let release = Outcome::DragEnd {
            id: item.id,
            at: point(&item, 0.0),
        };
        send(&mut env, &held, release, item.rect);
        let mut expected = EditRecipe::default();
        expected.develop.mix.hue[7] = 100;
        assert_eq!(env.vm.edit_recipe(), Some(expected), "{by_key}");
        assert_eq!(env.vm.mix_axis(), MixAxis::Saturation, "{by_key}");
        assert_eq!(steps(&env), Some((2, 1)), "{by_key}");
    }
}

#[test]
fn a_drag_of_another_panel_stays_open_while_the_keys_turn_the_tab() {
    let (mut env, _) = editing_with(EditRecipe::default());
    let photo = env.vm.edit_photo().expect("edit mode").to_owned();
    let folder = env.vm.workspace_revisions().folder;
    env.vm.edit_drag(&photo, folder, EditParam::Exposure, 40);

    for _ in 0..5 {
        env.vm.edit_select_group(1);
    }

    assert_eq!(env.vm.mix_axis(), MixAxis::Saturation);
    assert_eq!(env.runner.count_of(DELAY), 0);
}

#[test]
fn the_tab_stays_on_the_next_photo_and_starts_at_hue_again_after_closing() {
    let (mut env, _) = editing_with(EditRecipe::default());
    choose(&mut env, mix(MixAxis::Luminance, MixBand::Blue));
    choose(&mut env, EditParam::Sharpen);

    env.vm.next();
    settle(&mut env);
    assert_eq!(env.vm.edit_param(), Some(EditParam::Sharpen));
    assert_eq!(env.vm.mix_axis(), MixAxis::Luminance);
    assert_eq!(texts(&env, "en")[1], "Red luminance 0");

    env.vm.toggle_edit_mode();
    assert_eq!(env.vm.mix_axis(), MixAxis::Hue);
    env.vm.toggle_edit_mode();
    settle(&mut env);
    assert_eq!(env.vm.mix_axis(), MixAxis::Hue);
    assert_eq!(texts(&env, "en")[1], "Red hue 0");
}

#[test]
fn reset_all_undo_and_redo_carry_the_values() {
    let (mut env, _) = editing_with(mixed());
    let photo = env.vm.edit_photo().expect("edit mode").to_owned();
    let folder = env.vm.workspace_revisions().folder;

    env.vm.edit_reset_all(&photo, folder);
    assert_eq!(env.vm.edit_recipe(), Some(EditRecipe::default()));
    env.vm.edit_undo();
    assert_eq!(env.vm.edit_recipe(), Some(mixed()));
    env.vm.edit_redo();
    assert_eq!(env.vm.edit_recipe(), Some(EditRecipe::default()));
}

#[test]
fn a_paste_and_a_preset_carry_the_values() {
    for preset in [false, true] {
        let (mut env, _) = editing_with(mixed());
        let photo = env.vm.edit_photo().expect("edit mode").to_owned();
        let folder = env.vm.workspace_revisions().folder;
        env.vm.apply_edit_action(&photo, folder, &EditAction::Copy);
        env.vm.next();
        settle(&mut env);
        assert_eq!(env.vm.edit_recipe(), Some(EditRecipe::default()));
        let photo = env.vm.edit_photo().expect("edit mode").to_owned();

        let action = if preset {
            EditAction::ApplyPreset(PresetValues::of(&mixed()))
        } else {
            EditAction::Paste
        };
        env.vm.apply_edit_action(&photo, folder, &action);

        assert_eq!(env.vm.edit_recipe(), Some(mixed()), "preset {preset}");
    }
}

#[test]
fn the_history_names_the_value_that_changed() {
    let (mut env, _) = editing_with(EditRecipe::default());
    let photo = env.vm.edit_photo().expect("edit mode").to_owned();
    let folder = env.vm.workspace_revisions().folder;

    env.vm
        .edit_set(&photo, folder, mix(MixAxis::Luminance, MixBand::Blue), -20);

    let PanelSnapshot::History(history) = panels::read(PanelKind::History, &env.vm, &ShellSnapshot::default()) else {
        panic!("history snapshot");
    };
    let rows: Vec<&str> = history.rows.iter().map(|row| row.text.as_str()).collect();
    assert_eq!(rows, ["Blue luminance -20", "Start"]);
}
