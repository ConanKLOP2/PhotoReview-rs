//! The frame of the workspace layout and the layout switch (`docs/WORKSPACE-PLAN.md`, W5). Rust-only, no C# counterpart.

use pr_app::input::primitives::{PointD, RectD, SizeD};
use pr_app::input::review_command::PanelToggle;
use pr_app::overlay::tools_menu::{self, OverlayCommands};
use pr_app::workspace::frame::{
    FrameAction, FrameInfo, SWITCH_HEIGHT, SWITCH_WIDTH, action, build_scene, classic_switch_rect, tooltip,
};
use pr_app::workspace::layout::{Chrome, WorkspaceModule, WorkspaceView, compute};
use pr_app::workspace::scene::{Scene, SceneItem};
use pr_core::settings::workspace_settings::{LayoutChoice, PanelFlags, WorkspaceSettings};

const SIZES: [(f64, f64); 6] = [
    (320.0, 240.0),
    (360.0, 240.0),
    (634.0, 400.0),
    (960.0, 500.0),
    (1024.0, 720.0),
    (2560.0, 1400.0),
];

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

fn size(width: f64, height: f64) -> SizeD {
    SizeD { width, height }
}

fn items(scene: &Scene) -> Vec<SceneItem> {
    scene.items().map(|(item, _)| item.clone()).collect()
}

fn find(scene: &Scene, wanted: FrameAction) -> Option<SceneItem> {
    items(scene).into_iter().find(|item| action(item.id) == Some(wanted))
}

fn overlap(a: RectD, b: RectD) -> bool {
    a.x < b.right() - 1e-9 && b.x < a.right() - 1e-9 && a.y < b.bottom() - 1e-9 && b.y < a.bottom() - 1e-9
}

const TOOLBAR: RectD = RectD {
    x: 8.0,
    y: 8.0,
    width: 211.0,
    height: 40.0,
};

#[test]
fn the_classic_button_stands_right_of_the_toolbar_and_inside_the_client() {
    let client = size(320.0, 240.0);
    let rect = classic_switch_rect(TOOLBAR, client).expect("a button");
    assert_eq!((rect.x, rect.y), (223.0, 12.0));
    assert_eq!((rect.width, rect.height), (SWITCH_WIDTH, SWITCH_HEIGHT));

    let wide = RectD {
        width: 300.0,
        ..TOOLBAR
    };
    assert_eq!(classic_switch_rect(wide, client).map(|r| r.right()), Some(320.0));
    let none = RectD { width: 0.0, ..TOOLBAR };
    assert_eq!(classic_switch_rect(none, client), None);
}

#[test]
fn classic_has_only_the_switch_button() {
    let client = size(1024.0, 720.0);
    let shown = info(LayoutChoice::Classic);
    let scene = build_scene(&shown, client, 1.0, Some(TOOLBAR));
    assert_eq!(items(&scene).len(), 1);
    assert!(find(&scene, FrameAction::SwitchLayout).is_some());

    let mut unconnected = shown.clone();
    unconnected.switch_available = false;
    let mut fullscreen = shown.clone();
    fullscreen.chrome.fullscreen = true;
    assert!(items(&build_scene(&unconnected, client, 1.0, Some(TOOLBAR))).is_empty());
    assert!(items(&build_scene(&fullscreen, client, 1.0, Some(TOOLBAR))).is_empty());
    assert!(items(&build_scene(&shown, client, 1.0, None)).is_empty());
}

#[test]
fn workspace_items_fit_the_client_without_overlap_and_off_the_photo() {
    for (width, height) in SIZES {
        for dpi in [1.0, 1.5, 2.0] {
            for module in [WorkspaceModule::Library, WorkspaceModule::Develop] {
                let mut shown = info(LayoutChoice::Workspace);
                shown.chrome.module = module;
                let at = format!("{width}x{height} at {dpi}");
                let area = compute(size(width, height), dpi, &shown.chrome).image_area;
                let all = items(&build_scene(&shown, size(width, height), dpi, None));

                for (index, item) in all.iter().enumerate() {
                    let r = item.rect;
                    assert!(r.width > 0.0 && r.height > 0.0, "{at}: {item:?}");
                    assert!(
                        r.x >= 0.0 && r.y >= 0.0 && r.right() <= width + 1e-9 && r.bottom() <= height + 1e-9,
                        "{at}: {item:?}"
                    );
                    assert!(!overlap(r, area), "{at}: {item:?} covers the photo");
                    for other in &all[index + 1..] {
                        assert!(!overlap(r, other.rect), "{at}: {item:?} and {other:?}");
                    }
                }
                let mut expected = vec![
                    FrameAction::SwitchLayout,
                    FrameAction::Tools,
                    FrameAction::Settings,
                    FrameAction::OpenFolder,
                    FrameAction::Module(WorkspaceModule::Library),
                    FrameAction::Module(WorkspaceModule::Develop),
                ];
                // A 240-high window has no room for the toolbar under the photo.
                if height >= 272.0 {
                    expected.extend(
                        [WorkspaceView::Loupe, WorkspaceView::Compare, WorkspaceView::Survey].map(FrameAction::View),
                    );
                }
                for wanted in expected {
                    assert!(
                        all.iter().any(|item| action(item.id) == Some(wanted)),
                        "{at}: {wanted:?} is missing"
                    );
                }
                let switch = all
                    .iter()
                    .find(|item| action(item.id) == Some(FrameAction::SwitchLayout))
                    .expect("switch");
                assert!(
                    all.iter()
                        .filter(|item| item.rect.y < 36.0 && item.rect.height == SWITCH_HEIGHT)
                        .all(|item| item.rect.x <= switch.rect.x),
                    "{at}: the switch button is the outermost"
                );
            }
        }
    }
}

