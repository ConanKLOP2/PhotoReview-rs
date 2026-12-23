//! The Rust-only survey keys of `input::shortcut_router` (`docs/LIGHTROOM-PLAN.md`, C8; the key table of
//! `docs/adr/ADR-D-2026-12-22-lightroom-features.md`). No C# counterpart.

use pr_app::input::key_id::KeyId;
use pr_app::input::primitives::KeyModifiers;
use pr_app::input::review_command::ReviewCommand;
use pr_app::input::shortcut_router::{RouteState, ShortcutRouter, SurveyKeys};
use pr_core::metadata::{Rating, XmpChange};
use pr_core::model::enums::FileOperationType;
use pr_core::settings::app_settings::AppSettings;
use pr_core::settings::shortcuts::ReviewAction;

fn router(change: impl FnOnce(&mut AppSettings)) -> ShortcutRouter {
    let mut settings = AppSettings::default();
    change(&mut settings);
    ShortcutRouter::from_settings(&settings.shortcuts, &settings.actions)
}

fn state(survey: SurveyKeys) -> RouteState {
    RouteState {
        survey,
        // Compare or the survey is on screen.
        is_compare_visible: survey == SurveyKeys::Open,
        ..RouteState::new(false, true)
    }
}

fn route(router: &ShortcutRouter, key: KeyId, survey: SurveyKeys) -> Option<ReviewCommand> {
    router.try_resolve(key, KeyId::NONE, KeyModifiers::NONE, state(survey))
}

#[test]
fn of_maps_the_cell_count() {
    assert_eq!(SurveyKeys::of(None), SurveyKeys::Off);
    assert_eq!(SurveyKeys::of(Some(0)), SurveyKeys::Closed);
    assert_eq!(SurveyKeys::of(Some(3)), SurveyKeys::Open);
}

#[test]
fn survey_keys_off_resolve_as_before() {
    let router = router(|_| {});
    assert_eq!(RouteState::new(false, true).survey, SurveyKeys::Off);
    for key in [KeyId::N, KeyId::S, KeyId::BACK] {
        assert_eq!(route(&router, key, SurveyKeys::Off), None, "{key:?}");
    }
    assert_eq!(
        route(&router, KeyId::ESCAPE, SurveyKeys::Off),
        Some(ReviewCommand::CLOSE)
    );
    assert_eq!(route(&router, KeyId::RIGHT, SurveyKeys::Off), Some(ReviewCommand::NEXT));
}

#[test]
fn ctrl_e_exports_only_outside_a_survey() {
    let router = router(|_| {});
    let ctrl_e = |survey| router.try_resolve(KeyId::E, KeyId::NONE, KeyModifiers::CONTROL, state(survey));
    assert_eq!(ctrl_e(SurveyKeys::Closed), Some(ReviewCommand::EXPORT_JPEG));
    assert_eq!(ctrl_e(SurveyKeys::Open), None);
}

#[test]
fn a_closed_survey_marks_with_s_and_opens_with_n() {
    let router = router(|_| {});
    let closed = |key| route(&router, key, SurveyKeys::Closed);
    assert_eq!(closed(KeyId::S), Some(ReviewCommand::MARK_FOR_SURVEY));
    assert_eq!(closed(KeyId::N), Some(ReviewCommand::TOGGLE_SURVEY));
    assert_eq!(closed(KeyId::BACK), None);
    assert_eq!(closed(KeyId::LEFT), Some(ReviewCommand::PREVIOUS));
    assert_eq!(closed(KeyId::RIGHT), Some(ReviewCommand::NEXT));
    assert_eq!(closed(KeyId::ESCAPE), Some(ReviewCommand::CLOSE));
}

#[test]
fn an_open_survey_has_the_keys_of_its_column() {
    let router = router(|_| {});
    let open = |key| route(&router, key, SurveyKeys::Open);
    assert_eq!(open(KeyId::N), Some(ReviewCommand::TOGGLE_SURVEY));
    assert_eq!(open(KeyId::BACK), Some(ReviewCommand::SURVEY_DROP));
    assert_eq!(open(KeyId::LEFT), Some(ReviewCommand::SURVEY_PREVIOUS));
    assert_eq!(open(KeyId::RIGHT), Some(ReviewCommand::SURVEY_NEXT));
    assert_eq!(open(KeyId::S), None);
    assert_eq!(open(KeyId::UP), None);
    assert_eq!(open(KeyId::DOWN), None);
    assert_eq!(
        router.try_resolve(
            KeyId::RIGHT,
            KeyId::NONE,
            KeyModifiers::CONTROL,
            state(SurveyKeys::Open)
        ),
        Some(ReviewCommand::SURVEY_NEXT)
    );
}

