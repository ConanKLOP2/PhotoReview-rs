//! The mouse and the drawing of the workspace frame (W5, Rust-only, no C# counterpart): a fake window and a fake frame;
//! no OS window.
#![cfg(windows)]

#[path = "common/overlay_fakes.rs"]
mod overlay_fakes;

use std::cell::{Cell, RefCell};
use std::rc::{Rc, Weak};

use overlay_fakes::{FakeShellWindow, FakeTextRenderer, RecordingDrawContext};
use pr_app::input::primitives::{PointD, RectD, SizeD};
use pr_app::workspace::frame::{FrameAction, FrameInfo, action, build_scene};
use pr_app::workspace::layout::{Chrome, WorkspaceModule, WorkspaceView, compute};
use pr_app::workspace::scene::Scene;
use pr_core::settings::workspace_settings::{LayoutChoice, WorkspaceSettings};
use pr_platform_win::host::contracts::{ShellWindowApi, WindowMessage, WindowMessageHandler};
use pr_platform_win::shell_workspace::input::{WorkspaceHost, WorkspaceInput};
use pr_platform_win::shell_workspace::paint::paint;
use pr_platform_win::win32::messages::{
    WM_CAPTURECHANGED, WM_LBUTTONDBLCLK, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MBUTTONDOWN, WM_MBUTTONUP, WM_MOUSEHWHEEL,
    WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_RBUTTONDBLCLK, WM_RBUTTONDOWN, WM_RBUTTONUP, WM_XBUTTONDOWN, WM_XBUTTONUP,
};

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
    performed: RefCell<Vec<FrameAction>>,
    stops: Cell<usize>,
}

impl WorkspaceHost for FakeHost {
    fn scene(&self) -> Rc<Scene> {
        Rc::clone(&self.scene)
    }
    fn image_area(&self) -> Option<RectD> {
        self.area
    }
    fn stop_glide(&self) {
        self.stops.set(self.stops.get() + 1);
    }
    fn perform(&self, action: FrameAction, _anchor: PointD) {
        self.performed.borrow_mut().push(action);
    }
    fn hover_changed(&self) {}
    fn relay_mouse(&self, _message: u32, _wparam: usize, _lparam: isize) {}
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
        },
        switch_available: true,
        has_images: true,
        develop_available: true,
        language: "en".to_owned(),
    }
}

fn rig(layout: LayoutChoice) -> Rig {
    let info = info(layout);
    let area = (layout == LayoutChoice::Workspace).then(|| compute(CLIENT, 1.0, &info.chrome).image_area);
    let window = Rc::new(FakeShellWindow::default());
    let host = Rc::new(FakeHost {
        scene: Rc::new(build_scene(&info, CLIENT, 1.0, Some(TOOLBAR))),
        area,
        ..FakeHost::default()
    });
    let weak: Weak<FakeHost> = Rc::downgrade(&host);
    let input = Rc::new(WorkspaceInput::new(Rc::clone(&window) as Rc<dyn ShellWindowApi>, weak));
    Rig { window, host, input }
}

impl Rig {
    fn send(&self, msg: u32, lparam: isize) -> Option<isize> {
        self.input.try_handle(&WindowMessage {
            hwnd: self.window.handle,
            msg,
            wparam: 0,
            lparam,
        })
    }

    fn at(&self, msg: u32, (x, y): (i16, i16)) -> Option<isize> {
        self.send(msg, (isize::from(y) << 16) | isize::from(x as u16))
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

    fn performed(&self) -> Vec<FrameAction> {
        self.host.performed.borrow().clone()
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
fn a_press_outside_the_photo_stops_the_glide() {
    let rig = rig(LayoutChoice::Workspace);
    rig.at(WM_LBUTTONDOWN, ON_PHOTO);
    assert_eq!(rig.host.stops.get(), 0);
    rig.at(WM_LBUTTONDOWN, ON_PANEL);
    rig.at(WM_RBUTTONDOWN, ON_PANEL);
    assert_eq!(rig.host.stops.get(), 2);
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
