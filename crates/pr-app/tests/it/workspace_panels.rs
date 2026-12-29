//! The panel framework of the workspace (`docs/WORKSPACE-PLAN.md`, W6). Rust-only, no C# counterpart. Fake edit source,
//! temporary photos.

use crate::support;

use std::sync::Arc;
use std::time::Duration;

use pr_app::coordinators::develop::{EditAnswer, EditHandle, EditLook, EditSource, ToneRenderer};
use pr_app::coordinators::presenter::photo_info::PhotoInfo;
use pr_app::input::primitives::{PointD, PointerButton, RectD, SizeD};
use pr_app::input::review_command::ReviewCommand;
use pr_app::localization::curve_texts::{self, CurveText};
use pr_app::localization::workspace_texts::{self, WorkspaceText};
use pr_app::viewmodels::edit::{EditParam, KeyValue, LookField};
use pr_app::viewmodels::main::WorkspaceStore;
use pr_app::workspace::builder::{
    Built, CHAR_WIDTH, GAP, GROUP_FILM, GROUP_GRID, GROUP_LEFT, GROUP_RIGHT, HEADER_INDEX, LINE, PAD, PanelBuilder,
    PanelUi, ROW, Reveal,
};
use pr_app::workspace::frame::{FrameInfo, SWITCH_WIDTH};
use pr_app::workspace::interact::{Outcome, PointerEvent, PointerMachine};
use pr_app::workspace::layout::{Chrome, PANEL_WIDTH, WorkspaceModule, WorkspaceView, compute};
use pr_app::workspace::panels::{
    self, PanelAction, PanelKind, PanelSnapshot, ShellSnapshot, Slot, details, develop, edit_rows,
};
use pr_app::workspace::scene::{ItemKind, Scene, SceneItem, WidgetId};
use pr_app::workspace::snapshot::{Composed, PanelCache, add_film, compose, develop_values_visible};
use pr_app::workspace::toolbar::arrange;
use pr_core::edit::recipe::EditRecipe;
use pr_core::edit::store::Fingerprint;
use pr_core::library::json_store::StoreError;
use pr_core::settings::workspace_settings::{
    ClosedSections, LayoutChoice, PanelFlags, SECTION_NAMES, WorkspaceSettings,
};
use pr_core::sync::CancelToken;
use pr_core::time::DateTimeUtc;
use pr_imaging::decode_types::PlatformImage;
use pr_imaging::develop::RenderScale;
use pr_imaging::develop::render::LookError;
use pr_imaging::exif_summary::{ExifRational, ExifSummary};
use support::main_env::MainEnv;
use support::presenter_fakes::FormatFixture;

struct NoStore;

impl WorkspaceStore for NoStore {
    fn save(&self, _value: &WorkspaceSettings) -> std::io::Result<()> {
        Ok(())
    }
}

struct FakeEdits;

impl EditSource for FakeEdits {
    fn lookup(&self, _photo: &str) -> EditAnswer {
        EditAnswer::Unchanged
    }

    fn reset(&self) {}

    fn open(&self, _photo: &str) -> Result<EditHandle, String> {
        Ok(EditHandle {
            recipe: EditRecipe::default(),
            fingerprint: Fingerprint {
                hash: [0; 32],
                length: 1,
            },
        })
    }

    fn save(&self, _photo: &str, _handle: &EditHandle) -> Result<(), StoreError> {
        Ok(())
    }
}

/// Two photos, the first with a long name, opened in the workspace with edits connected.
fn env() -> MainEnv {
    let mut env = MainEnv::new();
    let renderer: ToneRenderer = Arc::new(|_: &PlatformImage, look: &EditLook, _: RenderScale, _: &CancelToken| {
        Ok::<_, LookError>(Some(PlatformImage::Opaque(Arc::new(look.tone))))
    });
    env.vm.set_develop(Arc::new(FakeEdits), renderer);
    env.vm
        .set_edit_delay(Arc::new(|_: Duration, cancel: &CancelToken| !cancel.is_canceled()));
    env.vm.set_workspace_store(
        Arc::new(NoStore),
        WorkspaceSettings {
            layout: LayoutChoice::Workspace,
            ..WorkspaceSettings::default()
        },
    );
    let long = format!("a{}.jpg", "very-long-name-".repeat(8));
    let (folder, _) = env.images("album", &[long.as_str(), "b.jpg"]);
    env.open(&folder);
    settle(&mut env);
    env
}

fn settle(env: &mut MainEnv) {
    env.settle();
    env.settle_until("the edit renders", |env| {
        !env.vm.presenter().is_developing() && env.vm.is_idle()
    });
}

fn size(width: f64, height: f64) -> SizeD {
    SizeD { width, height }
}

fn refreshed(env: &MainEnv, client: SizeD, dpi: f64) -> (FrameInfo, PanelCache) {
    let info = env.vm.workspace_frame_info();
    let layout = compute(client, dpi, &info.chrome);
    let mut cache = PanelCache::default();
    cache.refresh(
        &env.vm,
        &ShellSnapshot::default(),
        &panels::visible(&info.chrome, &layout),
    );
    (info, cache)
}

/// The items of the panels; the toolbar segments lie outside the columns and are not clipped.
fn panel_items(composed: &Composed) -> Vec<(SceneItem, Option<RectD>)> {
    composed
        .scene
        .items()
        .filter(|(item, _)| PanelKind::from_owner(item.id.owner).is_some_and(|kind| kind.slot() != Slot::Toolbar))
        .map(|(item, clip)| (item.clone(), clip))
        .collect()
}

fn overlap(a: RectD, b: RectD) -> bool {
    a.x < b.right() - 1e-9 && b.x < a.right() - 1e-9 && a.y < b.bottom() - 1e-9 && b.y < a.bottom() - 1e-9
}

#[test]
fn every_item_lies_inside_its_column_and_none_overlap() {
    let mut env = env();
    for module in [WorkspaceModule::Library, WorkspaceModule::Develop] {
        env.vm.show_module(module);
        settle(&mut env);
        for (width, height) in [(320.0, 240.0), (960.0, 500.0), (1024.0, 720.0), (2560.0, 1400.0)] {
            for dpi in [1.0, 1.5, 2.0] {
                for language in ["en", "vi"] {
                    let client = size(width, height);
                    let (mut info, cache) = refreshed(&env, client, dpi);
                    info.language = language.to_owned();
                    let composed = compose(&info, &cache, &mut PanelUi::default(), client, dpi, None);
                    let layout = compute(client, dpi, &info.chrome);
                    let items = panel_items(&composed);
                    assert_eq!(items.is_empty(), layout.left.is_none() && layout.right.is_none());
                    // The pinned strip is not clipped: nothing scrolls it.
                    let shown: Vec<RectD> = items
                        .iter()
                        .map(|(item, clip)| {
                            let pinned = PanelKind::from_owner(item.id.owner) == Some(PanelKind::ToolStrip);
                            let Some(clip) = clip else {
                                assert!(pinned, "panel items are clipped: {item:?}");
                                return item.rect;
                            };
                            let top = item.rect.y.max(clip.y);
                            RectD {
                                y: top,
                                height: (item.rect.bottom().min(clip.bottom()) - top).max(0.0),
                                ..item.rect
                            }
                        })
                        .collect();
                    for (at, (item, _)) in items.iter().enumerate() {
                        let inside = [layout.left, layout.right]
                            .into_iter()
                            .flatten()
                            .any(|column| item.rect.x >= column.x - 1e-9 && item.rect.right() <= column.right() + 1e-9);
                        assert!(inside, "{width}x{height} {module:?}: {item:?}");
                        assert!(
                            shown[at].height == 0.0 || !overlap(shown[at], layout.image_area),
                            "{item:?}"
                        );
                        for (other_at, (other, _)) in items.iter().enumerate().skip(at + 1) {
                            let pinned = |item: &SceneItem| item.id.owner == PanelKind::ToolStrip.owner();
                            // Scrolled content runs under the strip; everything else must not overlap out of view
                            // either.
                            let apart = if pinned(item) == pinned(other) {
                                !overlap(item.rect, other.rect)
                            } else {
                                shown[at].height == 0.0
                                    || shown[other_at].height == 0.0
                                    || !overlap(shown[at], shown[other_at])
                            };
                            assert!(apart, "{item:?} and {other:?}");
                        }
                    }
                }
            }
        }
    }
}

