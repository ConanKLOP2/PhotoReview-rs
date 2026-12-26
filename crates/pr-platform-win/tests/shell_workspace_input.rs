//! The mouse and the drawing of the workspace frame (W5, Rust-only, no C# counterpart): a fake window and a fake frame;
//! no OS window.
#![cfg(windows)]

#[path = "common/overlay_fakes.rs"]
mod overlay_fakes;
#[path = "common/viewing_fakes.rs"]
mod viewing_fakes;

use std::any::Any;
use std::cell::{Cell, RefCell};
use std::rc::{Rc, Weak};
use std::sync::Arc;

use overlay_fakes::{FakeShellWindow, FakeTextRenderer, RecordingDrawContext};
use pr_app::input::primitives::{PointD, RectD, SizeD};
use pr_app::services::render::{ColorF, GpuImage, GpuImageCache, RenderError, TextTrimming};
use pr_app::workspace::crop::CropPart;
use pr_app::workspace::frame::{FrameAction, FrameInfo, action, build_scene};
use pr_app::workspace::interact::Outcome;
use pr_app::workspace::layout::{Chrome, WorkspaceModule, WorkspaceView, compute};
use pr_app::workspace::palette::WorkspacePalette;
use pr_app::workspace::panels::{PanelKind, crop, develop, navigator};
use pr_app::workspace::scene::{GroupId, IconKind, ItemKind, Scene, SceneItem, WidgetId};
use pr_core::settings::workspace_settings::{LayoutChoice, WorkspaceSettings};
use pr_imaging::pixels::{PixelBuffer, PixelLayout};
use pr_platform_win::host::contracts::{ShellCursor, ShellWindowApi, WindowMessage, WindowMessageHandler};
use pr_platform_win::host::frame_clock::base::HostFrameClock;
use pr_platform_win::shell_input::environment::ShellInputEnvironment;
use pr_platform_win::shell_workspace::input::{WM_ENTERMENULOOP, WM_EXITMENULOOP, WorkspaceHost, WorkspaceInput};
use pr_platform_win::shell_workspace::pace::DragPacer;
use pr_platform_win::shell_workspace::paint::{paint, paint_crop, paint_grid, paint_navigator};
use pr_platform_win::win32::messages::{
    WM_CAPTURECHANGED, WM_ENABLE, WM_ENTERSIZEMOVE, WM_EXITSIZEMOVE, WM_LBUTTONDBLCLK, WM_LBUTTONDOWN, WM_LBUTTONUP,
    WM_MBUTTONDBLCLK, WM_MBUTTONDOWN, WM_MBUTTONUP, WM_MOUSEHWHEEL, WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_RBUTTONDBLCLK,
    WM_RBUTTONDOWN, WM_RBUTTONUP, WM_XBUTTONDBLCLK, WM_XBUTTONDOWN, WM_XBUTTONUP,
};
use viewing_fakes::FakeHostClock;

const CLIENT: SizeD = SizeD {
    width: 800.0,
    height: 600.0,
};
/// On the left panel (its strip ends at 12).
const ON_PANEL: (i16, i16) = (100, 200);
/// In the middle of the photo.
const ON_PHOTO: (i16, i16) = (500, 200);
const TOOLBAR: RectD = RectD {
    x: 8.0,
    y: 8.0,
    width: 211.0,
    height: 40.0,
};

/// Every mouse message with the answer of a swallowed one.
const OTHER_MESSAGES: [(u32, isize); 10] = [
    (WM_LBUTTONDOWN, 0),
    (WM_LBUTTONDBLCLK, 0),
    (WM_RBUTTONDOWN, 0),
    (WM_RBUTTONUP, 0),
    (WM_RBUTTONDBLCLK, 0),
    (WM_MBUTTONDOWN, 0),
    (WM_MBUTTONUP, 0),
    (WM_XBUTTONDOWN, 1),
    (WM_XBUTTONUP, 1),
    (WM_MOUSEWHEEL, 0),
];

#[derive(Default)]
struct FakeHost {
    scene: Rc<Scene>,
    area: Option<RectD>,
    outcomes: RefCell<Vec<(Outcome, Option<RectD>)>>,
    stops: Cell<usize>,
    grid: Cell<bool>,
    loops_entered: Cell<usize>,
    /// The presses and the scene requests, in order.
    log: RefCell<Vec<&'static str>>,
}

impl WorkspaceHost for FakeHost {
    fn scene(&self) -> Rc<Scene> {
        self.log.borrow_mut().push("scene");
        Rc::clone(&self.scene)
    }
    fn image_area(&self) -> Option<RectD> {
        self.area
    }
    fn owns_centre(&self) -> bool {
        self.grid.get()
    }
    fn press_began(&self) {
        self.log.borrow_mut().push("press");
    }
    fn stop_glide(&self) {
        self.stops.set(self.stops.get() + 1);
    }
    fn outcome(&self, outcome: Outcome, item: Option<RectD>, _anchor: PointD) {
        self.outcomes.borrow_mut().push((outcome, item));
    }
    fn hover_changed(&self) {}
    fn relay_mouse(&self, _message: u32, _wparam: usize, _lparam: isize) {}
    fn foreign_loop_entered(&self) {
        self.loops_entered.set(self.loops_entered.get() + 1);
    }
}

