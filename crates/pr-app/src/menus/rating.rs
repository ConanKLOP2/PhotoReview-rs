//! Rust-only, no C# counterpart (`docs/LIGHTROOM-PLAN.md`, R5b): the rating submenu of the right-click menu. It is
//! appended after the C# items, and only with rating on, so the C# menu stays as it is. It ends with "Add keywords" and,
//! while there is a metadata template, the entry that applies it.

use pr_core::metadata::{Flag, Label, Rating, XmpChange, XmpMetadata};
use pr_core::settings::app_settings::AppSettings;
use pr_core::settings::context_menu::ContextMenuItemId;

use crate::input::key_id::KeyId;
use crate::input::primitives::KeyModifiers;
use crate::input::review_command::ReviewCommand;
use crate::input::shortcut_router::{RouteState, ShortcutRouter, SurveyKeys, WorkspaceKeys};
use crate::localization::feature_texts::{FeatureText, text_for};
use crate::localization::{cull_texts, keyword_texts, photo_info_texts};
use crate::menus::builder::{display_key_name, separator};
use crate::menus::model::{MenuItemKind, MenuItemModel};
use crate::services::shortcut_key_name::try_parse;

/// Id of the submenu.
pub const SUBMENU_ID: &str = "Rating";
/// Id of the entry that asks for keywords.
pub const ADD_KEYWORDS_ID: &str = "Rating.AddKeywords";
/// Id of the entry that applies the metadata template.
pub const APPLY_TEMPLATE_ID: &str = "Rating.ApplyTemplate";
/// Id of the auto-advance switch.
pub const AUTO_ADVANCE_ID: &str = "Rating.AutoAdvance";