fn built(env: &MainEnv, kind: PanelKind, collapsed: bool) -> Built {
    let snapshot = panels::read(kind, &env.vm, &ShellSnapshot::default());
    let area = RectD {
        x: 0.0,
        y: 0.0,
        width: 250.0,
        height: 600.0,
    };
    let mut builder = PanelBuilder::new(kind.owner(), area, "en");
    panels::build(&snapshot, &mut builder);
    builder.finish(collapsed)
}

#[test]
fn a_stub_panel_has_no_items_and_no_header() {
    let env = env();
    for &kind in panels::ALL {
        if matches!(
            kind,
            PanelKind::Details | PanelKind::Develop | PanelKind::Navigator | PanelKind::ToolZoom
        ) {
            continue;
        }
        let built = built(&env, kind, false);
        assert!(built.items.is_empty(), "{kind:?}");
        assert_eq!(built.height, 0.0, "{kind:?}");
    }
}

#[test]
fn a_collapsed_section_keeps_only_its_header() {
    let env = env();
    let open = built(&env, PanelKind::Details, false);
    let closed = built(&env, PanelKind::Details, true);

    assert!(open.items.len() > 1);
    assert_eq!(closed.items.len(), 1);
    assert_eq!(closed.items[0].id.index, HEADER_INDEX);
    assert!(matches!(closed.items[0].kind, ItemKind::Header { open: false, .. }));
    assert!(closed.height < open.height);
    // The header keeps its hover text.
    assert_eq!(closed.tips, [(closed.items[0].id, panels::header_tip("en").to_owned())]);
}

#[test]
fn a_long_text_is_wrapped_into_at_most_three_rows_with_the_whole_on_hover() {
    // 100 DIP of panel leave 84 for a row: 14 characters.
    let area = RectD {
        x: 0.0,
        y: 0.0,
        width: 100.0,
        height: 600.0,
    };
    let built = |text: &str| {
        let mut builder = PanelBuilder::new(1, area, "en");
        builder.wrapped_label([0, 1, 2], text);
        builder.finish(false)
    };
    let rows = |text: &str| -> Vec<String> {
        let items = built(text).items;
        let texts = items.into_iter().filter_map(|item| match item.kind {
            ItemKind::Label { text } => Some(text),
            _ => None,
        });
        texts.collect()
    };

    assert_eq!(rows("short text"), ["short text"]);
    assert_eq!(rows("one two three four five"), ["one two three", "four five"]);
    let long = "one two three four five six seven eight nine ten";
    assert_eq!(rows(long), ["one two three", "four five six", "seven eight nine ten"]);
    let tips = built(long).tips;
    assert_eq!(tips.len(), 3);
    assert!(tips.iter().all(|(_, tip)| tip == long));
}

#[test]
fn the_lines_of_a_wrapped_text_touch_and_one_gap_follows_them() {
    let area = RectD {
        x: 0.0,
        y: 0.0,
        width: 100.0,
        height: 600.0,
    };
    let tops = |text: &str| -> Vec<(f64, f64)> {
        let mut builder = PanelBuilder::new(1, area, "en");
        builder.wrapped_label([0, 1, 2], text);
        builder.label(3, "next".to_owned());
        let items = builder.finish(false).items;
        items.iter().map(|item| (item.rect.y, item.rect.height)).collect()
    };

    assert_eq!(
        tops("one two three four five six seven eight nine ten"),
        [(0.0, LINE), (LINE, LINE), (2.0 * LINE, LINE), (3.0 * LINE + GAP, ROW)]
    );
    assert_eq!(tops("short text"), [(0.0, LINE), (LINE + GAP, ROW)]);
    assert_eq!(LINE, 16.0);
}

#[test]
fn the_hint_of_the_curve_takes_one_row() {
    // The buttons under it must not move when a point is selected.
    for language in ["en", "vi"] {
        let hint = curve_texts::text_for(language, CurveText::Hint);
        let needed = f64::from(u32::try_from(hint.chars().count()).expect("short")) * CHAR_WIDTH;
        assert!(needed <= PANEL_WIDTH - 2.0 * PAD, "{hint}");
    }
}

#[test]
fn a_scroll_offset_stays_inside_the_content() {
    let mut ui = PanelUi::default();
    ui.set_extent(GROUP_RIGHT, 500.0, 200.0);

    assert!(!ui.scroll_by(GROUP_RIGHT, -10.0));
    assert!(ui.scroll_by(GROUP_RIGHT, 1000.0));
    assert_eq!(ui.scroll(GROUP_RIGHT), 300.0);
    assert_eq!(ui.set_extent(GROUP_RIGHT, 250.0, 200.0), 50.0);
    assert_eq!(ui.set_extent(GROUP_RIGHT, 100.0, 200.0), 0.0);
    assert_eq!(ui.set_extent(GROUP_RIGHT, f64::NAN, 200.0), 0.0);
}

#[test]
fn a_scroll_offset_survives_content_that_is_empty_for_a_moment() {
    let mut ui = PanelUi::default();
    ui.set_extent(GROUP_RIGHT, 266.0, 224.0);
    assert!(ui.scroll_by(GROUP_RIGHT, 40.0));

    assert_eq!(ui.set_extent(GROUP_RIGHT, 0.0, 224.0), 0.0);
    assert!(!ui.scroll_by(GROUP_RIGHT, 48.0), "nothing to scroll");

    assert_eq!(ui.set_extent(GROUP_RIGHT, 266.0, 224.0), 40.0);
}

/// The text and the slider of the chosen parameter are wholly inside their clip.
pub(crate) fn chosen_row_on_screen(info: &FrameInfo, scene: &Scene) -> bool {
    const SLACK: f64 = 1e-9;
    // As in `edit_rows` and `look_rows`: the low 8 bits of an id are the code; a parameter's text has 64 above its
    // slider, a look slider is 160 and its text 192 plus its place.
    let (owner, codes) = match info.edit_param {
        Some(KeyValue::Param(param)) => {
            let code = (0_u32..)
                .zip(EditParam::ALL)
                .find_map(|(code, other)| (other == param).then_some(code))
                .expect("a parameter");
            (edit_rows::panel_of(param).owner(), [code, 64 + code])
        }
        Some(KeyValue::Look(field)) => {
            let at = (0_u32..)
                .zip(LookField::ALL)
                .find_map(|(at, other)| (other == field).then_some(at))
                .expect("a slider");
            (field.panel().owner(), [160 + at, 192 + at])
        }
        None => return false,
    };
    let mut rows = scene
        .items()
        .filter(|(item, _)| {
            item.id.owner == owner && item.id.index != HEADER_INDEX && codes.contains(&(item.id.index & 0xFF))
        })
        .peekable();
    rows.peek().is_some()
        && rows.all(|(item, clip)| {
            clip.is_none_or(|clip| {
                item.rect.x >= clip.x - SLACK
                    && item.rect.y >= clip.y - SLACK
                    && item.rect.right() <= clip.right() + SLACK
                    && item.rect.bottom() <= clip.bottom() + SLACK
            })
        })
}