fn packed((x, y): (i16, i16)) -> isize {
    (isize::from(y) << 16) | (x as u16) as isize
}

struct Rig {
    window: Rc<FakeShellWindow>,
    host: Rc<FakeHost>,
    input: Rc<WorkspaceInput>,
}

fn info(layout: LayoutChoice) -> FrameInfo {
    FrameInfo {
        chrome: Chrome {
            settings: WorkspaceSettings {
                layout,
                ..WorkspaceSettings::default()
            },
            module: WorkspaceModule::Library,
            view: WorkspaceView::Loupe,
            fullscreen: false,
            wanted_side: None,
        },
        switch_available: true,
        has_images: true,
        develop_available: true,
        cropping: false,
        masking: false,
        picking: false,
        guiding: false,
        edit_param: None,
        edit_photo: None,
        value_unnamed: false,
        language: "en".to_owned(),
    }
}

fn rig(layout: LayoutChoice) -> Rig {
    let info = info(layout);
    let area = (layout == LayoutChoice::Workspace).then(|| compute(CLIENT, 1.0, &info.chrome).image_area);
    rig_over(build_scene(&info, CLIENT, 1.0, Some(TOOLBAR)), area)
}

/// A fixed clock: every press comes at once, so a second one at the same place is a double click.
fn environment() -> ShellInputEnvironment {
    ShellInputEnvironment {
        message_time: Box::new(|| 1000),
        double_click_time_ms: Box::new(|| 500),
        double_click_size_pixels: Box::new(|_| (4, 4)),
        ..ShellInputEnvironment::default()
    }
}

fn rig_over(scene: Scene, area: Option<RectD>) -> Rig {
    let window = Rc::new(FakeShellWindow::default());
    let host = Rc::new(FakeHost {
        scene: Rc::new(scene),
        area,
        ..FakeHost::default()
    });
    let weak: Weak<FakeHost> = Rc::downgrade(&host);
    let input = WorkspaceInput::new(Rc::clone(&window) as Rc<dyn ShellWindowApi>, weak);
    let input = Rc::new(input.with_environment(environment()));
    Rig { window, host, input }
}

impl Rig {
    fn send(&self, msg: u32, lparam: isize) -> Option<isize> {
        self.send_with(msg, 0, lparam)
    }

    fn send_with(&self, msg: u32, wparam: usize, lparam: isize) -> Option<isize> {
        self.input.try_handle(&WindowMessage {
            hwnd: self.window.handle,
            msg,
            wparam,
            lparam,
        })
    }

    fn at(&self, msg: u32, point: (i16, i16)) -> Option<isize> {
        self.send(msg, packed(point))
    }

    fn outcomes(&self) -> Vec<Outcome> {
        self.host
            .outcomes
            .borrow()
            .iter()
            .map(|(outcome, _)| *outcome)
            .collect()
    }

    fn switch_centre(&self) -> (i16, i16) {
        let (item, _) = self
            .host
            .scene
            .items()
            .find(|(item, _)| action(item.id) == Some(FrameAction::SwitchLayout))
            .expect("switch button");
        (
            (item.rect.x + item.rect.width / 2.0) as i16,
            (item.rect.y + item.rect.height / 2.0) as i16,
        )
    }

    /// The frame actions of the clicks.
    fn performed(&self) -> Vec<FrameAction> {
        self.outcomes()
            .into_iter()
            .filter_map(|outcome| match outcome {
                Outcome::Click { id, .. } => action(id),
                _ => None,
            })
            .collect()
    }
}

#[test]
fn an_image_pan_passes_through_a_panel() {
    let rig = rig(LayoutChoice::Workspace);
    rig.window.captured.set(true); // the pan holds the capture

    for (msg, _) in OTHER_MESSAGES {
        assert_eq!(rig.at(msg, ON_PANEL), None, "{msg:#x}");
    }
    assert_eq!(rig.at(WM_MOUSEMOVE, ON_PANEL), None);
    assert_eq!(rig.at(WM_LBUTTONUP, ON_PANEL), None);
    assert_eq!(rig.host.stops.get(), 0);
}

#[test]
fn a_panel_press_never_reaches_the_photo() {
    let rig = rig(LayoutChoice::Workspace);

    for (msg, answer) in OTHER_MESSAGES.into_iter().chain([(WM_MOUSEHWHEEL, 0)]) {
        assert_eq!(rig.at(msg, ON_PANEL), Some(answer), "{msg:#x}");
        assert_eq!(rig.at(msg, ON_PHOTO), None, "{msg:#x}");
    }
    assert!(!rig.window.captured.get(), "a press on bare panel holds nothing");
    assert!(rig.performed().is_empty());
}

