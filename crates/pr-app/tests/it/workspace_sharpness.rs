//! The "Sharpness and noise" and "Effects" panels of Develop. Rust-only, no C# counterpart. Fake edit source and
//! renderer; the save delay is a job the test runs.

use crate::support;
use crate::workspace_panels::chosen_row_on_screen;

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use pr_app::coordinators::develop::{EditAnswer, EditHandle, EditLook, EditSource, ToneRenderer};
use pr_app::input::primitives::{PointD, RectD, SizeD};
use pr_app::menus::edit::EditAction;
use pr_app::viewmodels::edit::EditParam;
use pr_app::viewmodels::main::WorkspaceStore;
use pr_app::workspace::builder::{PanelBuilder, PanelUi};
use pr_app::workspace::interact::Outcome;
use pr_app::workspace::layout::{WorkspaceModule, compute};
use pr_app::workspace::panels::{self, PanelKind, PanelSnapshot, ShellSnapshot};
use pr_app::workspace::scene::{ItemKind, SLIDER_KNOB_WIDTH, SceneItem};
use pr_app::workspace::snapshot::{PanelCache, compose};
use pr_core::edit::preset::PresetValues;
use pr_core::edit::recipe::EditRecipe;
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

/// The edits in memory, by file name.
#[derive(Default)]
struct FakeStore {
    recipes: Mutex<HashMap<String, EditRecipe>>,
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
fn editing_with(recipe: EditRecipe) -> MainEnv {
    let mut env = MainEnv::new();
    let store = Arc::new(FakeStore::default());
    lock(&store.recipes).insert("a.jpg".to_owned(), recipe);
    let renderer: ToneRenderer = Arc::new(|_: &PlatformImage, look: &EditLook, _: RenderScale, _: &CancelToken| {
        Ok::<_, LookError>(Some(PlatformImage::Opaque(Arc::new(look.clone()))))
    });
    env.vm.set_develop(store as Arc<dyn EditSource>, renderer);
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
    env
}

/// Every value of the two panels, and one of another panel.
fn detailed() -> EditRecipe {
    let mut recipe = EditRecipe {
        exposure: 40,
        ..EditRecipe::default()
    };
    recipe.develop.detail.sharpen = 60;
    recipe.develop.detail.radius = 5;
    recipe.develop.detail.threshold = 10;
    recipe.develop.detail.noise_luminance = 20;
    recipe.develop.detail.noise_color = 30;
    recipe.develop.vignette.amount = -40;
    recipe.develop.vignette.midpoint = 15;
    recipe.develop.vignette.feather = -25;
    recipe
}

fn snapshot(env: &MainEnv, kind: PanelKind) -> PanelSnapshot {
    panels::read(kind, &env.vm, &ShellSnapshot::default())
}

fn items(snapshot: &PanelSnapshot, kind: PanelKind, language: &str) -> Vec<SceneItem> {
    let area = RectD {
        x: 0.0,
        y: 0.0,
        width: 250.0,
        height: 600.0,
    };
    let mut builder = PanelBuilder::new(kind.owner(), area, language);
    panels::build(snapshot, &mut builder);
    builder.finish(false).items
}

/// The section title and the texts of the panel, top to bottom.
fn texts(env: &MainEnv, kind: PanelKind, language: &str) -> Vec<String> {
    items(&snapshot(env, kind), kind, language)
        .into_iter()
        .filter_map(|item| match item.kind {
            ItemKind::Header { text, .. } | ItemKind::Label { text } => Some(text),
            _ => None,
        })
        .collect()
}

fn slider(snapshot: &PanelSnapshot, kind: PanelKind, at: usize) -> SceneItem {
    items(snapshot, kind, "en")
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

/// The look of the rendered picture on screen; `None` for the unedited one.
fn shown_look(env: &MainEnv) -> Option<EditLook> {
    match env.vm.current_image()? {
        PlatformImage::Opaque(any) => any.downcast_ref::<EditLook>().cloned(),
        PlatformImage::Pixels(_) => None,
    }
}

#[test]
fn both_panels_are_in_develop_between_the_curve_and_the_geometry_only() {
    let mut env = editing_with(EditRecipe::default());
    let shown = |env: &MainEnv| {
        let info = env.vm.workspace_frame_info();
        let client = SizeD {
            width: 1024.0,
            height: 720.0,
        };
        panels::visible(&info.chrome, &compute(client, 1.0, &info.chrome))
    };
    let both = |visible: &[PanelKind]| {
        visible
            .iter()
            .any(|kind| matches!(kind, PanelKind::Sharpness | PanelKind::Effects))
    };
    let order = [
        PanelKind::Curve,
        PanelKind::ColourMix,
        PanelKind::Grading,
        PanelKind::Sharpness,
        PanelKind::Effects,
        PanelKind::Calibration,
        PanelKind::Lens,
        PanelKind::Geometry,
    ];
    assert!(shown(&env).windows(order.len()).any(|run| run == order));

    env.vm.show_module(WorkspaceModule::Library);
    settle(&mut env);
    assert!(!both(&shown(&env)), "Library");

    env.vm.show_module(WorkspaceModule::Develop);
    env.vm.switch_layout();
    settle(&mut env);
    assert!(!both(&shown(&env)), "Classic");
}

#[test]
fn the_panels_show_their_rows_in_both_languages() {
    let mut recipe = EditRecipe::default();
    recipe.develop.vignette.amount = -20;
    let env = editing_with(recipe);

    assert_eq!(
        texts(&env, PanelKind::Sharpness, "en"),
        [
            "Sharpness and noise",
            "Sharpening 0",
            "Sharpening radius 1.0 px",
            "Sharpening threshold 0",
            "Noise reduction 0",
            "Colour noise reduction 0",
            "Best judged at 100%",
        ]
    );
    assert_eq!(
        texts(&env, PanelKind::Effects, "en"),
        [
            "Effects",
            "Vignette -20",
            "Vignette midpoint 0",
            "Vignette softness 0",
            "Grain",
            "Amount 0",
            "Size 25",
            "Roughness 50",
        ]
    );

    env.format.use_language(true);
    assert_eq!(
        texts(&env, PanelKind::Sharpness, "vi"),
        [
            "Độ nét và nhiễu",
            "Làm nét 0",
            "Bán kính làm nét 1.0 px",
            "Ngưỡng làm nét 0",
            "Khử nhiễu độ sáng 0",
            "Khử nhiễu màu 0",
            "Nên xem ở mức 100%",
        ]
    );
    assert_eq!(
        texts(&env, PanelKind::Effects, "vi"),
        [
            "Hiệu ứng",
            "Tối góc -20",
            "Điểm giữa tối góc 0",
            "Độ mềm tối góc 0",
            "Hạt phim",
            "Lượng 0",
            "Cỡ 25",
            "Độ thô 50",
        ]
    );
}

/// The panel, the place of the slider in it, and what a value of that slider changes.
type Field = (PanelKind, usize, fn(&mut EditRecipe, i32), (i32, i32));

#[test]
fn a_click_a_drag_and_a_double_click_change_only_the_field_of_the_slider() {
    let fields: [Field; 8] = [
        (PanelKind::Sharpness, 0, |r, v| r.develop.detail.sharpen = v, (0, 150)),
        (PanelKind::Sharpness, 1, |r, v| r.develop.detail.radius = v, (-5, 20)),
        (PanelKind::Sharpness, 2, |r, v| r.develop.detail.threshold = v, (0, 100)),
        (
            PanelKind::Sharpness,
            3,
            |r, v| r.develop.detail.noise_luminance = v,
            (0, 100),
        ),
        (
            PanelKind::Sharpness,
            4,
            |r, v| r.develop.detail.noise_color = v,
            (0, 100),
        ),
        (PanelKind::Effects, 0, |r, v| r.develop.vignette.amount = v, (-100, 100)),
        (
            PanelKind::Effects,
            1,
            |r, v| r.develop.vignette.midpoint = v,
            (-100, 100),
        ),
        (
            PanelKind::Effects,
            2,
            |r, v| r.develop.vignette.feather = v,
            (-100, 100),
        ),
    ];
    for (kind, at, set, (min, max)) in fields {
        let mut env = editing_with(detailed());
        let expected = |value: i32| {
            let mut recipe = detailed();
            set(&mut recipe, value);
            recipe
        };

        let shown = snapshot(&env, kind);
        let item = slider(&shown, kind, at);
        assert!(send(&mut env, &shown, click(&item, 1.0), item.rect));
        assert_eq!(env.vm.edit_recipe(), Some(expected(max)), "{kind:?} {at} click");

        let shown = snapshot(&env, kind);
        let item = slider(&shown, kind, at);
        let drag = Outcome::Drag {
            id: item.id,
            from: point(&item, 1.0),
            at: point(&item, 0.0),
        };
        assert!(send(&mut env, &shown, drag, item.rect));
        let release = Outcome::DragEnd {
            id: item.id,
            at: point(&item, 0.0),
        };
        assert!(send(&mut env, &shown, release, item.rect));
        assert_eq!(env.vm.edit_recipe(), Some(expected(min)), "{kind:?} {at} drag");

        // Away from 0 again, so that the double click has something to take back.
        let shown = snapshot(&env, kind);
        let item = slider(&shown, kind, at);
        assert!(send(&mut env, &shown, click(&item, 1.0), item.rect));

        let shown = snapshot(&env, kind);
        let item = slider(&shown, kind, at);
        assert!(send(&mut env, &shown, Outcome::DoubleClick(item.id), item.rect));
        assert_eq!(env.vm.edit_recipe(), Some(expected(0)), "{kind:?} {at} double click");
    }
}

#[test]
fn the_radius_can_be_set_while_the_sharpening_is_zero() {
    let mut env = editing_with(EditRecipe::default());
    for (share, radius) in [(0.0, -5), (1.0, 20)] {
        let shown = snapshot(&env, PanelKind::Sharpness);
        let item = slider(&shown, PanelKind::Sharpness, 1);
        assert!(item.enabled);
        assert!(send(&mut env, &shown, click(&item, share), item.rect));
        let detail = env.vm.edit_recipe().expect("a recipe").develop.detail;
        assert_eq!((detail.sharpen, detail.radius), (0, radius));
    }
}

#[test]
fn a_drag_is_one_history_step_with_its_name() {
    let mut env = editing_with(EditRecipe::default());
    let shown = snapshot(&env, PanelKind::Sharpness);
    let item = slider(&shown, PanelKind::Sharpness, 0);
    for share in [0.25, 0.5, 1.0] {
        let drag = Outcome::Drag {
            id: item.id,
            from: point(&item, 0.0),
            at: point(&item, share),
        };
        assert!(send(&mut env, &shown, drag, item.rect));
    }
    let release = Outcome::DragEnd {
        id: item.id,
        at: point(&item, 1.0),
    };
    assert!(send(&mut env, &shown, release, item.rect));

    assert_eq!(
        env.vm.edit_history().map(|(states, at)| (states.len(), at)),
        Some((2, 1))
    );
    let PanelSnapshot::History(history) = snapshot(&env, PanelKind::History) else {
        panic!("history snapshot");
    };
    let rows: Vec<&str> = history.rows.iter().map(|row| row.text.as_str()).collect();
    assert_eq!(rows, ["Sharpening 150", "Start"]);
    env.vm.edit_undo();
    assert_eq!(env.vm.edit_recipe(), Some(EditRecipe::default()));
}

#[test]
fn reset_all_clears_the_values() {
    let mut env = editing_with(detailed());
    let photo = env.vm.edit_photo().expect("edit mode").to_owned();
    let folder = env.vm.workspace_revisions().folder;

    env.vm.edit_reset_all(&photo, folder);

    assert_eq!(env.vm.edit_recipe(), Some(EditRecipe::default()));
}

#[test]
fn before_shows_the_photo_without_the_values() {
    let mut env = editing_with(detailed());
    assert_eq!(shown_look(&env), Some(EditLook::of(&detailed())));

    env.vm.set_before_after(true);
    settle(&mut env);

    assert_eq!(shown_look(&env), None);
    assert!(env.vm.current_image().is_some());
    assert_eq!(env.vm.edit_recipe(), Some(detailed()), "the recipe stays");
}

#[test]
fn a_paste_and_a_preset_carry_the_values() {
    for preset in [false, true] {
        let mut env = editing_with(detailed());
        let photo = env.vm.edit_photo().expect("edit mode").to_owned();
        let folder = env.vm.workspace_revisions().folder;
        env.vm.apply_edit_action(&photo, folder, &EditAction::Copy);
        env.vm.next();
        settle(&mut env);
        assert_eq!(env.vm.edit_recipe(), Some(EditRecipe::default()));
        let photo = env.vm.edit_photo().expect("edit mode").to_owned();

        let action = if preset {
            EditAction::ApplyPreset(PresetValues::of(&detailed()))
        } else {
            EditAction::Paste
        };
        env.vm.apply_edit_action(&photo, folder, &action);

        assert_eq!(env.vm.edit_recipe(), Some(detailed()), "preset {preset}");
    }
}

#[test]
fn the_chosen_row_of_both_panels_is_scrolled_into_view() {
    let mut env = editing_with(EditRecipe::default());
    let client = SizeD {
        width: 800.0,
        height: 240.0,
    };
    let mut ui = PanelUi::default();
    for param in [EditParam::SharpenRadius, EditParam::VignetteFeather] {
        for _ in 0..EditParam::ALL.len() {
            if env.vm.edit_param() == Some(param) {
                break;
            }
            env.vm.edit_select(1);
        }
        assert_eq!(env.vm.edit_param(), Some(param));
        let info = env.vm.workspace_frame_info();
        let mut cache = PanelCache::default();
        cache.refresh(
            &env.vm,
            &ShellSnapshot::default(),
            &panels::visible(&info.chrome, &compute(client, 1.0, &info.chrome)),
        );
        let composed = compose(&info, &cache, &mut ui, client, 1.0, None);
        assert!(chosen_row_on_screen(&info, &composed.scene), "{param:?}");
    }
}

#[test]
fn a_drag_ends_when_its_panel_is_closed() {
    for (param, own, other) in [
        (EditParam::Sharpen, PanelKind::Sharpness, PanelKind::Effects),
        (EditParam::VignetteAmount, PanelKind::Effects, PanelKind::Sharpness),
    ] {
        let mut env = editing_with(EditRecipe::default());
        let photo = env.vm.edit_photo().expect("edit mode").to_owned();
        let folder = env.vm.workspace_revisions().folder;
        env.vm.edit_drag(&photo, folder, param, 40);

        env.vm.want_panels(&[own]);
        assert_eq!(env.runner.count_of(DELAY), 0, "{param:?}");
        env.vm.want_panels(&[other]);
        assert_eq!(env.runner.count_of(DELAY), 1, "{param:?}");
    }
}

#[test]
fn the_note_is_no_slider_and_does_nothing() {
    let mut env = editing_with(EditRecipe::default());
    let shown = snapshot(&env, PanelKind::Sharpness);
    // "Reset section" follows the note.
    let note = items(&shown, PanelKind::Sharpness, "en")
        .into_iter()
        .rfind(|item| matches!(item.kind, ItemKind::Label { .. }))
        .expect("the note");
    assert!(
        matches!(&note.kind, ItemKind::Label { text } if text == "Best judged at 100%"),
        "{note:?}"
    );
    assert!(!note.kind.is_interactive());

    for outcome in [click(&note, 0.5), Outcome::DoubleClick(note.id)] {
        assert!(!send(&mut env, &shown, outcome, note.rect));
    }
    assert_eq!(env.vm.edit_recipe(), Some(EditRecipe::default()));
}
