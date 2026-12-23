//! The "Export" submenu model (`docs/LIGHTROOM-PLAN.md`, E6). Rust-only, no C# counterpart. Pure.

use pr_app::coordinators::export::{ExportOptions, LONG_SIDE_CHOICES, QUALITY_CHOICES};
use pr_app::menus::export::{self, ExportMenuAction, ExportMenuState};
use pr_app::menus::model::{MenuItemKind, MenuItemModel};

fn state(running: bool) -> ExportMenuState {
    ExportMenuState {
        language: "vi".to_owned(),
        options: ExportOptions {
            quality: 85,
            longest_side: Some(2560),
        },
        running,
    }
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
    let items = export::entries(&state(false));

    let checked: Vec<&str> = flatten(&items)
        .into_iter()
        .filter(|item| item.is_checked)
        .map(|item| item.id.as_str())
        .collect();
    assert_eq!(checked, ["Export.Quality.85", "Export.LongSide.2560"]);
    assert_eq!(find(&items, "Export").text, "Xuất ảnh");
    assert_eq!(find(&items, "Export.Run").shortcut_text.as_deref(), Some("Ctrl+E"));
}

#[test]
fn run_and_cancel_enablement_follows_running() {
    for running in [false, true] {
        let items = export::entries(&state(running));
        assert_eq!(find(&items, "Export.Run").is_enabled, !running);
        assert_eq!(find(&items, "Export.Cancel").is_enabled, running);
    }
}

#[test]
fn every_id_parses_back_and_unknown_values_are_rejected() {
    let items = export::entries(&state(false));
    let actions: Vec<ExportMenuAction> = flatten(&items)
        .into_iter()
        .filter(|item| matches!(item.kind, MenuItemKind::Command | MenuItemKind::Toggle))
        .map(|item| export::action(&item.id).unwrap_or_else(|| panic!("{} does nothing", item.id)))
        .collect();

    let expected: Vec<ExportMenuAction> = [ExportMenuAction::Run, ExportMenuAction::Cancel]
        .into_iter()
        .chain(QUALITY_CHOICES.map(ExportMenuAction::Quality))
        .chain(LONG_SIDE_CHOICES.map(ExportMenuAction::LongestSide))
        .collect();
    assert_eq!(actions, expected);
    for id in [
        "Export",
        "Export.QualityMenu",
        "Export.Quality.93",
        "Export.LongSide.7",
        "Export.LongSide.",
        "Undo",
    ] {
        assert_eq!(export::action(id), None, "{id}");
    }
}
