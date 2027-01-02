//! The workspace keys of the shortcut router (`docs/WORKSPACE-PLAN.md`, 1.7). Rust-only, no C# counterpart.

use pr_app::input::key_id::KeyId;
use pr_app::input::primitives::KeyModifiers;
use pr_app::input::review_command::{PanelToggle, ReviewCommand, ReviewCommandType};
use pr_app::input::shortcut_router::{RouteState, ShortcutRouter, SurveyKeys, WorkspaceKeys};
use pr_app::workspace::strip::GridKey;
use pr_core::settings::shortcuts::{ReviewAction, ShortcutMappings};

const WORKSPACE: [WorkspaceKeys; 6] = [
    WorkspaceKeys::Loupe,
    WorkspaceKeys::Grid,
    WorkspaceKeys::Compare,
    WorkspaceKeys::Survey,
    WorkspaceKeys::Develop,
    WorkspaceKeys::Crop,
];
const NONE: KeyModifiers = KeyModifiers::NONE;
const SHIFT: KeyModifiers = KeyModifiers::SHIFT;
const CTRL: KeyModifiers = KeyModifiers::CONTROL;

fn actions() -> Vec<ReviewAction> {
    ReviewAction::defaults(&|n| format!("Action {n}"), "Backup")
}

fn router() -> ShortcutRouter {
    ShortcutRouter::from_settings(&ShortcutMappings::default(), &actions())
}

fn state(workspace: WorkspaceKeys) -> RouteState {
    RouteState {
        workspace,
        rating_enabled: true,
        collections_enabled: true,
        survey: SurveyKeys::Closed,
        is_edit_mode: workspace == WorkspaceKeys::Develop,
        ..RouteState::new(false, true)
    }
}

fn press(router: &ShortcutRouter, key: KeyId, modifiers: KeyModifiers, state: RouteState) -> Option<ReviewCommand> {
    router.try_resolve(key, KeyId::NONE, modifiers, state)
}

fn all_keys() -> impl Iterator<Item = KeyId> {
    (0..=172).filter_map(KeyId::from_value)
}

#[test]
fn classic_never_answers_with_a_workspace_command() {
    let router = router();
    for key in all_keys() {
        for bits in 0..16_u8 {
            for has_image in [false, true] {
                for is_edit_mode in [false, true] {
                    let state = RouteState {
                        is_edit_mode,
                        has_image,
                        ..state(WorkspaceKeys::Off)
                    };
                    if let Some(command) = press(&router, key, KeyModifiers(bits), state) {
                        // A turn is an edit command, so Classic has it too, in edit mode.
                        let turn = is_edit_mode && command.kind == ReviewCommandType::EditTurn;
                        // Ctrl+K is a key of both layouts.
                        let keywords = command.kind == ReviewCommandType::AddKeywords;
                        // The quick edit of Classic has the edit history, copy, paste and Before/After of Develop.
                        let quick_edit = is_edit_mode
                            && matches!(
                                command.kind,
                                ReviewCommandType::EditUndo
                                    | ReviewCommandType::EditRedo
                                    | ReviewCommandType::CopyEdits
                                    | ReviewCommandType::PasteEdits
                                    | ReviewCommandType::ToggleBeforeAfter
                            );
                        assert!(
                            turn || keywords || quick_edit || (command.kind as u8) < ReviewCommandType::ShowGrid as u8,
                            "{key:?} {bits} {command:?}"
                        );
                    }
                }
            }
        }
    }
}

#[test]
fn q_toggles_the_spot_tool_in_develop_only() {
    let router = router();
    for workspace in [
        WorkspaceKeys::Develop,
        WorkspaceKeys::Crop,
        WorkspaceKeys::Mask,
        WorkspaceKeys::Pick,
        WorkspaceKeys::Upright,
    ] {
        assert_eq!(
            press(&router, KeyId::Q, NONE, state(workspace)),
            Some(ReviewCommand::TOGGLE_SPOT),
            "{workspace:?}"
        );
    }
    for workspace in [
        WorkspaceKeys::Off,
        WorkspaceKeys::Loupe,
        WorkspaceKeys::Grid,
        WorkspaceKeys::Compare,
        WorkspaceKeys::Survey,
    ] {
        assert_eq!(press(&router, KeyId::Q, NONE, state(workspace)), None, "{workspace:?}");
    }
    assert!(ReviewCommandType::ToggleSpot.ignores_auto_repeat());
}