#[test]
fn the_open_top_bar_has_its_collapse_tab_at_every_width() {
    let shown = info(LayoutChoice::Workspace);
    for width in (320_u16..=640).map(f64::from) {
        let scene = build_scene(&shown, size(width, 400.0), 1.0, None);
        let tab = find(&scene, FrameAction::Panel(PanelToggle::Top)).unwrap_or_else(|| panic!("no tab at {width}"));
        for item in items(&scene) {
            assert!(item.id == tab.id || !overlap(tab.rect, item.rect), "{width}: {item:?}");
        }
    }
}

#[test]
fn a_collapsed_top_bar_is_one_handle_and_the_strips_open_their_panels() {
    let mut shown = info(LayoutChoice::Workspace);
    shown.chrome.settings.panels = PanelFlags {
        top: false,
        left: false,
        ..shown.chrome.settings.panels
    };
    let scene = build_scene(&shown, size(1024.0, 720.0), 1.0, None);

    let top = scene.hit(PointD { x: 500.0, y: 4.0 }).expect("the strip");
    assert_eq!(action(top.id), Some(FrameAction::Panel(PanelToggle::Top)));
    assert_eq!((top.rect.width, top.rect.height), (1024.0, 8.0));
    assert!(find(&scene, FrameAction::SwitchLayout).is_none());
    for (x, panel) in [(5.0, PanelToggle::Left), (1019.0, PanelToggle::Right)] {
        let strip = scene.hit(PointD { x, y: 300.0 }).expect("a strip");
        assert_eq!(action(strip.id), Some(FrameAction::Panel(panel)));
    }
}

#[test]
fn the_grid_and_develop_need_a_photo() {
    let mut shown = info(LayoutChoice::Workspace);
    shown.has_images = false;
    shown.develop_available = false;
    let scene = build_scene(&shown, size(1024.0, 720.0), 1.0, None);

    for wanted in [
        FrameAction::View(WorkspaceView::Grid),
        FrameAction::Module(WorkspaceModule::Develop),
        FrameAction::View(WorkspaceView::Loupe),
    ] {
        assert!(!find(&scene, wanted).expect("item").enabled, "{wanted:?}");
    }
    assert!(
        find(&scene, FrameAction::Module(WorkspaceModule::Library))
            .expect("item")
            .enabled
    );
}

#[test]
fn full_screen_loupe_has_no_frame() {
    let mut shown = info(LayoutChoice::Workspace);
    shown.chrome.fullscreen = true;
    assert!(items(&build_scene(&shown, size(1024.0, 720.0), 1.0, None)).is_empty());
}

#[test]
fn the_switch_tooltip_names_the_other_layout_in_both_languages() {
    for (layout, language, text) in [
        (LayoutChoice::Classic, "en", "Switch to workspace layout"),
        (LayoutChoice::Classic, "vi", "Chuyển sang bố cục không gian làm việc"),
        (LayoutChoice::Workspace, "en", "Switch to classic layout"),
        (LayoutChoice::Workspace, "vi", "Chuyển sang bố cục cổ điển"),
    ] {
        let mut shown = info(layout);
        shown.language = language.to_owned();
        let scene = build_scene(&shown, size(1024.0, 720.0), 1.0, Some(TOOLBAR));
        let switch = find(&scene, FrameAction::SwitchLayout).expect("switch");
        assert_eq!(tooltip(switch.id, &shown).as_deref(), Some(text));
    }
}

#[derive(Default)]
struct Commands {
    toggled: usize,
    low_resource: usize,
}

impl OverlayCommands for Commands {
    fn open_folder(&mut self) {}
    fn show_settings(&mut self) {}
    fn fit(&mut self) {}
    fn show_skipped_files(&mut self) {}
    fn show_recovery(&mut self) {}
    fn show_diagnostics(&mut self) {}
    fn show_benchmark(&mut self) {}
    fn clear_cache(&mut self) {}
    fn remove_duplicates(&mut self, _numbered: bool) {}
    fn toggle_layout(&mut self) {
        self.toggled += 1;
    }
    fn toggle_low_resource(&mut self) {
        self.low_resource += 1;
    }
}

#[test]
fn the_tools_entry_changes_the_layout() {
    for (on, language, text) in [
        (false, "en", "Switch to workspace layout"),
        (true, "vi", "Chuyển sang bố cục cổ điển"),
    ] {
        let [_, entry] = tools_menu::layout_entries(on, language);
        assert_eq!(entry.id, tools_menu::TOGGLE_LAYOUT);
        assert_eq!(entry.text, text);
    }
    assert!(
        tools_menu::build(true)
            .iter()
            .all(|item| item.id != tools_menu::TOGGLE_LAYOUT)
    );
    let mut commands = Commands::default();
    assert!(tools_menu::execute(
        Some(tools_menu::TOGGLE_LAYOUT),
        &mut commands,
        false
    ));
    assert_eq!(commands.toggled, 1);
}

#[test]
fn the_tools_entry_of_the_low_resource_switch_is_a_check_mark() {
    for (on, language, text) in [(false, "en", "Save CPU and RAM"), (true, "vi", "Tiết kiệm CPU và RAM")] {
        let [_, entry] = tools_menu::low_resource_entries(on, language);
        assert_eq!(entry.id, tools_menu::TOGGLE_LOW_RESOURCE);
        assert_eq!(entry.text, text);
        assert_eq!(entry.is_checked, on);
        assert!(entry.is_enabled);
    }
    let mut commands = Commands::default();
    assert!(tools_menu::execute(
        Some(tools_menu::TOGGLE_LOW_RESOURCE),
        &mut commands,
        false
    ));
    assert_eq!((commands.low_resource, commands.toggled), (1, 0));
}
