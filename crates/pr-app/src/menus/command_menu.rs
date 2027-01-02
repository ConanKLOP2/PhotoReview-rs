//! Rust-only, no C# counterpart: the "File actions" and "View" submenus of the right-click menu and the entry that lists
//! the keys, and the key names added to entries of other menus. Appended after the C# items, which stay as they are.
//!
//! Every entry runs the command its key sends, so confirmation, journal, Undo and multi-select are those of the key.

use pr_core::settings::app_settings::AppSettings;

use crate::input::primitives::KeyModifiers;
use crate::input::review_command::ReviewCommand;
use crate::input::shortcut_router::{RouteState, ShortcutRouter, SurveyKeys};
use crate::localization::cull_texts;
use crate::menus::builder::separator;
use crate::menus::model::{MenuItemKind, MenuItemModel};
use crate::viewmodels::main::routed_key;

/// Every id of a file command starts with this: it acts on the photo shown when the menu opened.
pub const FILE_PREFIX: &str = "FileMenu.";
const ACTION_PREFIX: &str = "FileMenu.Action.";
const MOVE_ID: &str = "FileMenu.Move";
const COPY_ID: &str = "FileMenu.Copy";
const COMPARE_ID: &str = "ViewMenu.Compare";
const FULLSCREEN_ID: &str = "ViewMenu.Fullscreen";
const INFO_ID: &str = "ViewMenu.Info";
const KEEP_ZOOM_ID: &str = "ViewMenu.KeepZoom";
// It marks the photo of the menu, so it has the file prefix: another photo on screen drops it.
const SURVEY_MARK_ID: &str = "FileMenu.SurveyMark";
const SURVEY_ID: &str = "ViewMenu.Survey";
/// Id of the entry that lists the keys.
pub const SHORTCUTS_ID: &str = "Keys.Help";

/// What the submenus are built from, taken when the menu opens.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommandMenuState {
    pub language: String,
    pub has_photo: bool,
    pub compare: bool,
    pub fullscreen: bool,
}

/// The command of an id of these menus; `None` for every other id.
pub fn command_of(id: &str) -> Option<ReviewCommand> {
    if let Some(index) = id.strip_prefix(ACTION_PREFIX) {
        return index.parse().ok().map(ReviewCommand::action);
    }
    Some(match id {
        MOVE_ID => ReviewCommand::move_to_folder(false),
        COPY_ID => ReviewCommand::copy_to_folder(false),
        COMPARE_ID => ReviewCommand::TOGGLE_COMPARE,
        FULLSCREEN_ID => ReviewCommand::FULLSCREEN,
        INFO_ID => ReviewCommand::TOGGLE_INFO_OVERLAY,
        KEEP_ZOOM_ID => ReviewCommand::TOGGLE_KEEP_ZOOM,
        SURVEY_MARK_ID => ReviewCommand::MARK_FOR_SURVEY,
        SURVEY_ID => ReviewCommand::TOGGLE_SURVEY,
        SHORTCUTS_ID => ReviewCommand::SHORTCUT_HELP,
        _ => return None,
    })
}

fn entry(id: String, kind: MenuItemKind, text: String, key: Option<String>) -> MenuItemModel {
    MenuItemModel {
        id,
        kind,
        text: text.clone(),
        shortcut_text: key,
        is_enabled: true,
        is_checked: false,
        children: Vec::new(),
        automation_name: Some(text),
    }
}

fn submenu(id: &str, text: String, children: Vec<MenuItemModel>) -> MenuItemModel {
    let mut menu = entry(id.to_owned(), MenuItemKind::Submenu, text, None);
    menu.children = children;
    menu
}