#[test]
fn a_binding_or_an_action_of_the_user_on_q_wins() {
    let bound = ShortcutMappings {
        fit_width2: "Q".to_owned(),
        ..ShortcutMappings::default()
    };
    let bound = ShortcutRouter::from_settings(&bound, &actions());
    let mut changed = actions();
    changed[0].shortcut = "Q".to_owned();
    let changed = ShortcutRouter::from_settings(&ShortcutMappings::default(), &changed);
    let develop = state(WorkspaceKeys::Develop);

    assert_eq!(
        press(&bound, KeyId::Q, NONE, develop).map(|command| command.kind),
        Some(ReviewCommandType::FitWidth2)
    );
    assert_eq!(press(&changed, KeyId::Q, NONE, develop), Some(ReviewCommand::action(0)));
}

#[test]
fn view_and_panel_keys_answer_in_the_workspace() {
    let router = router();
    let loupe = state(WorkspaceKeys::Loupe);
    let cases = [
        (KeyId::G, NONE, ReviewCommand::SHOW_GRID),
        (KeyId::E, NONE, ReviewCommand::SHOW_LOUPE),
        (KeyId::D, NONE, ReviewCommand::SHOW_DEVELOP),
        (KeyId::TAB, NONE, ReviewCommand::toggle_panels(PanelToggle::Sides)),
        (KeyId::TAB, SHIFT, ReviewCommand::toggle_panels(PanelToggle::All)),
        (KeyId::F6, NONE, ReviewCommand::toggle_panels(PanelToggle::Film)),
        (KeyId::F7, NONE, ReviewCommand::toggle_panels(PanelToggle::Left)),
        (KeyId::F8, NONE, ReviewCommand::toggle_panels(PanelToggle::Right)),
        (KeyId::Z, NONE, ReviewCommand::ZOOM_TOGGLE_ACTUAL),
        (KeyId::OEM5, NONE, ReviewCommand::TOGGLE_FILTER_BAR),
        (KeyId::N, NONE, ReviewCommand::TOGGLE_SURVEY),
        (KeyId::C, NONE, ReviewCommand::TOGGLE_COMPARE),
        (KeyId::E, CTRL | SHIFT, ReviewCommand::EXPORT_JPEG),
        // F5 keeps the Backup action, Enter its Move action.
        (KeyId::F5, NONE, ReviewCommand::action(3)),
        (KeyId::ENTER, NONE, ReviewCommand::action(0)),
        (KeyId::PAGE_DOWN, NONE, ReviewCommand::NEXT_FOLDER),
    ];
    for (key, modifiers, expected) in cases {
        assert_eq!(press(&router, key, modifiers, loupe), Some(expected), "{key:?}");
    }
    let no_pair = RouteState {
        has_compare_pair: false,
        ..loupe
    };
    assert_eq!(
        press(&router, KeyId::C, NONE, no_pair),
        Some(ReviewCommand::TWO_PHOTO_VIEW)
    );
}

#[test]
fn grid_keys_move_the_selection_and_size_the_cells() {
    let router = router();
    let grid = state(WorkspaceKeys::Grid);
    let cases = [
        (KeyId::LEFT, ReviewCommand::grid_move(GridKey::Left)),
        (KeyId::RIGHT, ReviewCommand::grid_move(GridKey::Right)),
        (KeyId::UP, ReviewCommand::grid_move(GridKey::Up)),
        (KeyId::DOWN, ReviewCommand::grid_move(GridKey::Down)),
        (KeyId::PAGE_UP, ReviewCommand::grid_move(GridKey::PageUp)),
        (KeyId::PAGE_DOWN, ReviewCommand::grid_move(GridKey::PageDown)),
        (KeyId::ENTER, ReviewCommand::SHOW_LOUPE),
        (KeyId::ADD, ReviewCommand::cell_size(1)),
        (KeyId::OEM_PLUS, ReviewCommand::cell_size(1)),
        (KeyId::SUBTRACT, ReviewCommand::cell_size(-1)),
        (KeyId::OEM_MINUS, ReviewCommand::cell_size(-1)),
    ];
    for (key, expected) in cases {
        assert_eq!(press(&router, key, NONE, grid), Some(expected), "{key:?}");
        assert_eq!(
            expected.grid_key().is_some(),
            expected.kind == ReviewCommandType::GridMove
        );
    }
}