fn row_on_screen(env: &MainEnv, client: SizeD, ui: &mut PanelUi) -> bool {
    let (info, cache) = refreshed(env, client, 1.0);
    chosen_row_on_screen(&info, &compose(&info, &cache, ui, client, 1.0, None).scene)
}

fn values_visible(env: &MainEnv, client: SizeD) -> bool {
    let info = env.vm.workspace_frame_info();
    develop_values_visible(&info, &compute(client, 1.0, &info.chrome))
}

#[test]
fn the_overlay_stays_off_the_photo_while_develop_shows_its_right_column() {
    let mut env = env();
    env.vm.show_module(WorkspaceModule::Develop);
    settle(&mut env);

    // Whether the chosen row is folded or scrolled away makes no difference.
    assert!(values_visible(&env, size(1024.0, 720.0)));
    assert!(values_visible(&env, size(800.0, 240.0)));
    // A window too small for the column.
    assert!(!values_visible(&env, size(600.0, 720.0)));

    // The overlay would cover the crop frame, the mask handles or the photo to pick from.
    for tool in 0..3 {
        let mut info = env.vm.workspace_frame_info();
        info.cropping = tool == 0;
        info.masking = tool == 1;
        info.picking = tool == 2;
        let client = size(600.0, 720.0);
        assert!(
            develop_values_visible(&info, &compute(client, 1.0, &info.chrome)),
            "{tool}"
        );
    }

    env.vm.show_module(WorkspaceModule::Library);
    settle(&mut env);
    assert!(!values_visible(&env, size(1024.0, 720.0)), "Library has no value rows");
}

#[test]
fn the_overlay_names_the_value_while_the_status_line_reads_before() {
    let mut env = env();
    env.vm.show_module(WorkspaceModule::Develop);
    settle(&mut env);
    let client = size(1024.0, 720.0);

    env.vm.set_before_after(true);
    settle(&mut env);
    env.vm.edit_select(1);
    assert!(env.vm.is_before_shown());
    assert!(!values_visible(&env, client));

    env.vm.set_before_after(false);
    settle(&mut env);
    assert!(values_visible(&env, client));
}

#[test]
fn the_column_brings_the_chosen_row_into_view_once() {
    let mut env = env();
    env.vm.show_module(WorkspaceModule::Develop);
    settle(&mut env);

    assert!(row_on_screen(&env, size(1024.0, 720.0), &mut PanelUi::default()));

    let mut collapsed = PanelUi::default();
    collapsed.toggle(PanelKind::Develop);
    assert!(!row_on_screen(&env, size(1024.0, 720.0), &mut collapsed));

    // A low window: the column scrolls to the chosen row once, and the user can scroll away from it.
    let low = size(800.0, 240.0);
    let mut ui = PanelUi::default();
    assert!(row_on_screen(&env, low, &mut ui));
    assert!(ui.scroll_by(GROUP_RIGHT, 1000.0));
    assert!(!row_on_screen(&env, low, &mut ui));
    env.vm.edit_select(1);
    assert!(row_on_screen(&env, low, &mut ui), "another row is chosen");
}

/// The text and the slider of `param` in the right column, each with the clip of the column.
fn chosen_row(env: &MainEnv, client: SizeD, ui: &mut PanelUi, param: EditParam) -> [(SceneItem, RectD); 2] {
    let (info, cache) = refreshed(env, client, 1.0);
    let composed = compose(&info, &cache, ui, client, 1.0, None);
    let code = (0_u32..)
        .zip(EditParam::ALL)
        .find_map(|(code, other)| (other == param).then_some(code))
        .expect("a parameter");
    // As in `edit_rows`: the low 8 bits of an id are the code, and a text has 64 above its slider.
    [64 + code, code].map(|code| {
        panel_items(&composed)
            .into_iter()
            .find(|(item, _)| item.id.owner == edit_rows::panel_of(param).owner() && item.id.index & 0xFF == code)
            .map(|(item, clip)| (item, clip.expect("a clip")))
            .expect("the row")
    })
}

#[test]
fn a_value_chosen_with_the_pointer_does_not_scroll_the_column() {
    let mut env = env();
    env.vm.show_module(WorkspaceModule::Develop);
    settle(&mut env);
    let low = size(800.0, 240.0);
    let mut ui = PanelUi::default();

    // The text of a row that is not chosen is cut off; its slider can still be pressed.
    let [label, _] = chosen_row(&env, low, &mut ui, EditParam::Temperature);
    assert!(ui.scroll_by(GROUP_RIGHT, label.0.rect.y - label.1.y + 10.0));
    let scrolled = ui.scroll(GROUP_RIGHT);
    let [_, (slider, _)] = chosen_row(&env, low, &mut ui, EditParam::Temperature);
    let at = PointD {
        x: slider.rect.x + slider.rect.width * 0.75,
        y: slider.rect.y + slider.rect.height / 2.0,
    };

    let mut machine = PointerMachine::default();
    let down = |clicks| PointerEvent::Down {
        button: PointerButton::Left,
        clicks,
        ctrl: false,
        shift: false,
    };
    let (info, cache) = refreshed(&env, low, 1.0);
    let scene = compose(&info, &cache, &mut ui, low, 1.0, None).scene;
    machine.handle(&scene, down(1), at);
    let click = machine.handle(&scene, PointerEvent::Up, at);
    let snapshot = cache.get(PanelKind::Develop).expect("the panel");
    let Some(PanelAction::Develop(action)) = panels::action(&click, Some(slider.rect), snapshot) else {
        panic!("no action for {click:?}");
    };
    develop::apply(&mut env.vm, &action);
    develop::keep_scroll(&mut ui, &env.vm, &action);
    assert_eq!(env.vm.edit_param(), Some(EditParam::Temperature));

    // The window can compose before its panels are read again: the new frame info with the old snapshots.
    compose(&env.vm.workspace_frame_info(), &cache, &mut ui, low, 1.0, None);
    assert_eq!(ui.scroll(GROUP_RIGHT), scrolled, "the old choice is not brought back");

    let (info, cache) = refreshed(&env, low, 1.0);
    let scene = compose(&info, &cache, &mut ui, low, 1.0, None).scene;
    assert_eq!(ui.scroll(GROUP_RIGHT), scrolled);
    assert_eq!(
        machine.handle(&scene, down(2), at),
        Outcome::DoubleClick(slider.id),
        "the second click finds the same slider"
    );

    // The crop button chooses a row far from the pointer: the column goes to it.
    let crop = develop::Action {
        command: develop::Command::Crop,
        ..action
    };
    develop::apply(&mut env.vm, &crop);
    develop::keep_scroll(&mut ui, &env.vm, &crop);
    settle(&mut env);
    assert_eq!(env.vm.edit_param(), Some(EditParam::CropSize));
    let [_, (slider, clip)] = chosen_row(&env, low, &mut ui, EditParam::CropSize);
    assert!(slider.rect.y >= clip.y && slider.rect.bottom() <= clip.bottom());
}

