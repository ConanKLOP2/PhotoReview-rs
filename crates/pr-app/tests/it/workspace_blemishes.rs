//! "Find blemishes" of the spot tool: propose, choose, heal in one step. Rust-only, no C# counterpart. Fake edit source,
//! renderer, finders and settings store; the jobs are held back where a test needs one in flight. One test runs the real
//! finder on a synthetic picture.

use std::collections::HashMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use pr_app::coordinators::develop::{EditAnswer, EditHandle, EditLook, EditSource, ToneRenderer};
use pr_app::input::primitives::{PointD, RectD, SizeD};
use pr_app::localization::workspace_texts::{self, WorkspaceText};
use pr_app::viewmodels::main::{
    BlemishFinder, BlemishRequest, BlemishSources, BlemishView, SpotFinder, VisiblePart, WorkspaceStore,
};
use pr_app::workspace::builder::{Built, PanelBuilder};
use pr_app::workspace::interact::Outcome;
use pr_app::workspace::panels::mask_overlay::MaskHandle;
use pr_app::workspace::panels::{self, PanelKind, PanelSnapshot, ShellSnapshot};
use pr_app::workspace::scene::{ItemKind, SceneItem};
use pr_core::edit::local::{Locals, MAX_SPOTS, Point, SPOT_RADIUS_MAX, Spot, SpotMode};
use pr_core::edit::recipe::{CropRecipe, EditRecipe, Geometry};
use pr_core::edit::store::Fingerprint;
use pr_core::library::json_store::StoreError;
use pr_core::model::enums::DecoderBackend;
use pr_core::settings::workspace_settings::{LayoutChoice, WorkspaceSettings};
use pr_core::sync::CancelToken;
use pr_imaging::decode_types::{
    DecodeRequest, DecodedImage, DecodedImageOptions, DecodedImageView, ImageInfo, PlatformImage,
};
use pr_imaging::decoder_traits::{DecodeError, ImageDecoder};
use pr_imaging::develop::RenderScale;
use pr_imaging::develop::blemish::Blemish;
use pr_imaging::develop::render::{LookError, healed_base};
use pr_imaging::develop::spot::SpotPoint;
use pr_imaging::pixels::{PixelBuffer, PixelLayout};

use crate::support::main_env::{EnvOptions, MainEnv};
use crate::support::preview_fakes::lock;
use crate::workspace_masks::{overlay_frame, overlay_items, overlay_snapshot, settle, states, target};

const NAMES: [&str; 2] = ["a.jpg", "b.jpg"];
const SEARCH: &str = "PhotoReviewRs.BlemishSearch";
const HEAL: &str = "PhotoReviewRs.BlemishHeal";
const SPOT: &str = "PhotoReviewRs.SpotSearch";
/// The photo of the default decoder, upright.
const SIZE: (i32, i32) = (6000, 4000);
const AREA: RectD = RectD {
    x: 100.0,
    y: 40.0,
    width: 700.0,
    height: 500.0,
};