#[test]
fn escape_in_an_open_survey_never_closes_the_window() {
    let router = router(|_| {});
    for is_fullscreen in [false, true] {
        let open = RouteState {
            is_fullscreen,
            ..state(SurveyKeys::Open)
        };
        for has_image in [false, true] {
            assert_eq!(
                router.try_resolve(
                    KeyId::ESCAPE,
                    KeyId::NONE,
                    KeyModifiers::NONE,
                    RouteState { has_image, ..open }
                ),
                Some(ReviewCommand::TOGGLE_SURVEY)
            );
        }
    }
}

#[test]
fn a_rebound_next_key_selects_cells_and_the_free_arrow_still_does() {
    let router = router(|settings| {
        settings.shortcuts.next = "J".into();
        settings.shortcuts.previous = "N".into();
    });
    let open = |key| route(&router, key, SurveyKeys::Open);
    assert_eq!(open(KeyId::J), Some(ReviewCommand::SURVEY_NEXT));
    assert_eq!(open(KeyId::N), Some(ReviewCommand::SURVEY_PREVIOUS));
    assert_eq!(open(KeyId::RIGHT), Some(ReviewCommand::SURVEY_NEXT));
    assert_eq!(open(KeyId::LEFT), Some(ReviewCommand::SURVEY_PREVIOUS));
}

#[test]
fn a_key_the_user_bound_keeps_its_meaning() {
    let commands = router(|settings| {
        settings.shortcuts.skip = "S".into();
        settings.shortcuts.refresh = "N".into();
        settings.shortcuts.send_to_recycle_bin = "Back".into();
    });
    for survey in [SurveyKeys::Closed, SurveyKeys::Open] {
        assert_eq!(route(&commands, KeyId::S, survey), Some(ReviewCommand::SKIP));
        assert_eq!(route(&commands, KeyId::N, survey), Some(ReviewCommand::REFRESH));
        assert_eq!(route(&commands, KeyId::BACK, survey), Some(ReviewCommand::RECYCLE));
    }
    let actions = router(|settings| {
        settings.actions = ["S", "N", "Back", "Right"]
            .map(|shortcut| ReviewAction {
                shortcut: shortcut.to_owned(),
                operation: FileOperationType::Copy,
                ..ReviewAction::new("a")
            })
            .to_vec();
    });
    for (index, key) in (0..).zip([KeyId::S, KeyId::N, KeyId::BACK, KeyId::RIGHT]) {
        for survey in [SurveyKeys::Closed, SurveyKeys::Open] {
            assert_eq!(
                route(&actions, key, survey),
                Some(ReviewCommand::action(index)),
                "{key:?}"
            );
        }
    }
}

#[test]
fn rating_keys_stay_metadata_commands_in_a_survey() {
    let router = router(|_| {});
    let rating = RouteState {
        rating_enabled: true,
        ..state(SurveyKeys::Open)
    };
    let five = XmpChange::Rating(Rating::new(5).unwrap());
    for (modifiers, advance) in [(KeyModifiers::NONE, false), (KeyModifiers::SHIFT, true)] {
        assert_eq!(
            router.try_resolve(KeyId::D5, KeyId::NONE, modifiers, rating),
            ReviewCommand::metadata(&five, advance)
        );
    }
}

#[test]
fn survey_keys_do_nothing_without_an_image_or_with_a_modifier() {
    let router = router(|_| {});
    let empty = RouteState {
        has_image: false,
        ..state(SurveyKeys::Closed)
    };
    for key in [KeyId::S, KeyId::N] {
        assert_eq!(
            router.try_resolve(key, KeyId::NONE, KeyModifiers::NONE, empty),
            None,
            "{key:?}"
        );
        for modifiers in [KeyModifiers::SHIFT, KeyModifiers::CONTROL, KeyModifiers::ALT] {
            assert_eq!(
                router.try_resolve(key, KeyId::NONE, modifiers, state(SurveyKeys::Closed)),
                None,
                "{key:?} {modifiers:?}"
            );
        }
    }
}