#[test]
fn a_click_that_cuts_the_history_leaves_the_column_under_the_pointer() {
    let mut env = env();
    env.vm.show_module(WorkspaceModule::Develop);
    settle(&mut env);
    for _ in 0..8 {
        env.vm.edit_adjust(1, false);
    }
    // Back to an old state: the states after it stay listed until the next change.
    let (states, _) = env.vm.edit_history().expect("steps");
    let (count, old) = (states.len(), states[1].clone());
    let photo = env.vm.edit_photo().expect("edit mode").to_owned();
    let folder = env.vm.workspace_revisions().folder;
    env.vm.edit_jump(&photo, folder, 1, old);
    settle(&mut env);

    // High enough for the slider to be on screen with the column at its end.
    let window = size(1024.0, 1120.0);
    let mut ui = PanelUi::default();
    chosen_row(&env, window, &mut ui, EditParam::Straighten);
    assert!(ui.scroll_by(GROUP_RIGHT, 10_000.0));
    let scrolled = ui.scroll(GROUP_RIGHT);
    let [_, (slider, clip)] = chosen_row(&env, window, &mut ui, EditParam::Straighten);
    assert!(slider.rect.y >= clip.y && slider.rect.bottom() <= clip.bottom());
    let at = PointD {
        x: slider.rect.x + slider.rect.width * 0.75,
        y: slider.rect.y + slider.rect.height / 2.0,
    };
    let mut machine = PointerMachine::default();
    let down = |clicks| PointerEvent::Down {
        button: PointerButton::Left,
        clicks,
        ctrl: false,
        shift: false,
    };
    let (info, cache) = refreshed(&env, window, 1.0);
    let scene = compose(&info, &cache, &mut ui, window, 1.0, None).scene;
    machine.handle(&scene, down(1), at);
    let click = machine.handle(&scene, PointerEvent::Up, at);
    let snapshot = cache.get(PanelKind::Geometry).expect("the panel");
    let Some(PanelAction::Geometry(action)) = panels::action(&click, Some(slider.rect), snapshot) else {
        panic!("no action for {click:?}");
    };
    develop::apply(&mut env.vm, &action);
    develop::keep_scroll(&mut ui, &env.vm, &action);
    settle(&mut env);
    assert!(env.vm.edit_history().expect("steps").0.len() < count, "cut");

    let (info, cache) = refreshed(&env, window, 1.0);
    let scene = compose(&info, &cache, &mut ui, window, 1.0, None).scene;
    assert_eq!(ui.scroll(GROUP_RIGHT), scrolled);
    assert_eq!(
        machine.handle(&scene, down(2), at),
        Outcome::DoubleClick(slider.id),
        "the second click finds the same slider"
    );

    // The next scroll gives the room back.
    assert!(ui.scroll_by(GROUP_RIGHT, -10_000.0));
    compose(&info, &cache, &mut ui, window, 1.0, None);
    assert!(ui.scroll_by(GROUP_RIGHT, 10_000.0));
    assert!(ui.scroll(GROUP_RIGHT) < scrolled);
}

/// The largest offset of the right column for what is on screen now.
fn right_limit(info: &FrameInfo, cache: &PanelCache, client: SizeD) -> f64 {
    let mut ui = PanelUi::default();
    compose(info, cache, &mut ui, client, 1.0, None);
    ui.scroll_by(GROUP_RIGHT, 10_000.0);
    ui.scroll(GROUP_RIGHT)
}

#[test]
fn a_held_column_is_let_go_when_the_photo_the_window_or_the_module_changes() {
    let mut env = env();
    env.vm.show_module(WorkspaceModule::Develop);
    settle(&mut env);
    for _ in 0..8 {
        env.vm.edit_adjust(1, false);
    }
    settle(&mut env);
    let window = size(1024.0, 720.0);
    let mut ui = PanelUi::default();
    let (info, cache) = refreshed(&env, window, 1.0);
    compose(&info, &cache, &mut ui, window, 1.0, None);
    assert!(ui.scroll_by(GROUP_RIGHT, 10_000.0));
    let scrolled = ui.scroll(GROUP_RIGHT);
    ui.hold_scroll(GROUP_RIGHT);

    let (states, _) = env.vm.edit_history().expect("steps");
    let old = states[1].clone();
    let photo = env.vm.edit_photo().expect("edit mode").to_owned();
    let folder = env.vm.workspace_revisions().folder;
    env.vm.edit_jump(&photo, folder, 1, old);
    env.vm.edit_adjust(1, false);
    settle(&mut env);
    let (info, cache) = refreshed(&env, window, 1.0);
    compose(&info, &cache, &mut ui, window, 1.0, None);
    let short = right_limit(&info, &cache, window);
    assert!(short > 0.0 && short < scrolled, "{short} {scrolled}");
    assert_eq!(ui.scroll(GROUP_RIGHT), scrolled, "held beyond the content");

    let next = FrameInfo {
        edit_photo: Some("other.jpg".to_owned()),
        ..info.clone()
    };
    compose(&next, &cache, &mut ui, window, 1.0, None);
    assert_eq!(ui.scroll(GROUP_RIGHT), short, "another photo");

    compose(&info, &cache, &mut ui, window, 1.0, None);
    ui.hold_scroll(GROUP_RIGHT);
    let taller = size(1024.0, 900.0);
    let (tall_info, tall_cache) = refreshed(&env, taller, 1.0);
    compose(&tall_info, &tall_cache, &mut ui, taller, 1.0, None);
    let limit = right_limit(&tall_info, &tall_cache, taller);
    assert!(limit < short, "{limit} {short}");
    assert_eq!(ui.scroll(GROUP_RIGHT), limit, "a taller window");

    compose(&info, &cache, &mut ui, window, 1.0, None);
    ui.hold_scroll(GROUP_RIGHT);
    env.vm.show_module(WorkspaceModule::Library);
    settle(&mut env);
    let (info, cache) = refreshed(&env, window, 1.0);
    compose(&info, &cache, &mut ui, window, 1.0, None);
    let limit = right_limit(&info, &cache, window);
    assert!(limit < short, "{limit} {short}");
    assert_eq!(ui.scroll(GROUP_RIGHT), 0.0, "Library has its own offset");
}

#[test]
fn every_chosen_value_is_scrolled_into_view_at_each_size_and_language() {
    let mut env = env();
    env.vm.show_module(WorkspaceModule::Develop);
    settle(&mut env);
    let sizes = [(320.0, 240.0), (960.0, 500.0), (1024.0, 720.0)];
    let mut uis: Vec<[PanelUi; 2]> = sizes.iter().map(|_| Default::default()).collect();
    // The workspace draws the tone curve: its three values are not walked.
    for value in KeyValue::walk(false) {
        assert_eq!(env.vm.key_value(), Some(value));
        for (&(width, height), pair) in sizes.iter().zip(&mut uis) {
            for (language, ui) in ["en", "vi"].into_iter().zip(pair) {
                let client = size(width, height);
                let (mut info, cache) = refreshed(&env, client, 1.0);
                info.language = language.to_owned();
                let composed = compose(&info, &cache, ui, client, 1.0, None);
                // The smallest window has no panels.
                assert_eq!(
                    chosen_row_on_screen(&info, &composed.scene),
                    width > 320.0,
                    "{value:?} {width}x{height} {language}"
                );
            }
        }
        env.vm.edit_select(1);
    }
}

