//! The tool strip pinned over the Develop column, and the column going to the section of a tool. Rust-only, no C#
//! counterpart. The fixtures are those of the mask and AI tool tests.

use pr_app::input::primitives::{PointD, RectD, SizeD};
use pr_app::viewmodels::main::{MainViewModel, MaskKind};
use pr_app::workspace::builder::{CHAR_WIDTH, GROUP_RIGHT, HEADER_INDEX, PanelBuilder, PanelUi};
use pr_app::workspace::frame::FrameInfo;
use pr_app::workspace::interact::Outcome;
use pr_app::workspace::layout::{CENTRE_MIN_HEIGHT, PANEL_WIDTH, STRIPS_MIN_WIDTH, TOP_BAR, WorkspaceModule, compute};
use pr_app::workspace::panels::tool_strip::{self, Tool};
use pr_app::workspace::panels::{self, PanelKind, ShellSnapshot, Slot};
use pr_app::workspace::scene::{ItemKind, SceneItem};
use pr_app::workspace::snapshot::{Composed, PanelCache, compose};

use crate::support::main_env::MainEnv;
use crate::workspace_masks::{add, editing, settle, states};

/// Height of the strip: 4 DIP and two rows of 22 with 4 under each.
const STRIP: f64 = 56.0;
/// A window low enough for the column to scroll to any section used here.
const LOW: SizeD = SizeD {
    width: 1024.0,
    height: 400.0,
};
const EN: [&str; 6] = ["Crop", "Spot", "Remove", "Masks", "Neutral", "Noise"];

fn built(env: &MainEnv, language: &str) -> Vec<SceneItem> {
    let snapshot = panels::read(PanelKind::ToolStrip, &env.vm, &ShellSnapshot::default());
    let area = RectD {
        x: 0.0,
        y: 0.0,
        width: PANEL_WIDTH,
        height: 600.0,
    };
    let mut builder = PanelBuilder::new(PanelKind::ToolStrip.owner(), area, language);
    panels::build(&snapshot, &mut builder);
    builder.finish(false).items
}

/// The button `name`: whether it can be pressed and whether it shows its tool as open.
fn button(env: &MainEnv, name: &str) -> (SceneItem, bool, bool) {
    let item = built(env, "en")
        .into_iter()
        .find(|item| matches!(&item.kind, ItemKind::Button { text, .. } if text == name))
        .unwrap_or_else(|| panic!("no button {name}"));
    let active = matches!(item.kind, ItemKind::Button { active: true, .. });
    let enabled = item.enabled;
    (item, enabled, active)
}

fn press(env: &mut MainEnv, name: &str) {
    let (item, ..) = button(env, name);
    let snapshot = panels::read(PanelKind::ToolStrip, &env.vm, &ShellSnapshot::default());
    let click = Outcome::Click {
        id: item.id,
        at: PointD {
            x: item.rect.x,
            y: item.rect.y,
        },
        ctrl: false,
        shift: false,
    };
    let action = panels::action(&click, Some(item.rect), &snapshot).expect("an action");
    panels::apply(&mut env.vm, &action);
    settle(env);
}

fn open(vm: &MainViewModel) -> Option<Tool> {
    tool_strip::open_tool(vm)
}

fn opens_and_closes(env: &mut MainEnv, name: &str, tool: Tool) {
    press(env, name);
    assert_eq!(open(&env.vm), Some(tool), "{name}");
    for other in EN {
        assert_eq!(button(env, other).2, other == name, "{name}: {other}");
    }
    press(env, name);
    assert_eq!(open(&env.vm), None, "{name}");
    assert!(!button(env, name).2, "{name}");
}

#[test]
fn each_button_opens_and_closes_its_tool_and_shows_it() {
    let mut env = editing();
    opens_and_closes(&mut env, "Crop", Tool::Crop);
    opens_and_closes(&mut env, "Spot", Tool::Spot);
    opens_and_closes(&mut env, "Neutral", Tool::Neutral);

    add(&mut env, MaskKind::Linear);
    add(&mut env, MaskKind::Radial);
    env.vm.close_masks();
    settle(&mut env);
    let steps = states(&env);
    press(&mut env, "Masks");
    assert_eq!(env.vm.selected_mask().map(|(at, _)| at), Some(1), "the last mask");
    press(&mut env, "Masks");
    opens_and_closes(&mut env, "Masks", Tool::Masks);
    assert_eq!(states(&env), steps, "opening a tool is no edit");
}