struct Entry {
    id: &'static str,
    text: FeatureText<'static>,
    change: XmpChange,
    /// The fixed key and its name.
    key: Option<(KeyId, &'static str)>,
}

fn entry(
    id: &'static str,
    text: FeatureText<'static>,
    change: XmpChange,
    key: Option<(KeyId, &'static str)>,
) -> Option<Entry> {
    Some(Entry { id, text, change, key })
}

/// The entries in menu order; `None` is a separator.
fn table() -> Vec<Option<Entry>> {
    let stars = |id, count, key, name| {
        let text = if count == 0 {
            FeatureText::NoRating
        } else {
            FeatureText::Stars(count)
        };
        Rating::new(count).and_then(|rating| entry(id, text, XmpChange::Rating(rating), Some((key, name))))
    };
    let flag = |id, text, flag, key, name| entry(id, text, XmpChange::Flag(flag), Some((key, name)));
    let label = |id, text, label, key, name| entry(id, text, XmpChange::Label(Some(label)), Some((key, name)));
    vec![
        stars("Rating.Stars.0", 0, KeyId::D0, "D0"),
        stars("Rating.Stars.1", 1, KeyId::D1, "D1"),
        stars("Rating.Stars.2", 2, KeyId::D2, "D2"),
        stars("Rating.Stars.3", 3, KeyId::D3, "D3"),
        stars("Rating.Stars.4", 4, KeyId::D4, "D4"),
        stars("Rating.Stars.5", 5, KeyId::D5, "D5"),
        None,
        flag("Rating.Flag.Pick", FeatureText::Picked, Flag::Picked, KeyId::P, "P"),
        flag(
            "Rating.Flag.Reject",
            FeatureText::Rejected,
            Flag::Rejected,
            KeyId::X,
            "X",
        ),
        flag(
            "Rating.Flag.None",
            FeatureText::Unflagged,
            Flag::Unflagged,
            KeyId::U,
            "U",
        ),
        None,
        label("Rating.Label.Red", FeatureText::Red, Label::Red, KeyId::D6, "D6"),
        label(
            "Rating.Label.Yellow",
            FeatureText::Yellow,
            Label::Yellow,
            KeyId::D7,
            "D7",
        ),
        label("Rating.Label.Green", FeatureText::Green, Label::Green, KeyId::D8, "D8"),
        label("Rating.Label.Blue", FeatureText::Blue, Label::Blue, KeyId::D9, "D9"),
        entry("Rating.Label.None", FeatureText::NoLabel, XmpChange::Label(None), None),
    ]
}

/// The change of a submenu id; `None` for every other id.
pub fn change_of(id: &str) -> Option<XmpChange> {
    table()
        .into_iter()
        .flatten()
        .find_map(|entry| (entry.id == id).then_some(entry.change))
}

/// What is checked: the value the photo has; an unset value checks the "none" entry.
fn is_current(change: &XmpChange, values: &XmpMetadata) -> bool {
    match change {
        XmpChange::Rating(rating) => values.rating.unwrap_or(Rating::UNRATED) == *rating,
        XmpChange::Flag(flag) => values.flag.unwrap_or(Flag::Unflagged) == *flag,
        XmpChange::Label(label) => values.label == *label,
        // No entry of this menu changes keywords or texts.
        XmpChange::Keywords(_) | XmpChange::Text(_) => false,
    }
}

/// With rating on the default zoom keys rate, so a zoom entry of the C# items names its key only while the key still
/// zooms. With rating off the items are not touched.
pub fn drop_taken_zoom_keys(items: &mut [MenuItemModel], settings: &AppSettings, route: RouteState) {
    if !route.rating_enabled {
        return;
    }
    let router = ShortcutRouter::from_settings(&settings.shortcuts, &settings.actions);
    drop_in(items, &router, settings, route);
}

fn drop_in(items: &mut [MenuItemModel], router: &ShortcutRouter, settings: &AppSettings, route: RouteState) {
    for item in items {
        // The only entries whose default keys (`2`, `4`) the rating keys take.
        let bound = if item.id == ContextMenuItemId::ZoomToLevel.name() {
            Some((&settings.shortcuts.click_zoom, ReviewCommand::CLICK_ZOOM))
        } else if item.id == ContextMenuItemId::ZoomFitWidth2.name() {
            Some((&settings.shortcuts.fit_width2, ReviewCommand::FIT_WIDTH2))
        } else {
            None
        };
        if let Some((name, command)) = bound {
            let routed = try_parse(Some(name.as_str()))
                .and_then(|key| router.try_resolve(key, KeyId::NONE, KeyModifiers::NONE, route));
            if routed != Some(command) {
                item.shortcut_text = None;
            }
        }
        drop_in(&mut item.children, router, settings, route);
    }
}

/// Off where Ctrl+K does not add keywords (see the shortcut router), bindings of the user aside.
fn add_keywords_entry(router: &ShortcutRouter, language_code: &str, state: RouteState) -> MenuItemModel {
    let edits_in_classic = state.is_edit_mode && state.workspace == WorkspaceKeys::Off;
    let tool_open = matches!(
        state.workspace,
        WorkspaceKeys::Crop | WorkspaceKeys::Mask | WorkspaceKeys::Pick | WorkspaceKeys::Upright
    );
    let routed = router.try_resolve(KeyId::K, KeyId::NONE, KeyModifiers::CONTROL, state);
    let text = keyword_texts::menu_entry(language_code);
    MenuItemModel {
        id: ADD_KEYWORDS_ID.to_owned(),
        kind: MenuItemKind::Command,
        text: text.clone(),
        shortcut_text: (routed == Some(ReviewCommand::ADD_KEYWORDS)).then(|| "Ctrl+K".to_owned()),
        is_enabled: !(edits_in_classic || tool_open || state.survey == SurveyKeys::Open),
        is_checked: false,
        children: Vec::new(),
        automation_name: Some(text),
    }
}

/// A separator and the submenu. A key is shown only where it rates now (a key the user bound keeps its meaning, and in
/// edit mode no key rates).
pub fn entries(
    values: &XmpMetadata,
    language_code: &str,
    settings: &AppSettings,
    route: RouteState,
) -> [MenuItemModel; 2] {
    let router = ShortcutRouter::from_settings(&settings.shortcuts, &settings.actions);
    // The submenu is built only with rating on.
    let state = RouteState {
        rating_enabled: true,
        ..route
    };
    let mut children: Vec<MenuItemModel> = table()
        .into_iter()
        .enumerate()
        .map(|(position, slot)| {
            let Some(Entry { id, text, change, key }) = slot else {
                return separator(format!("Separator.{SUBMENU_ID}.{position}"));
            };
            let shortcut_text = key.and_then(|(key, name)| {
                let routed = router.try_resolve(key, KeyId::NONE, KeyModifiers::NONE, state);
                let command = ReviewCommand::metadata(&change, false);
                (command.is_some() && routed == command).then(|| display_key_name(name))
            });
            let text = text_for(language_code, text);
            MenuItemModel {
                id: id.to_owned(),
                kind: MenuItemKind::Toggle,
                text: text.clone(),
                shortcut_text,
                is_enabled: true,
                is_checked: is_current(&change, values),
                children: Vec::new(),
                automation_name: Some(text),
            }
        })
        .collect();
    children.push(separator(format!("Separator.{SUBMENU_ID}.Keywords")));
    children.push(add_keywords_entry(&router, language_code, state));
    let title = text_for(language_code, FeatureText::RatingMenu);
    [
        separator(format!("Separator.{SUBMENU_ID}")),
        MenuItemModel {
            id: SUBMENU_ID.to_owned(),
            kind: MenuItemKind::Submenu,
            text: title.clone(),
            shortcut_text: None,
            is_enabled: true,
            is_checked: false,
            children,
            automation_name: Some(title),
        },
    ]
}

/// Puts the auto-advance switch at the end of the submenu of `entries`; after [`add_template_entry`], which reads the
/// last entry.
pub fn add_auto_advance_entry(entries: &mut [MenuItemModel; 2], language_code: &str, on: bool) {
    let [_, submenu] = entries;
    let text = cull_texts::auto_advance(language_code);
    submenu
        .children
        .push(separator(format!("Separator.{SUBMENU_ID}.AutoAdvance")));
    submenu.children.push(MenuItemModel {
        id: AUTO_ADVANCE_ID.to_owned(),
        kind: MenuItemKind::Toggle,
        text: text.clone(),
        shortcut_text: None,
        is_enabled: true,
        is_checked: on,
        children: Vec::new(),
        automation_name: Some(text),
    });
}

/// Puts "Apply metadata template" after "Add keywords" of `entries`, off where that one is.
pub fn add_template_entry(entries: &mut [MenuItemModel; 2], language_code: &str) {
    let [_, submenu] = entries;
    let is_enabled = submenu.children.last().is_some_and(|keywords| keywords.is_enabled);
    let text = photo_info_texts::apply_template_menu(language_code);
    submenu.children.push(MenuItemModel {
        id: APPLY_TEMPLATE_ID.to_owned(),
        kind: MenuItemKind::Command,
        text: text.clone(),
        shortcut_text: None,
        is_enabled,
        is_checked: false,
        children: Vec::new(),
        automation_name: Some(text),
    });
}
