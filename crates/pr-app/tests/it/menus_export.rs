//! The "Export" submenu model (`docs/LIGHTROOM-PLAN.md`, E6). Rust-only, no C# counterpart. Pure.

use std::sync::Arc;

use pr_app::coordinators::export::{ExportOptions, LONG_SIDE_CHOICES, QUALITY_CHOICES};
use pr_app::input::shortcut_router::{RouteState, SurveyKeys};
use pr_app::localization::export_texts;
use pr_app::menus::export::{self, ExportMenuAction, ExportMenuState};
use pr_app::menus::model::{MenuItemKind, MenuItemModel};
use pr_core::edit::export_format::ExportFormat;
use pr_core::edit::export_settings::{ExportPreset, Watermark, WatermarkAnchor, WatermarkSource};
use pr_core::settings::app_settings::AppSettings;

fn state(running: bool) -> ExportMenuState {
    ExportMenuState {
        language: "vi".to_owned(),
        options: ExportOptions {
            format: ExportFormat::Jpeg,
            quality: 85,
            longest_side: Some(2560),
            watermark: None,
            upscale: None,
            target: Default::default(),
            sharpening: Default::default(),
            keywords_rating: false,
            keep_location: false,
        },
        presets: Vec::new(),
        watermark_set_up: false,
        running,
        explorer: false,
        export_folder: false,
    }
}

fn entries(running: bool) -> Vec<MenuItemModel> {
    export::entries(&state(running), &AppSettings::default(), RouteState::new(false, true))
}

fn flatten(items: &[MenuItemModel]) -> Vec<&MenuItemModel> {
    items
        .iter()
        .flat_map(|item| std::iter::once(item).chain(flatten(&item.children)))
        .collect()
}

fn find<'a>(items: &'a [MenuItemModel], id: &str) -> &'a MenuItemModel {
    flatten(items)
        .into_iter()
        .find(|item| item.id == id)
        .unwrap_or_else(|| panic!("no {id}"))
}

#[test]
fn entries_check_the_current_quality_and_size() {
    let items = entries(false);

    let checked: Vec<&str> = flatten(&items)
        .into_iter()
        .filter(|item| item.is_checked)
        .map(|item| item.id.as_str())
        .collect();
    assert_eq!(
        checked,
        ["Export.Format.jpeg", "Export.Quality.85", "Export.LongSide.2560"]
    );
    assert_eq!(find(&items, "Export").text, "Xuất ảnh");
    assert_eq!(find(&items, "Export.Run").shortcut_text.as_deref(), Some("Ctrl+E"));
}

#[test]
fn run_and_cancel_enablement_follows_running() {
    for running in [false, true] {
        let items = entries(running);
        assert_eq!(find(&items, "Export.Run").is_enabled, !running);
        assert_eq!(find(&items, "Export.Options").is_enabled, !running);
        assert_eq!(find(&items, "Export.Cancel").is_enabled, running);
    }
}

#[test]
fn every_id_parses_back_and_unknown_values_are_rejected() {
    let items = entries(false);
    let actions: Vec<ExportMenuAction> = flatten(&items)
        .into_iter()
        .filter(|item| matches!(item.kind, MenuItemKind::Command | MenuItemKind::Toggle))
        .map(|item| export::action(&item.id).unwrap_or_else(|| panic!("{} does nothing", item.id)))
        .collect();

    let expected: Vec<ExportMenuAction> = [
        ExportMenuAction::Run,
        ExportMenuAction::Options,
        ExportMenuAction::Watermark,
        ExportMenuAction::Cancel,
    ]
    .into_iter()
    .chain(ExportFormat::ALL.map(ExportMenuAction::Format))
    .chain(QUALITY_CHOICES.map(ExportMenuAction::Quality))
    .chain(LONG_SIDE_CHOICES.map(ExportMenuAction::LongestSide))
    .collect();
    assert_eq!(actions, expected);
    for id in [
        "Export",
        "Export.QualityMenu",
        "Export.FormatMenu",
        "Export.Format16Note",
        "Export.Format.png",
        "Export.Quality.93",
        "Export.LongSide.7",
        "Export.LongSide.",
        "Undo",
    ] {
        assert_eq!(export::action(id), None, "{id}");
    }
}

#[test]
fn ctrl_e_is_named_only_where_it_exports() {
    let named = |settings: &AppSettings, route: RouteState| {
        let items = export::entries(&state(false), settings, route);
        find(&items, "Export.Run").shortcut_text.clone()
    };
    let plain = AppSettings::default();
    let route = RouteState::new(false, true);
    let ctrl_e = Some("Ctrl+E".to_owned());

    let mut editing = route;
    editing.is_edit_mode = true;
    assert_eq!(named(&plain, editing), ctrl_e);

    let mut survey = route;
    survey.survey = SurveyKeys::Open;
    assert_eq!(named(&plain, survey), None);
    assert_eq!(named(&plain, RouteState::new(false, false)), None);

    let mut fit = AppSettings::default();
    fit.shortcuts.toggle_fit = "E".to_owned();
    assert_eq!(named(&fit, route), None);
    let mut undo = AppSettings::default();
    undo.shortcuts.undo = "E".to_owned();
    assert_eq!(named(&undo, route), None);
}

