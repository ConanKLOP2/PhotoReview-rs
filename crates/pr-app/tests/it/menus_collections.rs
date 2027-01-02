//! The "Collections" submenu (`docs/LIGHTROOM-PLAN.md`, L8) and the `B` key. Rust-only, no C# counterpart.

use pr_app::input::key_id::KeyId;
use pr_app::input::primitives::KeyModifiers;
use pr_app::input::review_command::ReviewCommand;
use pr_app::input::shortcut_router::{RouteState, ShortcutRouter};
use pr_app::menus::collections::{self, CollectionAction, CollectionItem, CollectionMenu, CollectionMenuState};
use pr_app::menus::model::MenuItemModel;
use pr_core::settings::app_settings::AppSettings;

fn item(name: &str, member: bool, in_folder: usize, shown: bool) -> CollectionItem {
    CollectionItem {
        name: name.to_owned(),
        member,
        in_folder,
        shown,
    }
}

fn state(language: &str, items: Vec<CollectionItem>) -> CollectionMenuState {
    CollectionMenuState {
        language: language.to_owned(),
        photo: "1.jpg".to_owned(),
        folder_epoch: 1,
        can_show: true,
        items,
        open_all: false,
        classic: false,
        list_shown: false,
    }
}

fn two() -> Vec<CollectionItem> {
    vec![item("Quick Collection", true, 2, false), item("Trip", false, 7, true)]
}

fn all(items: &[MenuItemModel]) -> Vec<&MenuItemModel> {
    items
        .iter()
        .flat_map(|entry| std::iter::once(entry).chain(all(&entry.children)))
        .collect()
}

fn find<'a>(menu: &'a CollectionMenu, id: &str) -> Option<&'a MenuItemModel> {
    all(&menu.items).into_iter().find(|entry| entry.id == id)
}

fn route() -> RouteState {
    RouteState::new(false, true)
}

#[test]
fn the_quick_collection_comes_first_and_cannot_be_renamed_or_deleted() {
    for (language, quick) in [("en", "Quick Collection"), ("vi", "Bộ sưu tập nhanh")] {
        let menu = collections::entries(&state(language, two()), &AppSettings::default(), route());

        let add = find(&menu, "Collections.Add.0").expect("quick");
        assert_eq!(add.text, quick);
        assert!(add.is_checked);
        assert!(!find(&menu, "Collections.Add.1").expect("trip").is_checked);
        assert_eq!(
            find(&menu, "Collections.Show.0").expect("show").text,
            format!("{quick} (2)")
        );
        assert_eq!(find(&menu, "Collections.Rename.0"), None);
        assert_eq!(find(&menu, "Collections.Delete.0"), None);
        assert_eq!(
            menu.action("Collections.Rename.1"),
            Some(&CollectionAction::Rename("Trip".to_owned()))
        );
        assert_eq!(
            menu.action("Collections.Delete.1"),
            Some(&CollectionAction::Delete("Trip".to_owned()))
        );
        assert_eq!(menu.action("Collections.New"), Some(&CollectionAction::New));
    }
}

#[test]
fn the_shown_collection_is_ticked_and_choosing_it_shows_all_again() {
    let menu = collections::entries(&state("en", two()), &AppSettings::default(), route());

    assert!(find(&menu, "Collections.Show.1").expect("trip").is_checked);
    assert!(find(&menu, "Collections").expect("root").is_checked);
    assert_eq!(menu.action("Collections.Show.1"), Some(&CollectionAction::Show(None)));
    assert_eq!(
        menu.action("Collections.Show.0"),
        Some(&CollectionAction::Show(Some("Quick Collection".to_owned())))
    );
    assert_eq!(
        menu.action("Collections.Add.1"),
        Some(&CollectionAction::Toggle("Trip".to_owned()))
    );

    let mut without = state("en", two());
    without.can_show = false;
    let menu = collections::entries(&without, &AppSettings::default(), route());
    assert_eq!(find(&menu, "Collections.Show"), None);
}

#[test]
fn a_long_name_is_cut_and_no_id_holds_a_name() {
    let name = format!("a\n{}", "x".repeat(200));
    let items = vec![item("Quick Collection", false, 0, false), item(&name, false, 0, false)];
    let menu = collections::entries(&state("en", items), &AppSettings::default(), route());

    let text = &find(&menu, "Collections.Add.1").expect("long").text;
    assert!(text.chars().count() <= 61 && !text.contains('\n'), "{text}");
    assert!(all(&menu.items).iter().all(|entry| !entry.id.contains('x')));
    assert_eq!(menu.action("Collections.Add.1"), Some(&CollectionAction::Toggle(name)));
}

fn shortcut(settings: &AppSettings) -> Option<String> {
    let menu = collections::entries(&state("en", two()), settings, route());
    find(&menu, "Collections.Add.0").and_then(|entry| entry.shortcut_text.clone())
}

#[test]
fn b_toggles_the_quick_collection_unless_the_user_bound_it() {
    let route = |settings: &AppSettings, modifiers, enabled, has_image| {
        let router = ShortcutRouter::from_settings(&settings.shortcuts, &settings.actions);
        let mut state = RouteState::new(false, has_image);
        state.collections_enabled = enabled;
        router.try_resolve(KeyId::B, KeyId::NONE, modifiers, state)
    };
    let plain = AppSettings::default();
    let toggle = Some(ReviewCommand::TOGGLE_QUICK_COLLECTION);
    assert_eq!(route(&plain, KeyModifiers::NONE, true, true), toggle);
    assert_eq!(route(&plain, KeyModifiers::NONE, false, true), None);
    assert_eq!(route(&plain, KeyModifiers::NONE, true, false), None);
    for modifiers in [KeyModifiers::SHIFT, KeyModifiers::CONTROL, KeyModifiers::ALT] {
        assert_eq!(route(&plain, modifiers, true, true), None, "{modifiers:?}");
    }
    assert_eq!(shortcut(&plain).as_deref(), Some("B"));

    let mut bound = AppSettings::default();
    bound.shortcuts.compare = "B".into();
    assert_eq!(
        route(&bound, KeyModifiers::NONE, true, true),
        Some(ReviewCommand::TOGGLE_COMPARE)
    );
    assert_eq!(shortcut(&bound), None);
}

#[test]
fn the_quick_key_is_not_named_in_edit_mode() {
    let editing = RouteState {
        is_edit_mode: true,
        ..route()
    };

    let menu = collections::entries(&state("en", two()), &AppSettings::default(), editing);

    let add = find(&menu, "Collections.Add.0").expect("quick");
    assert_eq!(add.shortcut_text, None);
    assert!(add.is_enabled);
}

#[test]
fn the_lists_across_folders_are_opened_and_left_from_the_menu() {
    let mut asked = state("en", two());
    asked.open_all = true;
    asked.classic = true;
    asked.list_shown = true;
    asked.photo.clear();
    let menu = collections::entries(&asked, &AppSettings::default(), RouteState::new(false, true));

    assert_eq!(
        menu.action("Collections.OpenAll.1"),
        Some(&CollectionAction::OpenAll("Trip".to_owned()))
    );
    assert_eq!(menu.action("Collections.LeaveList"), Some(&CollectionAction::LeaveList));
    assert_eq!(menu.action("Collections.RunAgain"), Some(&CollectionAction::RunAgain));
    assert_eq!(menu.action("Collections.Add.0"), None, "no photo to add");
}