#[test]
fn develop_keys_answer_in_develop() {
    let router = router();
    let develop = state(WorkspaceKeys::Develop);
    let cases = [
        (KeyId::OEM5, NONE, Some(ReviewCommand::TOGGLE_BEFORE_AFTER)),
        (KeyId::R, NONE, Some(ReviewCommand::TOGGLE_CROP)),
        (KeyId::Y, NONE, None),
        (KeyId::Y, SHIFT, None),
        (KeyId::C, CTRL | SHIFT, Some(ReviewCommand::COPY_EDITS)),
        (KeyId::V, CTRL | SHIFT, Some(ReviewCommand::PASTE_EDITS)),
        (KeyId::Z, CTRL, Some(ReviewCommand::EDIT_UNDO)),
        (KeyId::Z, CTRL | SHIFT, Some(ReviewCommand::EDIT_UNDO)),
        (KeyId::Y, CTRL, Some(ReviewCommand::EDIT_REDO)),
        // Rating and Quick Collection keys work, unlike in the Classic edit mode.
        (KeyId::B, NONE, Some(ReviewCommand::TOGGLE_QUICK_COLLECTION)),
    ];
    for (key, modifiers, expected) in cases {
        assert_eq!(press(&router, key, modifiers, develop), expected, "{key:?}");
    }
    let rated = press(&router, KeyId::D5, NONE, develop);
    assert_eq!(rated.map(|command| command.kind), Some(ReviewCommandType::SetRating));

    let classic_edit = RouteState {
        is_edit_mode: true,
        ..state(WorkspaceKeys::Off)
    };
    assert_eq!(press(&router, KeyId::D5, NONE, classic_edit), None);
    assert_eq!(press(&router, KeyId::B, NONE, classic_edit), None);
}

#[test]
fn develop_ctrl_z_never_reaches_the_file_undo() {
    let rebound = ShortcutMappings {
        undo: "U".to_owned(),
        ..ShortcutMappings::default()
    };
    for router in [router(), ShortcutRouter::from_settings(&rebound, &actions())] {
        for workspace in [WorkspaceKeys::Develop, WorkspaceKeys::Crop] {
            for has_image in [false, true] {
                let state = RouteState {
                    has_image,
                    ..state(workspace)
                };
                assert_eq!(press(&router, KeyId::Z, CTRL, state), Some(ReviewCommand::EDIT_UNDO));
                for key in all_keys() {
                    for bits in 0..16_u8 {
                        assert_ne!(
                            press(&router, key, KeyModifiers(bits), state),
                            Some(ReviewCommand::UNDO),
                            "{key:?} {bits}"
                        );
                    }
                }
            }
        }
    }
    let router = ShortcutRouter::from_settings(&rebound, &actions());
    assert_eq!(
        press(&router, KeyId::U, CTRL, state(WorkspaceKeys::Develop)),
        Some(ReviewCommand::EDIT_UNDO)
    );
}

#[test]
fn escape_never_closes_the_window_in_the_workspace() {
    let router = router();
    for workspace in WORKSPACE {
        for bits in 0..16_u8 {
            for has_image in [false, true] {
                let windowed = RouteState {
                    has_image,
                    ..state(workspace)
                };
                let fullscreen = RouteState {
                    is_fullscreen: true,
                    ..windowed
                };
                let modifiers = KeyModifiers(bits);
                assert_eq!(
                    press(&router, KeyId::ESCAPE, modifiers, windowed),
                    Some(ReviewCommand::WORKSPACE_ESCAPE)
                );
                assert_eq!(
                    press(&router, KeyId::ESCAPE, modifiers, fullscreen),
                    Some(ReviewCommand::EXIT_FULLSCREEN)
                );
            }
        }
    }
}

#[test]
fn ctrl_a_selects_all_in_the_loupe_and_the_grid_only() {
    let default = router();
    for workspace in WORKSPACE {
        let expected = matches!(workspace, WorkspaceKeys::Loupe | WorkspaceKeys::Grid);
        assert_eq!(
            press(&default, KeyId::A, CTRL, state(workspace)) == Some(ReviewCommand::SELECT_ALL),
            expected,
            "{workspace:?}"
        );
    }
    assert_eq!(press(&default, KeyId::A, CTRL, state(WorkspaceKeys::Off)), None);
    let rebound = ShortcutMappings {
        skip: "A".to_owned(),
        ..ShortcutMappings::default()
    };
    let rebound = ShortcutRouter::from_settings(&rebound, &actions());
    assert_ne!(
        press(&rebound, KeyId::A, CTRL, state(WorkspaceKeys::Grid)),
        Some(ReviewCommand::SELECT_ALL)
    );
}