#[test]
fn the_format_names_the_run_entry_and_only_jpeg_has_a_quality() {
    for (format, run, quality, note) in [
        (ExportFormat::Jpeg, "Xuất thành JPEG", true, false),
        (ExportFormat::Png8, "Xuất thành PNG", false, false),
        (ExportFormat::Png16, "Xuất thành PNG", false, true),
        (ExportFormat::Tiff8, "Xuất thành TIFF", false, false),
        (ExportFormat::Tiff16, "Xuất thành TIFF", false, true),
        (ExportFormat::Dng, "Xuất thành DNG", false, false),
        (ExportFormat::JpegHdr, "Xuất thành JPEG HDR", true, false),
    ] {
        let mut chosen = state(false);
        chosen.options.format = format;
        let items = export::entries(&chosen, &AppSettings::default(), RouteState::new(false, true));

        assert_eq!(find(&items, "Export.Run").text, run, "{format:?}");
        assert_eq!(find(&items, "Export.QualityMenu").is_enabled, quality, "{format:?}");
        assert_eq!(
            find(&items, "Export.LongSideMenu").is_enabled,
            format != ExportFormat::Dng,
            "{format:?}"
        );
        assert_eq!(find(&items, "Export.FormatMenu").text, "Định dạng");
        let shown = flatten(&items)
            .into_iter()
            .find(|item| item.id == "Export.Format16Note");
        assert_eq!(shown.is_some(), note, "{format:?}");
        if let Some(shown) = shown {
            assert!(!shown.is_enabled);
            assert_eq!(shown.text, export_texts::sixteen_menu_note("vi"));
            assert!(shown.text.starts_with("16 bit chỉ thật với"), "{}", shown.text);
        }
    }
}

#[test]
fn presets_have_a_submenu_only_when_there_are_some_and_the_equal_one_is_checked() {
    assert!(
        !flatten(&entries(false))
            .iter()
            .any(|item| item.id == "Export.PresetMenu")
    );

    let mut shown = state(false);
    let preset = |name: &str, options| ExportPreset {
        name: name.to_owned(),
        options,
    };
    shown.presets = vec![
        preset("Print", ExportOptions::default()),
        preset("Web", shown.options.clone()),
    ];
    let items = export::entries(&shown, &AppSettings::default(), RouteState::new(false, true));

    assert_eq!(find(&items, "Export.PresetMenu").text, "Preset xuất");
    assert_eq!(find(&items, "Export.Preset.0").text, "Print");
    assert!(!find(&items, "Export.Preset.0").is_checked);
    assert!(find(&items, "Export.Preset.1").is_checked);
    assert_eq!(export::preset_index("Export.Preset.1"), Some(1));
    for id in [
        "Export.PresetMenu",
        "Export.Preset.",
        "Export.Preset.x",
        "Export.Quality.85",
    ] {
        assert_eq!(export::preset_index(id), None, "{id}");
    }
}

#[test]
fn a_value_outside_the_lists_is_shown_as_one_more_checked_entry() {
    let mut shown = state(false);
    shown.options.quality = 60;
    shown.options.longest_side = Some(3000);
    let items = export::entries(&shown, &AppSettings::default(), RouteState::new(false, true));

    let quality = find(&items, "Export.QualityMenu");
    assert_eq!(quality.children.len(), QUALITY_CHOICES.len() + 1);
    assert!(find(&items, "Export.Quality.60").is_checked);
    let side = find(&items, "Export.LongSideMenu");
    assert_eq!(side.children.len(), LONG_SIDE_CHOICES.len() + 1);
    assert_eq!(find(&items, "Export.LongSide.3000").text, "3000 px");
    assert!(find(&items, "Export.LongSide.3000").is_checked);
}

#[test]
fn options_and_watermark_follow_the_run_entry() {
    let items = entries(false);

    let ids: Vec<&str> = find(&items, "Export")
        .children
        .iter()
        .take(4)
        .map(|item| item.id.as_str())
        .collect();
    assert_eq!(
        ids,
        ["Export.Run", "Export.Options", "Export.Watermark", "Export.Cancel"]
    );
    assert_eq!(find(&items, "Export.Options").text, "Xuất với tùy chọn…");
    assert_eq!(find(&items, "Export.Watermark").text, "Watermark");
}

#[test]
fn the_watermark_entry_is_enabled_when_one_is_set_up_and_checked_when_it_is_on() {
    let mark = Arc::new(Watermark {
        source: WatermarkSource::Text {
            text: "Me".to_owned(),
            white: true,
            shadow: true,
        },
        anchor: WatermarkAnchor::BottomRight,
        size: 4,
        opacity: 60,
        margin: 3,
    });
    for (set_up, on) in [(false, false), (true, false), (true, true)] {
        let mut shown = state(false);
        shown.watermark_set_up = set_up;
        shown.options.watermark = on.then(|| Arc::clone(&mark));
        let items = export::entries(&shown, &AppSettings::default(), RouteState::new(false, true));

        let entry = find(&items, "Export.Watermark");
        assert_eq!((entry.is_enabled, entry.is_checked), (set_up, on));
    }
}
