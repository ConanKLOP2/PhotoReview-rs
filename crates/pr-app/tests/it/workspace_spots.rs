//! The spot tool of the workspace Develop: placing, moving and removing spots. Rust-only, no C# counterpart. Fake edit
//! source, renderer, source finder and settings store; the search thread is held back where a test needs it in flight.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use pr_app::coordinators::develop::{
    EditAnswer, EditHandle, EditLook, EditSource, ToneRenderer, render_platform_image,
};
use pr_app::input::primitives::{PointD, RectD};
use pr_app::input::review_command::ReviewCommand;
use pr_app::localization::workspace_texts::{self, WorkspaceText};
use pr_app::viewmodels::edit::EditParam;
use pr_app::viewmodels::main::{
    MaskKind, SpotFinder, SpotValue, WorkspaceStore, find_spot_source, one_search_at_a_time,
};
use pr_app::workspace::builder::{Built, PanelBuilder};
use pr_app::workspace::interact::{Outcome, PointerEvent, PointerMachine};
use pr_app::workspace::panels::{self, PanelKind, PanelSnapshot, ShellSnapshot};
use pr_app::workspace::scene::{ItemKind, Scene, SceneItem};
use pr_core::edit::local::{Locals, MAX_SPOTS, Point, Spot, SpotMode};
use pr_core::edit::recipe::{CropRecipe, EditRecipe, Geometry};
use pr_core::edit::store::Fingerprint;
use pr_core::library::json_store::StoreError;
use pr_core::settings::workspace_settings::{LayoutChoice, WorkspaceSettings};
use pr_core::sync::CancelToken;
use pr_imaging::decode_types::PlatformImage;
use pr_imaging::develop::RenderScale;
use pr_imaging::develop::render::{LookError, healed_base};
use pr_imaging::pixels::{PixelBuffer, PixelLayout};

use crate::support::main_env::{EnvOptions, MainEnv};
use crate::support::preview_fakes::lock;
use crate::workspace_blemishes::Skin;

const NAMES: [&str; 3] = ["a.jpg", "b.jpg", "c.jpg"];
const SEARCH: &str = "PhotoReviewRs.SpotSearch";
/// The photo of the fixture, upright.
const SIZE: (i32, i32) = (6000, 4000);
const AREA: RectD = RectD {
    x: 100.0,
    y: 40.0,
    width: 700.0,
    height: 500.0,
};
const PHOTO: RectD = RectD {
    x: 50.0,
    y: 50.0,
    width: 600.0,
    height: 400.0,
};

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

/// The targets the fake finder was asked for.
type Asked = Arc<Mutex<Vec<Point>>>;

fn settle(env: &mut MainEnv) {
    env.settle();
    env.settle_until("the edit renders", |env| {
        !env.vm.presenter().is_developing() && env.vm.is_idle()
    });
}

/// Runs everything but the source searches.
fn hold_searches(env: &mut MainEnv) {
    env.settle_holding("the searches held back", &[SEARCH], |_| false);
}

/// Develop open on the first photo, which has `recipe`; a source is always a tenth of the width to the right.
fn editing(recipe: EditRecipe) -> (MainEnv, Asked) {
    let renderer: ToneRenderer = Arc::new(|_: &PlatformImage, look: &EditLook, _: RenderScale, _: &CancelToken| {
        Ok::<_, LookError>(Some(PlatformImage::Opaque(Arc::new(look.tone))))
    });
    editing_in(MainEnv::new(), renderer, recipe)
}

/// [`editing`] in `env` with `renderer`.
fn editing_in(mut env: MainEnv, renderer: ToneRenderer, recipe: EditRecipe) -> (MainEnv, Asked) {
    let store = FakeStore::default();
    lock(&store.recipes).insert(NAMES[0].to_owned(), recipe);
    env.vm.set_develop(Arc::new(store) as Arc<dyn EditSource>, renderer);
    env.vm
        .set_edit_delay(Arc::new(|_: Duration, cancel: &CancelToken| !cancel.is_canceled()));
    env.vm.set_workspace_store(
        Arc::new(NoWorkspaceFile),
        WorkspaceSettings {
            layout: LayoutChoice::Workspace,
            ..WorkspaceSettings::default()
        },
    );
    let asked = Asked::default();
    let seen = Arc::clone(&asked);
    let finder: SpotFinder = Arc::new(
        move |_: &PlatformImage, _: &EditLook, target: Point, _: i32, _: &CancelToken| {
            lock(&seen).push(target);
            Some(Point {
                x: target.x + 10_000,
                y: target.y,
            })
        },
    );
    env.vm.set_spot_finder(finder);
    let (folder, _) = env.images("album", &NAMES);
    env.open(&folder);
    env.vm.toggle_edit_mode();
    settle(&mut env);
    assert!(env.vm.edit_recipe().is_some());
    (env, asked)
}

fn target(env: &MainEnv) -> (String, i64) {
    let photo = env.vm.edit_photo().expect("edit mode").to_owned();
    (photo, env.vm.workspace_revisions().folder)
}

/// [`editing`] with the spot tool open.
fn spotting(recipe: EditRecipe) -> (MainEnv, Asked) {
    let (mut env, asked) = editing(recipe);
    let (photo, epoch) = target(&env);
    env.vm.toggle_spot_tool(&photo, epoch);
    settle(&mut env);
    assert!(env.vm.is_spotting());
    (env, asked)
}

fn click(env: &mut MainEnv, x: f64, y: f64) {
    let (photo, epoch) = target(env);
    env.vm.place_spot(&photo, epoch, PointD { x, y });
}

fn place(env: &mut MainEnv, x: f64, y: f64) {
    click(env, x, y);
    settle(env);
}

fn states(env: &MainEnv) -> usize {
    env.vm.edit_history().map_or(0, |(states, _)| states.len())
}

fn near(point: Point, x: i32, y: i32) -> bool {
    (point.x - x).abs() <= 1 && (point.y - y).abs() <= 1
}

