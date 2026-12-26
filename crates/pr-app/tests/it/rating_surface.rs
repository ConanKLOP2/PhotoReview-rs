//! Rust-only (`docs/LIGHTROOM-PLAN.md`, R5b): the badge, the rating submenu and the on/off entry of the Tools menu,
//! in English and Vietnamese. No C# counterpart; the C# menu goldens are in `menu_model.rs` and are not touched.

use crate::overlay_fakes;

use overlay_fakes::FakeTextRenderer;
use pr_app::input::primitives::{RectD, SizeD};
use pr_app::input::shortcut_router::{RouteState, SurveyKeys, WorkspaceKeys};
use pr_app::menus::builder;
use pr_app::menus::model::{ContextMenuBuildContext, MenuItemModel};
use pr_app::menus::rating::{
    ADD_KEYWORDS_ID, APPLY_TEMPLATE_ID, add_template_entry, change_of, drop_taken_zoom_keys, entries,
};
use pr_app::overlay::capture_badge::CapturePairBadge;
use pr_app::overlay::contracts::{OverlayElement, OverlayLayoutContext};
use pr_app::overlay::layer::LayerElement;
use pr_app::overlay::metadata_badge::{MetadataBadge, badge_text};
use pr_app::overlay::model::OverlayModel;
use pr_app::overlay::tools_menu;
use pr_app::overlay::zoom_indicator::ZoomIndicatorPanel;
use pr_core::metadata::{Flag, Label, Rating, XmpChange, XmpMetadata};
use pr_core::settings::app_settings::AppSettings;
use pr_core::settings::context_menu::apply_hidden;
use pr_l10n::localizer::built_in_english_localizer;

fn values(stars: Option<u8>, flag: Option<Flag>, label: Option<Label>) -> XmpMetadata {
    XmpMetadata {
        rating: stars.and_then(Rating::new),
        flag,
        label,
        ..Default::default()
    }
}

