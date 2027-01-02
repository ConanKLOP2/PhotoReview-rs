//! The seams of the features: nothing of them shows while they are empty, and their keys yield to the user's own.
//! Rust-only, no C# counterpart.

use crate::support;

use std::sync::Arc;

use pr_app::coordinators::export::{ExportFailure, ExportRequest, ExportStage, Exported, JpegExporter};
use pr_app::input::feature_keys::{FeatureKey, FeatureKeySet};
use pr_app::input::key_id::KeyId;
use pr_app::input::primitives::KeyModifiers;
use pr_app::input::review_command::{ReviewCommand, ReviewCommandType};
use pr_app::input::shortcut_router::{RouteState, ShortcutRouter, SurveyKeys, WorkspaceKeys};
use pr_app::menus::model::{MenuItemKind, MenuItemModel};
use pr_app::viewmodels::main::{ChangeSet, more_tools_menu};
use pr_core::settings::app_settings::AppSettings;
use pr_core::settings::shortcuts::ReviewAction;
use pr_core::sync::CancelToken;
use support::main_env::MainEnv;

const NONE: KeyModifiers = KeyModifiers::NONE;
const SHIFT: KeyModifiers = KeyModifiers::SHIFT;
const CONTROL: KeyModifiers = KeyModifiers::CONTROL;

fn control_shift() -> KeyModifiers {
    KeyModifiers::CONTROL | KeyModifiers::SHIFT
}