fn spot_at(x: i32, y: i32, radius: i32) -> Spot {
    Spot {
        mode: SpotMode::Heal,
        target: Point { x, y },
        source: Point { x: x + 10_000, y },
        radius,
        feather: 25,
        opacity: 100,
    }
}

fn with_spots(spots: Vec<Spot>) -> EditRecipe {
    EditRecipe {
        locals: Some(Arc::new(Locals {
            masks: Vec::new(),
            spots,
            removals: Vec::new(),
        })),
        ..EditRecipe::default()
    }
}

fn overlay_snapshot(env: &MainEnv) -> PanelSnapshot {
    let shell = ShellSnapshot {
        photo: PHOTO,
        ..ShellSnapshot::default()
    };
    panels::read(PanelKind::MaskOverlay, &env.vm, &shell)
}

fn overlay_items(snapshot: &PanelSnapshot) -> Vec<SceneItem> {
    let mut builder = PanelBuilder::new(PanelKind::MaskOverlay.owner(), AREA, "en");
    panels::build(snapshot, &mut builder);
    builder.finish(false).items
}

fn middle(rect: RectD) -> PointD {
    PointD {
        x: rect.x + rect.width / 2.0,
        y: rect.y + rect.height / 2.0,
    }
}

fn send(env: &mut MainEnv, snapshot: &PanelSnapshot, item: &SceneItem, outcome: Outcome) {
    if let Some(action) = panels::action(&outcome, Some(item.rect), snapshot) {
        panels::apply(&mut env.vm, &action);
    }
    settle(env);
}

/// A drag of the middle of `item` by fractions of the photo, and its release. Both come from one snapshot, and the wait
/// is after the release only: with a held handle the view model is never idle.
fn pull(env: &mut MainEnv, snapshot: &PanelSnapshot, item: &SceneItem, x: f64, y: f64) {
    let from = middle(item.rect);
    let at = PointD {
        x: from.x + x * PHOTO.width,
        y: from.y + y * PHOTO.height,
    };
    let drag = Outcome::Drag { id: item.id, from, at };
    let action = panels::action(&drag, Some(item.rect), snapshot).expect("a drag");
    panels::apply(&mut env.vm, &action);
    send(env, snapshot, item, Outcome::DragEnd { id: item.id, at });
}

fn panel(env: &MainEnv, kind: PanelKind) -> (PanelSnapshot, Built) {
    let snapshot = panels::read(kind, &env.vm, &ShellSnapshot::default());
    let mut builder = PanelBuilder::new(kind.owner(), AREA, "en");
    panels::build(&snapshot, &mut builder);
    (snapshot, builder.finish(false))
}

fn retouch_panel(env: &MainEnv) -> (PanelSnapshot, Built) {
    panel(env, PanelKind::Retouch)
}

/// The text of every button, check and label of the panel `kind`.
fn texts(env: &MainEnv, kind: PanelKind) -> Vec<String> {
    panel(env, kind)
        .1
        .items
        .into_iter()
        .filter_map(|item| match item.kind {
            ItemKind::Button { text, .. } | ItemKind::Check { text, .. } | ItemKind::Label { text } => Some(text),
            _ => None,
        })
        .collect()
}

fn button(built: &Built, label: &str) -> SceneItem {
    built
        .items
        .iter()
        .find(|item| matches!(&item.kind, ItemKind::Button { text, .. } if text == label))
        .cloned()
        .unwrap_or_else(|| panic!("no button {label}"))
}

fn press_button(env: &mut MainEnv, label: &str) {
    let (snapshot, built) = retouch_panel(env);
    let item = button(&built, label);
    let outcome = Outcome::Click {
        id: item.id,
        at: middle(item.rect),
        ctrl: false,
        shift: false,
    };
    send(env, &snapshot, &item, outcome);
}

#[test]
fn a_click_shows_a_ring_at_once_and_adds_the_spot_when_its_source_is_found() {
    let (mut env, asked) = spotting(EditRecipe::default());
    let snapshot = overlay_snapshot(&env);
    let area = overlay_items(&snapshot)[0].clone();
    let at = PointD {
        x: area.rect.x + 0.25 * area.rect.width,
        y: area.rect.y + 0.5 * area.rect.height,
    };
    let outcome = Outcome::Click {
        id: area.id,
        at,
        ctrl: false,
        shift: false,
    };
    let action = panels::action(&outcome, Some(area.rect), &snapshot).expect("an action");
    panels::apply(&mut env.vm, &action);
    hold_searches(&mut env);

    assert_eq!(env.vm.pending_spots().len(), 1);
    assert!(env.vm.spots().is_empty());
    assert_eq!(states(&env), 0);
    let PanelSnapshot::MaskOverlay(ring) = overlay_snapshot(&env) else {
        panic!("the overlay");
    };
    assert!(ring.frame.is_some_and(|frame| !frame.lines.is_empty()));

    settle(&mut env);

    assert!(env.vm.pending_spots().is_empty());
    let spots = env.vm.spots();
    assert_eq!(spots.len(), 1);
    assert!(near(spots[0].target, 25_000, 50_000), "{:?}", spots[0]);
    assert!(near(spots[0].source, 35_000, 50_000), "{:?}", spots[0]);
    assert_eq!(
        (spots[0].mode, spots[0].radius, spots[0].feather, spots[0].opacity),
        (SpotMode::Heal, 1_000, 25, 100)
    );
    assert_eq!(lock(&asked).len(), 1);
    // The start and the spot.
    assert_eq!(states(&env), 2);
    let PanelSnapshot::History(history) = panels::read(PanelKind::History, &env.vm, &ShellSnapshot::default()) else {
        panic!("the history");
    };
    assert_eq!(history.rows[0].text, "Spot removal");
}