#[test]
fn filmstrip_header_items_are_not_clipped_to_the_cells() {
    let item = |index, x, y| SceneItem {
        id: WidgetId {
            owner: PanelKind::Filmstrip.owner(),
            index,
        },
        rect: RectD {
            x,
            y,
            width: 16.0,
            height: 16.0,
        },
        kind: ItemKind::Star { filled: false },
        enabled: true,
    };
    let cells = RectD {
        x: 0.0,
        y: 620.0,
        width: 100.0,
        height: 92.0,
    };
    let built = Built {
        items: vec![item(0, 40.0, 602.0), item(1, 40.0, 620.0)],
        extent: Some(300.0),
        ..Built::default()
    };
    let mut ui = PanelUi::default();
    let mut scene = Scene::default();
    add_film(&mut scene, &mut ui, built, cells);

    let clips: Vec<Option<RectD>> = scene.items().map(|(_, clip)| clip).collect();
    assert_eq!(clips, [None, Some(cells)]);
    assert!(ui.scroll_by(GROUP_FILM, 50.0));
}

#[test]
fn a_column_higher_than_the_panel_scrolls() {
    let mut env = env();
    env.vm.show_module(WorkspaceModule::Develop);
    settle(&mut env);
    let client = size(1024.0, 240.0);
    let (info, cache) = refreshed(&env, client, 1.0);
    let mut ui = PanelUi::default();
    // The left column comes first in the scene and does not move with the right one.
    let header = |composed: &Composed| {
        panel_items(composed)
            .iter()
            .find(|(item, _)| PanelKind::from_owner(item.id.owner).is_some_and(|kind| kind.slot() == Slot::Right))
            .expect("the right column has items")
            .0
            .rect
            .y
    };
    let before = header(&compose(&info, &cache, &mut ui, client, 1.0, None));

    assert!(ui.scroll_by(GROUP_RIGHT, 20.0));

    let composed = compose(&info, &cache, &mut ui, client, 1.0, None);
    assert_eq!(header(&composed), before - 20.0);
    let right = compute(client, 1.0, &info.chrome).right.expect("a right column");
    assert!(
        composed
            .marks
            .iter()
            .any(|mark| mark.x >= right.x && mark.right() <= right.right() && mark.bottom() <= right.bottom()),
        "{:?}",
        composed.marks
    );
}

fn chrome(layout: LayoutChoice, module: WorkspaceModule) -> Chrome {
    Chrome {
        settings: WorkspaceSettings {
            layout,
            ..WorkspaceSettings::default()
        },
        module,
        view: WorkspaceView::Loupe,
        fullscreen: false,
        wanted_side: None,
    }
}

fn shown(chrome: &Chrome, width: f64) -> Vec<PanelKind> {
    panels::visible(chrome, &compute(size(width, 720.0), 1.0, chrome))
}

#[test]
fn the_retouch_panel_is_above_the_masks_panel_in_develop_only() {
    let at = |kind: PanelKind| panels::ALL.iter().position(|&other| other == kind).expect("registered");
    assert_eq!(at(PanelKind::Retouch) + 1, at(PanelKind::Masks));
    assert_eq!(PanelKind::Retouch.slot(), Slot::Right);
    let develop = chrome(LayoutChoice::Workspace, WorkspaceModule::Develop);
    assert!(shown(&develop, 1024.0).contains(&PanelKind::Retouch));
    let library = chrome(LayoutChoice::Workspace, WorkspaceModule::Library);
    assert!(!shown(&library, 1024.0).contains(&PanelKind::Retouch));
}

#[test]
fn visible_panels_follow_module_layout_and_flags() {
    use PanelKind as P;
    let library = chrome(LayoutChoice::Workspace, WorkspaceModule::Library);
    assert_eq!(
        shown(&library, 1024.0),
        [
            P::Navigator,
            P::Folders,
            P::LibraryRoots,
            P::Collections,
            P::Filters,
            P::Searches,
            P::Bursts,
            P::Places,
            P::People,
            P::Export,
            P::Histogram,
            P::Rating,
            P::Details,
            P::AiModels,
            P::PhotoInfo,
            P::Keywords,
            P::Analysis,
            P::Assistant,
            P::Filmstrip,
            P::ToolRating,
            P::ToolSort,
            P::ToolZoom
        ]
    );
    let develop = chrome(LayoutChoice::Workspace, WorkspaceModule::Develop);
    let in_develop = shown(&develop, 1024.0);
    assert!(in_develop.contains(&P::Presets) && in_develop.contains(&P::Develop));
    assert!(!in_develop.contains(&P::Folders) && !in_develop.contains(&P::Details));
    assert!(in_develop.contains(&P::Proof) && in_develop.contains(&P::Calibration));
    assert!(!in_develop.contains(&P::Places) && !in_develop.contains(&P::People));

    // Only one panel fits: Library keeps the left one; under 634 neither.
    assert!(!shown(&library, 700.0).contains(&P::Details));
    assert!(shown(&library, 700.0).contains(&P::Collections));
    assert!(!shown(&library, 633.0).contains(&P::Collections));

    let mut closed = library;
    closed.settings.panels = PanelFlags {
        right: false,
        film: false,
        ..closed.settings.panels
    };
    let without = shown(&closed, 1024.0);
    assert!(!without.contains(&P::Details) && !without.contains(&P::Filmstrip));

    let mut fullscreen = library;
    fullscreen.fullscreen = true;
    assert!(shown(&fullscreen, 1024.0).is_empty());
    assert!(shown(&chrome(LayoutChoice::Classic, WorkspaceModule::Library), 1024.0).is_empty());
}

#[test]
fn details_show_every_value_the_photo_has() {
    let ratio = |numerator, denominator| Some(ExifRational { numerator, denominator });
    let mut info = PhotoInfo {
        file_name: "IMG_1.jpg".to_owned(),
        width: 6000,
        height: 4000,
        exif: Some(ExifSummary {
            date_taken: DateTimeUtc::from_ticks(638_500_000_000_000_000),
            camera_make: Some("Canon".to_owned()),
            camera_model: Some("Canon EOS R5".to_owned()),
            lens_model: Some("RF24-70mm F2.8".to_owned()),
            iso: Some(400),
            focal_length: ratio(50, 1),
            f_number: ratio(28, 10),
            exposure_time: ratio(1, 250),
        }),
        raw_preview_width: 0,
        raw_preview_height: 0,
    };
    let format = FormatFixture::new();

    let rows = details::rows_of(&info, &format.ctx());
    assert_eq!(rows.len(), 9, "{rows:?}");
    assert_eq!(rows[0], "IMG_1.jpg");

    info.exif = None;
    assert_eq!(details::rows_of(&info, &format.ctx()).len(), 2);
}