#[test]
fn a_menu_a_resize_and_a_dialog_are_foreign_loops_until_each_ends() {
    let rig = rig(LayoutChoice::Workspace);
    let loops = [
        ((WM_ENTERMENULOOP, 1), (WM_EXITMENULOOP, 1)),
        ((WM_ENTERSIZEMOVE, 0), (WM_EXITSIZEMOVE, 0)),
        // WM_ENABLE: wparam 0 disables the window, 1 enables it again.
        ((WM_ENABLE, 0), (WM_ENABLE, 1)),
    ];
    for (index, ((enter, entering), (exit, leaving))) in loops.into_iter().enumerate() {
        assert!(!rig.input.in_foreign_loop(), "{enter:#x}");
        assert_eq!(rig.send_with(enter, entering, 0), None, "{enter:#x}");
        assert!(rig.input.in_foreign_loop(), "{enter:#x}");
        assert_eq!(rig.host.loops_entered.get(), index + 1, "{enter:#x}");
        assert_eq!(rig.send_with(exit, leaving, 0), None, "{exit:#x}");
        assert!(!rig.input.in_foreign_loop(), "{exit:#x}");
    }

    // The system menu starts a move: the end of one loop leaves the other.
    rig.send(WM_ENTERMENULOOP, 0);
    rig.send(WM_ENTERSIZEMOVE, 0);
    rig.send(WM_EXITMENULOOP, 0);
    assert!(rig.input.in_foreign_loop());
    rig.send(WM_EXITSIZEMOVE, 0);
    assert!(!rig.input.in_foreign_loop());
}

#[test]
fn a_press_outside_the_photo_stops_the_glide() {
    let rig = rig(LayoutChoice::Workspace);
    rig.at(WM_LBUTTONDOWN, ON_PHOTO);
    assert_eq!(rig.host.stops.get(), 0);
    rig.at(WM_LBUTTONDOWN, ON_PANEL);
    rig.at(WM_RBUTTONDOWN, ON_PANEL);
    assert_eq!(rig.host.stops.get(), 2);
}

#[test]
fn every_button_down_is_told_before_the_scene_is_asked_for() {
    const DOWNS: [u32; 8] = [
        WM_LBUTTONDOWN,
        WM_LBUTTONDBLCLK,
        WM_RBUTTONDOWN,
        WM_RBUTTONDBLCLK,
        WM_MBUTTONDOWN,
        WM_MBUTTONDBLCLK,
        WM_XBUTTONDOWN,
        WM_XBUTTONDBLCLK,
    ];
    for holding in [false, true] {
        for msg in DOWNS {
            let rig = rig(LayoutChoice::Workspace);
            if holding {
                rig.at(WM_LBUTTONDOWN, rig.switch_centre());
                rig.host.log.borrow_mut().clear();
            }
            rig.at(msg, ON_PANEL);
            let log = rig.host.log.borrow();
            assert_eq!(log.first(), Some(&"press"), "{msg:#x} holding {holding}");
            assert_eq!(log.iter().filter(|entry| **entry == "press").count(), 1, "{msg:#x}");
        }
    }

    let rig = rig(LayoutChoice::Workspace);
    for msg in [
        WM_MOUSEMOVE,
        WM_LBUTTONUP,
        WM_RBUTTONUP,
        WM_MBUTTONUP,
        WM_XBUTTONUP,
        WM_MOUSEWHEEL,
        WM_MOUSEHWHEEL,
    ] {
        rig.at(msg, ON_PANEL);
        assert!(!rig.host.log.borrow().contains(&"press"), "{msg:#x}");
    }
}

#[test]
fn a_release_without_a_swallowed_press_passes() {
    let rig = rig(LayoutChoice::Workspace);
    assert_eq!(rig.at(WM_LBUTTONUP, ON_PANEL), None);
}

#[test]
fn a_click_on_the_switch_runs_it_once_also_when_our_release_reports_the_capture() {
    let rig = rig(LayoutChoice::Workspace);
    let input = Rc::downgrade(&rig.input);
    *rig.window.on_release.borrow_mut() = Some(Box::new(move || {
        let input = input.upgrade().expect("input");
        input.try_handle(&WindowMessage {
            hwnd: 7,
            msg: WM_CAPTURECHANGED,
            wparam: 0,
            lparam: 0,
        });
    }));
    let centre = rig.switch_centre();

    assert_eq!(rig.at(WM_LBUTTONDOWN, centre), Some(0));
    assert!(rig.window.captured.get());
    assert_eq!(rig.at(WM_MOUSEMOVE, ON_PHOTO), Some(0), "our own drag");
    assert_eq!(rig.at(WM_MOUSEMOVE, centre), Some(0));
    assert_eq!(rig.at(WM_LBUTTONUP, centre), Some(0));

    assert!(!rig.window.captured.get());
    assert_eq!(rig.performed(), [FrameAction::SwitchLayout]);
}

#[test]
fn a_release_off_the_button_runs_nothing() {
    let rig = rig(LayoutChoice::Workspace);
    assert_eq!(rig.at(WM_LBUTTONDOWN, rig.switch_centre()), Some(0));
    assert_eq!(rig.at(WM_LBUTTONUP, ON_PHOTO), Some(0));
    assert!(rig.performed().is_empty());
}

#[test]
fn a_stolen_capture_or_a_cancel_drops_the_press() {
    let rig = rig(LayoutChoice::Workspace);
    let centre = rig.switch_centre();
    rig.at(WM_LBUTTONDOWN, centre);
    assert_eq!(rig.send(WM_CAPTURECHANGED, 99), None);
    rig.window.captured.set(false);
    assert_eq!(rig.at(WM_LBUTTONUP, centre), None);

    rig.at(WM_LBUTTONDOWN, centre);
    rig.input.cancel();
    assert!(!rig.window.captured.get());
    assert_eq!(rig.at(WM_LBUTTONUP, centre), None);
    assert!(rig.performed().is_empty());
}