#[test]
fn masks_without_a_mask_and_noise_change_nothing() {
    let mut env = editing();
    press(&mut env, "Masks");

    assert_eq!(open(&env.vm), None);
    assert!(env.vm.masks().is_empty());
    assert_eq!(states(&env), 0);

    let mut rig = crate::workspace_ai_noise::rig();
    assert!(button(&rig.env, "Noise").1);
    press(&mut rig.env, "Noise");
    assert_eq!(open(&rig.env.vm), None);
    assert!(!button(&rig.env, "Noise").2);
    assert_eq!(states(&rig.env), 0);
}

#[test]
fn masks_without_a_mask_closes_the_other_tool() {
    let mut env = editing();
    for (name, tool) in [("Spot", Tool::Spot), ("Crop", Tool::Crop), ("Neutral", Tool::Neutral)] {
        press(&mut env, name);
        assert_eq!(open(&env.vm), Some(tool), "{name}");
        press(&mut env, "Masks");
        assert_eq!(open(&env.vm), None, "{name}");
    }
    assert_eq!(states(&env), 0);

    let mut rig = crate::workspace_ai_remove::rig();
    assert_eq!(open(&rig.env.vm), Some(Tool::Remove));
    press(&mut rig.env, "Masks");
    assert_eq!(open(&rig.env.vm), None);
}

#[test]
fn the_remove_button_opens_and_closes_the_remove_tool() {
    let mut rig = crate::workspace_ai_remove::rig();
    assert!(button(&rig.env, "Remove").1);
    assert!(button(&rig.env, "Remove").2);
    assert!(!button(&rig.env, "Masks").2, "the Remove tool is not the Masks tool");

    press(&mut rig.env, "Remove");
    assert_eq!(open(&rig.env.vm), None);
    opens_and_closes(&mut rig.env, "Remove", Tool::Remove);
}

#[test]
fn remove_and_noise_are_unusable_without_the_ai_tools() {
    let env = editing();
    for name in EN {
        assert_eq!(button(&env, name).1, !matches!(name, "Remove" | "Noise"), "{name}");
    }
}

#[test]
fn there_is_no_strip_without_a_recipe_or_in_the_library() {
    let mut env = editing();
    env.vm.show_module(WorkspaceModule::Library);
    settle(&mut env);

    assert!(built(&env, "en").is_empty());
    let info = env.vm.workspace_frame_info();
    let layout = compute(LOW, 1.0, &info.chrome);
    assert!(!panels::visible(&info.chrome, &layout).contains(&PanelKind::ToolStrip));
}

#[test]
fn the_texts_fit_their_buttons_in_both_languages() {
    let env = editing();
    for language in ["en", "vi"] {
        let items = built(&env, language);
        assert_eq!(items.len(), 6, "{language}");
        for item in items {
            let ItemKind::Button { text, .. } = &item.kind else {
                panic!("{item:?}");
            };
            let needed = f64::from(u32::try_from(text.chars().count()).expect("short")) * CHAR_WIDTH;
            assert!(needed <= item.rect.width, "{language}: {text}");
        }
    }
}

#[test]
fn each_tool_has_its_section() {
    let sections = [
        (Tool::Crop, Some(PanelKind::Geometry)),
        (Tool::Spot, Some(PanelKind::Retouch)),
        (Tool::Remove, Some(PanelKind::Removal)),
        (Tool::Masks, Some(PanelKind::Masks)),
        (Tool::Neutral, None),
        (Tool::Noise, Some(PanelKind::Raw)),
    ];
    for (tool, section) in sections {
        assert_eq!(tool_strip::section(tool), section, "{tool:?}");
    }
}

/// The frame and the snapshots of the panels on screen, but those of `without`.
fn read(env: &MainEnv, client: SizeD, without: Option<PanelKind>) -> (FrameInfo, PanelCache) {
    let info = env.vm.workspace_frame_info();
    let mut visible = panels::visible(&info.chrome, &compute(client, 1.0, &info.chrome));
    visible.retain(|&kind| Some(kind) != without);
    let mut cache = PanelCache::default();
    cache.refresh(&env.vm, &ShellSnapshot::default(), &visible);
    (info, cache)
}

fn composed(env: &MainEnv, client: SizeD, ui: &mut PanelUi) -> Composed {
    let (info, cache) = read(env, client, None);
    compose(&info, &cache, ui, client, 1.0, None)
}