/// Every key of a feature, the name a user would bind to it, and a layout it works in.
fn feature_table() -> [(FeatureKey, KeyId, KeyModifiers, &'static str, WorkspaceKeys); 12] {
    use FeatureKey as F;
    use WorkspaceKeys as W;
    [
        (F::SecondToggle, KeyId::F12, NONE, "F12", W::Off),
        (F::SecondMode, KeyId::F12, SHIFT, "F12", W::Off),
        (F::SecondLock, KeyId::F12, CONTROL, "F12", W::Off),
        (F::StackGroup, KeyId::G, CONTROL, "G", W::Loupe),
        (F::StackUngroup, KeyId::G, control_shift(), "G", W::Grid),
        (F::StackToggle, KeyId::G, SHIFT, "G", W::Loupe),
        (F::StackTop, KeyId::S, SHIFT, "S", W::Grid),
        (F::SlidePause, KeyId::SPACE, NONE, "Space", W::Off),
        (F::VideoPlay, KeyId::SPACE, NONE, "Space", W::Loupe),
        (F::VideoBack, KeyId::OEM_COMMA, NONE, "OemComma", W::Off),
        (F::VideoForward, KeyId::OEM_PERIOD, NONE, "OemPeriod", W::Grid),
        (F::VideoMute, KeyId::OEM2, NONE, "OemQuestion", W::Off),
    ]
}

fn router(change: impl FnOnce(&mut AppSettings)) -> ShortcutRouter {
    let mut settings = AppSettings::default();
    change(&mut settings);
    ShortcutRouter::from_settings(&settings.shortcuts, &settings.actions)
}

fn state(workspace: WorkspaceKeys, keys: &[FeatureKey]) -> RouteState {
    RouteState {
        workspace,
        features: keys.iter().copied().collect(),
        ..RouteState::new(false, true)
    }
}

fn resolve(router: &ShortcutRouter, key: KeyId, modifiers: KeyModifiers, state: RouteState) -> Option<ReviewCommand> {
    router.try_resolve(key, KeyId::NONE, modifiers, state)
}

#[test]
fn without_a_feature_every_key_answers_as_before() {
    let router = router(|_| {});
    for workspace in [WorkspaceKeys::Off, WorkspaceKeys::Loupe, WorkspaceKeys::Grid] {
        let escape = if workspace == WorkspaceKeys::Off {
            ReviewCommand::CLOSE
        } else {
            ReviewCommand::WORKSPACE_ESCAPE
        };
        for (_, key, modifiers, _, _) in feature_table() {
            let expected = (key == KeyId::SPACE).then_some(ReviewCommand::SKIP);
            assert_eq!(
                resolve(&router, key, modifiers, state(workspace, &[])),
                expected,
                "{key:?} {modifiers:?} {workspace:?}"
            );
        }
        assert_eq!(
            resolve(&router, KeyId::ESCAPE, NONE, state(workspace, &[])),
            Some(escape)
        );
    }
}

#[test]
fn each_key_runs_its_feature_while_the_set_holds_it() {
    let router = router(|_| {});
    for (feature, key, modifiers, _, workspace) in feature_table() {
        let command = resolve(&router, key, modifiers, state(workspace, &[feature]));
        assert_eq!(command, Some(ReviewCommand::feature(feature)), "{feature:?}");
        assert_eq!(command.and_then(ReviewCommand::feature_key), Some(feature));

        // Every other key of a feature that is on leaves this one alone.
        let others: Vec<FeatureKey> = FeatureKey::ALL.into_iter().filter(|other| *other != feature).collect();
        let without = resolve(&router, key, modifiers, state(workspace, &others));
        assert_ne!(without, Some(ReviewCommand::feature(feature)), "{feature:?}");
    }
}

#[test]
fn a_binding_of_the_user_wins_over_a_feature_key() {
    for (feature, key, modifiers, name, workspace) in feature_table() {
        let bound = router(|settings| {
            settings.shortcuts.skip = String::new();
            name.clone_into(&mut settings.shortcuts.next);
        });
        let command = resolve(&bound, key, modifiers, state(workspace, &[feature]));
        assert_ne!(
            command.map(|command| command.kind),
            Some(ReviewCommandType::Feature),
            "{feature:?}"
        );

        let action = router(|settings| {
            let mut own = ReviewAction::defaults(&|_| String::new(), "")[0].clone();
            name.clone_into(&mut own.shortcut);
            settings.actions = vec![own];
        });
        let command = resolve(&action, key, modifiers, state(workspace, &[feature]));
        assert_ne!(
            command.map(|command| command.kind),
            Some(ReviewCommandType::Feature),
            "{feature:?}"
        );
    }
}

#[test]
fn escape_stops_the_slideshow_before_every_other_escape_rule() {
    let router = router(|_| {});
    let on = [FeatureKey::SlideStop];
    let open = state(WorkspaceKeys::Off, &on);
    for case in [
        open,
        RouteState {
            is_fullscreen: true,
            ..open
        },
        RouteState {
            is_edit_mode: true,
            ..open
        },
        RouteState {
            survey: SurveyKeys::Open,
            ..open
        },
        RouteState {
            has_image: false,
            ..open
        },
        state(WorkspaceKeys::Loupe, &on),
        state(WorkspaceKeys::Develop, &on),
    ] {
        assert_eq!(
            resolve(&router, KeyId::ESCAPE, NONE, case),
            Some(ReviewCommand::feature(FeatureKey::SlideStop)),
            "{case:?}"
        );
    }
}

#[test]
fn the_second_screen_keys_work_in_full_screen_and_without_a_photo() {
    let router = router(|_| {});
    let case = RouteState {
        is_fullscreen: true,
        has_image: false,
        ..state(WorkspaceKeys::Off, &[FeatureKey::SecondToggle])
    };
    assert_eq!(
        resolve(&router, KeyId::F12, NONE, case),
        Some(ReviewCommand::feature(FeatureKey::SecondToggle))
    );
}

#[test]
fn a_running_slideshow_takes_space_before_a_video() {
    let router = router(|_| {});
    let both = state(WorkspaceKeys::Off, &[FeatureKey::SlidePause, FeatureKey::VideoPlay]);
    assert_eq!(
        resolve(&router, KeyId::SPACE, NONE, both),
        Some(ReviewCommand::feature(FeatureKey::SlidePause))
    );
}

#[test]
fn stack_keys_work_only_in_the_loupe_and_the_grid() {
    let router = router(|_| {});
    let stacks = [
        FeatureKey::StackGroup,
        FeatureKey::StackUngroup,
        FeatureKey::StackToggle,
        FeatureKey::StackTop,
    ];
    for workspace in [WorkspaceKeys::Off, WorkspaceKeys::Develop, WorkspaceKeys::Compare] {
        for (key, modifiers) in [
            (KeyId::G, CONTROL),
            (KeyId::G, control_shift()),
            (KeyId::G, SHIFT),
            (KeyId::S, SHIFT),
        ] {
            let command = resolve(&router, key, modifiers, state(workspace, &stacks));
            assert_ne!(
                command.map(|command| command.kind),
                Some(ReviewCommandType::Feature),
                "{key:?} {modifiers:?} {workspace:?}"
            );
        }
    }
}

#[test]
fn only_the_video_steps_repeat_while_held() {
    for feature in FeatureKey::ALL {
        let steps = matches!(feature, FeatureKey::VideoBack | FeatureKey::VideoForward);
        assert_eq!(
            ReviewCommand::feature(feature).ignores_auto_repeat(),
            !steps,
            "{feature:?}"
        );
    }
}

#[test]
fn a_change_of_a_feature_is_a_change_that_is_not_only_thumbnails() {
    let features = ChangeSet {
        features: true,
        ..ChangeSet::default()
    };
    assert!(!features.is_empty());
    assert!(!features.is_only_thumbnails());

    let mut merged = ChangeSet {
        thumbnails: true,
        ..ChangeSet::default()
    };
    merged.merge(features.clone());
    assert!(merged.features && !merged.is_only_thumbnails());
    merged.merge(ChangeSet::default());
    assert!(merged.features);
}

#[test]
fn the_submenu_of_the_features_appears_only_with_an_entry() {
    assert!(more_tools_menu(Vec::new(), "en").is_empty());

    let entry = MenuItemModel {
        id: "Feature.Print.Run".to_owned(),
        kind: MenuItemKind::Command,
        text: "Print".to_owned(),
        shortcut_text: None,
        is_enabled: true,
        is_checked: false,
        children: Vec::new(),
        automation_name: Some("Print".to_owned()),
    };
    for (language, title) in [("en", "More tools"), ("vi-VN", "Công cụ thêm")] {
        let menu = more_tools_menu(vec![entry.clone()], language);
        assert_eq!(menu.len(), 2);
        assert_eq!(menu[0].kind, MenuItemKind::Separator);
        assert_eq!(menu[1].kind, MenuItemKind::Submenu);
        assert_eq!(menu[1].text, title);
        assert_eq!(menu[1].children, std::slice::from_ref(&entry));
    }
}

#[test]
fn empty_features_add_nothing_to_the_window() {
    let mut env = MainEnv::new();
    let (folder, paths) = env.images("features_empty", &["a.png"]);
    env.open(&folder);

    assert!(env.vm.is_idle());
    assert!(env.vm.feature_menu().is_empty());
    assert_eq!(env.vm.feature_keys(), FeatureKeySet::default());
    assert!(!env.vm.other_heavy_job());
    assert!(!env.vm.cancel_features());
    assert_eq!(env.vm.apply_feature("Feature.Print.Run"), ChangeSet::default());
    for feature in FeatureKey::ALL {
        let changes = env.vm.apply_feature_command(ReviewCommand::feature(feature));
        assert_eq!(changes, ChangeSet::default(), "{feature:?}");
    }
    let badge = env.vm.photo_badge(&paths[0]);
    assert_eq!((badge.stack, badge.video), (None, None));
}

struct Canceling;

impl JpegExporter for Canceling {
    fn export(
        &self,
        _request: &ExportRequest,
        _cancel: &CancelToken,
        _stage: &dyn Fn(ExportStage),
    ) -> Result<Exported, ExportFailure> {
        Err(ExportFailure::Canceled)
    }
}

#[test]
fn a_running_export_is_a_heavy_job() {
    let mut env = MainEnv::new();
    env.vm.set_exporter(Arc::new(Canceling));
    let (folder, _) = env.images("features_heavy", &["a.png"]);
    env.open(&folder);

    env.vm.export_current();

    assert!(env.vm.is_exporting());
    assert!(env.vm.other_heavy_job());
    env.settle();
    assert!(!env.vm.other_heavy_job());
}

#[test]
fn ctrl_l_filters_the_picks_in_classic_only() {
    let router = router(|_| {});
    let on = [FeatureKey::PickFilter];
    assert_eq!(
        resolve(&router, KeyId::L, CONTROL, state(WorkspaceKeys::Off, &on)),
        Some(ReviewCommand::feature(FeatureKey::PickFilter))
    );
    for workspace in [WorkspaceKeys::Loupe, WorkspaceKeys::Grid, WorkspaceKeys::Develop] {
        assert_eq!(
            resolve(&router, KeyId::L, CONTROL, state(workspace, &on)),
            None,
            "{workspace:?}"
        );
    }
}