#[test]
fn classic_takes_only_a_press_on_the_switch_button() {
    let rig = rig(LayoutChoice::Classic);
    for (msg, _) in OTHER_MESSAGES.into_iter().chain([(WM_MOUSEHWHEEL, 0)]) {
        assert_eq!(rig.at(msg, ON_PANEL), None, "{msg:#x}");
    }
    let centre = rig.switch_centre();
    assert_eq!(rig.at(WM_LBUTTONDOWN, centre), Some(0));
    assert_eq!(rig.at(WM_LBUTTONUP, centre), Some(0));
    assert_eq!(rig.performed(), [FrameAction::SwitchLayout]);
}

#[test]
fn the_classic_switch_button_keeps_its_rounded_fills() {
    let scene = build_scene(&info(LayoutChoice::Classic), CLIENT, 1.0, Some(TOOLBAR));
    let id = scene.items().next().expect("switch button").0.id;
    let palette = WorkspacePalette::default();
    let tint = |a: f32, color: ColorF| ColorF { a, ..color };
    for (hover, pressed, over) in [
        (None, None, None),
        (Some(id), None, Some(tint(0.15, palette.text))),
        (Some(id), Some(id), Some(tint(0.5, palette.accent))),
    ] {
        let mut context = RecordingDrawContext::new();

        paint(
            &mut context,
            None,
            &scene,
            hover,
            pressed,
            &FakeTextRenderer::new(),
            0.25,
        );

        let rounded: Vec<ColorF> = context
            .fills
            .iter()
            .filter(|fill| fill.rounded)
            .map(|fill| fill.color)
            .collect();
        let expected: Vec<ColorF> = [palette.bar].into_iter().chain(over).collect();
        assert_eq!(rounded, expected, "{hover:?} {pressed:?}");
    }
}

#[test]
fn the_workspace_draws_the_new_looks() {
    let layout = compute(CLIENT, 1.0, &info(LayoutChoice::Workspace).chrome);
    let develop_button = area(10.0, 50.0, 100.0, 24.0);
    let primary = area(10.0, 110.0, 200.0, 24.0);
    let progress = area(10.0, 150.0, 200.0, 24.0);
    let slider = area(10.0, 190.0, 200.0, 24.0);
    let active_button = area(10.0, 230.0, 100.0, 24.0);
    let button = |text: &str| ItemKind::Button {
        text: text.to_owned(),
        active: false,
    };
    let develop_owner = PanelKind::Develop.owner();
    let items = [
        (develop_owner, develop_button, button("Auto")),
        (
            PanelKind::ToolSort.owner(),
            area(10.0, 80.0, 100.0, 24.0),
            button("Sort"),
        ),
        (
            develop_owner,
            area(120.0, 50.0, 24.0, 24.0),
            ItemKind::Icon {
                icon: IconKind::Settings,
                active: false,
            },
        ),
        (develop_owner, primary, ItemKind::Primary { text: "Go".to_owned() }),
        (develop_owner, progress, ItemKind::Progress { fraction: Some(0.5) }),
        (
            develop_owner,
            slider,
            ItemKind::Slider {
                value: 0.5,
                min: 0.0,
                max: 1.0,
            },
        ),
        (
            develop_owner,
            active_button,
            ItemKind::Button {
                text: "Active".to_owned(),
                active: true,
            },
        ),
    ];
    let mut scene = Scene::default();
    let mut slider_id = None;
    for (index, (owner, rect, kind)) in (0..).zip(items) {
        let id = WidgetId { owner, index };
        if rect == slider {
            slider_id = Some(id);
        }
        scene.push(SceneItem {
            id,
            rect,
            kind,
            enabled: true,
        });
    }
    let palette = WorkspacePalette::default();
    let mut context = RecordingDrawContext::new();

    paint(
        &mut context,
        Some(&layout),
        &scene,
        slider_id,
        None,
        &FakeTextRenderer::new(),
        0.25,
    );

    let rounded: Vec<(RectD, ColorF)> = context
        .fills
        .iter()
        .filter(|fill| fill.rounded)
        .map(|fill| (fill.rect, fill.color))
        .collect();
    assert_eq!(
        rounded,
        [
            (develop_button, palette.button),
            (primary, palette.primary),
            (area(10.0, 160.0, 200.0, 4.0), palette.canvas),
            (area(10.0, 160.0, 100.0, 4.0), palette.primary),
            (active_button, palette.button_active),
        ]
    );
    let ink = |label: &str| {
        context
            .texts
            .iter()
            .find(|(text, ..)| text == label)
            .map(|(_, _, color, _)| *color)
    };
    assert_eq!(ink("Go"), Some(palette.primary_text));
    assert_eq!(ink("Active"), Some(palette.bright));
    let knob = context
        .fills
        .iter()
        .find(|fill| fill.color == palette.bright)
        .expect("lit knob");
    assert_eq!((knob.rect.y, knob.rect.height), (slider.y, slider.height));
    assert!(
        context
            .fills
            .iter()
            .any(|fill| fill.color == palette.accent && fill.rect == area(10.0, 200.5, 200.0, 3.0))
    );
}