/// The parts on screen of the items of the right column.
fn shown(scene: &Composed) -> Vec<(SceneItem, RectD)> {
    scene
        .scene
        .items()
        .filter(|(item, _)| {
            PanelKind::from_owner(item.id.owner)
                .is_some_and(|kind| matches!(kind.slot(), Slot::Right | Slot::RightHeader))
        })
        .filter_map(|(item, clip)| {
            let mut rect = item.rect;
            if let Some(clip) = clip {
                let top = rect.y.max(clip.y);
                rect.height = rect.bottom().min(clip.bottom()) - top;
                rect.y = top;
            }
            (rect.height > 0.0).then(|| (item.clone(), rect))
        })
        .collect()
}

fn overlap(a: RectD, b: RectD) -> bool {
    a.x < b.right() - 1e-9 && b.x < a.right() - 1e-9 && a.y < b.bottom() - 1e-9 && b.y < a.bottom() - 1e-9
}

#[test]
fn the_strip_stays_at_the_top_and_nothing_overlaps_at_any_offset_and_size() {
    let env = editing();
    let smallest = SizeD {
        width: STRIPS_MIN_WIDTH,
        height: TOP_BAR + CENTRE_MIN_HEIGHT,
    };
    let large = SizeD {
        width: 1500.0,
        height: 1000.0,
    };
    let middle = SizeD {
        width: 1024.0,
        height: 720.0,
    };
    for client in [large, middle, smallest] {
        let column = compute(client, 1.0, &env.vm.workspace_frame_info().chrome)
            .right
            .expect("the right column");
        let mut ui = PanelUi::default();
        composed(&env, client, &mut ui);
        ui.scroll_by(GROUP_RIGHT, -1.0e6);
        loop {
            let scene = composed(&env, client, &mut ui);
            let items = shown(&scene);
            let strip: Vec<f64> = items
                .iter()
                .filter(|(item, _)| item.id.owner == PanelKind::ToolStrip.owner())
                .map(|(item, _)| item.rect.y)
                .collect();
            let (first, second) = (column.y + 4.0, column.y + 30.0);
            assert_eq!(strip, [first, first, first, second, second, second], "{client:?}");
            for (at, (item, rect)) in items.iter().enumerate() {
                assert!(
                    rect.x >= column.x && rect.right() <= column.right() && rect.bottom() <= column.bottom() + 1e-9,
                    "{client:?}: {item:?}"
                );
                if item.id.owner != PanelKind::ToolStrip.owner() {
                    assert!(rect.y >= column.y + STRIP - 1e-9, "{client:?}: {item:?}");
                }
                for (other, second) in &items[at + 1..] {
                    assert!(!overlap(*rect, *second), "{client:?}: {item:?} and {other:?}");
                }
            }
            if !ui.scroll_by(GROUP_RIGHT, 100.0) {
                break;
            }
        }
    }
}

/// The header of the section of `kind` and how far it lies under the top of the scrolled view.
fn header(env: &MainEnv, scene: &Composed, kind: PanelKind) -> (bool, f64) {
    let column = compute(LOW, 1.0, &env.vm.workspace_frame_info().chrome)
        .right
        .expect("the right column");
    let (item, _) = scene
        .scene
        .items()
        .find(|(item, _)| item.id.owner == kind.owner() && item.id.index == HEADER_INDEX)
        .unwrap_or_else(|| panic!("no header of {kind:?}"));
    let ItemKind::Header { open, .. } = item.kind else {
        panic!("{item:?}");
    };
    // Rounded: the offset is added and taken away again in floating point.
    (open, ((item.rect.y - column.y - STRIP) * 1000.0).round() / 1000.0)
}

fn below_top(env: &MainEnv, ui: &mut PanelUi, kind: PanelKind) -> f64 {
    let scene = composed(env, LOW, ui);
    header(env, &scene, kind).1
}

#[test]
fn a_shown_section_is_opened_and_lies_at_the_top_of_the_view() {
    let env = editing();
    let mut ui = PanelUi::default();
    ui.toggle(PanelKind::Geometry);
    composed(&env, LOW, &mut ui);
    let version = ui.version();

    ui.show_section(PanelKind::Geometry, true);

    assert_ne!(ui.version(), version);
    assert!(!ui.is_collapsed(PanelKind::Geometry));
    let scene = composed(&env, LOW, &mut ui);
    assert_eq!(header(&env, &scene, PanelKind::Geometry), (true, 0.0));
}

