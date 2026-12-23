//! Rust-only (`docs/LIGHTROOM-PLAN.md`, R5b): the badge, the rating submenu and the on/off entry of the Tools menu,
//! in English and Vietnamese. No C# counterpart; the C# menu goldens are in `menu_model.rs` and are not touched.

#[path = "overlay_fakes.rs"]
mod overlay_fakes;

use overlay_fakes::FakeTextRenderer;
use pr_app::input::primitives::SizeD;
use pr_app::menus::rating::{change_of, entries};
use pr_app::overlay::contracts::{OverlayElement, OverlayLayoutContext};
use pr_app::overlay::metadata_badge::{MetadataBadge, badge_text};
use pr_app::overlay::model::OverlayModel;
use pr_app::overlay::tools_menu;
use pr_core::metadata::{Flag, Label, Rating, XmpChange, XmpMetadata};
use pr_core::settings::app_settings::AppSettings;

fn values(stars: Option<u8>, flag: Option<Flag>, label: Option<Label>) -> XmpMetadata {
    XmpMetadata {
        rating: stars.and_then(Rating::new),
        flag,
        label,
    }
}

#[test]
fn the_badge_names_what_is_set_and_is_empty_otherwise() {
    let all = values(Some(3), Some(Flag::Picked), Some(Label::Green));
    assert_eq!(badge_text(&all, "en"), "★★★  ⚑ Pick  ● Green");
    assert_eq!(badge_text(&all, "vi"), "★★★  ⚑ Chọn  ● Xanh lá");
    let rejected = values(None, Some(Flag::Rejected), Some(Label::Custom("Mine".to_owned())));
    assert_eq!(badge_text(&rejected, "en"), "✕ Reject  ● Mine");
    for unset in [XmpMetadata::default(), values(Some(0), Some(Flag::Unflagged), None)] {
        assert_eq!(badge_text(&unset, "en"), "");
    }
}

#[test]
fn the_badge_shows_only_with_a_text_and_stays_inside_the_window() {
    let renderer = FakeTextRenderer::default();
    let client = SizeD {
        width: 800.0,
        height: 600.0,
    };
    let context = OverlayLayoutContext::new(client, 1.0, &renderer);
    let mut badge = MetadataBadge::new();
    assert!(!badge.is_visible());
    badge.apply(&OverlayModel {
        metadata_badge_text: "★★".to_owned(),
        ..OverlayModel::default()
    });
    assert!(badge.is_visible());
    badge.arrange(&context);
    let bounds = badge.bounds();
    assert!(bounds.width > 0.0 && bounds.x + bounds.width <= client.width - 8.0 + 0.01);
    assert!(bounds.y >= 44.0 - 0.01);
    badge.apply(&OverlayModel::default());
    assert!(!badge.is_visible());
}

#[test]
fn the_submenu_lists_every_change_and_checks_the_current_ones() {
    let settings = AppSettings::default();
    let current = values(Some(2), None, Some(Label::Blue));
    for (language, title) in [("en", "Rating"), ("vi", "Xếp hạng")] {
        let [separator, submenu] = entries(&current, language, &settings);
        assert_eq!(separator.id, "Separator.Rating");
        assert_eq!(submenu.text, title);
        let items: Vec<_> = submenu
            .children
            .iter()
            .filter(|item| !item.id.starts_with("Separator"))
            .collect();
        assert_eq!(items.len(), 14);
        for item in &items {
            assert!(change_of(&item.id).is_some(), "{}", item.id);
            assert!(!item.text.is_empty());
        }
        let checked: Vec<&str> = items
            .iter()
            .filter(|item| item.is_checked)
            .map(|item| item.id.as_str())
            .collect();
        assert_eq!(checked, ["Rating.Stars.2", "Rating.Flag.None", "Rating.Label.Blue"]);
    }
    assert_eq!(change_of("Rating.Label.None"), Some(XmpChange::Label(None)));
    assert_eq!(change_of("Undo"), None);
}

#[test]
fn a_key_is_shown_only_where_it_still_rates() {
    let mut settings = AppSettings::default();
    settings.shortcuts.next = "P".to_owned();
    let [_, submenu] = entries(&XmpMetadata::default(), "en", &settings);
    let shortcut = |id: &str| {
        submenu
            .children
            .iter()
            .find(|item| item.id == id)
            .and_then(|item| item.shortcut_text.clone())
    };
    assert_eq!(shortcut("Rating.Flag.Pick"), None, "the user bound P");
    assert_eq!(shortcut("Rating.Flag.Reject").as_deref(), Some("X"));
    assert_eq!(shortcut("Rating.Stars.1").as_deref(), Some("1"));
}

#[test]
fn the_tools_menu_entry_is_separate_from_the_csharp_items() {
    for (language, text) in [("en", "Rating, flags and labels"), ("vi", "Xếp hạng, cờ và nhãn màu")] {
        let [_, toggle] = tools_menu::rating_entries(true, language);
        assert_eq!(toggle.id, tools_menu::TOGGLE_RATING);
        assert_eq!(toggle.text, text);
        assert!(toggle.is_checked);
        assert!(!tools_menu::rating_entries(false, language)[1].is_checked);
    }
    assert!(
        tools_menu::build(true)
            .iter()
            .all(|item| item.id != tools_menu::TOGGLE_RATING)
    );
}
