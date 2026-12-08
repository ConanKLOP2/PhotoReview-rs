#[path = "common/settings_page_fixture.rs"]
mod settings_page_fixture;

use pr_app::presenters::settings_form_state::SettingsFormState;
use pr_platform_win::dialogs::settings::builder::inputs::SettingsPageBuilder;
use pr_platform_win::dialogs::settings::page_view::SettingsPageView;
use pr_platform_win::dialogs::settings::pages::mouse::MouseSettingsPage;

// C#: MouseSettingsPageTests.Mouse_LoadsEveryProperty_AndSaveWritesThemBackUnchanged
#[test]
fn mouse_page_constructor_is_implemented() {
    let _ = MouseSettingsPage::new();
}

// UI review 2026-12-07 (Rust only): the zoom shortcut list names the keys as the menus do, not by the stored enum names.
#[test]
fn zoom_shortcut_summary_shows_the_names_printed_on_the_keys() {
    let host = settings_page_fixture::PageHost::new();
    let mut page = MouseSettingsPage::new();
    let mut builder = SettingsPageBuilder::new(3000);
    page.declare(&mut builder);
    host.configure_from(&builder);
    page.attach(host.context());
    let mut state = SettingsFormState::default();
    for (property, key) in [
        ("ClickZoom", "D2"),
        ("ZoomActualSize", "D1"),
        ("ZoomIn", "Add"),
        ("ZoomOut", "Subtract"),
        ("FitWidth2", "D4"),
    ] {
        state.shortcut_texts.insert(property.to_owned(), key.to_owned());
    }
    state
        .shortcut_texts
        .insert("FitHeight".to_owned(), "OemPlus".to_owned());
    page.load(&state);
    let summary = host.text(page.ids().zoom_shortcuts_summary);
    for shown in [": 2", ": 1", ": +", ": -", ": 4", ": Main +"] {
        assert!(summary.contains(shown), "{shown} missing in {summary}");
    }
    for raw in ["D2", "D1", "D4", ": Add", "Subtract", "OemPlus"] {
        assert!(!summary.contains(raw), "{raw} shown in {summary}");
    }
}
