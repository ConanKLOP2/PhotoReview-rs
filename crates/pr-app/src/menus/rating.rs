//! Rust-only, no C# counterpart (`docs/LIGHTROOM-PLAN.md`, R5b): the rating submenu of the right-click menu. It is
//! appended after the C# items, and only with rating on, so the C# menu stays as it is.

use pr_core::metadata::{Flag, Label, Rating, XmpChange, XmpMetadata};
use pr_core::settings::app_settings::AppSettings;

use crate::input::key_id::KeyId;
use crate::input::primitives::KeyModifiers;
use crate::input::review_command::ReviewCommand;
use crate::input::shortcut_router::{RouteState, ShortcutRouter};
use crate::localization::feature_texts::{FeatureText, text_for};
use crate::menus::builder::{display_key_name, separator};
use crate::menus::model::{MenuItemKind, MenuItemModel};

/// Id of the submenu.
pub const SUBMENU_ID: &str = "Rating";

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
    }
}

/// A separator and the submenu. A key is shown only where it still rates (a key the user bound keeps its meaning).
pub fn entries(values: &XmpMetadata, language_code: &str, settings: &AppSettings) -> [MenuItemModel; 2] {
    let router = ShortcutRouter::from_settings(&settings.shortcuts, &settings.actions);
    let mut state = RouteState::new(false, true);
    state.rating_enabled = true;
    let children = table()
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