#[test]
fn details_follow_the_photo_on_screen_and_are_empty_in_a_multi_view() {
    let mut env = env();
    let rows = |env: &MainEnv| details::read(&env.vm, &ShellSnapshot::default()).rows;
    assert!(rows(&env)[0].starts_with('a'));

    env.vm.show_view(WorkspaceView::Compare);
    settle(&mut env);
    assert!(rows(&env).is_empty());

    env.vm.show_view(WorkspaceView::Loupe);
    env.vm.next();
    settle(&mut env);
    assert_eq!(rows(&env)[0], "b.jpg");
}

#[test]
fn develop_rows_appear_with_an_open_recipe_and_mark_the_chosen_value() {
    let mut env = env();
    assert!(built(&env, PanelKind::Develop, false).items.is_empty());

    env.vm.apply_workspace_command(ReviewCommand::SHOW_DEVELOP);
    settle(&mut env);

    let PanelSnapshot::Develop(snapshot) = panels::read(PanelKind::Develop, &env.vm, &ShellSnapshot::default()) else {
        panic!("develop snapshot");
    };
    assert!(snapshot.shows_values());
    assert_eq!(snapshot.rows.len(), edit_rows::params_of(PanelKind::Develop).count());
    assert_eq!(snapshot.rows.iter().filter(|row| row.starts_with("▸ ")).count(), 1);
    assert!(snapshot.rows[0].starts_with("▸ "));
}

const KEYED: [PanelKind; 4] = [
    PanelKind::Presets,
    PanelKind::Folders,
    PanelKind::Collections,
    PanelKind::Filters,
];

#[test]
fn next_reads_no_folder_wide_panel_again() {
    let mut env = env();
    let mut cache = PanelCache::default();
    let shell = ShellSnapshot::default();
    assert!(cache.refresh(&env.vm, &shell, panels::ALL));
    assert!(!cache.refresh(&env.vm, &shell, panels::ALL), "nothing changed");

    env.vm.next();
    settle(&mut env);
    assert!(cache.refresh(&env.vm, &shell, panels::ALL));

    for kind in KEYED {
        assert_eq!(cache.reads(kind), 1, "{kind:?}");
    }
    assert_eq!(cache.reads(PanelKind::Details), 3);
}

#[test]
fn a_closed_panel_is_not_read_and_new_panel_data_reads_again() {
    let mut env = env();
    let shell = ShellSnapshot::default();
    let mut cache = PanelCache::default();
    cache.refresh(&env.vm, &shell, &[PanelKind::Folders]);
    assert_eq!(cache.reads(PanelKind::Details), 0);
    assert!(cache.get(PanelKind::Details).is_none());

    assert!(env.vm.note_panel_data(PanelKind::Histogram).workspace);
    cache.refresh(&env.vm, &shell, &[PanelKind::Folders]);
    assert_eq!(cache.reads(PanelKind::Folders), 1, "another panel's worker");

    assert!(env.vm.note_panel_data(PanelKind::Folders).workspace);
    cache.refresh(&env.vm, &shell, &[PanelKind::Folders]);
    assert_eq!(cache.reads(PanelKind::Folders), 2);

    assert!(cache.refresh(&env.vm, &shell, &[]), "the panel was closed");
    assert!(cache.get(PanelKind::Folders).is_none());
}

#[test]
fn a_pan_reads_only_the_panels_it_names_and_keeps_every_slot() {
    let mut env = env();
    env.vm.show_module(WorkspaceModule::Develop);
    settle(&mut env);
    let info = env.vm.workspace_frame_info();
    let visible = panels::visible(&info.chrome, &compute(size(2560.0, 1400.0), 1.0, &info.chrome));
    let pan = [PanelKind::Navigator, PanelKind::Crop];
    assert!(pan.iter().all(|kind| visible.contains(kind)), "{visible:?}");
    let shell = |x| ShellSnapshot {
        viewport_offset: PointD { x, y: 0.0 },
        viewport_extent: size(800.0, 600.0),
        photo: RectD {
            x: -x,
            y: 0.0,
            width: 1600.0,
            height: 1200.0,
        },
        ..ShellSnapshot::default()
    };
    let mut cache = PanelCache::default();
    assert!(!cache.refresh_only(&env.vm, &shell(0.0), &pan), "no slot yet");
    assert!(cache.get(PanelKind::Navigator).is_none());
    assert_eq!(cache.reads(PanelKind::Navigator), 0);

    cache.refresh(&env.vm, &shell(0.0), &visible);
    let reads: Vec<u64> = visible.iter().map(|&kind| cache.reads(kind)).collect();
    let generation = cache.generation();

    assert!(!cache.refresh_only(&env.vm, &shell(0.0), &pan), "the same offset");
    assert_eq!(cache.generation(), generation);

    assert!(cache.refresh_only(&env.vm, &shell(40.0), &pan));
    assert_ne!(cache.generation(), generation);
    for (&kind, before) in visible.iter().zip(reads) {
        let again = if pan.contains(&kind) { 2 } else { 0 };
        assert_eq!(cache.reads(kind), before + again, "{kind:?}");
        assert!(cache.get(kind).is_some(), "{kind:?}");
    }
}

#[test]
fn classic_has_no_panel_and_starts_no_job() {
    let mut env = env();
    env.vm.switch_layout();
    settle(&mut env);
    let info = env.vm.workspace_frame_info();
    let visible = panels::visible(&info.chrome, &compute(size(1024.0, 720.0), 1.0, &info.chrome));
    assert!(visible.is_empty());
    let jobs = env.runner.pending();

    assert!(env.vm.want_panels(&visible).is_empty());

    assert_eq!(env.runner.pending(), jobs);
}

#[test]
fn every_workspace_text_exists_in_both_languages() {
    for &text in WorkspaceText::ALL {
        for language in ["en", "vi"] {
            assert!(!workspace_texts::text_for(language, text).is_empty(), "{text:?}");
        }
    }
}

#[test]
fn the_toolbar_gives_the_views_what_the_segments_leave() {
    let bar = RectD {
        x: 100.0,
        y: 600.0,
        width: 500.0,
        height: 36.0,
    };
    let empty = arrange(bar, 0.0, 0.0, 0.0);
    assert_eq!(empty.views, bar);
    assert_eq!((empty.rating, empty.sort, empty.zoom), (None, None, None));

    let full = arrange(bar, 100.0, 80.0, 90.0);
    let parts = [Some(full.views), full.rating, full.sort, full.zoom];
    let parts: Vec<RectD> = parts.into_iter().flatten().collect();
    assert_eq!(parts.len(), 4);
    for (at, part) in parts.iter().enumerate() {
        assert!(part.x >= bar.x && part.right() <= bar.right());
        assert!(parts[at + 1..].iter().all(|other| !overlap(*part, *other)));
    }
    assert!(full.views.width >= 4.0 * SWITCH_WIDTH);

    // Sort goes first, then rating, then zoom.
    let narrow = |width| arrange(RectD { width, ..bar }, 100.0, 80.0, 90.0);
    assert!(narrow(400.0).sort.is_none() && narrow(400.0).rating.is_some());
    assert!(narrow(300.0).rating.is_none() && narrow(300.0).zoom.is_some());
    assert!(narrow(200.0).zoom.is_none());
}