fn rating_on() -> RouteState {
    RouteState {
        rating_enabled: true,
        ..RouteState::new(false, true)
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
        let [separator, submenu] = entries(&current, language, &settings, rating_on());
        assert_eq!(separator.id, "Separator.Rating");
        assert_eq!(submenu.text, title);
        let items: Vec<_> = submenu
            .children
            .iter()
            .filter(|item| !item.id.starts_with("Separator") && item.id != ADD_KEYWORDS_ID)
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
    let [_, submenu] = entries(&XmpMetadata::default(), "en", &settings, rating_on());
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
fn the_template_entry_follows_add_keywords_and_is_off_with_it() {
    let settings = AppSettings::default();
    let survey = RouteState {
        survey: SurveyKeys::Open,
        ..rating_on()
    };
    for (route, enabled) in [(rating_on(), true), (survey, false)] {
        let mut pair = entries(&XmpMetadata::default(), "en", &settings, route);
        add_template_entry(&mut pair, "en");
        let [.., keywords, template] = pair[1].children.as_slice() else {
            panic!("two entries at least");
        };
        assert_eq!(keywords.id, ADD_KEYWORDS_ID);
        assert_eq!(template.id, APPLY_TEMPLATE_ID);
        assert_eq!(template.text, "Apply metadata template");
        assert_eq!(template.shortcut_text, None);
        assert_eq!(template.is_enabled, enabled);
    }
}

#[test]
fn add_keywords_names_ctrl_k_and_is_off_where_the_key_does_nothing() {
    let settings = AppSettings::default();
    let entry = |language: &str, route: RouteState| {
        let [_, submenu] = entries(&XmpMetadata::default(), language, &settings, route);
        let last = submenu.children.last().expect("an entry").clone();
        assert_eq!(last.id, ADD_KEYWORDS_ID);
        (last.text, last.shortcut_text, last.is_enabled)
    };
    let on = |text: &str| (text.to_owned(), Some("Ctrl+K".to_owned()), true);
    assert_eq!(entry("en", rating_on()), on("Add keywords…"));
    assert_eq!(entry("vi", rating_on()), on("Thêm từ khoá…"));
    let develop = RouteState {
        is_edit_mode: true,
        workspace: WorkspaceKeys::Develop,
        ..rating_on()
    };
    assert_eq!(entry("en", develop), on("Add keywords…"));

    let off = ("Add keywords…".to_owned(), None, false);
    let classic_edit = RouteState {
        is_edit_mode: true,
        ..rating_on()
    };
    let crop = RouteState {
        workspace: WorkspaceKeys::Crop,
        ..develop
    };
    let survey = RouteState {
        survey: SurveyKeys::Open,
        ..rating_on()
    };
    for route in [classic_edit, crop, survey] {
        assert_eq!(entry("en", route), off, "{route:?}");
    }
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

/// The C# items with nothing hidden (the zoom entries are hidden by default).
fn csharp_items(settings: &AppSettings) -> Vec<MenuItemModel> {
    builder::build(&ContextMenuBuildContext {
        settings,
        has_image: true,
        can_undo: true,
        is_fit: true,
        effective_zoom: None,
        can_open_in_external_editor: true,
        can_copy_path: true,
        is_compare_visible: false,
    })
    .expect("menu")
}

fn key_of(items: &[MenuItemModel], id: &str) -> Option<Option<String>> {
    items.iter().find_map(|item| {
        if item.id == id {
            Some(item.shortcut_text.clone())
        } else {
            key_of(&item.children, id)
        }
    })
}

fn all_visible() -> AppSettings {
    let mut settings = AppSettings::default();
    apply_hidden(&mut settings, std::iter::empty());
    settings
}

#[test]
fn a_zoom_key_that_rates_is_not_named_with_rating_on() {
    let settings = all_visible();
    let plain = csharp_items(&settings);

    let mut off = plain.clone();
    drop_taken_zoom_keys(&mut off, &settings, RouteState::new(false, true));
    assert_eq!(off, plain);

    let mut on = plain.clone();
    drop_taken_zoom_keys(&mut on, &settings, rating_on());
    for id in ["ZoomToLevel", "ZoomFitWidth2"] {
        assert!(key_of(&plain, id).expect(id).is_some(), "{id}");
        assert_eq!(key_of(&on, id), Some(None), "{id}");
    }
    for id in ["ZoomFitWidth", "ZoomFitHeight", "Refresh"] {
        assert_eq!(key_of(&on, id), key_of(&plain, id), "{id}");
    }
}

#[test]
fn a_rebound_zoom_key_is_still_named_with_rating_on() {
    let mut settings = all_visible();
    settings.shortcuts.click_zoom = "F6".to_owned();
    let mut items = csharp_items(&settings);

    drop_taken_zoom_keys(&mut items, &settings, rating_on());

    assert_eq!(key_of(&items, "ZoomToLevel"), Some(Some("F6".to_owned())));
}

#[test]
fn no_rating_key_is_named_in_edit_mode() {
    let route = RouteState {
        is_edit_mode: true,
        ..rating_on()
    };

    let [_, submenu] = entries(&XmpMetadata::default(), "en", &AppSettings::default(), route);

    assert!(submenu.children.iter().all(|item| item.shortcut_text.is_none()));
}

/// The boxes of the zoom indicator, the capture-pair badge and the rating badge after one layout.
fn badge_boxes(width: f64, model: &OverlayModel) -> [RectD; 3] {
    let renderer = FakeTextRenderer::default();
    let context = OverlayLayoutContext::new(SizeD { width, height: 600.0 }, 1.0, &renderer);
    let mut zoom = ZoomIndicatorPanel::new(&built_in_english_localizer());
    zoom.apply(model);
    let mut pair = CapturePairBadge::new();
    pair.apply(model);
    let mut badge = MetadataBadge::new();
    badge.apply(model);
    let mut layer = LayerElement::new("Layer");
    layer.add(Box::new(zoom)).add(Box::new(pair)).add(Box::new(badge));

    layer.arrange(&context);

    [
        layer.child::<ZoomIndicatorPanel>(0).expect("zoom").bounds(),
        layer.child::<CapturePairBadge>(1).expect("pair").bounds(),
        layer.child::<MetadataBadge>(2).expect("badge").bounds(),
    ]
}

fn full_badges(font_size: f64) -> OverlayModel {
    OverlayModel {
        zoom_indicator_visible: true,
        zoom_indicator_text: "100%".to_owned(),
        capture_pair_visible: true,
        capture_pair_text: "JPEG+RAW".to_owned(),
        metadata_badge_text: "★★★★★  ⚑ Pick  ● Green".to_owned(),
        font_size,
        ..OverlayModel::default()
    }
}

#[test]
fn the_badge_moves_below_the_pair_badge_in_a_narrow_window() {
    let [_, pair, badge] = badge_boxes(240.0, &full_badges(12.0));

    assert!(badge.x < pair.right() && pair.x < badge.right(), "they share columns");
    assert!(badge.y >= pair.bottom(), "{badge:?} {pair:?}");
}

#[test]
fn the_badge_stays_in_its_row_when_there_is_room_or_no_pair_badge() {
    let [_, pair, badge] = badge_boxes(3000.0, &full_badges(12.0));
    assert_eq!(badge.y, pair.y);

    let alone = OverlayModel {
        capture_pair_visible: false,
        ..full_badges(12.0)
    };
    let [_, _, narrow] = badge_boxes(240.0, &alone);
    assert_eq!(narrow.y, badge.y);
}

#[test]
fn the_badge_moves_below_a_tall_zoom_indicator() {
    let model = OverlayModel {
        capture_pair_visible: false,
        ..full_badges(40.0)
    };

    let [zoom, _, badge] = badge_boxes(800.0, &model);

    assert!(badge.y >= zoom.bottom(), "{badge:?} {zoom:?}");
}