#[test]
fn the_handles_move_the_target_and_the_source_one_step_each() {
    let (mut env, asked) = spotting(EditRecipe::default());
    place(&mut env, 0.25, 0.5);

    // The photo, then the source and the target of the selected spot.
    let snapshot = overlay_snapshot(&env);
    let target_handle = overlay_items(&snapshot)[2].clone();
    pull(&mut env, &snapshot, &target_handle, 0.1, 0.0);
    let spot = env.vm.spots()[0];
    assert!(near(spot.target, 35_000, 50_000), "{spot:?}");
    assert!(near(spot.source, 35_000, 50_000), "{spot:?}");
    assert_eq!(states(&env), 3);

    let snapshot = overlay_snapshot(&env);
    let source_handle = overlay_items(&snapshot)[1].clone();
    pull(&mut env, &snapshot, &source_handle, 0.0, 0.25);
    let spot = env.vm.spots()[0];
    assert!(near(spot.target, 35_000, 50_000), "{spot:?}");
    assert!(near(spot.source, 35_000, 75_000), "{spot:?}");
    assert_eq!(states(&env), 4);
    assert_eq!(lock(&asked).len(), 1, "the source is searched once");
}

#[test]
fn a_spot_lands_under_the_pointer_of_a_turned_and_cropped_photo() {
    for turns in 0..4 {
        let recipe = EditRecipe {
            geometry: Geometry {
                turns,
                straighten: 0,
                ..Geometry::default()
            },
            crop: Some(CropRecipe {
                ratio_width: 1,
                ratio_height: 1,
                ..CropRecipe::default()
            }),
            ..EditRecipe::default()
        };
        let look = EditLook::of(&recipe);
        let (mut env, _) = spotting(recipe);
        place(&mut env, 0.25, 0.5);

        let target = env.vm.spots()[0].target;
        let pixel = |value: i32, side: i32| f64::from(value) * f64::from(side) / 100_000.0 - 0.5;
        let (width, height) = look.size(SIZE.0, SIZE.1);
        let (x, y) = look.shown_point(pixel(target.x, SIZE.0), pixel(target.y, SIZE.1), SIZE.0, SIZE.1);
        let shown = ((x + 0.5) / f64::from(width), (y + 0.5) / f64::from(height));
        assert!(
            (shown.0 - 0.25).abs() < 1e-3 && (shown.1 - 0.5).abs() < 1e-3,
            "{turns}: {target:?} {shown:?}"
        );
    }
}

#[test]
fn the_recycle_key_is_refused_in_the_words_of_the_spot_tool() {
    let (mut env, _) = spotting(EditRecipe::default());

    env.vm.apply_workspace_command(ReviewCommand::MASK_NO_RECYCLE);
    settle(&mut env);

    assert_eq!(
        env.vm.status_text(),
        workspace_texts::text_for("en", WorkspaceText::SpotNoRecycle)
    );
}

#[test]
fn a_source_found_too_late_adds_nothing() {
    let (mut env, _) = spotting(EditRecipe::default());
    click(&mut env, 0.25, 0.5);
    hold_searches(&mut env);
    env.vm.close_masks();
    settle(&mut env);
    assert!(env.vm.spots().is_empty());
    assert_eq!(states(&env), 0);

    // The undo of the step before replaces the list.
    let (photo, epoch) = target(&env);
    env.vm.toggle_spot_tool(&photo, epoch);
    place(&mut env, 0.25, 0.5);
    click(&mut env, 0.75, 0.5);
    hold_searches(&mut env);
    env.vm.edit_undo();
    settle(&mut env);
    assert!(env.vm.spots().is_empty());

    // Another photo.
    click(&mut env, 0.25, 0.5);
    hold_searches(&mut env);
    env.vm.toggle_edit_mode();
    settle(&mut env);
    env.vm.toggle_edit_mode();
    settle(&mut env);
    assert!(env.vm.spots().is_empty());
}

#[test]
fn a_257th_spot_is_refused_also_while_the_256th_is_searched() {
    let spots = vec![spot_at(10_000, 10_000, 200); MAX_SPOTS - 1];
    let (mut env, asked) = spotting(with_spots(spots));
    click(&mut env, 0.25, 0.5);
    click(&mut env, 0.75, 0.5);

    assert_eq!(env.vm.pending_spots().len(), 1);
    assert_eq!(
        env.vm.status_text(),
        workspace_texts::text_for("en", WorkspaceText::SpotsFull)
    );
    settle(&mut env);
    assert_eq!(env.vm.spots().len(), MAX_SPOTS);
    place(&mut env, 0.75, 0.75);
    assert_eq!(env.vm.spots().len(), MAX_SPOTS);
    assert_eq!(lock(&asked).len(), 1);
}

#[test]
fn a_click_on_a_spot_selects_it_and_places_none() {
    let spots = vec![spot_at(25_000, 50_000, 3_000), spot_at(75_000, 50_000, 3_000)];
    let (mut env, asked) = spotting(with_spots(spots));
    assert_eq!(env.vm.selected_spot(), None);

    place(&mut env, 0.26, 0.5);
    assert_eq!(env.vm.selected_spot().map(|(at, _)| at), Some(0));
    // A second click on it lets it go, so that the wheel sizes the next one.
    place(&mut env, 0.26, 0.5);
    assert_eq!(env.vm.selected_spot(), None);
    assert_eq!(env.vm.spots().len(), 2);
    assert!(lock(&asked).is_empty());
}

#[test]
fn a_second_click_on_a_waiting_ring_places_no_second_spot() {
    let (mut env, asked) = spotting(EditRecipe::default());
    click(&mut env, 0.25, 0.5);
    hold_searches(&mut env);
    click(&mut env, 0.25, 0.5);
    assert_eq!(env.vm.pending_spots().len(), 1);

    settle(&mut env);

    assert_eq!(env.vm.spots().len(), 1);
    assert_eq!(lock(&asked).len(), 1);
    assert_eq!(states(&env), 2);
}