#[test]
fn the_default_closed_sections_start_no_worker() {
    let env = env();
    let mut ui = PanelUi::default();
    assert_eq!(ui.closed(), ClosedSections::default());

    ui.set_closed(env.vm.closed_sections());

    let closed: Vec<PanelKind> = panels::ALL
        .iter()
        .copied()
        .filter(|&kind| ui.is_collapsed(kind))
        .collect();
    assert_eq!(
        closed,
        [
            PanelKind::Bursts,
            PanelKind::Places,
            PanelKind::People,
            PanelKind::Curve,
            PanelKind::ColourMix,
            PanelKind::Grading,
            PanelKind::Calibration,
            PanelKind::Lens,
            PanelKind::Geometry,
            PanelKind::Perspective,
            PanelKind::AiModels,
            PanelKind::Analysis,
            PanelKind::Assistant,
            PanelKind::Proof,
        ]
    );
    assert_eq!(ui.closed(), ClosedSections::initial());
    assert_eq!(
        ui.open_panels(&[PanelKind::Develop, PanelKind::Lens]),
        [PanelKind::Develop]
    );
}

#[test]
fn only_one_section_stays_open_and_the_other_column_is_left_alone() {
    let mut ui = PanelUi::default();
    ui.toggle(PanelKind::Navigator);
    ui.toggle(PanelKind::Curve);

    ui.only(PanelKind::Curve);

    for &kind in panels::ALL {
        let expected = match kind {
            PanelKind::Curve => false,
            PanelKind::Navigator => true,
            _ => kind.slot() == Slot::Right && kind.section_name().is_some(),
        };
        assert_eq!(ui.is_collapsed(kind), expected, "{kind:?}");
    }
}

#[test]
fn each_module_keeps_its_own_offsets_of_the_columns() {
    let mut ui = PanelUi::default();
    let mut at = |module, view, delta: [f64; 2]| {
        ui.follow_context(module, view, None);
        [(GROUP_LEFT, delta[0]), (GROUP_RIGHT, delta[1])].map(|(group, delta)| {
            ui.set_extent(group, 500.0, 200.0);
            ui.scroll_by(group, delta);
            ui.scroll(group)
        })
    };
    let (library, develop) = (WorkspaceModule::Library, WorkspaceModule::Develop);
    let loupe = WorkspaceView::Loupe;

    assert_eq!(at(develop, loupe, [10.0, 40.0]), [10.0, 40.0]);
    assert_eq!(at(library, loupe, [0.0, 0.0]), [0.0, 0.0]);
    assert_eq!(at(library, loupe, [20.0, 70.0]), [20.0, 70.0]);
    assert_eq!(at(develop, loupe, [0.0, 0.0]), [10.0, 40.0]);
    assert_eq!(at(library, loupe, [0.0, 0.0]), [20.0, 70.0]);
    // Another view of the same module keeps them.
    assert_eq!(at(library, WorkspaceView::Grid, [0.0, 0.0]), [20.0, 70.0]);
}

#[test]
fn every_section_header_has_a_stored_name_and_the_hover_text() {
    // The stored names are append only, so their order is not the order of the panels.
    let mut names: Vec<&str> = panels::ALL.iter().filter_map(|kind| kind.section_name()).collect();
    let mut stored = SECTION_NAMES.to_vec();
    names.sort_unstable();
    stored.sort_unstable();
    assert_eq!(names, stored);

    let mut env = env();
    for module in [WorkspaceModule::Library, WorkspaceModule::Develop] {
        env.vm.show_module(module);
        settle(&mut env);
        let client = size(1024.0, 720.0);
        let (info, cache) = refreshed(&env, client, 1.0);
        let composed = compose(&info, &cache, &mut PanelUi::default(), client, 1.0, None);
        let headers: Vec<WidgetId> = panel_items(&composed)
            .iter()
            .filter(|(item, _)| item.id.index == HEADER_INDEX)
            .map(|(item, _)| item.id)
            .collect();
        assert!(!headers.is_empty(), "{module:?}");
        for id in headers {
            let kind = PanelKind::from_owner(id.owner).expect("a panel");
            assert!(kind.section_name().is_some(), "{kind:?}");
            let tip = (id, panels::header_tip("en").to_owned());
            assert!(composed.tips.contains(&tip), "{kind:?}");
        }
    }
    assert_eq!(panels::header_tip("vi-VN"), "Ctrl+bấm: đóng các mục khác");
}

#[test]
fn a_closed_section_keeps_its_header_without_its_worker() {
    // The headers of a fresh window with `closed` applied before the first ask of the workers.
    let headers = |module: WorkspaceModule, view: WorkspaceView, closed: ClosedSections| -> Vec<(PanelKind, bool)> {
        let mut env = env();
        env.vm.show_module(module);
        // Asking for the loupe would leave Develop.
        if view == WorkspaceView::Grid {
            env.vm.show_view(view);
            settle(&mut env);
        }
        let client = size(1024.0, 720.0);
        let mut ui = PanelUi::default();
        ui.set_closed(closed);
        let info = env.vm.workspace_frame_info();
        let visible = panels::visible(&info.chrome, &compute(client, 1.0, &info.chrome));
        env.vm.want_panels(&ui.open_panels(&visible));
        settle(&mut env);
        let (info, cache) = refreshed(&env, client, 1.0);
        let composed = compose(&info, &cache, &mut ui, client, 1.0, None);
        panel_items(&composed)
            .iter()
            .filter_map(|(item, _)| match item.kind {
                ItemKind::Header { open, .. } => PanelKind::from_owner(item.id.owner).map(|kind| (kind, open)),
                _ => None,
            })
            .collect()
    };
    let all = ClosedSections::from_names(SECTION_NAMES.iter().copied());
    for (module, lost) in [
        (WorkspaceModule::Library, PanelKind::Folders),
        (WorkspaceModule::Develop, PanelKind::Histogram),
        (WorkspaceModule::Develop, PanelKind::AiModels),
    ] {
        let open = headers(module, WorkspaceView::Loupe, ClosedSections::default());
        let closed = headers(module, WorkspaceView::Loupe, all);
        assert!(closed.contains(&(lost, false)), "{module:?} {lost:?}: {closed:?}");
        assert!(closed.iter().all(|&(_, open)| !open), "{closed:?}");
        for (kind, _) in open {
            assert!(closed.contains(&(kind, false)), "{module:?} {kind:?}");
        }
    }
    // The grid has no histogram, closed or not.
    let grid = headers(WorkspaceModule::Library, WorkspaceView::Grid, all);
    assert!(grid.iter().all(|&(kind, _)| kind != PanelKind::Histogram), "{grid:?}");
}

/// A right column that shows 200 of 1000.
fn long_column() -> PanelUi {
    let mut ui = PanelUi::default();
    ui.set_extent(GROUP_RIGHT, 1000.0, 200.0);
    ui
}

#[test]
fn a_wheel_notch_over_a_column_glides_twice_the_distance_in_120_ms() {
    let mut ui = long_column();

    assert!(ui.glide_by(GROUP_RIGHT, 48.0, 0.0));
    assert!(ui.advance(0.0));
    assert_eq!(ui.scroll(GROUP_RIGHT), 0.0);
    assert!(ui.advance(60.0));
    assert_eq!(ui.scroll(GROUP_RIGHT), 72.0);
    assert!(!ui.advance(120.0));
    assert_eq!(ui.scroll(GROUP_RIGHT), 96.0);

    let version = ui.version();
    assert!(!ui.advance(180.0));
    assert_eq!(ui.version(), version);
}

