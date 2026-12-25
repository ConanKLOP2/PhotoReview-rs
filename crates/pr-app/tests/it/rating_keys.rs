//! The Rust-only rating, flag and label keys of `input::shortcut_router` (`docs/LIGHTROOM-PLAN.md`, R5a; key table
//! P-495). No C# counterpart.

use pr_app::input::key_id::KeyId;
use pr_app::input::primitives::KeyModifiers;
use pr_app::input::review_command::{ReviewCommand, ReviewCommandType};
use pr_app::input::shortcut_router::{RouteState, ShortcutRouter};
use pr_core::metadata::{Flag, Label, Rating, XmpChange};
use pr_core::model::enums::FileOperationType;
use pr_core::settings::app_settings::AppSettings;
use pr_core::settings::shortcuts::ReviewAction;

fn router(change: impl FnOnce(&mut AppSettings)) -> ShortcutRouter {
    let mut settings = AppSettings::default();
    change(&mut settings);
    ShortcutRouter::from_settings(&settings.shortcuts, &settings.actions)
}

fn state(rating_enabled: bool) -> RouteState {
    RouteState {
        rating_enabled,
        ..RouteState::new(false, true)
    }
}

fn route(router: &ShortcutRouter, key: KeyId, modifiers: KeyModifiers) -> Option<ReviewCommand> {
    router.try_resolve(key, KeyId::NONE, modifiers, state(true))
}

/// The change and "then next" of the command a key resolves to with rating on.
fn rating(router: &ShortcutRouter, key: KeyId, modifiers: KeyModifiers) -> Option<(XmpChange, bool)> {
    route(router, key, modifiers).and_then(ReviewCommand::metadata_change)
}

fn stars(n: u8) -> XmpChange {
    XmpChange::Rating(Rating::new(n).unwrap())
}

fn table() -> Vec<(KeyId, XmpChange)> {
    let label = |label| XmpChange::Label(Some(label));
    vec![
        (KeyId::D0, stars(0)),
        (KeyId::D1, stars(1)),
        (KeyId::D2, stars(2)),
        (KeyId::D3, stars(3)),
        (KeyId::D4, stars(4)),
        (KeyId::D5, stars(5)),
        (KeyId::D6, label(Label::Red)),
        (KeyId::D7, label(Label::Yellow)),
        (KeyId::D8, label(Label::Green)),
        (KeyId::D9, label(Label::Blue)),
        (KeyId::P, XmpChange::Flag(Flag::Picked)),
        (KeyId::X, XmpChange::Flag(Flag::Rejected)),
        (KeyId::U, XmpChange::Flag(Flag::Unflagged)),
    ]
}

#[test]
fn every_key_of_the_table_assigns_and_shift_moves_on() {
    let router = router(|_| {});
    for (key, change) in table() {
        assert_eq!(
            rating(&router, key, KeyModifiers::NONE),
            Some((change.clone(), false)),
            "{key:?}"
        );
        assert_eq!(
            rating(&router, key, KeyModifiers::SHIFT),
            Some((change, true)),
            "{key:?}"
        );
        for chord in [
            KeyModifiers::CONTROL,
            KeyModifiers::ALT,
            KeyModifiers::WINDOWS,
            KeyModifiers::CONTROL | KeyModifiers::SHIFT,
        ] {
            assert_eq!(rating(&router, key, chord), None, "{key:?} {chord:?}");
        }
        assert_eq!(
            router.try_resolve(
                key,
                KeyId::NONE,
                KeyModifiers::NONE,
                RouteState {
                    rating_enabled: true,
                    ..RouteState::new(false, false)
                }
            ),
            None,
            "{key:?} without an image"
        );
    }
}