#[test]
fn a_wish_waits_for_a_layout_that_has_its_panel() {
    let env = editing();
    let mut ui = PanelUi::default();
    composed(&env, LOW, &mut ui);
    ui.show_section(PanelKind::Geometry, true);

    let (info, cache) = read(&env, LOW, Some(PanelKind::Geometry));
    compose(&info, &cache, &mut ui, LOW, 1.0, None);

    assert_eq!(below_top(&env, &mut ui, PanelKind::Geometry), 0.0);
}

#[test]
fn an_unforced_wish_leaves_a_section_in_sight_where_it_is() {
    let env = editing();
    let mut ui = PanelUi::default();
    composed(&env, LOW, &mut ui);
    ui.show_section(PanelKind::Geometry, true);
    composed(&env, LOW, &mut ui);

    // In the upper half of the view.
    assert!(ui.scroll_by(GROUP_RIGHT, -20.0));
    ui.show_section(PanelKind::Geometry, false);
    assert_eq!(below_top(&env, &mut ui, PanelKind::Geometry), 20.0);

    // In the lower half.
    assert!(ui.scroll_by(GROUP_RIGHT, -130.0));
    assert_eq!(below_top(&env, &mut ui, PanelKind::Geometry), 150.0);
    ui.show_section(PanelKind::Geometry, false);
    assert_eq!(below_top(&env, &mut ui, PanelKind::Geometry), 0.0);
}

#[test]
fn a_scroll_after_or_before_the_layout_of_a_wish_stays() {
    let env = editing();
    let mut ui = PanelUi::default();
    composed(&env, LOW, &mut ui);
    ui.show_section(PanelKind::Geometry, true);
    composed(&env, LOW, &mut ui);
    assert!(ui.scroll_by(GROUP_RIGHT, -30.0));
    assert_eq!(below_top(&env, &mut ui, PanelKind::Geometry), 30.0);

    // A waiting wish is dropped by the scroll.
    ui.show_section(PanelKind::Geometry, true);
    assert!(ui.scroll_by(GROUP_RIGHT, -10.0));
    assert_eq!(below_top(&env, &mut ui, PanelKind::Geometry), 40.0);
}

#[test]
fn content_that_grows_after_a_press_does_not_move_a_column_at_its_end() {
    let env = editing();
    let client = SizeD {
        width: 1024.0,
        height: 720.0,
    };
    let mut ui = PanelUi::default();
    // Laid out open once, so that opening it again does not bring the chosen row into view.
    composed(&env, client, &mut ui);
    ui.toggle(PanelKind::Develop);
    let scene = composed(&env, client, &mut ui);
    let (last, _) = shown_headers(&scene).last().copied().expect("a section");
    ui.show_section(last, true);
    let scene = composed(&env, client, &mut ui);
    let column = compute(client, 1.0, &env.vm.workspace_frame_info().chrome)
        .right
        .expect("the right column");
    let (_, top) = *shown_headers(&scene).last().expect("a section");
    assert!(
        top > column.y + STRIP + 1.0,
        "the section cannot reach the top of the view"
    );
    let offset = ui.scroll(GROUP_RIGHT);
    assert!(offset > 0.0);

    ui.settle_scroll(GROUP_RIGHT);
    ui.toggle(PanelKind::Develop);
    composed(&env, client, &mut ui);

    assert_eq!(ui.scroll(GROUP_RIGHT), offset);
}

#[test]
fn only_a_press_in_the_column_or_on_the_photo_settles_the_right_scroll() {
    for kind in [
        PanelKind::Develop,
        PanelKind::Masks,
        PanelKind::Crop,
        PanelKind::MaskOverlay,
    ] {
        assert!(kind.settles_right_scroll(), "{kind:?}");
    }
    for kind in [
        PanelKind::Navigator,
        PanelKind::Presets,
        PanelKind::Export,
        PanelKind::Filmstrip,
        PanelKind::Grid,
        PanelKind::FilterBar,
        PanelKind::ToolZoom,
        PanelKind::ToolStrip,
    ] {
        assert!(!kind.settles_right_scroll(), "{kind:?}");
    }
}

/// The sections of the right column from the top, each with the place of its header.
fn shown_headers(scene: &Composed) -> Vec<(PanelKind, f64)> {
    scene
        .scene
        .items()
        .filter(|(item, _)| item.id.index == HEADER_INDEX)
        .filter_map(|(item, _)| {
            let kind = PanelKind::from_owner(item.id.owner)?;
            (kind.slot() == Slot::Right).then_some((kind, item.rect.y))
        })
        .collect()
}