#[test]
fn a_click_on_a_handle_is_a_click_on_the_photo_under_it() {
    let (mut env, _) = spotting(with_spots(vec![spot_at(25_000, 50_000, 200)]));
    place(&mut env, 0.25, 0.5);
    let snapshot = overlay_snapshot(&env);
    let handle = overlay_items(&snapshot)[2].clone();
    // 9 DIP beside the target: inside its grip, outside its ring of 1.2 DIP.
    let at = PointD {
        x: middle(handle.rect).x + 9.0,
        y: middle(handle.rect).y,
    };
    let outcome = Outcome::Click {
        id: handle.id,
        at,
        ctrl: false,
        shift: false,
    };
    send(&mut env, &snapshot, &handle, outcome);

    let spots = env.vm.spots();
    assert_eq!(spots.len(), 2);
    assert!(near(spots[1].target, 26_500, 50_000), "{:?}", spots[1]);
}

#[test]
fn a_source_found_during_a_drag_is_a_step_of_its_own_and_the_drag_goes_on() {
    let (mut env, _) = spotting(EditRecipe::default());
    click(&mut env, 0.25, 0.5);
    hold_searches(&mut env);
    let (photo, epoch) = target(&env);
    env.vm.edit_drag(&photo, epoch, EditParam::Exposure, 40);
    // Not `settle`: with a held slider the view model is never idle.
    env.runner.run_all();
    env.pump();
    assert_eq!(env.vm.spots().len(), 1);

    env.vm.edit_drag(&photo, epoch, EditParam::Exposure, 60);
    env.vm.edit_drag_end();
    settle(&mut env);

    assert_eq!(env.vm.spots().len(), 1);
    assert_eq!(env.vm.edit_recipe().map(|recipe| recipe.exposure), Some(60));
    // The start, the spot and the drag.
    assert_eq!(states(&env), 3);
    env.vm.edit_undo();
    settle(&mut env);
    assert_eq!(env.vm.spots().len(), 1);
    assert_eq!(env.vm.edit_recipe().map(|recipe| recipe.exposure), Some(0));
}

#[test]
fn a_press_on_the_photo_outlives_a_spot_that_arrives_before_its_release() {
    let (mut env, _) = spotting(EditRecipe::default());
    click(&mut env, 0.25, 0.5);
    hold_searches(&mut env);
    // The next speck is pressed now, and released when the first search has ended.
    let pressed = overlay_snapshot(&env);
    let area = overlay_items(&pressed)[0].clone();
    settle(&mut env);
    assert_eq!(env.vm.spots().len(), 1);
    let released = overlay_snapshot(&env);
    assert_eq!(overlay_items(&released)[0].id, area.id);

    let click_at = |x: f64, y: f64| Outcome::Click {
        id: area.id,
        at: PointD {
            x: area.rect.x + x * area.rect.width,
            y: area.rect.y + y * area.rect.height,
        },
        ctrl: false,
        shift: false,
    };
    // A command of the scene of the press.
    send(&mut env, &pressed, &area, click_at(0.75, 0.5));
    let spots = env.vm.spots();
    assert_eq!(spots.len(), 2);
    assert!(near(spots[1].target, 75_000, 50_000), "{:?}", spots[1]);

    // A handle acts on the selected spot, which changes: a press on it is stale.
    click(&mut env, 0.25, 0.75);
    hold_searches(&mut env);
    let before = overlay_items(&overlay_snapshot(&env));
    settle(&mut env);
    let released = overlay_snapshot(&env);
    let after = overlay_items(&released);
    assert_eq!(after[0].id, area.id);
    assert_ne!(after[1].id, before[1].id);
    // A command of the scene of the release, as the window builds it.
    send(&mut env, &released, &area, click_at(0.75, 0.25));
    assert_eq!(env.vm.spots().len(), 4);
}

#[test]
fn a_reset_drops_the_spots_that_still_wait() {
    // With a value to take back, and with nothing to take back.
    for exposure in [40, 0] {
        let recipe = EditRecipe {
            exposure,
            ..EditRecipe::default()
        };
        let (mut env, _) = spotting(recipe);
        click(&mut env, 0.25, 0.5);
        hold_searches(&mut env);
        let (photo, epoch) = target(&env);
        env.vm.edit_reset_all(&photo, epoch);
        assert!(env.vm.pending_spots().is_empty());
        settle(&mut env);
        assert!(env.vm.spots().is_empty(), "{exposure}");

        click(&mut env, 0.25, 0.5);
        hold_searches(&mut env);
        env.vm.edit_reset(true);
        settle(&mut env);
        assert!(env.vm.spots().is_empty(), "{exposure}");
    }
}

#[test]
fn the_keys_resize_and_remove_the_selected_spot_a_waiting_one_first() {
    let (mut env, _) = spotting(with_spots(vec![spot_at(25_000, 50_000, 1_000)]));
    place(&mut env, 0.25, 0.5);
    env.vm.apply_workspace_command(ReviewCommand::MASK_LARGER);
    settle(&mut env);
    assert_eq!(env.vm.spots()[0].radius, 1_125);
    env.vm.apply_workspace_command(ReviewCommand::MASK_SMALLER);
    settle(&mut env);
    assert_eq!(env.vm.spots()[0].radius, 985);
    assert_eq!(states(&env), 3);

    click(&mut env, 0.75, 0.5);
    hold_searches(&mut env);
    env.vm.apply_workspace_command(ReviewCommand::MASK_DELETE);
    settle(&mut env);
    assert_eq!(env.vm.spots().len(), 1);
    assert!(env.vm.pending_spots().is_empty());

    env.vm.apply_workspace_command(ReviewCommand::MASK_DELETE);
    settle(&mut env);
    assert!(env.vm.spots().is_empty());
    assert_eq!(env.vm.edit_recipe().and_then(|recipe| recipe.locals), None);
    assert!(env.vm.is_spotting(), "the tool stays open");
    assert_eq!(states(&env), 4);
    assert!(env.bin.recycled().is_empty());
}

#[test]
fn the_panel_opens_the_tool_says_its_limit_and_switches_the_mode() {
    let (mut env, _) = editing(EditRecipe::default());
    let (_, built) = retouch_panel(&env);
    let spot = button(&built, "Spot");
    let tip = workspace_texts::text_for("en", WorkspaceText::SpotToolTip);
    assert!(built.tips.iter().any(|(id, text)| *id == spot.id && *text == tip));

    press_button(&mut env, "Spot");
    assert!(env.vm.is_spotting());
    place(&mut env, 0.25, 0.5);
    press_button(&mut env, "Clone");
    assert_eq!(env.vm.spots()[0].mode, SpotMode::Clone);
    press_button(&mut env, "Delete");
    assert!(env.vm.spots().is_empty());
    press_button(&mut env, "Done");
    assert!(!env.vm.is_masking());
}