/// The edits in memory, by file name.
#[derive(Default)]
struct FakeStore {
    recipes: Mutex<HashMap<String, EditRecipe>>,
    saves: Arc<AtomicUsize>,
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
        self.saves.fetch_add(1, Ordering::SeqCst);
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

/// What the fakes answer and what they were asked.
#[derive(Default)]
struct Fakes {
    found: Mutex<Vec<Blemish>>,
    /// Each search, and whether it was canceled when it ran.
    searches: Mutex<Vec<(BlemishRequest, bool)>>,
    /// The number of discs no source may lie on, of each heal.
    avoided: Mutex<Vec<usize>>,
    saves: Arc<AtomicUsize>,
}

fn blemish(x: i32, y: i32, maybe_mole: bool) -> Blemish {
    Blemish {
        center: SpotPoint { x, y },
        radius: 400,
        score: 10.0,
        maybe_mole,
    }
}

/// Two places to heal and a possible mole.
fn three() -> Vec<Blemish> {
    vec![
        blemish(20_000, 30_000, false),
        blemish(40_000, 30_000, false),
        blemish(60_000, 30_000, true),
    ]
}

fn open_develop(env: &mut MainEnv, store: FakeStore) {
    let renderer: ToneRenderer = Arc::new(|_: &PlatformImage, look: &EditLook, _: RenderScale, _: &CancelToken| {
        Ok::<_, LookError>(Some(PlatformImage::Opaque(Arc::new(look.tone))))
    });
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
    let (folder, _) = env.images("album", &NAMES);
    env.open(&folder);
    env.vm.toggle_edit_mode();
    settle(env);
    let (photo, epoch) = target(env);
    env.vm.toggle_spot_tool(&photo, epoch);
    settle(env);
    assert!(env.vm.is_spotting());
}

/// The spot tool open on the first photo, which has `recipe`. A source is a tenth of the width to the right; the place
/// at a fifth of the width has none.
fn spotting(recipe: EditRecipe) -> (MainEnv, Arc<Fakes>) {
    let fakes = Arc::new(Fakes::default());
    *lock(&fakes.found) = three();
    let mut env = MainEnv::new();
    let seen = Arc::clone(&fakes);
    let finder: BlemishFinder = Arc::new(
        move |_: &PlatformImage, _: &EditLook, request: &BlemishRequest, cancel: &CancelToken| {
            lock(&seen.searches).push((request.clone(), cancel.is_canceled()));
            Some(lock(&seen.found).clone())
        },
    );
    env.vm.set_blemish_finder(finder);
    let seen = Arc::clone(&fakes);
    let sources: BlemishSources = Arc::new(
        move |_: &PlatformImage,
              _: &EditLook,
              targets: &[(Point, i32)],
              avoid: &[(SpotPoint, i32)],
              _: &CancelToken| {
            lock(&seen.avoided).push(avoid.len());
            Some(
                targets
                    .iter()
                    .map(|&(at, _)| {
                        (at.y != 90_000).then_some(Point {
                            x: at.x + 10_000,
                            y: at.y,
                        })
                    })
                    .collect::<Vec<_>>(),
            )
        },
    );
    env.vm.set_blemish_sources(sources);
    let spot: SpotFinder = Arc::new(|_: &PlatformImage, _: &EditLook, at: Point, _: i32, _: &CancelToken| {
        Some(Point {
            x: at.x + 10_000,
            y: at.y,
        })
    });
    env.vm.set_spot_finder(spot);
    let store = FakeStore {
        saves: Arc::clone(&fakes.saves),
        ..FakeStore::default()
    };
    lock(&store.recipes).insert(NAMES[0].to_owned(), recipe);
    open_develop(&mut env, store);
    (env, fakes)
}

fn find(env: &mut MainEnv) {
    let (photo, epoch) = target(env);
    env.vm.find_blemishes(&photo, epoch, VisiblePart::default());
}

fn found(env: &mut MainEnv) {
    find(env);
    settle(env);
}

fn heal(env: &mut MainEnv) {
    let (photo, epoch) = target(env);
    env.vm.heal_blemishes(&photo, epoch);
}

fn click(env: &mut MainEnv, x: f64, y: f64) {
    let (photo, epoch) = target(env);
    env.vm.place_spot(&photo, epoch, PointD { x, y });
    settle(env);
}

fn hold(env: &mut MainEnv, job: &str) {
    env.settle_holding("the job held back", &[job], |_| false);
}

fn chosen(env: &MainEnv) -> Vec<bool> {
    env.vm.blemish_proposals().iter().map(|place| place.chosen).collect()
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

fn old_spot() -> Spot {
    Spot {
        mode: SpotMode::Heal,
        target: Point { x: 10_000, y: 10_000 },
        source: Point { x: 20_000, y: 10_000 },
        radius: 200,
        feather: 25,
        opacity: 100,
    }
}

fn panel(env: &MainEnv, shell: &ShellSnapshot) -> (PanelSnapshot, Built) {
    let snapshot = panels::read(PanelKind::Retouch, &env.vm, shell);
    let mut builder = PanelBuilder::new(PanelKind::Retouch.owner(), AREA, "en");
    panels::build(&snapshot, &mut builder);
    (snapshot, builder.finish(false))
}

fn item_text(item: &SceneItem) -> Option<&str> {
    match &item.kind {
        ItemKind::Button { text, .. } | ItemKind::Primary { text } => Some(text),
        _ => None,
    }
}

/// The button `label` of the Retouch panel: whether it is enabled, and `None` without it.
fn enabled(env: &MainEnv, label: &str) -> Option<bool> {
    panel(env, &ShellSnapshot::default())
        .1
        .items
        .iter()
        .find(|item| item_text(item) == Some(label))
        .map(|item| item.enabled)
}

fn press_in(env: &mut MainEnv, shell: &ShellSnapshot, label: &str) {
    let (snapshot, built) = panel(env, shell);
    let item = built
        .items
        .iter()
        .find(|item| item_text(item) == Some(label))
        .unwrap_or_else(|| panic!("no button {label}"));
    let outcome = Outcome::Click {
        id: item.id,
        at: PointD {
            x: item.rect.x + item.rect.width / 2.0,
            y: item.rect.y + item.rect.height / 2.0,
        },
        ctrl: false,
        shift: false,
    };
    let action = panels::action(&outcome, Some(item.rect), &snapshot).expect("an action");
    panels::apply(&mut env.vm, &action);
    settle(env);
}

fn press(env: &mut MainEnv, label: &str) {
    press_in(env, &ShellSnapshot::default(), label);
}

fn says(env: &MainEnv, text: WorkspaceText) -> bool {
    let text = workspace_texts::text_for("en", text);
    panel(env, &ShellSnapshot::default())
        .1
        .tips
        .iter()
        .any(|(_, tip)| *tip == text)
}

#[test]
fn a_search_changes_nothing_and_a_heal_is_one_step() {
    let (mut env, fakes) = spotting(EditRecipe::default());

    press(&mut env, "Find blemishes");

    assert_eq!(chosen(&env), [true, true, false]);
    assert_eq!(states(&env), 0);
    assert_eq!(fakes.saves.load(Ordering::SeqCst), 0);
    assert_eq!(env.vm.edit_recipe(), Some(EditRecipe::default()));
    assert_eq!(lock(&fakes.searches)[0].0.sensitivity, 40);
    assert!(says(&env, WorkspaceText::BlemishCheckRings));
    assert!(says(&env, WorkspaceText::BlemishMoles));

    press(&mut env, "Heal 2");

    let spots = env.vm.spots();
    assert_eq!(spots.len(), 2);
    assert_eq!(
        spots[0],
        Spot {
            mode: SpotMode::Heal,
            target: Point { x: 20_000, y: 30_000 },
            source: Point { x: 30_000, y: 30_000 },
            radius: 400,
            feather: 50,
            opacity: 100,
        }
    );
    // Also the one that was not chosen may not be copied from.
    assert_eq!(*lock(&fakes.avoided), [3]);
    assert_eq!(env.vm.blemish_view(), BlemishView::Idle);
    // The start and the heal.
    assert_eq!(states(&env), 2);

    env.vm.edit_undo();
    settle(&mut env);
    assert!(env.vm.spots().is_empty());
}

#[test]
fn a_click_inside_a_proposal_flips_it_and_elsewhere_places_a_spot() {
    let (mut env, _) = spotting(with_spots(vec![old_spot()]));
    found(&mut env);
    let frame = overlay_frame(&env).expect("a frame");
    // Two rings of 24 pieces and the cross of the mole; the spot that is there is hidden, and so are its handles.
    assert_eq!(frame.lines.len(), 2 * 24 + 2);
    assert!(frame.handles.is_empty());
    assert_eq!(env.vm.selected_spot(), None);

    click(&mut env, 0.2, 0.3);
    assert_eq!(chosen(&env), [false, true, false]);
    click(&mut env, 0.6, 0.3);
    assert_eq!(chosen(&env), [false, true, true]);
    assert!(!says(&env, WorkspaceText::BlemishMoles));
    click(&mut env, 0.2, 0.3);
    assert_eq!(chosen(&env), [true, true, true]);
    assert_eq!(env.vm.spots().len(), 1);

    click(&mut env, 0.8, 0.8);
    assert_eq!(env.vm.spots().len(), 2);
    assert_eq!(env.vm.blemish_proposals().len(), 3);
}

#[test]
fn choose_none_disables_the_heal_and_discard_ends_the_proposals() {
    let (mut env, _) = spotting(EditRecipe::default());
    found(&mut env);

    press(&mut env, "Choose none");
    assert_eq!(chosen(&env), [false, false, false]);
    assert_eq!(enabled(&env, "Heal 0"), Some(false));
    heal(&mut env);
    assert_eq!(env.runner.count_of(HEAL), 0);

    press(&mut env, "Choose all");
    assert_eq!(chosen(&env), [true, true, false]);
    assert_eq!(enabled(&env, "Heal 2"), Some(true));
    assert!(says(&env, WorkspaceText::BlemishMoles));

    press(&mut env, "Discard");
    assert_eq!(env.vm.blemish_view(), BlemishView::Idle);
    assert!(env.vm.blemish_proposals().is_empty());
    assert!(env.vm.is_spotting());
    assert_eq!(states(&env), 0);
}

#[test]
fn choose_all_takes_the_possible_moles_when_there_is_nothing_else() {
    let (mut env, fakes) = spotting(EditRecipe::default());
    *lock(&fakes.found) = vec![blemish(60_000, 30_000, true)];
    found(&mut env);

    press(&mut env, "Choose all");

    assert_eq!(chosen(&env), [true]);
}

#[test]
fn a_place_clicked_while_the_search_ran_is_not_proposed() {
    let (mut env, _) = spotting(EditRecipe::default());
    find(&mut env);
    let (photo, epoch) = target(&env);
    env.vm.place_spot(&photo, epoch, PointD { x: 0.2, y: 0.3 });

    // The search answers before the source of that spot.
    hold(&mut env, SPOT);
    assert!(env.vm.spots().is_empty());
    assert_eq!(chosen(&env), [true, false]);

    settle(&mut env);
    assert_eq!(env.vm.spots().len(), 1);
}

#[test]
fn a_search_that_ends_during_a_drag_leaves_the_release_to_end_it() {
    let (mut env, _) = spotting(with_spots(vec![old_spot()]));
    click(&mut env, 0.1, 0.1);
    find(&mut env);
    hold(&mut env, SEARCH);
    let snapshot = overlay_snapshot(&env);
    let PanelSnapshot::MaskOverlay(overlay) = &snapshot else {
        panic!("the overlay");
    };
    let handles = &overlay.frame.as_ref().expect("a frame").handles;
    let at = handles
        .iter()
        .position(|(handle, _)| *handle == MaskHandle::SpotTarget)
        .expect("the target handle");
    // The photo comes first.
    let item = overlay_items(&snapshot).swap_remove(at + 1);
    let from = PointD {
        x: item.rect.x + item.rect.width / 2.0,
        y: item.rect.y + item.rect.height / 2.0,
    };
    let to = PointD {
        x: from.x + 30.0,
        y: from.y,
    };
    let drag = Outcome::Drag {
        id: item.id,
        from,
        at: to,
    };
    let action = panels::action(&drag, Some(item.rect), &snapshot).expect("a drag");
    panels::apply(&mut env.vm, &action);

    env.runner.run_all();
    env.pump();
    assert_eq!(env.vm.blemish_proposals().len(), 3);
    let at_result = env.vm.spots()[0].target;

    let later = PointD {
        x: from.x + 60.0,
        y: from.y,
    };
    let drag = Outcome::Drag {
        id: item.id,
        from,
        at: later,
    };
    let action = panels::action(&drag, Some(item.rect), &overlay_snapshot(&env)).expect("a drag");
    panels::apply(&mut env.vm, &action);
    let moved = env.vm.spots()[0].target;
    assert!(moved.x > at_result.x);

    let release = Outcome::DragEnd { id: item.id, at: later };
    let action = panels::action(&release, None, &overlay_snapshot(&env)).expect("the press still counts");
    panels::apply(&mut env.vm, &action);
    settle(&mut env);
    assert_eq!(env.vm.spots()[0].target, moved);
    assert_eq!(env.vm.selected_spot(), None);
    // The start and the drag.
    assert_eq!(states(&env), 2);
}

#[test]
fn a_search_that_ends_during_a_slider_drag_keeps_the_held_spot() {
    let (mut env, _) = spotting(with_spots(vec![old_spot()]));
    click(&mut env, 0.1, 0.1);
    find(&mut env);
    hold(&mut env, SEARCH);
    let (snapshot, built) = panel(&env, &ShellSnapshot::default());
    // Size is the first slider.
    let size = built
        .items
        .into_iter()
        .find(|item| matches!(item.kind, ItemKind::Slider { .. }))
        .expect("the size slider");
    let from = PointD {
        x: size.rect.x,
        y: size.rect.y,
    };
    let drag = |at| Outcome::Drag { id: size.id, from, at };
    let action = panels::action(&drag(from), Some(size.rect), &snapshot).expect("a drag");
    panels::apply(&mut env.vm, &action);

    env.runner.run_all();
    env.pump();
    assert_eq!(env.vm.blemish_proposals().len(), 3);

    let right = PointD {
        x: size.rect.right(),
        y: size.rect.y,
    };
    let (snapshot, _) = panel(&env, &ShellSnapshot::default());
    let action = panels::action(&drag(right), Some(size.rect), &snapshot).expect("a drag");
    panels::apply(&mut env.vm, &action);
    assert_eq!(env.vm.spots()[0].radius, SPOT_RADIUS_MAX);

    let release = Outcome::DragEnd { id: size.id, at: right };
    let (snapshot, _) = panel(&env, &ShellSnapshot::default());
    let action = panels::action(&release, Some(size.rect), &snapshot).expect("the release");
    panels::apply(&mut env.vm, &action);
    settle(&mut env);
    assert_eq!(env.vm.spots()[0].radius, SPOT_RADIUS_MAX);
    // The start and the drag.
    assert_eq!(states(&env), 2);
}

#[test]
fn a_heal_takes_the_strongest_up_to_the_limit_and_says_what_it_left_out() {
    let (mut env, fakes) = spotting(with_spots(vec![old_spot(); MAX_SPOTS - 2]));
    // The first has no source.
    *lock(&fakes.found) = std::iter::once(blemish(20_000, 90_000, false))
        .chain((3..7).map(|at| blemish(at * 10_000, 30_000, false)))
        .collect();
    found(&mut env);

    heal(&mut env);
    env.runner.run_all();
    env.pump();

    assert_eq!(env.vm.status_text(), workspace_texts::blemish_left_out("en", 1, 2));
    settle(&mut env);
    let spots = env.vm.spots();
    assert_eq!(spots.len(), MAX_SPOTS);
    assert_eq!(spots[MAX_SPOTS - 2].target, Point { x: 30_000, y: 30_000 });
    assert_eq!(spots[MAX_SPOTS - 1].target, Point { x: 40_000, y: 30_000 });
}

#[test]
fn a_search_that_finds_nothing_says_so() {
    let (mut env, fakes) = spotting(EditRecipe::default());
    lock(&fakes.found).clear();

    find(&mut env);
    env.runner.run_all();
    env.pump();

    assert_eq!(
        env.vm.status_text(),
        workspace_texts::text_for("en", WorkspaceText::BlemishNone)
    );
    assert_eq!(env.vm.blemish_view(), BlemishView::Idle);
}

#[test]
fn an_answer_that_comes_too_late_is_dropped() {
    let (mut env, _) = spotting(EditRecipe::default());
    let nothing = |env: &MainEnv| {
        assert_eq!(env.vm.blemish_view(), BlemishView::Idle);
        assert!(env.vm.blemish_proposals().is_empty());
    };

    find(&mut env);
    hold(&mut env, SEARCH);
    assert_eq!(env.vm.blemish_view(), BlemishView::Searching);
    press_cancel(&mut env);
    nothing(&env);
    settle(&mut env);
    nothing(&env);

    find(&mut env);
    hold(&mut env, SEARCH);
    env.vm.close_masks();
    settle(&mut env);
    let (photo, epoch) = target(&env);
    env.vm.toggle_spot_tool(&photo, epoch);
    settle(&mut env);
    nothing(&env);

    // The undo of a step before.
    click(&mut env, 0.8, 0.8);
    find(&mut env);
    hold(&mut env, SEARCH);
    env.vm.edit_undo();
    settle(&mut env);
    nothing(&env);

    find(&mut env);
    hold(&mut env, SEARCH);
    env.vm.next();
    settle(&mut env);
    env.vm.previous();
    settle(&mut env);
    nothing(&env);
}

fn press_cancel(env: &mut MainEnv) {
    let (photo, epoch) = target(env);
    env.vm.cancel_blemishes(&photo, epoch);
}

#[test]
fn a_canceled_heal_gives_the_proposals_back_and_a_closed_tool_adds_nothing() {
    let (mut env, _) = spotting(EditRecipe::default());
    found(&mut env);

    heal(&mut env);
    hold(&mut env, HEAL);
    assert_eq!(env.vm.blemish_view(), BlemishView::Healing);
    press_cancel(&mut env);
    settle(&mut env);
    assert!(env.vm.spots().is_empty());
    assert_eq!(chosen(&env), [true, true, false]);

    heal(&mut env);
    hold(&mut env, HEAL);
    env.vm.close_masks();
    settle(&mut env);
    assert!(env.vm.spots().is_empty());
    assert_eq!(states(&env), 0);
}

#[test]
fn a_turn_ends_the_proposals() {
    let (mut env, _) = spotting(EditRecipe::default());
    found(&mut env);

    let (photo, epoch) = target(&env);
    env.vm.edit_turn(&photo, epoch, 1);
    settle(&mut env);

    assert!(env.vm.blemish_proposals().is_empty());
}

#[test]
fn a_second_search_replaces_the_first() {
    let (mut env, fakes) = spotting(EditRecipe::default());
    find(&mut env);
    hold(&mut env, SEARCH);
    find(&mut env);
    settle(&mut env);
    let canceled: Vec<bool> = lock(&fakes.searches).iter().map(|search| search.1).collect();
    assert_eq!(canceled, [true, false]);
    assert_eq!(env.vm.blemish_proposals().len(), 3);

    click(&mut env, 0.2, 0.3);
    *lock(&fakes.found) = vec![blemish(50_000, 50_000, false)];
    found(&mut env);
    assert_eq!(chosen(&env), [true]);
}

#[test]
fn a_search_leaves_out_the_spots_there_and_needs_the_open_tool() {
    let (mut env, fakes) = spotting(with_spots(vec![old_spot()]));
    assert_eq!(env.vm.blemish_sensitivity(), 40);
    found(&mut env);
    let spot = old_spot();
    let disc = (
        SpotPoint {
            x: spot.target.x,
            y: spot.target.y,
        },
        spot.radius,
    );
    assert_eq!(lock(&fakes.searches)[0].0.avoid, [disc]);

    env.vm.close_masks();
    found(&mut env);
    assert_eq!(lock(&fakes.searches).len(), 1, "the tool is closed");
}

#[test]
fn the_end_of_a_drag_of_the_sensitivity_searches_again() {
    let (mut env, fakes) = spotting(EditRecipe::default());
    found(&mut env);
    let (photo, epoch) = target(&env);

    env.vm.set_blemish_sensitivity(&photo, epoch, 70, None);
    settle(&mut env);
    assert_eq!(lock(&fakes.searches).len(), 1);

    env.vm
        .set_blemish_sensitivity(&photo, epoch, 70, Some(VisiblePart::default()));
    settle(&mut env);
    let asked: Vec<u8> = lock(&fakes.searches)
        .iter()
        .map(|search| search.0.sensitivity)
        .collect();
    assert_eq!(asked, [40, 70]);
    assert_eq!(states(&env), 0);
}

fn near(point: SpotPoint, x: i32, y: i32) -> bool {
    (point.x - x).abs() <= 1 && (point.y - y).abs() <= 1
}

/// A photo of 600 x 400 DIP at twice the size of its viewport twice over: the second quarter of each side is on screen.
fn zoomed() -> ShellSnapshot {
    ShellSnapshot {
        photo: RectD {
            x: -600.0,
            y: -400.0,
            width: 2400.0,
            height: 1600.0,
        },
        viewport_extent: SizeD {
            width: 600.0,
            height: 400.0,
        },
        ..ShellSnapshot::default()
    }
}

#[test]
fn a_search_looks_at_the_part_on_screen() {
    let (mut env, fakes) = spotting(EditRecipe::default());
    let fitted = ShellSnapshot {
        photo: RectD {
            x: 50.0,
            y: 50.0,
            width: 600.0,
            height: 400.0,
        },
        viewport_extent: SizeD {
            width: 700.0,
            height: 500.0,
        },
        ..ShellSnapshot::default()
    };

    press_in(&mut env, &fitted, "Find blemishes");
    press(&mut env, "Discard");
    press_in(&mut env, &zoomed(), "Find blemishes");

    let searches = lock(&fakes.searches);
    let (whole, part) = (searches[0].0.area, searches[1].0.area);
    assert!(near(whole.0, 0, 0) && near(whole.1, 100_000, 100_000), "{whole:?}");
    assert!(near(part.0, 25_000, 25_000) && near(part.1, 50_000, 50_000), "{part:?}");
}

#[test]
fn the_part_on_screen_of_a_cropped_and_turned_photo_is_searched() {
    let recipe = EditRecipe {
        geometry: Geometry {
            turns: 1,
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
    let (mut env, fakes) = spotting(recipe);

    press_in(&mut env, &zoomed(), "Find blemishes");

    let area = lock(&fakes.searches)[0].0.area;
    let (width, height) = look.size(SIZE.0, SIZE.1);
    let shown = |point: SpotPoint| {
        let pixel = |value: i32, side: i32| f64::from(value) * f64::from(side) / 100_000.0 - 0.5;
        let (x, y) = look.shown_point(pixel(point.x, SIZE.0), pixel(point.y, SIZE.1), SIZE.0, SIZE.1);
        ((x + 0.5) / f64::from(width), (y + 0.5) / f64::from(height))
    };
    let (one, other) = (shown(area.0), shown(area.1));
    for (low, high) in [
        (one.0.min(other.0), one.0.max(other.0)),
        (one.1.min(other.1), one.1.max(other.1)),
    ] {
        assert!(
            (low - 0.25).abs() < 1e-3 && (high - 0.5).abs() < 1e-3,
            "{area:?} {one:?} {other:?}"
        );
    }
}

#[test]
fn a_place_beside_the_part_on_screen_of_a_straightened_photo_is_left_out() {
    let recipe = EditRecipe {
        geometry: Geometry {
            straighten: 1_000,
            ..Geometry::default()
        },
        ..EditRecipe::default()
    };
    let (mut env, fakes) = spotting(recipe);
    lock(&fakes.found).clear();
    let (photo, epoch) = target(&env);
    let visible = VisiblePart::of(zoomed().photo, zoomed().viewport_extent);
    env.vm.find_blemishes(&photo, epoch, visible);
    settle(&mut env);
    let (low, high) = lock(&fakes.searches)[0].0.area;

    // A corner of the box around the turned part is not in the part; its middle is.
    let middle = ((low.x + high.x) / 2, (low.y + high.y) / 2);
    *lock(&fakes.found) = vec![
        blemish(low.x + 500, low.y + 500, false),
        blemish(middle.0, middle.1, false),
    ];
    env.vm.find_blemishes(&photo, epoch, visible);
    settle(&mut env);

    let centres: Vec<Point> = env.vm.blemish_proposals().iter().map(|place| place.center).collect();
    assert_eq!(
        centres,
        [Point {
            x: middle.0,
            y: middle.1
        }]
    );
}

#[test]
fn the_classic_layout_never_starts_a_search() {
    let (mut env, fakes) = spotting(EditRecipe::default());
    let (photo, epoch) = target(&env);
    env.vm.switch_layout();
    settle(&mut env);

    env.vm.find_blemishes(&photo, epoch, VisiblePart::default());

    assert_eq!(env.runner.count_of(SEARCH), 0);
    settle(&mut env);
    assert!(lock(&fakes.searches).is_empty());
}

/// The size of the synthetic photo.
const SKIN: (i32, i32) = (600, 450);
const RED_DOT: (i32, i32) = (200, 225);
const MOLE_DOT: (i32, i32) = (400, 225);

/// Light skin that grows lighter to the right, with seeded grain, a red dot and a dark one: the picture of the finder's
/// own tests.
fn skin() -> PixelBuffer {
    let mut image = PixelBuffer::allocate(SKIN.0, SKIN.1, PixelLayout::Bgr32).expect("a buffer");
    let mut state = 1_u32;
    for y in 0..SKIN.1 {
        let row = image.get_row_mut(y).expect("row");
        for (x, pixel) in (0..).zip(row.chunks_exact_mut(4)) {
            state ^= state << 13;
            state ^= state >> 17;
            state ^= state << 5;
            let grain = i32::try_from(state % 13).expect("small") - 6;
            let shade = 850 + 300 * x / SKIN.0;
            let near = |(cx, cy): (i32, i32)| (x - cx).pow(2) + (y - cy).pow(2) <= 9;
            let parts = if near(RED_DOT) {
                [30, 35, 90]
            } else if near(MOLE_DOT) {
                [25, 25, 25]
            } else {
                [100; 3]
            };
            for ((to, base), part) in pixel.iter_mut().zip([170, 195, 235]).zip(parts) {
                let value = (base * shade / 1000 + grain).clamp(0, 255) * part / 100;
                *to = u8::try_from(value).expect("a byte");
            }
            pixel[3] = 255;
        }
    }
    image
}

/// Every decode gives [`skin`].
#[derive(Debug)]
pub(crate) struct Skin;

impl ImageDecoder for Skin {
    fn decode(&self, _request: &DecodeRequest) -> Result<Arc<dyn DecodedImageView>, DecodeError> {
        let pixels = skin();
        let bytes = pixels.byte_count();
        let image = DecodedImage::new(
            PlatformImage::Pixels(Arc::new(pixels)),
            SKIN.0,
            SKIN.1,
            bytes,
            DecodedImageOptions {
                downscaled: false,
                orientation: 1,
                actual_backend: DecoderBackend::Wpf,
                original_width: SKIN.0,
                original_height: SKIN.1,
                exif: None,
                is_degraded_fallback: false,
            },
        )
        .unwrap_or_else(|error| panic!("test image: {error}"));
        Ok(Arc::new(image))
    }

    fn read_info(&self, _path: &str) -> Result<ImageInfo, DecodeError> {
        Ok(ImageInfo::new(SKIN.0, SKIN.1))
    }
}

/// A preview smaller than the photo on screen; a full decode gives the whole photo.
#[derive(Debug)]
struct Previewed;

const PREVIEW: (i32, i32) = (600, 450);
const WHOLE: (i32, i32) = (1200, 900);

impl ImageDecoder for Previewed {
    fn decode(&self, request: &DecodeRequest) -> Result<Arc<dyn DecodedImageView>, DecodeError> {
        let size = if request.is_downscale_requested() {
            PREVIEW
        } else {
            WHOLE
        };
        let pixels = PixelBuffer::allocate(size.0, size.1, PixelLayout::Bgr32).expect("a buffer");
        let bytes = pixels.byte_count();
        let image = DecodedImage::new(
            PlatformImage::Pixels(Arc::new(pixels)),
            size.0,
            size.1,
            bytes,
            DecodedImageOptions {
                downscaled: size != WHOLE,
                orientation: 1,
                actual_backend: DecoderBackend::Wpf,
                original_width: WHOLE.0,
                original_height: WHOLE.1,
                exif: None,
                is_degraded_fallback: false,
            },
        )
        .unwrap_or_else(|error| panic!("test image: {error}"));
        Ok(Arc::new(image))
    }

    fn read_info(&self, _path: &str) -> Result<ImageInfo, DecodeError> {
        Ok(ImageInfo::new(WHOLE.0, WHOLE.1))
    }
}

#[test]
fn a_search_waits_for_the_full_picture() {
    let mut env = MainEnv::with_options(EnvOptions {
        decoder: Arc::new(Previewed),
        ..EnvOptions::default()
    });
    let widths = Arc::new(Mutex::new(Vec::new()));
    let seen = Arc::clone(&widths);
    let finder: BlemishFinder = Arc::new(
        move |base: &PlatformImage, _: &EditLook, _: &BlemishRequest, _: &CancelToken| {
            lock(&seen).push(base.as_pixels().map(|pixels| pixels.width()));
            Some(Vec::new())
        },
    );
    env.vm.set_blemish_finder(finder);
    open_develop(&mut env, FakeStore::default());

    find(&mut env);

    assert_eq!(env.runner.count_of(SEARCH), 0);
    assert_eq!(env.vm.blemish_view(), BlemishView::Searching);
    // The full picture was asked for: the search goes on with it, without a second click.
    settle(&mut env);
    assert_eq!(*lock(&widths), [Some(WHOLE.0)]);
    assert_eq!(env.vm.blemish_view(), BlemishView::Idle);
}

#[test]
fn a_waiting_search_can_be_cancelled() {
    let mut env = MainEnv::with_options(EnvOptions {
        decoder: Arc::new(Previewed),
        ..EnvOptions::default()
    });
    let finder: BlemishFinder = Arc::new(|_: &PlatformImage, _: &EditLook, _: &BlemishRequest, _: &CancelToken| {
        panic!("it was cancelled");
    });
    env.vm.set_blemish_finder(finder);
    open_develop(&mut env, FakeStore::default());
    find(&mut env);

    let (photo, epoch) = target(&env);
    env.vm.cancel_blemishes(&photo, epoch);
    assert_eq!(env.vm.blemish_view(), BlemishView::Idle);
    settle(&mut env);
    assert_eq!(env.vm.blemish_view(), BlemishView::Idle);
}

#[test]
fn the_real_finder_proposes_painted_dots_and_heals_the_chosen_one() {
    let mut env = MainEnv::with_options(EnvOptions {
        decoder: Arc::new(Skin),
        ..EnvOptions::default()
    });
    open_develop(&mut env, FakeStore::default());

    found(&mut env);

    // Within three pixels.
    let at = |point: Point, (x, y): (i32, i32)| {
        (point.x - (x * 1000 + 500) / 6).abs() <= 500 && (point.y - (y * 2000 + 1000) / 9).abs() <= 667
    };
    let proposals = env.vm.blemish_proposals().to_vec();
    let red = proposals
        .iter()
        .find(|place| at(place.center, RED_DOT))
        .expect("the red dot");
    let mole = proposals
        .iter()
        .find(|place| at(place.center, MOLE_DOT))
        .expect("the dark dot");
    assert!(red.chosen && !red.maybe_mole, "{red:?}");
    assert!(!mole.chosen && mole.maybe_mole, "{mole:?}");

    heal(&mut env);
    settle(&mut env);

    let spots = env.vm.spots();
    assert!(
        spots
            .iter()
            .any(|spot| at(spot.target, RED_DOT) && spot.source != spot.target),
        "{spots:?}"
    );
    // Each source is a place of its own beside its target, not a corner of the photo.
    assert!(
        spots.iter().all(|spot| (spot.source.x - spot.target.x).abs() < 20_000
            && spot.source.x > 1_000
            && spot.source.y > 1_000),
        "{spots:?}"
    );
    assert!(!spots.iter().any(|spot| at(spot.target, MOLE_DOT)), "{spots:?}");
    assert_eq!(states(&env), 2);
}

#[test]
fn the_searches_read_the_healed_picture_the_renders_keep() {
    let mut env = MainEnv::with_options(EnvOptions {
        decoder: Arc::new(Skin),
        ..EnvOptions::default()
    });
    let seen: Arc<Mutex<Vec<Arc<PixelBuffer>>>> = Arc::default();
    let healed = |base: &PlatformImage, look: &EditLook| {
        healed_base(base.as_pixels().expect("pixels"), look, &CancelToken::none())
            .expect("heal")
            .expect("a healed picture")
    };
    let record = Arc::clone(&seen);
    let finder: BlemishFinder = Arc::new(
        move |base: &PlatformImage, look: &EditLook, _: &BlemishRequest, _: &CancelToken| {
            lock(&record).push(healed(base, look));
            Some(three())
        },
    );
    env.vm.set_blemish_finder(finder);
    let record = Arc::clone(&seen);
    let sources: BlemishSources = Arc::new(
        move |base: &PlatformImage, look: &EditLook, _: &[(Point, i32)], _: &[(SpotPoint, i32)], _: &CancelToken| {
            lock(&record).push(healed(base, look));
            None
        },
    );
    env.vm.set_blemish_sources(sources);
    let store = FakeStore::default();
    lock(&store.recipes).insert(NAMES[0].to_owned(), with_spots(vec![old_spot()]));
    open_develop(&mut env, store);

    // The renderer is a fake: the cache is filled as a render fills it.
    let planes = env.vm.presenter().develop_planes();
    let base = env.vm.presenter().unedited_image().expect("a photo on screen");
    let look = EditLook::of(&env.vm.edit_recipe().expect("a recipe"));
    let kept = planes.lease().run(|| healed(&base, &look));
    assert_eq!(planes.heals(), 1);

    found(&mut env);
    heal(&mut env);
    settle(&mut env);

    let seen = lock(&seen);
    assert_eq!(seen.len(), 2);
    assert!(seen.iter().all(|picture| Arc::ptr_eq(picture, &kept)));
    assert_eq!(planes.heals(), 1);
    assert_eq!(planes.healed_reads(), 2, "both searches only read the cache");
}