/// A separator, "File actions", "View" and "Keyboard shortcuts". A key is shown only where it does the entry now.
pub fn entries(state: &CommandMenuState, settings: &AppSettings, route: RouteState) -> Vec<MenuItemModel> {
    let router = ShortcutRouter::from_settings(&settings.shortcuts, &settings.actions);
    let code = state.language.as_str();
    let key = |name: &str, command| routed_key(&router, name, KeyModifiers::NONE, route, command);

    let mut files: Vec<MenuItemModel> = settings
        .actions
        .iter()
        .enumerate()
        .filter_map(|(index, action)| {
            let number = i32::try_from(index).ok()?;
            let destination = action.destination.trim();
            let text = if destination.is_empty() {
                action.name.clone()
            } else {
                format!("{} → {destination}", action.name)
            };
            let shortcut = key(&action.shortcut, ReviewCommand::action(number));
            Some(entry(
                format!("{ACTION_PREFIX}{index}"),
                MenuItemKind::Command,
                text,
                shortcut,
            ))
        })
        .collect();
    files.push(separator("Separator.FileMenu".to_owned()));
    files.push(entry(
        MOVE_ID.to_owned(),
        MenuItemKind::Command,
        cull_texts::move_to(code),
        key(&settings.shortcuts.move_to_folder, ReviewCommand::move_to_folder(false)),
    ));
    files.push(entry(
        COPY_ID.to_owned(),
        MenuItemKind::Command,
        cull_texts::copy_to(code),
        key(&settings.shortcuts.copy_to_folder, ReviewCommand::copy_to_folder(false)),
    ));
    for item in &mut files {
        if item.kind != MenuItemKind::Separator {
            item.is_enabled = state.has_photo;
        }
    }

    let toggle = |id: &str, text, shortcut, checked| {
        let mut item = entry(id.to_owned(), MenuItemKind::Toggle, text, shortcut);
        item.is_checked = checked;
        item
    };
    let mut compare = toggle(
        COMPARE_ID,
        cull_texts::compare(code),
        key(&settings.shortcuts.compare, ReviewCommand::TOGGLE_COMPARE),
        state.compare,
    );
    compare.is_enabled = state.has_photo;
    let survey_open = route.survey == SurveyKeys::Open;
    let mut mark = entry(
        SURVEY_MARK_ID.to_owned(),
        MenuItemKind::Command,
        cull_texts::survey_mark(code),
        key("S", ReviewCommand::MARK_FOR_SURVEY),
    );
    mark.is_enabled = state.has_photo && !survey_open;
    let mut survey = toggle(
        SURVEY_ID,
        cull_texts::survey(code),
        key("N", ReviewCommand::TOGGLE_SURVEY),
        survey_open,
    );
    survey.is_enabled = state.has_photo;
    let view = vec![
        compare,
        mark,
        survey,
        toggle(
            FULLSCREEN_ID,
            cull_texts::fullscreen(code),
            key(&settings.shortcuts.fullscreen, ReviewCommand::FULLSCREEN),
            state.fullscreen,
        ),
        toggle(
            INFO_ID,
            cull_texts::info_overlay(code),
            key(
                &settings.shortcuts.toggle_info_overlay,
                ReviewCommand::TOGGLE_INFO_OVERLAY,
            ),
            settings.show_info_overlay,
        ),
        toggle(
            KEEP_ZOOM_ID,
            cull_texts::keep_zoom(code),
            key(&settings.shortcuts.toggle_keep_zoom, ReviewCommand::TOGGLE_KEEP_ZOOM),
            settings.keep_zoom_across_images,
        ),
    ];

    vec![
        separator("Separator.Commands".to_owned()),
        submenu("FileMenu", cull_texts::file_menu(code), files),
        submenu("ViewMenu", cull_texts::view_menu(code), view),
        entry(
            SHORTCUTS_ID.to_owned(),
            MenuItemKind::Command,
            cull_texts::shortcuts_title(code),
            key("F1", ReviewCommand::SHORTCUT_HELP),
        ),
    ]
}

/// Names the fixed and configured keys of entries that other builders leave without one: Undo, Open folder, Settings,
/// and Auto, Copy and Paste of the quick edit. A key is named only where it does that entry now (in edit mode Ctrl+Z
/// is the edit history, so Undo gets none).
pub fn add_key_hints(items: &mut [MenuItemModel], settings: &AppSettings, route: RouteState) {
    let router = ShortcutRouter::from_settings(&settings.shortcuts, &settings.actions);
    add_hints_in(items, &router, settings, route);
}

fn add_hints_in(items: &mut [MenuItemModel], router: &ShortcutRouter, settings: &AppSettings, route: RouteState) {
    let ctrl = KeyModifiers::CONTROL;
    let ctrl_shift = KeyModifiers(KeyModifiers::CONTROL.0 | KeyModifiers::SHIFT.0);
    for item in items {
        let hint = match item.id.as_str() {
            "Undo" => Some((settings.shortcuts.undo.as_str(), ctrl, ReviewCommand::UNDO, "Ctrl+")),
            "OpenFolder" => Some((
                settings.shortcuts.open_folder.as_str(),
                ctrl,
                ReviewCommand::OPEN_FOLDER,
                "Ctrl+",
            )),
            "Settings" => Some(("OemComma", ctrl, ReviewCommand::SHOW_SETTINGS, "Ctrl+")),
            "QuickEdit.Auto" => Some(("U", ctrl, ReviewCommand::AUTO_TONE, "Ctrl+")),
            "QuickEdit.Copy" => Some(("C", ctrl_shift, ReviewCommand::COPY_EDITS, "Ctrl+Shift+")),
            "QuickEdit.Paste" => Some(("V", ctrl_shift, ReviewCommand::PASTE_EDITS, "Ctrl+Shift+")),
            "QuickEdit.BeforeAfter" => Some(("Oem5", KeyModifiers::NONE, ReviewCommand::TOGGLE_BEFORE_AFTER, "")),
            _ => None,
        };
        if let Some((name, modifiers, command, prefix)) = hint
            && let Some(key) = routed_key(router, name, modifiers, route, command)
        {
            item.shortcut_text = Some(format!("{prefix}{key}"));
        }
        add_hints_in(&mut item.children, router, settings, route);
    }
}