#[test]
fn the_frame_is_drawn_around_the_photo_with_balanced_clips() {
    let info = info(LayoutChoice::Workspace);
    let layout = compute(CLIENT, 1.0, &info.chrome);
    let scene = build_scene(&info, CLIENT, 1.0, None);
    let mut context = RecordingDrawContext::new();

    paint(
        &mut context,
        Some(&layout),
        &scene,
        None,
        None,
        &FakeTextRenderer::new(),
        0.25,
    );

    assert_eq!(context.clip_depth(), 0);
    let area = layout.image_area;
    for fill in &context.fills {
        let r = fill.rect;
        assert!(
            r.right() <= area.x || r.x >= area.right() || r.bottom() <= area.y || r.y >= area.bottom(),
            "{r:?} covers the photo"
        );
    }
    assert!(context.texts.iter().any(|(text, ..)| text == "Library"));
}

const SLIDER: WidgetId = WidgetId { owner: 19, index: 0 };
const PANEL_GROUP: GroupId = GroupId(2);
const GRID_GROUP: GroupId = GroupId(4);
/// On the slider of the panel.
const ON_SLIDER: (i16, i16) = (50, 110);
/// Under the slider, still in the panel's group.
const IN_GROUP: (i16, i16) = (50, 300);
/// In a group inside the image area (the grid).
const IN_GRID: (i16, i16) = (600, 300);

fn area(x: f64, y: f64, width: f64, height: f64) -> RectD {
    RectD { x, y, width, height }
}

/// A slider in a scrolled panel left of the photo, and a scroll group inside the image area.
fn panel_rig() -> Rig {
    let mut scene = Scene::default();
    scene.begin_group(PANEL_GROUP, area(20.0, 100.0, 200.0, 300.0), PointD::default());
    scene.push(SceneItem {
        id: SLIDER,
        rect: area(30.0, 100.0, 150.0, 20.0),
        kind: ItemKind::Slider {
            value: 0.0,
            min: -1.0,
            max: 1.0,
        },
        enabled: true,
    });
    scene.end_group();
    scene.begin_group(GRID_GROUP, area(500.0, 200.0, 200.0, 200.0), PointD::default());
    scene.end_group();
    rig_over(scene, Some(area(250.0, 0.0, 550.0, 600.0)))
}

fn wheel(rig: &Rig, point: (i16, i16), delta: i16, keys: usize) -> Option<isize> {
    let wparam = (usize::from(delta as u16) << 16) | keys;
    rig.send_with(WM_MOUSEWHEEL, wparam, packed(point))
}

#[test]
fn the_wheel_scrolls_a_group_and_ctrl_resizes_it() {
    let rig = panel_rig();

    assert_eq!(wheel(&rig, IN_GROUP, 120, 0), Some(0));
    assert_eq!(wheel(&rig, IN_GRID, -120, 0), Some(0), "a group inside the image area");
    assert_eq!(wheel(&rig, IN_GRID, 120, 0x0008), Some(0));
    assert_eq!(wheel(&rig, (400, 100), 120, 0), None, "the photo");

    assert_eq!(
        rig.outcomes(),
        [
            Outcome::Scroll {
                group: PANEL_GROUP,
                delta: -48.0
            },
            Outcome::Scroll {
                group: GRID_GROUP,
                delta: 48.0
            },
            Outcome::Resize {
                group: GRID_GROUP,
                steps: 1
            },
        ]
    );
}

#[test]
fn over_a_painted_area_the_ring_follows_the_pointer_and_the_wheel_sizes_the_brush() {
    let id = WidgetId {
        owner: PanelKind::MaskOverlay.owner(),
        index: 0,
    };
    let mut scene = Scene::default();
    scene.push(SceneItem {
        id,
        rect: area(250.0, 0.0, 550.0, 600.0),
        kind: ItemKind::PaintArea,
        enabled: true,
    });
    let rig = rig_over(scene, Some(area(250.0, 0.0, 550.0, 600.0)));
    // The tool owns the photo.
    rig.host.grid.set(true);

    rig.at(WM_MOUSEMOVE, ON_PHOTO);
    assert_eq!(rig.input.brush_pointer(), Some(PointD { x: 500.0, y: 200.0 }));
    assert_eq!(wheel(&rig, ON_PHOTO, 120, 0), Some(0), "no zoom of the photo");
    assert_eq!(rig.outcomes(), [Outcome::BrushSize { id, steps: 1 }]);

    rig.at(WM_LBUTTONDOWN, ON_PHOTO);
    // A press keeps the ring where the pointer has left the area.
    rig.at(WM_MOUSEMOVE, ON_PANEL);
    assert_eq!(rig.input.brush_pointer(), Some(PointD { x: 100.0, y: 200.0 }));
    assert_eq!(wheel(&rig, ON_PHOTO, 120, 0), Some(0), "swallowed while painting");
    rig.at(WM_LBUTTONUP, ON_PANEL);
    assert_eq!(
        rig.outcomes()
            .iter()
            .filter(|outcome| matches!(outcome, Outcome::BrushSize { .. }))
            .count(),
        1
    );
    rig.at(WM_MOUSEMOVE, ON_PANEL);
    assert_eq!(rig.input.brush_pointer(), None);
}