#[test]
fn switched_off_the_router_is_unchanged_and_switched_on_only_the_table_keys_differ() {
    let router = router(|_| {});
    let names = ('A'..='Z')
        .map(String::from)
        .chain((0..=9).flat_map(|n| [format!("D{n}"), format!("NumPad{n}")]))
        .chain((1..=12).map(|n| format!("F{n}")))
        .chain(
            [
                "Left", "Right", "Up", "Down", "Home", "End", "PageUp", "PageDown", "Space", "Enter", "Delete", "Back",
                "Escape", "Add", "Subtract", "OemPlus", "OemMinus",
            ]
            .map(str::to_owned),
        );
    let keys: Vec<KeyId> = names.map(|name| KeyId::from_name(&name).unwrap()).collect();
    for key in keys {
        for modifiers in (0..16).map(KeyModifiers) {
            let off = router.try_resolve(key, KeyId::NONE, modifiers, state(false));
            assert_eq!(
                off.and_then(ReviewCommand::metadata_change),
                None,
                "{key:?} {modifiers:?}"
            );
            let on = router.try_resolve(key, KeyId::NONE, modifiers, state(true));
            let in_table = table().iter().any(|(k, _)| *k == key)
                && (modifiers == KeyModifiers::NONE || modifiers == KeyModifiers::SHIFT);
            // Ctrl+K, the keywords box, comes with the rating switch.
            let keywords = key == KeyId::K && modifiers == KeyModifiers::CONTROL;
            if !in_table && !keywords {
                assert_eq!(on, off, "{key:?} {modifiers:?}");
            }
        }
    }
}

#[test]
fn the_default_zoom_keys_zoom_while_rating_is_off_and_rate_while_it_is_on() {
    let router = router(|_| {});
    for (key, kind, n) in [
        (KeyId::D1, ReviewCommandType::ZoomActualSize, 1),
        (KeyId::D2, ReviewCommandType::ClickZoom, 2),
        (KeyId::D3, ReviewCommandType::CustomZoom, 3),
        (KeyId::D4, ReviewCommandType::FitWidth2, 4),
    ] {
        let off = router.try_resolve(key, KeyId::NONE, KeyModifiers::NONE, state(false));
        assert_eq!(off.map(|c| c.kind), Some(kind), "{key:?}");
        assert_eq!(rating(&router, key, KeyModifiers::NONE), Some((stars(n), false)));
    }
}

#[test]
fn a_zoom_command_the_user_moved_to_another_digit_keeps_it() {
    let router = router(|settings| {
        settings.shortcuts.zoom_actual_size = "D5".into();
        settings.shortcuts.click_zoom = "D1".into();
    });
    for modifiers in [KeyModifiers::NONE, KeyModifiers::SHIFT] {
        assert_eq!(
            route(&router, KeyId::D5, modifiers).map(|c| c.kind),
            Some(ReviewCommandType::ZoomActualSize)
        );
        assert_eq!(
            route(&router, KeyId::D1, modifiers).map(|c| c.kind),
            Some(ReviewCommandType::ClickZoom)
        );
    }
    // The key the zoom command left is free.
    assert_eq!(rating(&router, KeyId::D2, KeyModifiers::NONE), Some((stars(2), false)));
}

#[test]
fn a_user_binding_or_action_on_a_table_key_wins_with_and_without_shift() {
    let router = router(|settings| {
        settings.actions = vec![ReviewAction {
            shortcut: "D5".into(),
            operation: FileOperationType::Move,
            destination: "Best".into(),
            ..ReviewAction::new("Best")
        }];
        settings.shortcuts.compare = "P".into();
        settings.shortcuts.undo = "U".into();
        settings.shortcuts.toggle_capture_member = "X".into();
    });
    assert_eq!(
        route(&router, KeyId::D5, KeyModifiers::NONE).map(|c| c.kind),
        Some(ReviewCommandType::RunAction)
    );
    for modifiers in [KeyModifiers::NONE, KeyModifiers::SHIFT] {
        assert_eq!(
            route(&router, KeyId::P, modifiers).map(|c| c.kind),
            Some(ReviewCommandType::ToggleCompare)
        );
        // Bound, but not applicable right now: still not a rating key.
        for key in [KeyId::D5, KeyId::U, KeyId::X] {
            assert_eq!(rating(&router, key, modifiers), None, "{key:?} {modifiers:?}");
        }
    }
}
