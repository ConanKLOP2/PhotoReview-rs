//! Rust-only: the fixed keys of culling and of the keyboard (router), and the command menus that name them.

use pr_app::input::key_id::KeyId;
use pr_app::input::primitives::KeyModifiers;
use pr_app::input::review_command::ReviewCommand;
use pr_app::input::shortcut_router::{RouteState, ShortcutRouter, SurveyKeys};
use pr_app::menus::command_menu::{self, CommandMenuState};
use pr_app::menus::model::{MenuItemKind, MenuItemModel};
use pr_app::viewmodels::main::WorkspaceStore;
use pr_core::model::RawPairMode;
use pr_core::settings::app_settings::AppSettings;
use pr_core::settings::workspace_settings::{LayoutChoice, WorkspaceSettings};

use crate::support::main_env::{EnvOptions, MainEnv};

const CTRL_SHIFT: KeyModifiers = KeyModifiers(KeyModifiers::CONTROL.0 | KeyModifiers::SHIFT.0);

fn settings() -> AppSettings {
    MainEnv::new().vm.settings().as_ref().clone()
}

fn route(settings: &AppSettings, key: KeyId, modifiers: KeyModifiers, state: RouteState) -> Option<ReviewCommand> {
    ShortcutRouter::from_settings(&settings.shortcuts, &settings.actions).try_resolve(
        key,
        KeyId::NONE,
        modifiers,
        state,
    )
}

#[test]
fn classic_edit_mode_keeps_ctrl_z_for_the_edit_and_never_undoes_a_file() {
    let settings = settings();
    let editing = RouteState {
        is_edit_mode: true,
        ..RouteState::new(false, true)
    };
    let table = [
        (KeyId::Z, KeyModifiers::CONTROL, ReviewCommand::EDIT_UNDO),
        (KeyId::Y, KeyModifiers::CONTROL, ReviewCommand::EDIT_REDO),
        (KeyId::C, CTRL_SHIFT, ReviewCommand::COPY_EDITS),
        (KeyId::V, CTRL_SHIFT, ReviewCommand::PASTE_EDITS),
        (KeyId::OEM5, KeyModifiers::NONE, ReviewCommand::TOGGLE_BEFORE_AFTER),
    ];
    for (key, modifiers, command) in table {
        assert_eq!(route(&settings, key, modifiers, editing), Some(command), "{key:?}");
    }
    let viewing = RouteState::new(false, true);
    assert_eq!(
        route(&settings, KeyId::Z, KeyModifiers::CONTROL, viewing),
        Some(ReviewCommand::UNDO)
    );
    assert_eq!(route(&settings, KeyId::OEM5, KeyModifiers::NONE, viewing), None);
}

#[test]
fn f1_and_ctrl_comma_are_keys_only_where_the_host_has_them_and_they_are_free() {
    let mut settings = settings();
    let on = RouteState {
        app_keys: true,
        ..RouteState::new(false, false)
    };
    assert_eq!(
        route(&settings, KeyId::F1, KeyModifiers::NONE, on),
        Some(ReviewCommand::SHORTCUT_HELP)
    );
    assert_eq!(
        route(&settings, KeyId::OEM_COMMA, KeyModifiers::CONTROL, on),
        Some(ReviewCommand::SHOW_SETTINGS)
    );
    let off = RouteState::new(false, false);
    assert_eq!(route(&settings, KeyId::F1, KeyModifiers::NONE, off), None);
    settings.shortcuts.skip = "F1".to_owned();
    assert_ne!(
        route(&settings, KeyId::F1, KeyModifiers::NONE, on),
        Some(ReviewCommand::SHORTCUT_HELP)
    );
}

#[test]
fn a_rating_key_with_rating_off_is_a_hint_and_the_zoom_digits_stay() {
    let mut settings = settings();
    let hint = RouteState {
        rating_hint: true,
        ..RouteState::new(false, true)
    };
    for key in [KeyId::P, KeyId::X, KeyId::U, KeyId::D0, KeyId::D5, KeyId::D9] {
        assert_eq!(
            route(&settings, key, KeyModifiers::NONE, hint),
            Some(ReviewCommand::RATING_OFF_HINT),
            "{key:?}"
        );
    }
    assert_eq!(
        route(&settings, KeyId::D1, KeyModifiers::NONE, hint),
        Some(ReviewCommand::ZOOM_ACTUAL_SIZE)
    );
    settings.shortcuts.next = "P".to_owned();
    assert_eq!(
        route(&settings, KeyId::P, KeyModifiers::NONE, hint),
        Some(ReviewCommand::NEXT)
    );
}

fn walk<'a>(items: &'a [MenuItemModel], out: &mut Vec<&'a MenuItemModel>) {
    for item in items {
        out.push(item);
        walk(&item.children, out);
    }
}