#[test]
fn the_wheel_point_is_in_screen_pixels() {
    let rig = panel_rig();
    rig.window.dpi.set(1.5);
    rig.window.screen_offset.set(PointD { x: 1000.0, y: 200.0 });
    let on_screen = |(x, y): (i16, i16)| (x * 3 / 2 + 1000, y * 3 / 2 + 200);

    assert_eq!(wheel(&rig, on_screen(IN_GROUP), 120, 0), Some(0));
    assert_eq!(wheel(&rig, on_screen((400, 100)), 120, 0), None, "the photo");
    assert!(matches!(
        rig.outcomes()[..],
        [Outcome::Scroll { group: PANEL_GROUP, .. }]
    ));
}

#[test]
fn a_right_press_taken_by_the_frame_ends_there_also_over_the_photo() {
    let rig = panel_rig();
    let over_photo = (400, 100);

    assert_eq!(rig.at(WM_RBUTTONDOWN, IN_GROUP), Some(0));
    assert_eq!(rig.at(WM_RBUTTONUP, over_photo), Some(0), "no menu of the photo");

    // Pressed while a slider is dragged.
    assert_eq!(rig.at(WM_LBUTTONDOWN, ON_SLIDER), Some(0));
    assert_eq!(rig.at(WM_RBUTTONDOWN, over_photo), Some(0));
    assert_eq!(rig.at(WM_LBUTTONUP, ON_SLIDER), Some(0));
    assert_eq!(rig.at(WM_RBUTTONUP, over_photo), Some(0));

    assert_eq!(rig.at(WM_RBUTTONDOWN, over_photo), None);
    assert_eq!(rig.at(WM_RBUTTONUP, over_photo), None, "the photo's own click");
}

#[test]
fn a_right_click_on_an_item_asks_for_its_context() {
    let rig = panel_rig();

    assert_eq!(rig.at(WM_RBUTTONDOWN, ON_SLIDER), Some(0));
    assert_eq!(rig.at(WM_LBUTTONUP, ON_SLIDER), None, "not the button that is down");
    assert_eq!(rig.at(WM_RBUTTONUP, ON_SLIDER), Some(0));
    assert_eq!(rig.at(WM_RBUTTONDOWN, IN_GROUP), Some(0), "beside every item");
    assert_eq!(rig.at(WM_RBUTTONUP, IN_GROUP), Some(0));

    let at = PointD { x: 50.0, y: 110.0 };
    assert_eq!(rig.outcomes(), [Outcome::Context { id: SLIDER, at }]);
    assert!(!rig.window.captured.get());
}

#[test]
fn a_ctrl_click_and_a_double_click_are_told_apart() {
    let rig = panel_rig();

    rig.send_with(WM_LBUTTONDOWN, 0x0008, packed(ON_SLIDER));
    rig.at(WM_LBUTTONUP, ON_SLIDER);
    let on_slider = PointD { x: 50.0, y: 110.0 };
    assert_eq!(
        rig.outcomes(),
        [Outcome::Click {
            id: SLIDER,
            at: on_slider,
            ctrl: true,
            shift: false,
        }]
    );

    let rig = panel_rig();
    for _ in 0..2 {
        rig.at(WM_LBUTTONDOWN, ON_SLIDER);
        rig.at(WM_LBUTTONUP, ON_SLIDER);
    }
    assert_eq!(
        rig.outcomes(),
        [
            Outcome::Click {
                id: SLIDER,
                at: on_slider,
                ctrl: false,
                shift: false,
            },
            Outcome::DoubleClick(SLIDER)
        ]
    );
    assert!(!rig.window.captured.get());
}

#[test]
fn a_shift_click_is_passed_on_and_is_not_half_of_a_double_click() {
    let rig = panel_rig();
    // MK_SHIFT
    for _ in 0..2 {
        rig.send_with(WM_LBUTTONDOWN, 0x0004, packed(ON_SLIDER));
        rig.at(WM_LBUTTONUP, ON_SLIDER);
    }
    let click = Outcome::Click {
        id: SLIDER,
        at: PointD { x: 50.0, y: 110.0 },
        ctrl: false,
        shift: true,
    };
    assert_eq!(rig.outcomes(), [click, click]);
}

#[test]
fn a_slider_drag_ends_or_is_cancelled() {
    let rig = panel_rig();
    let from = PointD { x: 50.0, y: 110.0 };
    let at = PointD { x: 90.0, y: 110.0 };

    rig.at(WM_LBUTTONDOWN, ON_SLIDER);
    rig.at(WM_MOUSEMOVE, (90, 110));
    rig.at(WM_LBUTTONUP, (90, 110));
    rig.at(WM_LBUTTONDOWN, ON_SLIDER);
    rig.at(WM_MOUSEMOVE, (90, 110));
    rig.send(WM_CAPTURECHANGED, 99);

    let drag = Outcome::Drag { id: SLIDER, from, at };
    let outcomes = rig.outcomes();
    assert_eq!(outcomes[..2], [drag, Outcome::DragEnd { id: SLIDER, at }]);
    assert_eq!(outcomes.last(), Some(&Outcome::DragCancel(SLIDER)));
    assert_eq!(rig.host.outcomes.borrow()[0].1, Some(area(30.0, 100.0, 150.0, 20.0)));
}

/// An uploaded picture and the cache that always has it.
struct Uploaded;

impl GpuImage for Uploaded {
    fn pixel_buffer_id(&self) -> i64 {
        0
    }
    fn pixel_width(&self) -> i32 {
        0
    }
    fn pixel_height(&self) -> i32 {
        0
    }
    fn gpu_bytes(&self) -> i64 {
        0
    }
    fn as_any(&self) -> &dyn Any {
        self
    }
}

