//! Rust-only (no C# counterpart): the frame of the workspace layout and the layout switch button as a scene
//! (ADR-D-2026-12-24, plan sections 1.4 and 1.5, step W5). The panels are in [`panels`](super::panels).

use pr_core::settings::workspace_settings::LayoutChoice;

use crate::input::primitives::{RectD, SizeD};
use crate::input::review_command::PanelToggle;
use crate::localization::workspace_texts::{self, WorkspaceText};
use crate::viewmodels::edit::KeyValue;

use super::layout::{Chrome, WorkspaceLayout, WorkspaceModule, WorkspaceView, compute};
use super::scene::{IconKind, ItemKind, Scene, SceneItem, WidgetId};
use super::toolbar::views;

/// Size of the layout switch button and of the icon buttons of the top bar, DIP.
pub const SWITCH_WIDTH: f64 = 34.0;
pub const SWITCH_HEIGHT: f64 = 32.0;
/// Space between two buttons, and between the Classic toolbar and the switch button.
pub const SWITCH_GAP: f64 = 4.0;

/// Width of a labelled button (a module or a view).
pub(crate) const LABEL_WIDTH: f64 = 80.0;
/// Narrowest client whose module buttons carry their name; below it they are icons. Narrower, the labelled buttons
/// would leave no room for the collapse tab before the four buttons of the right edge.
const MODULE_LABELS_MIN_WIDTH: f64 =
    2.0 * (SWITCH_GAP + LABEL_WIDTH) + HANDLE_WIDTH + 4.0 * (SWITCH_WIDTH + SWITCH_GAP);
/// Size of the tab that collapses the open top bar.
const HANDLE_WIDTH: f64 = 48.0;
const HANDLE_HEIGHT: f64 = 6.0;

/// The builder id of every item of the frame.
const OWNER: u16 = 1;
const SWITCH: u32 = 0;
const LIBRARY: u32 = 1;
const DEVELOP: u32 = 2;
pub(crate) const LOUPE: u32 = 3;
pub(crate) const COMPARE: u32 = 4;
pub(crate) const SURVEY: u32 = 5;
pub(crate) const GRID: u32 = 6;
const TOOLS: u32 = 7;
const SETTINGS: u32 = 8;
const OPEN_FOLDER: u32 = 9;
const PANEL_TOP: u32 = 10;
const PANEL_LEFT: u32 = 11;
const PANEL_RIGHT: u32 = 12;

/// What the frame shows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FrameInfo {
    pub chrome: Chrome,
    /// The workspace settings are connected, so the layout can be changed and remembered.
    pub switch_available: bool,
    pub has_images: bool,
    /// There is a photo and edits are connected.
    pub develop_available: bool,
    /// The crop frame is open: the centre takes every press.
    pub cropping: bool,
    /// The mask tool is open: the centre takes every press, too.
    pub masking: bool,
    /// The neutral point picker is open: the photo takes the press.
    pub picking: bool,
    /// The guided upright tool is open: the photo takes the press.
    pub guiding: bool,
    /// The parameter the edit keys change; `None` outside edit mode.
    pub edit_param: Option<KeyValue>,
    /// The photo edit mode is on.
    pub edit_photo: Option<String>,
    /// The status line does not name the chosen value: it reads Before, or that the sensor development runs or failed.
    pub value_unnamed: bool,
    /// UI language code.
    pub language: String,
}

/// What a click on an item of the frame does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FrameAction {
    SwitchLayout,
    Module(WorkspaceModule),
    View(WorkspaceView),
    Panel(PanelToggle),
    OpenFolder,
    Settings,
    Tools,
}

const fn widget(index: u32) -> WidgetId {
    WidgetId { owner: OWNER, index }
}

/// Rust-only: every item of the frame that has an [`action`].
pub fn ids() -> impl Iterator<Item = WidgetId> {
    (SWITCH..=PANEL_RIGHT).map(widget)
}

/// The action of an item of the frame.
pub fn action(id: WidgetId) -> Option<FrameAction> {
    if id.owner != OWNER {
        return None;
    }
    Some(match id.index {
        SWITCH => FrameAction::SwitchLayout,
        LIBRARY => FrameAction::Module(WorkspaceModule::Library),
        DEVELOP => FrameAction::Module(WorkspaceModule::Develop),
        LOUPE => FrameAction::View(WorkspaceView::Loupe),
        COMPARE => FrameAction::View(WorkspaceView::Compare),
        SURVEY => FrameAction::View(WorkspaceView::Survey),
        GRID => FrameAction::View(WorkspaceView::Grid),
        TOOLS => FrameAction::Tools,
        SETTINGS => FrameAction::Settings,
        OPEN_FOLDER => FrameAction::OpenFolder,
        PANEL_TOP => FrameAction::Panel(PanelToggle::Top),
        PANEL_LEFT => FrameAction::Panel(PanelToggle::Left),
        PANEL_RIGHT => FrameAction::Panel(PanelToggle::Right),
        _ => return None,
    })
}

/// The hover text of an item. `None` for the handles and for the open-folder, settings and tools buttons, whose texts are
/// those of the Classic toolbar (the shell has them).
pub fn tooltip(id: WidgetId, info: &FrameInfo) -> Option<String> {
    if id.owner != OWNER {
        return None;
    }
    let text = match id.index {
        SWITCH if info.chrome.settings.layout == LayoutChoice::Classic => WorkspaceText::SwitchToWorkspace,
        SWITCH => WorkspaceText::SwitchToClassic,
        LIBRARY => WorkspaceText::ModuleLibrary,
        DEVELOP => WorkspaceText::ModuleDevelop,
        LOUPE => WorkspaceText::ViewLoupe,
        COMPARE => WorkspaceText::ViewCompare,
        SURVEY => WorkspaceText::ViewSurvey,
        GRID => WorkspaceText::ViewGrid,
        _ => return None,
    };
    Some(workspace_texts::text_for(&info.language, text))
}