#[test]
fn the_retouch_panel_has_the_rows_of_the_open_tool_only() {
    let (mut env, _) = editing(EditRecipe::default());
    assert_eq!(
        texts(&env, PanelKind::Retouch),
        ["Spot", "Soften skin", "Whiten teeth", "Brighten eyes", "Red eye"]
    );

    press_button(&mut env, "Spot");
    place(&mut env, 0.25, 0.5);
    let hint = workspace_texts::text_for("en", WorkspaceText::SpotHint);
    let shown = texts(&env, PanelKind::Retouch);
    for label in [
        "Spot",
        hint.as_str(),
        "Heal",
        "Clone",
        "Delete",
        "Show spots (O)",
        "Done",
    ] {
        assert!(shown.iter().any(|text| text == label), "{label}: {shown:?}");
    }
    assert!(
        shown.iter().any(|text| *text == workspace_texts::spot_count("en", 1)),
        "{shown:?}"
    );

    let (snapshot, built) = retouch_panel(&env);
    let rings = built
        .items
        .iter()
        .find(|item| matches!(&item.kind, ItemKind::Check { checked: true, .. }))
        .cloned()
        .expect("the check of the rings");
    let outcome = Outcome::Click {
        id: rings.id,
        at: middle(rings.rect),
        ctrl: false,
        shift: false,
    };
    send(&mut env, &snapshot, &rings, outcome);
    assert_eq!(env.vm.mask_tool().map(|tool| tool.overlay), Some(false));
}

#[test]
fn the_sliders_of_the_retouch_panel_set_the_selected_spot() {
    let (mut env, _) = spotting(with_spots(vec![spot_at(25_000, 50_000, 1_000)]));
    place(&mut env, 0.25, 0.5);
    // Size, feather, then opacity.
    let slider = |env: &MainEnv, at: usize| {
        let (snapshot, built) = retouch_panel(env);
        let item = built
            .items
            .into_iter()
            .filter(|item| matches!(item.kind, ItemKind::Slider { .. }))
            .nth(at)
            .expect("a slider");
        (snapshot, item)
    };

    // At the left end of the slider: the smallest value.
    let (snapshot, opacity) = slider(&env, 2);
    let outcome = Outcome::Click {
        id: opacity.id,
        at: PointD {
            x: opacity.rect.x,
            y: opacity.rect.y,
        },
        ctrl: false,
        shift: false,
    };
    send(&mut env, &snapshot, &opacity, outcome);
    assert_eq!(env.vm.spots()[0].opacity, 1);

    let (snapshot, opacity) = slider(&env, 2);
    send(&mut env, &snapshot, &opacity, Outcome::DoubleClick(opacity.id));
    assert_eq!(env.vm.spots()[0].opacity, 100);
}

#[test]
fn a_slider_of_the_retouch_panel_stays_held_while_the_masks_panel_is_collapsed() {
    let (mut env, _) = spotting(with_spots(vec![spot_at(25_000, 50_000, 1_000)]));
    place(&mut env, 0.25, 0.5);
    let (snapshot, built) = retouch_panel(&env);
    // Size, feather, then opacity.
    let opacity = built
        .items
        .into_iter()
        .filter(|item| matches!(item.kind, ItemKind::Slider { .. }))
        .nth(2)
        .expect("the opacity slider");
    let left = PointD {
        x: opacity.rect.x,
        y: opacity.rect.y,
    };
    let right = PointD {
        x: opacity.rect.right(),
        y: opacity.rect.y,
    };
    let click = Outcome::Click {
        id: opacity.id,
        at: left,
        ctrl: false,
        shift: false,
    };
    send(&mut env, &snapshot, &opacity, click);
    let before = states(&env);

    let (snapshot, _) = retouch_panel(&env);
    let drag = |at| Outcome::Drag {
        id: opacity.id,
        from: left,
        at,
    };
    let action = panels::action(&drag(middle(opacity.rect)), Some(opacity.rect), &snapshot).expect("a drag");
    panels::apply(&mut env.vm, &action);
    // The shell names the open panels after every change.
    env.vm.want_panels(&[PanelKind::Retouch]);
    let action = panels::action(&drag(right), Some(opacity.rect), &snapshot).expect("a drag");
    panels::apply(&mut env.vm, &action);
    let release = Outcome::DragEnd {
        id: opacity.id,
        at: right,
    };
    send(&mut env, &snapshot, &opacity, release);

    assert_eq!(env.vm.spots()[0].opacity, 100);
    assert_eq!(states(&env), before + 1);
}

/// A click, or with `steps` the wheel, on the item of the photo at the fractions (`x`, `y`) of it.
fn on_photo(env: &mut MainEnv, x: f64, y: f64, steps: Option<i32>) {
    let snapshot = overlay_snapshot(env);
    let area = overlay_items(&snapshot)[0].clone();
    assert!(matches!(area.kind, ItemKind::PaintArea), "the ring is drawn");
    let outcome = match steps {
        Some(steps) => Outcome::BrushSize { id: area.id, steps },
        None => Outcome::Click {
            id: area.id,
            at: PointD {
                x: area.rect.x + x * area.rect.width,
                y: area.rect.y + y * area.rect.height,
            },
            ctrl: false,
            shift: false,
        },
    };
    send(env, &snapshot, &area, outcome);
}

/// The wheel over the target handle of the selected spot.
fn on_target(env: &mut MainEnv, steps: i32) {
    let snapshot = overlay_snapshot(env);
    let handle = overlay_items(&snapshot)[2].clone();
    let id = handle.id;
    send(env, &snapshot, &handle, Outcome::BrushSize { id, steps });
}