#[test]
fn ctrl_shift_v_pastes_in_the_loupe_the_grid_and_develop() {
    let router = router();
    for workspace in WORKSPACE {
        let expected = matches!(
            workspace,
            WorkspaceKeys::Loupe | WorkspaceKeys::Grid | WorkspaceKeys::Develop | WorkspaceKeys::Crop
        );
        assert_eq!(
            press(&router, KeyId::V, CTRL | SHIFT, state(workspace)) == Some(ReviewCommand::PASTE_EDITS),
            expected,
            "{workspace:?}"
        );
    }
    let rebound = ShortcutMappings {
        skip: "V".to_owned(),
        ..ShortcutMappings::default()
    };
    let rebound = ShortcutRouter::from_settings(&rebound, &actions());
    assert_ne!(
        press(&rebound, KeyId::V, CTRL | SHIFT, state(WorkspaceKeys::Grid)),
        Some(ReviewCommand::PASTE_EDITS)
    );
}

#[test]
fn enter_closes_the_crop_frame() {
    let router = router();
    assert_eq!(
        press(&router, KeyId::ENTER, NONE, state(WorkspaceKeys::Crop)),
        Some(ReviewCommand::TOGGLE_CROP)
    );
}

#[test]
fn a_binding_of_the_user_wins_over_every_free_and_over_default_key() {
    let keys = [
        ("G", KeyId::G),
        ("E", KeyId::E),
        ("D", KeyId::D),
        ("F6", KeyId::F6),
        ("F7", KeyId::F7),
        ("F8", KeyId::F8),
        ("Z", KeyId::Z),
        ("PageUp", KeyId::PAGE_UP),
        ("PageDown", KeyId::PAGE_DOWN),
        ("Enter", KeyId::ENTER),
        ("Add", KeyId::ADD),
        ("Subtract", KeyId::SUBTRACT),
        ("R", KeyId::R),
        ("Y", KeyId::Y),
        ("Oem5", KeyId::OEM5),
    ];
    for (name, key) in keys {
        let shortcuts = ShortcutMappings {
            skip: name.to_owned(),
            ..ShortcutMappings::default()
        };
        let router = ShortcutRouter::from_settings(&shortcuts, &actions());
        for workspace in [WorkspaceKeys::Loupe, WorkspaceKeys::Grid, WorkspaceKeys::Develop] {
            let classic = RouteState {
                workspace: WorkspaceKeys::Off,
                ..state(workspace)
            };
            // Rating keys are the only ones that differ between Classic edit mode and Develop; none is in the list.
            assert_eq!(
                press(&router, key, NONE, state(workspace)),
                press(&router, key, NONE, classic),
                "{name} {workspace:?}"
            );
        }
    }
}

#[test]
fn a_changed_action_on_a_default_key_wins_over_the_grid_key() {
    let mut changed = actions();
    changed[0].destination = "Elsewhere".to_owned();
    let router = ShortcutRouter::from_settings(&ShortcutMappings::default(), &changed);

    assert_eq!(
        press(&router, KeyId::ENTER, NONE, state(WorkspaceKeys::Grid)),
        Some(ReviewCommand::action(0))
    );
}

#[test]
fn a_grid_command_round_trips_its_key() {
    for key in [
        GridKey::Left,
        GridKey::Right,
        GridKey::Up,
        GridKey::Down,
        GridKey::PageUp,
        GridKey::PageDown,
    ] {
        assert_eq!(ReviewCommand::grid_move(key).grid_key(), Some(key));
    }
    for which in [
        PanelToggle::Sides,
        PanelToggle::All,
        PanelToggle::Film,
        PanelToggle::Left,
        PanelToggle::Right,
        PanelToggle::Top,
    ] {
        assert_eq!(PanelToggle::from_code(which.code()), Some(which));
    }
    assert_eq!(PanelToggle::from_code(6), None);
    assert!(ReviewCommandType::Recycle.acts_on_selection());
    assert!(!ReviewCommandType::Next.acts_on_selection());
}

#[test]
fn a_users_binding_of_y_keeps_redo_off() {
    let shortcuts = ShortcutMappings {
        skip: "Y".to_owned(),
        ..ShortcutMappings::default()
    };
    let router = ShortcutRouter::from_settings(&shortcuts, &actions());
    assert_ne!(
        press(&router, KeyId::Y, CTRL, state(WorkspaceKeys::Develop)),
        Some(ReviewCommand::EDIT_REDO)
    );
}