/// Where the switch button lies in Classic: just right of the toolbar, inside the client. `None` while the toolbar has
/// no size.
pub fn classic_switch_rect(toolbar: RectD, client: SizeD) -> Option<RectD> {
    if toolbar.width <= 0.0 || toolbar.height <= 0.0 {
        return None;
    }
    Some(RectD {
        x: (toolbar.right() + SWITCH_GAP).min(client.width - SWITCH_WIDTH).max(0.0),
        y: (toolbar.y + (toolbar.height - SWITCH_HEIGHT) / 2.0).max(0.0),
        width: SWITCH_WIDTH,
        height: SWITCH_HEIGHT,
    })
}

pub(crate) fn push(scene: &mut Scene, index: u32, rect: RectD, kind: ItemKind, enabled: bool) {
    scene.push(SceneItem {
        id: widget(index),
        rect,
        kind,
        enabled,
    });
}

fn switch_icon() -> ItemKind {
    ItemKind::Icon {
        icon: IconKind::Switch,
        active: false,
    }
}

/// The clickable items of the frame. In Classic only the switch button beside `classic_toolbar` (the box of the Classic
/// toolbar), not in full screen.
pub fn build_scene(info: &FrameInfo, client: SizeD, dpi_scale: f64, classic_toolbar: Option<RectD>) -> Scene {
    build_scene_in(info, client, dpi_scale, classic_toolbar, None)
}

/// [`build_scene`] with the view buttons in `view_bar`, the part of the toolbar the other segments leave; `None` = all
/// of the toolbar.
pub fn build_scene_in(
    info: &FrameInfo,
    client: SizeD,
    dpi_scale: f64,
    classic_toolbar: Option<RectD>,
    view_bar: Option<RectD>,
) -> Scene {
    let mut scene = Scene::default();
    if info.chrome.settings.layout == LayoutChoice::Classic {
        if info.switch_available
            && !info.chrome.fullscreen
            && let Some(rect) = classic_toolbar.and_then(|toolbar| classic_switch_rect(toolbar, client))
        {
            push(&mut scene, SWITCH, rect, switch_icon(), true);
        }
        return scene;
    }
    let layout = compute(client, dpi_scale, &info.chrome);
    if let Some(top) = layout.top_bar {
        if info.chrome.settings.panels.top {
            top_bar(&mut scene, info, top);
        } else {
            push(&mut scene, PANEL_TOP, top, ItemKind::Handle, true);
        }
    }
    side_strips(&mut scene, &layout);
    if let Some(bar) = layout.tool_bar {
        views::build(&mut scene, info, view_bar.unwrap_or(bar));
    }
    scene
}

fn top_bar(scene: &mut Scene, info: &FrameInfo, top: RectD) {
    let button = |x: f64, width: f64| RectD {
        x,
        y: top.y + (top.height - SWITCH_HEIGHT) / 2.0,
        width,
        height: SWITCH_HEIGHT,
    };

    let labels = top.width >= MODULE_LABELS_MIN_WIDTH;
    let module_width = if labels { LABEL_WIDTH } else { SWITCH_WIDTH };
    let mut left = top.x + SWITCH_GAP;
    for (index, module, icon, text, enabled) in [
        (
            LIBRARY,
            WorkspaceModule::Library,
            IconKind::Library,
            WorkspaceText::ModuleLibrary,
            true,
        ),
        (
            DEVELOP,
            WorkspaceModule::Develop,
            IconKind::Develop,
            WorkspaceText::ModuleDevelop,
            info.develop_available,
        ),
    ] {
        let active = info.chrome.module == module;
        let kind = if labels {
            ItemKind::Button {
                text: workspace_texts::text_for(&info.language, text),
                active,
            }
        } else {
            ItemKind::Icon { icon, active }
        };
        push(scene, index, button(left, module_width), kind, enabled);
        left += module_width + SWITCH_GAP;
    }

    // From the right edge inwards: the switch button is the outermost.
    let icon = |icon| ItemKind::Icon { icon, active: false };
    let mut x = top.right() - SWITCH_GAP - SWITCH_WIDTH;
    let mut right = top.right();
    for (index, kind) in [
        (SWITCH, switch_icon()),
        (TOOLS, icon(IconKind::Tools)),
        (SETTINGS, icon(IconKind::Settings)),
        (OPEN_FOLDER, icon(IconKind::OpenFolder)),
    ] {
        if index == SWITCH && !info.switch_available {
            continue;
        }
        push(scene, index, button(x, SWITCH_WIDTH), kind, true);
        right = x;
        x -= SWITCH_WIDTH + SWITCH_GAP;
    }

    // The tab that collapses the bar sits in the free middle, over no button.
    let left_end = left - SWITCH_GAP;
    if right - left_end >= HANDLE_WIDTH {
        let tab = RectD {
            x: (left_end + right - HANDLE_WIDTH) / 2.0,
            y: top.y,
            width: HANDLE_WIDTH,
            height: HANDLE_HEIGHT,
        };
        push(scene, PANEL_TOP, tab, ItemKind::Handle, true);
    }
}

fn side_strips(scene: &mut Scene, layout: &WorkspaceLayout) {
    for (index, strip) in [(PANEL_LEFT, layout.left_strip), (PANEL_RIGHT, layout.right_strip)] {
        if let Some(rect) = strip {
            push(scene, index, rect, ItemKind::Handle, true);
        }
    }
}