fn values(spot: Spot) -> (i32, i32, i32) {
    (spot.radius, spot.feather, spot.opacity)
}

#[test]
fn the_next_spot_has_the_size_feather_and_opacity_of_the_last_change() {
    let (mut env, _) = spotting(EditRecipe::default());
    place(&mut env, 0.25, 0.5);
    let (photo, epoch) = target(&env);
    for (value, to) in [
        (SpotValue::Size, 2_000),
        (SpotValue::Feather, 60),
        (SpotValue::Opacity, 40),
    ] {
        env.vm.set_spot_value(&photo, epoch, Some(0), value, to, false);
        settle(&mut env);
    }

    place(&mut env, 0.75, 0.5);

    let spots = env.vm.spots();
    assert_eq!(values(spots[0]), (2_000, 60, 40));
    assert_eq!(values(spots[1]), (2_000, 60, 40));
}

#[test]
fn the_wheel_sizes_the_selected_spot_and_without_one_the_next() {
    let (mut env, asked) = spotting(EditRecipe::default());

    on_photo(&mut env, 0.0, 0.0, Some(2));

    assert_eq!(env.vm.spot_settings().radius, 1_265);
    assert_eq!(states(&env), 0);
    on_photo(&mut env, 0.25, 0.5, None);
    assert_eq!(env.vm.spots()[0].radius, 1_265);

    // The spot that arrived is selected and under the pointer.
    on_target(&mut env, -1);
    assert_eq!(env.vm.spot_settings().radius, 1_107);
    assert_eq!(env.vm.spots()[0].radius, 1_107);
    assert_eq!(states(&env), 3);

    // A click on the photo still selects a spot and places one; a drag does nothing.
    on_photo(&mut env, 0.75, 0.5, None);
    assert_eq!(env.vm.selected_spot().map(|(at, _)| at), Some(1));
    on_photo(&mut env, 0.25, 0.5, None);
    assert_eq!(env.vm.selected_spot().map(|(at, _)| at), Some(0));
    assert_eq!(env.vm.spots().len(), 2);
    assert_eq!(lock(&asked).len(), 2);
    let snapshot = overlay_snapshot(&env);
    let area = overlay_items(&snapshot)[0].clone();
    let drag = Outcome::Drag {
        id: area.id,
        from: middle(area.rect),
        at: PointD {
            x: area.rect.x,
            y: area.rect.y,
        },
    };
    assert!(panels::action(&drag, Some(area.rect), &snapshot).is_none());
}

#[test]
fn a_spot_has_the_size_of_its_click_and_an_undo_leaves_the_next_size() {
    let (mut env, _) = spotting(EditRecipe::default());
    click(&mut env, 0.25, 0.5);
    hold_searches(&mut env);
    env.vm.resize_spot(1);
    settle(&mut env);
    assert_eq!(env.vm.spots()[0].radius, 1_000);
    assert_eq!(env.vm.spot_settings().radius, 1_125);

    env.vm.apply_workspace_command(ReviewCommand::MASK_LARGER);
    settle(&mut env);
    assert_eq!(env.vm.spots()[0].radius, 1_125);
    env.vm.edit_undo();
    settle(&mut env);
    assert_eq!(env.vm.spots()[0].radius, 1_000);
    assert_eq!(env.vm.spot_settings().radius, 1_125);

    // A key on the selected spot stores its new size for the next one.
    env.vm.apply_workspace_command(ReviewCommand::MASK_SMALLER);
    settle(&mut env);
    assert_eq!(env.vm.spots()[0].radius, 875);
    assert_eq!(env.vm.spot_settings().radius, 875);
}

#[test]
fn the_wheel_over_the_handles_of_a_new_spot_sizes_it() {
    let (mut env, _) = spotting(EditRecipe::default());
    place(&mut env, 0.25, 0.5);

    let snapshot = overlay_snapshot(&env);
    let items = overlay_items(&snapshot);
    let mut scene = Scene::default();
    for item in &items {
        scene.push(item.clone());
    }
    // The source handle, then the target handle, which appeared under the pointer.
    for handle in &items[1..] {
        let wheel = PointerEvent::Wheel {
            delta: 120,
            ctrl: false,
        };
        let outcome = PointerMachine::default().handle(&scene, wheel, middle(handle.rect));
        assert_eq!(
            outcome,
            Outcome::BrushSize {
                id: handle.id,
                steps: 1
            }
        );
        assert!(scene.paints(handle.id), "the ring stays over a handle");
    }

    let handle = items[2].clone();
    send(
        &mut env,
        &snapshot,
        &handle,
        Outcome::BrushSize {
            id: handle.id,
            steps: 1,
        },
    );
    assert_eq!(env.vm.spot_settings().radius, 1_125);
    assert_eq!(env.vm.spots()[0].radius, 1_125);
}

#[test]
fn the_wheel_beside_the_selected_spot_sizes_the_next_one_and_the_key_goes_on_from_it() {
    let (mut env, _) = spotting(EditRecipe::default());
    place(&mut env, 0.25, 0.5);
    let before = states(&env);

    on_photo(&mut env, 0.0, 0.0, Some(5));
    assert_eq!(env.vm.selected_spot(), None, "the panel shows the next size");
    assert_eq!(env.vm.spot_settings().radius, 1_800);
    env.vm.apply_workspace_command(ReviewCommand::MASK_LARGER);
    settle(&mut env);

    assert_eq!(env.vm.spot_settings().radius, 2_025);
    assert_eq!(env.vm.spots()[0].radius, 1_000);
    assert_eq!(states(&env), before);
}

#[test]
fn wheel_notches_that_follow_each_other_are_one_step() {
    let (mut env, _) = spotting(EditRecipe::default());
    place(&mut env, 0.25, 0.5);
    let before = states(&env);

    for _ in 0..5 {
        on_target(&mut env, 1);
    }
    assert_eq!(env.vm.spots()[0].radius, 1_800);
    assert_eq!(states(&env), before + 1);
    env.vm.edit_undo();
    settle(&mut env);
    assert_eq!(env.vm.spots()[0].radius, 1_000);

    // After a move in the history, and after a key, a notch is a step of its own.
    env.vm.edit_redo();
    settle(&mut env);
    on_target(&mut env, 1);
    assert_eq!(states(&env), before + 2);
    env.vm.apply_workspace_command(ReviewCommand::MASK_LARGER);
    settle(&mut env);
    on_target(&mut env, 1);
    assert_eq!(states(&env), before + 4);
}