impl GpuImageCache for Uploaded {
    fn get_or_upload(&self, _pixels: &PixelBuffer) -> Result<Rc<dyn GpuImage>, RenderError> {
        Ok(Rc::new(Uploaded))
    }
    fn prefetch(&self, _pixels: &Arc<PixelBuffer>) -> Result<(), RenderError> {
        Ok(())
    }
    fn retain(&self, _pixel_buffer_ids: &[i64]) -> Result<(), RenderError> {
        Ok(())
    }
    fn budget_bytes(&self) -> i64 {
        0
    }
    fn set_budget_bytes(&self, _value: i64) -> Result<(), RenderError> {
        Ok(())
    }
    fn clear(&self) {}
}

#[test]
fn the_navigator_never_stretches_a_picture_of_another_shape() {
    // The items of a 3:2 photo.
    let drag_area = area(10.0, 20.0, 150.0, 100.0);
    let mut scene = Scene::default();
    for (index, rect, kind) in [
        (navigator::FRAME_INDEX, area(20.0, 30.0, 50.0, 40.0), ItemKind::Outline),
        (navigator::PICTURE_INDEX, drag_area, ItemKind::DragArea),
    ] {
        let id = WidgetId {
            owner: PanelKind::Navigator.owner(),
            index,
        };
        scene.push(SceneItem {
            id,
            rect,
            kind,
            enabled: true,
        });
    }
    let drawn = |width, height| {
        let pixels = PixelBuffer::allocate(width, height, PixelLayout::Bgr32).expect("pixels");
        let mut context = RecordingDrawContext::new();
        paint_navigator(&mut context, &scene, &Uploaded, &pixels);
        (context.images, context.strokes.len())
    };

    // The same shape, off by the rounding of a preview.
    let (images, frames) = drawn(301, 200);
    assert_eq!((images.len(), frames), (1, 1));

    // The next photo is upright: kept upright in the middle, without the old frame.
    let (images, frames) = drawn(200, 400);
    assert_eq!(images, [area(60.0, 20.0, 50.0, 100.0)]);
    assert_eq!(frames, 0);
}

type Taken = Rc<RefCell<Vec<i32>>>;

/// A pacer on a fake clock, and what its frame handler took.
fn pacer() -> (Rc<FakeHostClock>, Rc<DragPacer<i32>>, Taken) {
    let clock = FakeHostClock::new();
    let taken = Rc::new(RefCell::new(Vec::new()));
    let pacer = Rc::new_cyclic(|weak: &Weak<DragPacer<i32>>| {
        let weak = weak.clone();
        let taken = Rc::clone(&taken);
        let on_frame: Rc<dyn Fn()> = Rc::new(move || {
            if let Some(value) = weak.upgrade().and_then(|pacer| pacer.frame()) {
                taken.borrow_mut().push(value);
            }
        });
        DragPacer::new(Rc::clone(&clock) as Rc<dyn HostFrameClock>, on_frame)
    });
    (clock, pacer, taken)
}

#[test]
fn many_moves_in_a_frame_release_only_the_newest() {
    let (clock, pacer, taken) = pacer();

    for value in 1..=100 {
        pacer.push(value);
    }
    assert_eq!(clock.subscriber_count(), 1);
    assert!(taken.borrow().is_empty(), "nothing before the frame");
    clock.tick(0.0);

    assert_eq!(*taken.borrow(), [100]);
}

#[test]
fn an_idle_frame_leaves_the_clock_and_the_next_move_joins_again() {
    let (clock, pacer, taken) = pacer();
    pacer.push(1);
    clock.tick(0.0);
    clock.tick(16.0);
    assert_eq!(clock.subscriber_count(), 0);

    pacer.push(2);
    assert_eq!(clock.subscriber_count(), 1);
    clock.tick(32.0);

    assert_eq!(*taken.borrow(), [1, 2]);
}

#[test]
fn flush_returns_the_waiting_move_and_leaves_the_clock() {
    let (clock, pacer, taken) = pacer();
    pacer.push(7);

    assert_eq!(pacer.flush(), Some(7));
    assert_eq!(clock.subscriber_count(), 0);
    assert_eq!(pacer.flush(), None);
    clock.tick(0.0);
    assert!(taken.borrow().is_empty());
}

// ---- the grid (W8) ----------------------------------------------------------------------------------------------------------

#[test]
fn nothing_in_the_grid_reaches_the_photo_under_it() {
    let rig = rig(LayoutChoice::Workspace);
    for (message, _) in OTHER_MESSAGES {
        assert_eq!(rig.at(message, ON_PHOTO), None, "{message:#x} in the loupe");
    }
    assert_eq!(rig.at(WM_LBUTTONUP, ON_PHOTO), None);

    let grid = self::rig(LayoutChoice::Workspace);
    grid.host.grid.set(true);
    for (message, answer) in OTHER_MESSAGES {
        assert_eq!(grid.at(message, ON_PHOTO), Some(answer), "{message:#x}");
        // Ends a press.
        let _ = grid.at(WM_LBUTTONUP, ON_PHOTO);
        let _ = grid.at(WM_RBUTTONUP, ON_PHOTO);
    }
    assert_eq!(grid.at(WM_LBUTTONUP, ON_PHOTO), Some(0), "a release without a press");
    assert!(
        grid.outcomes()
            .iter()
            .all(|outcome| !matches!(outcome, Outcome::Click { .. }))
    );
}