#[test]
fn every_command_menu_entry_has_a_command_and_names_only_a_key_that_sends_it() {
    let settings = settings();
    let route_state = RouteState {
        app_keys: true,
        ..RouteState::new(false, true)
    };
    let state = CommandMenuState {
        language: "en".to_owned(),
        has_photo: true,
        compare: false,
        fullscreen: false,
    };
    let items = command_menu::entries(&state, &settings, route_state);
    let mut all = Vec::new();
    walk(&items, &mut all);
    let leaves: Vec<_> = all
        .into_iter()
        .filter(|item| matches!(item.kind, MenuItemKind::Command | MenuItemKind::Toggle))
        .collect();
    // The actions, Move, Copy, six of the view and the list of keys.
    assert_eq!(leaves.len(), settings.actions.len() + 9);
    for item in leaves {
        assert!(command_menu::command_of(&item.id).is_some(), "{}", item.id);
    }
    assert_eq!(command_menu::command_of("Undo"), None);
}

#[test]
fn undo_and_open_folder_name_their_keys_and_undo_does_not_in_edit_mode() {
    let settings = settings();
    let entry = |id: &str| MenuItemModel {
        id: id.to_owned(),
        kind: MenuItemKind::Command,
        text: id.to_owned(),
        shortcut_text: None,
        is_enabled: true,
        is_checked: false,
        children: Vec::new(),
        automation_name: None,
    };
    let keys = |route_state| {
        let mut items = [entry("Undo"), entry("OpenFolder")];
        command_menu::add_key_hints(&mut items, &settings, route_state);
        items.map(|item| item.shortcut_text)
    };
    let viewing = RouteState::new(false, true);
    assert_eq!(keys(viewing), [Some("Ctrl+Z".to_owned()), Some("Ctrl+O".to_owned())]);
    let editing = RouteState {
        is_edit_mode: true,
        ..viewing
    };
    assert_eq!(keys(editing), [None, Some("Ctrl+O".to_owned())]);
}

#[test]
fn the_list_of_keys_follows_the_bindings() {
    let env = MainEnv::new();
    let text = env.vm.shortcut_help_text();
    assert!(text.contains("F1: This list"), "{text}");
    assert!(text.contains("Ctrl+Z: Undo"), "{text}");
    assert!(!text.contains("Rating is off"), "{text}");
}

#[test]
fn toolbar_tips_name_the_keys() {
    let tips = MainEnv::new().vm.toolbar_tips();
    assert!(tips.open_folder.ends_with("(Ctrl+O)"), "{}", tips.open_folder);
    assert!(tips.fit.contains("press F,"), "{}", tips.fit);
}

#[test]
fn the_survey_entries_name_their_keys_and_follow_the_open_survey() {
    let settings = settings();
    let state = CommandMenuState {
        language: "en".to_owned(),
        has_photo: true,
        compare: false,
        fullscreen: false,
    };
    let read = |survey| {
        let route_state = RouteState {
            survey,
            ..RouteState::new(false, true)
        };
        let items = command_menu::entries(&state, &settings, route_state);
        let mut all = Vec::new();
        walk(&items, &mut all);
        ["FileMenu.SurveyMark", "ViewMenu.Survey"].map(|id| {
            let item = all.iter().find(|item| item.id == id).expect(id);
            (item.shortcut_text.clone(), item.is_enabled, item.is_checked)
        })
    };
    let key = |name: &str| Some(name.to_owned());
    assert_eq!(
        read(SurveyKeys::Closed),
        [(key("S"), true, false), (key("N"), true, false)]
    );
    assert_eq!(read(SurveyKeys::Open), [(None, false, false), (key("N"), true, true)]);
}

#[test]
fn view_compare_without_a_pair_shows_two_photos_in_the_workspace() {
    let mut env = MainEnv::new();
    env.vm.set_workspace_store(
        std::sync::Arc::new(NoStore),
        WorkspaceSettings {
            layout: LayoutChoice::Workspace,
            ..WorkspaceSettings::default()
        },
    );
    let (folder, _) = env.images("album", &["1.jpg", "2.jpg"]);
    env.open(&folder);

    env.vm.toggle_compare();
    env.settle();

    assert!(env.vm.multi_view_visible());
}

#[test]
fn the_list_of_keys_names_the_jpeg_or_raw_key_on_a_pair() {
    let mut env = MainEnv::with_options(EnvOptions {
        settings: Box::new(|settings| {
            settings.raw_support_enabled = true;
            settings.raw_pair_mode = RawPairMode::PreferJpeg;
            settings.shortcuts.toggle_capture_member = "J".to_owned();
        }),
        ..EnvOptions::default()
    });
    let (folder, _) = env.images("album", &["1.cr3", "1.jpg"]);
    env.open(&folder);

    let text = env.vm.shortcut_help_text();

    assert!(text.contains("J: JPEG or RAW"), "{text}");
}

struct NoStore;

impl WorkspaceStore for NoStore {
    fn save(&self, _value: &WorkspaceSettings) -> std::io::Result<()> {
        Ok(())
    }
}