#[test]
fn wheel_notches_that_lead_back_leave_no_step() {
    let (mut env, _) = spotting(with_spots(vec![spot_at(25_000, 50_000, 200)]));
    place(&mut env, 0.25, 0.5);

    on_target(&mut env, 1);
    assert_eq!(env.vm.spots()[0].radius, 250);
    on_target(&mut env, -1);

    assert_eq!(env.vm.spots()[0].radius, 200);
    assert_eq!(states(&env), 1);
}

#[test]
fn the_wheel_and_the_keys_leave_the_placed_spots_alone_while_one_is_searched() {
    let (mut env, _) = spotting(EditRecipe::default());
    place(&mut env, 0.25, 0.5);
    click(&mut env, 0.75, 0.5);
    hold_searches(&mut env);
    let before = states(&env);

    env.vm.wheel_spot(1, true);
    env.vm.apply_workspace_command(ReviewCommand::MASK_LARGER);

    assert_eq!(env.vm.spot_settings().radius, 1_265);
    assert_eq!(env.vm.spots()[0].radius, 1_000);
    assert_eq!(states(&env), before);
}

#[test]
fn the_wheel_on_a_newly_opened_tool_sizes_the_next_spot_only() {
    let (mut env, _) = spotting(with_spots(vec![spot_at(25_000, 50_000, 1_000)]));

    on_photo(&mut env, 0.0, 0.0, Some(1));

    assert_eq!(env.vm.spot_settings().radius, 1_125);
    assert_eq!(env.vm.spots()[0].radius, 1_000);
    assert_eq!(states(&env), 0);
}

#[test]
fn a_step_back_that_takes_the_selected_spot_selects_no_other() {
    let (mut env, _) = spotting(EditRecipe::default());
    place(&mut env, 0.25, 0.5);
    place(&mut env, 0.75, 0.5);
    env.vm.edit_undo();
    settle(&mut env);
    assert_eq!(env.vm.selected_spot(), None);

    env.vm.wheel_spot(1, true);
    settle(&mut env);

    assert_eq!(env.vm.spots()[0].radius, 1_000);
    assert_eq!(env.vm.spot_settings().radius, 1_125);
    env.vm.edit_redo();
    settle(&mut env);
    assert_eq!(env.vm.spots().len(), 2);
}

#[test]
fn deleting_the_selected_last_spot_selects_the_one_before_it() {
    let (mut env, _) = spotting(EditRecipe::default());
    place(&mut env, 0.25, 0.5);
    place(&mut env, 0.75, 0.5);

    env.vm.apply_workspace_command(ReviewCommand::MASK_DELETE);
    settle(&mut env);

    assert_eq!(env.vm.selected_spot().map(|(at, _)| at), Some(0));
}

#[test]
fn source_searches_hold_the_turn_and_a_dropped_one_does_not_run() {
    let turn: Arc<Mutex<()>> = Arc::default();
    let held = Arc::clone(&turn);
    let finder = one_search_at_a_time(
        turn,
        Arc::new(
            move |_: &PlatformImage, _: &EditLook, target: Point, _: i32, _: &CancelToken| {
                assert!(held.try_lock().is_err(), "another search must wait");
                Some(target)
            },
        ),
    );
    let image = PlatformImage::Opaque(Arc::new(0_u8));
    let look = EditLook::default();
    let target = Point { x: 1, y: 2 };

    assert_eq!(finder(&image, &look, target, 1_000, &CancelToken::new()), Some(target));
    let dropped = CancelToken::new();
    dropped.cancel();
    assert_eq!(finder(&image, &look, target, 1_000, &dropped), None);
}

#[test]
fn the_search_and_the_waiting_ring_have_the_size_of_the_next_spot() {
    let (mut env, _) = spotting(EditRecipe::default());
    let asked = Arc::new(Mutex::new(Vec::<i32>::new()));
    let seen = Arc::clone(&asked);
    env.vm.set_spot_finder(Arc::new(
        move |_: &PlatformImage, _: &EditLook, _: Point, radius: i32, _: &CancelToken| {
            lock(&seen).push(radius);
            None
        },
    ));
    let (photo, epoch) = target(&env);
    env.vm
        .set_spot_value(&photo, epoch, None, SpotValue::Size, 3_000, false);
    settle(&mut env);

    click(&mut env, 0.25, 0.5);
    hold_searches(&mut env);
    // 2 % of the long side beside it: inside a ring of 3 %, outside one of the default 1 %.
    click(&mut env, 0.27, 0.5);
    assert_eq!(env.vm.pending_spots().len(), 1);

    settle(&mut env);
    assert_eq!(*lock(&asked), [3_000]);
}

#[test]
fn without_a_spot_the_keys_and_the_sliders_set_the_next_one() {
    let (mut env, _) = spotting(EditRecipe::default());
    env.vm.apply_workspace_command(ReviewCommand::MASK_LARGER);
    settle(&mut env);
    assert_eq!(env.vm.spot_settings().radius, 1_125);

    // Size, feather, opacity: each at its left end.
    for at in 0..3 {
        let (snapshot, built) = retouch_panel(&env);
        let item = built
            .items
            .into_iter()
            .filter(|item| matches!(item.kind, ItemKind::Slider { .. }))
            .nth(at)
            .expect("a slider");
        let outcome = Outcome::Click {
            id: item.id,
            at: PointD {
                x: item.rect.x,
                y: item.rect.y,
            },
            ctrl: false,
            shift: false,
        };
        send(&mut env, &snapshot, &item, outcome);
    }

    let next = env.vm.spot_settings();
    assert_eq!((next.radius, next.feather, next.opacity), (200, 0, 1));
    assert_eq!(states(&env), 0);
}