#[test]
fn the_cells_are_painted_apart_from_the_frame() {
    let owner = PanelKind::Grid.owner();
    let cell = |owner: u16, index: u32| SceneItem {
        id: WidgetId { owner, index },
        rect: area(300.0, 100.0 + 50.0 * f64::from(index), 40.0, 40.0),
        kind: ItemKind::Thumbnail {
            path: format!("{index}.jpg"),
            selected: false,
            current: true,
            marked: false,
        },
        enabled: true,
    };
    let mut scene = Scene::default();
    scene.push(cell(owner, 0));
    scene.push(cell(PanelKind::Filmstrip.owner(), 1));

    // The frame of the current photo tells the cells apart.
    let drawn = |grid: bool| -> Vec<f64> {
        let mut context = RecordingDrawContext::new();
        let text = FakeTextRenderer::new();
        if grid {
            paint_grid(&mut context, &scene, None, None, &text);
        } else {
            paint(&mut context, None, &scene, None, None, &text, 0.25);
        }
        context.strokes.iter().map(|(rect, ..)| rect.y).collect()
    };
    assert_eq!(drawn(true), [100.0]);
    assert_eq!(drawn(false), [150.0]);
}

#[test]
fn a_row_is_drawn_from_its_left_edge_and_cut_at_its_end() {
    let label = "w".repeat(100);
    let mut scene = Scene::default();
    scene.push(SceneItem {
        id: WidgetId {
            owner: PanelKind::PhotoInfo.owner(),
            index: 10,
        },
        rect: area(100.0, 50.0, 234.0, 24.0),
        kind: ItemKind::Row { text: label.clone() },
        enabled: true,
    });
    let mut context = RecordingDrawContext::new();
    let text = FakeTextRenderer::new();

    paint(&mut context, None, &scene, None, None, &text, 0.25);

    let asked: Vec<(String, f64, TextTrimming)> = text
        .requests()
        .into_iter()
        .map(|(text, _, width, trimming)| (text, width, trimming))
        .collect();
    assert_eq!(asked, [(label, 222.0, TextTrimming::CharacterEllipsis)]);
    assert_eq!(context.texts[0].1.x, 106.0);
}

#[test]
fn the_parts_of_the_crop_frame_set_the_cursor() {
    let mut scene = Scene::default();
    for (index, part) in (0..).zip(CropPart::ALL) {
        scene.push(SceneItem {
            id: WidgetId {
                owner: PanelKind::Crop.owner(),
                index,
            },
            rect: area(300.0 + 20.0 * f64::from(index), 100.0, 20.0, 20.0),
            kind: ItemKind::CropPart(part),
            enabled: true,
        });
    }
    let rig = rig_over(scene, Some(area(212.0, 0.0, 400.0, 600.0)));
    rig.host.grid.set(true);

    let expected = [
        ShellCursor::SizeAll,
        ShellCursor::SizeWe,
        ShellCursor::SizeWe,
        ShellCursor::SizeNs,
        ShellCursor::SizeNs,
        ShellCursor::SizeNwse,
        ShellCursor::SizeNesw,
        ShellCursor::SizeNesw,
        ShellCursor::SizeNwse,
    ];
    for (x, cursor) in (310..).step_by(20).zip(expected) {
        rig.at(WM_MOUSEMOVE, (x, 110));
        assert_eq!(rig.window.cursor.get(), Some(cursor), "{x}");
    }

    // A drag keeps its cursor wherever the pointer goes.
    rig.at(WM_LBUTTONDOWN, (470, 110));
    rig.at(WM_MOUSEMOVE, (330, 110));
    assert_eq!(rig.window.cursor.get(), Some(ShellCursor::SizeNwse));
    rig.at(WM_LBUTTONUP, (330, 110));

    rig.at(WM_MOUSEMOVE, (330, 300));
    assert_eq!(rig.window.cursor.get(), Some(ShellCursor::Arrow));
}

#[test]
fn the_photo_outside_the_crop_frame_is_drawn_darker() {
    let photo = area(10.0, 20.0, 300.0, 200.0);
    let frame = crop::Frame {
        target: develop::Target {
            photo: "a.jpg".to_owned(),
            folder_epoch: 1,
            gesture: 1,
        },
        photo,
        kept: area(0.25, 0.0, 0.5, 0.5),
    };
    let mut context = RecordingDrawContext::new();

    paint_crop(&mut context, area(100.0, 0.0, 400.0, 400.0), &frame);

    // Below, left and right; nothing is left above the frame.
    let dimmed: Vec<RectD> = context.fills.iter().take(3).map(|fill| fill.rect).collect();
    assert_eq!(
        dimmed,
        [
            area(110.0, 120.0, 300.0, 100.0),
            area(110.0, 20.0, 75.0, 100.0),
            area(335.0, 20.0, 75.0, 100.0),
        ]
    );
    assert_eq!(context.strokes[0].0, area(185.0, 20.0, 150.0, 100.0));
    assert_eq!(context.clips, [area(100.0, 0.0, 400.0, 400.0)]);
}