#[test]
fn quick_notches_add_up_and_turning_back_starts_where_the_column_is() {
    let mut ui = long_column();
    for now in [0.0, 10.0, 20.0] {
        assert!(ui.glide_by(GROUP_RIGHT, 48.0, now));
        assert!(ui.advance(now));
    }
    assert!(!ui.advance(140.0));
    assert_eq!(ui.scroll(GROUP_RIGHT), 288.0);

    let mut ui = long_column();
    ui.glide_by(GROUP_RIGHT, 96.0, 0.0);
    ui.advance(60.0);
    assert_eq!(ui.scroll(GROUP_RIGHT), 144.0);
    assert!(ui.glide_by(GROUP_RIGHT, -48.0, 60.0));
    ui.advance(120.0);
    assert_eq!(ui.scroll(GROUP_RIGHT), 72.0);
    assert!(!ui.advance(180.0));
    assert_eq!(ui.scroll(GROUP_RIGHT), 48.0);
}

#[test]
fn a_glide_stays_inside_the_content() {
    let mut ui = long_column();
    assert!(!ui.glide_by(GROUP_RIGHT, -48.0, 0.0), "at the top");
    assert!(!ui.is_gliding(GROUP_RIGHT));

    assert!(ui.glide_by(GROUP_RIGHT, 480.0, 0.0));
    assert!(!ui.advance(120.0));
    assert_eq!(ui.scroll(GROUP_RIGHT), 800.0);
    assert!(!ui.glide_by(GROUP_RIGHT, 48.0, 200.0), "at the end");
}

#[test]
fn content_that_shrinks_during_a_glide_pulls_the_goal_in() {
    let mut ui = long_column();
    ui.glide_by(GROUP_RIGHT, 96.0, 0.0);
    ui.advance(30.0);
    assert_eq!(ui.set_extent(GROUP_RIGHT, 300.0, 200.0), 84.0);
    assert!(ui.advance(60.0));
    assert_eq!(ui.scroll(GROUP_RIGHT), 96.0);
    assert!(!ui.advance(120.0));
    assert_eq!(ui.scroll(GROUP_RIGHT), 100.0);

    // Already past the new end: the glide is over.
    let mut ui = long_column();
    ui.glide_by(GROUP_RIGHT, 96.0, 0.0);
    ui.advance(60.0);
    assert_eq!(ui.set_extent(GROUP_RIGHT, 300.0, 200.0), 100.0);
    assert!(!ui.is_gliding(GROUP_RIGHT));
    assert_eq!(ui.set_extent(GROUP_RIGHT, 1000.0, 200.0), 144.0);
}

#[test]
fn a_touchpad_another_group_and_the_saving_switch_scroll_at_once() {
    let mut ui = long_column();
    assert!(ui.glide_by(GROUP_RIGHT, 16.0, 0.0));
    assert_eq!(ui.scroll(GROUP_RIGHT), 16.0);
    assert!(!ui.is_gliding(GROUP_RIGHT));

    ui.set_extent(GROUP_GRID, 1000.0, 200.0);
    assert!(ui.glide_by(GROUP_GRID, 48.0, 0.0));
    assert_eq!(ui.scroll(GROUP_GRID), 48.0);
    assert!(!ui.is_gliding(GROUP_GRID));

    let mut ui = long_column();
    ui.glide_by(GROUP_RIGHT, 48.0, 0.0);
    ui.set_still(true);
    assert_eq!(ui.scroll(GROUP_RIGHT), 96.0, "a running glide ends at its goal");
    assert!(ui.glide_by(GROUP_RIGHT, 48.0, 0.0));
    assert_eq!(ui.scroll(GROUP_RIGHT), 192.0);
    assert!(!ui.is_gliding(GROUP_RIGHT));
}

#[test]
fn every_direct_change_of_a_column_ends_its_glide() {
    type Change = fn(&mut PanelUi);
    let changes: [(&str, Change, f64); 8] = [
        ("press", PanelUi::stop_glides, 72.0),
        (
            "scroll_by",
            |ui| {
                ui.scroll_by(GROUP_RIGHT, 1.0);
            },
            73.0,
        ),
        (
            "scroll_to",
            |ui| ui.scroll_to(GROUP_RIGHT, 1000.0, 200.0, |offset| offset),
            72.0,
        ),
        (
            "reveal",
            |ui| {
                let row = Reveal {
                    key: "row".to_owned(),
                    top: 0.0,
                    height: 22.0,
                };
                ui.reveal(GROUP_RIGHT, &row, 100.0, 1000.0, 200.0);
            },
            72.0,
        ),
        ("toggle", |ui| ui.toggle(PanelKind::Curve), 72.0),
        ("show_section", |ui| ui.show_section(PanelKind::Curve, true), 72.0),
        ("only", |ui| ui.only(PanelKind::Curve), 72.0),
        (
            "follow_context",
            |ui| ui.follow_context(WorkspaceModule::Develop, WorkspaceView::Loupe, Some("b.jpg")),
            72.0,
        ),
    ];
    for (name, change, offset) in changes {
        let mut ui = long_column();
        ui.follow_context(WorkspaceModule::Develop, WorkspaceView::Loupe, None);
        ui.glide_by(GROUP_RIGHT, 48.0, 0.0);
        ui.advance(60.0);
        // The same context again, as every layout asks, leaves the glide alone.
        ui.follow_context(WorkspaceModule::Develop, WorkspaceView::Loupe, None);
        assert!(ui.is_gliding(GROUP_RIGHT), "{name}");

        change(&mut ui);

        assert!(!ui.is_gliding(GROUP_RIGHT), "{name}");
        assert!(!ui.advance(120.0), "{name}");
        assert_eq!(ui.scroll(GROUP_RIGHT), offset, "{name}");
    }

    let mut ui = long_column();
    ui.glide_by(GROUP_RIGHT, 48.0, 0.0);
    assert!(ui.finish_glides());
    assert_eq!(ui.scroll(GROUP_RIGHT), 96.0);
    assert!(!ui.finish_glides());
}

#[test]
fn the_scroll_mark_shows_how_much_there_is_and_where_the_column_is() {
    let view = RectD {
        x: 10.0,
        y: 20.0,
        width: 260.0,
        height: 200.0,
    };
    let mark = |y, height| {
        Some(RectD {
            x: 265.0,
            y,
            width: 3.0,
            height,
        })
    };
    let mut ui = PanelUi::default();
    ui.set_extent(GROUP_RIGHT, 800.0, 200.0);
    assert_eq!(ui.mark(GROUP_RIGHT, view), mark(20.0, 50.0));
    ui.scroll_by(GROUP_RIGHT, 300.0);
    assert_eq!(ui.mark(GROUP_RIGHT, view), mark(95.0, 50.0));
    ui.scroll_by(GROUP_RIGHT, 300.0);
    assert_eq!(ui.mark(GROUP_RIGHT, view), mark(170.0, 50.0));

    // Never shorter than 24.
    ui.set_extent(GROUP_RIGHT, 4000.0, 200.0);
    ui.scroll_by(GROUP_RIGHT, -10_000.0);
    assert_eq!(ui.mark(GROUP_RIGHT, view), mark(20.0, 24.0));
    ui.scroll_by(GROUP_RIGHT, 10_000.0);
    assert_eq!(ui.mark(GROUP_RIGHT, view), mark(196.0, 24.0));

    ui.set_extent(GROUP_RIGHT, 200.0, 200.0);
    assert_eq!(ui.mark(GROUP_RIGHT, view), None);
}