#[test]
fn the_masks_panel_has_nothing_of_the_spot_tool() {
    let (mut env, _) = spotting(EditRecipe::default());
    place(&mut env, 0.25, 0.5);
    let shown = texts(&env, PanelKind::Masks);
    let count = workspace_texts::spot_count("en", 1);
    for label in [
        "Spot",
        "Heal",
        "Clone",
        "Delete",
        "Show spots (O)",
        "Show mask (O)",
        "Done",
        &count,
    ] {
        assert!(!shown.iter().any(|text| text == label), "{label}: {shown:?}");
    }
    let (_, built) = panel(&env, PanelKind::Masks);
    assert!(
        !built
            .items
            .iter()
            .any(|item| matches!(item.kind, ItemKind::Slider { .. }))
    );
}

#[test]
fn q_opens_and_closes_the_spot_tool() {
    let (mut env, _) = editing(EditRecipe::default());

    env.vm.apply_workspace_command(ReviewCommand::TOGGLE_SPOT);
    settle(&mut env);
    assert!(env.vm.is_spotting());

    env.vm.apply_workspace_command(ReviewCommand::TOGGLE_SPOT);
    settle(&mut env);
    assert!(!env.vm.is_masking());
    assert_eq!(states(&env), 0, "opening a tool is no edit");
}

#[test]
fn q_replaces_an_open_crop_frame_and_an_open_mask() {
    let (mut env, _) = editing(EditRecipe::default());
    env.vm.toggle_crop();
    settle(&mut env);
    assert!(env.vm.is_cropping());
    env.vm.apply_workspace_command(ReviewCommand::TOGGLE_SPOT);
    settle(&mut env);
    assert!(env.vm.is_spotting() && !env.vm.is_cropping());

    let (photo, epoch) = target(&env);
    env.vm.add_mask(&photo, epoch, MaskKind::Radial);
    settle(&mut env);
    assert!(env.vm.is_masking() && !env.vm.is_spotting());
    env.vm.apply_workspace_command(ReviewCommand::TOGGLE_SPOT);
    settle(&mut env);
    assert!(env.vm.is_spotting());
}

#[test]
fn q_does_nothing_without_an_open_recipe() {
    let (mut env, _) = editing(EditRecipe::default());
    env.vm.toggle_edit_mode();
    settle(&mut env);
    assert!(env.vm.edit_recipe().is_none());

    env.vm.apply_workspace_command(ReviewCommand::TOGGLE_SPOT);
    settle(&mut env);

    assert!(!env.vm.is_spotting());
}

#[test]
fn the_production_finder_searches_the_pixels() {
    let image = PixelBuffer::allocate(400, 300, PixelLayout::Bgr32).expect("a buffer");
    let target = Point { x: 50_000, y: 50_000 };
    let look = EditLook::default();
    let found = |image: &PlatformImage| find_spot_source(image, &look, target, 1_000, &CancelToken::none());

    let source = found(&PlatformImage::Pixels(Arc::new(image))).expect("room for a source");
    assert_ne!(source, target);
    assert_eq!(found(&PlatformImage::Opaque(Arc::new(0_u8))), None);
}

#[test]
fn the_spot_texts_are_in_both_languages() {
    for text in [
        WorkspaceText::PanelRetouch,
        WorkspaceText::SpotTool,
        WorkspaceText::SpotToolTip,
        WorkspaceText::SpotHint,
        WorkspaceText::SpotHeal,
        WorkspaceText::SpotClone,
        WorkspaceText::SpotOpacity,
        WorkspaceText::SpotSize,
        WorkspaceText::SpotShowRings,
        WorkspaceText::SpotsFull,
        WorkspaceText::SpotNoSource,
        WorkspaceText::SpotRemoval,
    ] {
        let (en, vi) = (
            workspace_texts::text_for("en", text),
            workspace_texts::text_for("vi", text),
        );
        assert!(!en.is_empty() && !vi.is_empty() && en != vi, "{text:?}");
    }
}

#[test]
fn the_source_search_reads_the_healed_picture_the_render_kept() {
    let skin = MainEnv::with_options(EnvOptions {
        decoder: Arc::new(Skin),
        ..EnvOptions::default()
    });
    let recipe = with_spots(vec![spot_at(10_000, 10_000, 200)]);
    let (mut env, _) = editing_in(skin, Arc::new(render_platform_image), recipe);
    let (photo, epoch) = target(&env);
    env.vm.toggle_spot_tool(&photo, epoch);
    settle(&mut env);
    let seen: Arc<Mutex<Vec<Arc<PixelBuffer>>>> = Arc::default();
    let record = Arc::clone(&seen);
    let finder: SpotFinder = Arc::new(
        move |base: &PlatformImage, look: &EditLook, _: Point, _: i32, cancel: &CancelToken| {
            let healed = healed_base(base.as_pixels().expect("pixels"), look, cancel)
                .expect("heal")
                .expect("a healed picture");
            lock(&record).push(healed);
            // No source: no spot is added, so the picture stays.
            None
        },
    );
    env.vm.set_spot_finder(finder);
    let planes = env.vm.presenter().develop_planes();
    let heals = planes.heals();
    assert!(heals > 0, "the photo was rendered with its spot");

    place(&mut env, 0.5, 0.5);

    assert_eq!(planes.heals(), heals);
    assert_eq!(planes.healed_reads(), 1, "the search only reads the cache");
    let base = env.vm.presenter().unedited_image().expect("a photo on screen");
    let look = EditLook::of(&env.vm.edit_recipe().expect("a recipe"));
    let kept = planes
        .lease()
        .run(|| healed_base(base.as_pixels().expect("pixels"), &look, &CancelToken::none()))
        .expect("heal")
        .expect("a healed picture");
    assert_eq!(planes.heals(), heals, "the render had kept it");
    let seen = lock(&seen);
    assert_eq!(seen.len(), 1);
    assert!(Arc::ptr_eq(&seen[0], &kept));
}
