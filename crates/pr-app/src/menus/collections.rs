//! Rust-only, no C# counterpart (`docs/LIGHTROOM-PLAN.md`, L8): the "Collections" submenu of the right-click menu. It
//! is appended after the C# items, the rating and the filter submenus, so the C# menu stays as it is.
//!
//! Ids are positions, never names: names are the user's text.

use pr_core::library::collections::QUICK_COLLECTION;
use pr_core::settings::app_settings::AppSettings;
use pr_core::text::eq_ignore_case;

use crate::input::key_id::KeyId;
use crate::input::primitives::KeyModifiers;
use crate::input::review_command::ReviewCommand;
use crate::input::shortcut_router::{RouteState, ShortcutRouter};
use crate::localization::feature_texts::{FeatureText, text_for};
use crate::localization::is_vietnamese;
use crate::localization::workspace_texts::{self, WorkspaceText};
use crate::menus::builder::{display_key_name, separator};
use crate::menus::library::{MAX_VALUES, shorten};
use crate::menus::model::{MenuItemKind, MenuItemModel};

/// Id of the submenu; every id inside it starts with this and a dot.
pub const SUBMENU_ID: &str = "Collections";

/// One collection, as the menu was opened.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CollectionItem {
    pub name: String,
    /// The photo of the menu is in it.
    pub member: bool,
    /// Photos of the folder that are in it.
    pub in_folder: usize,
    /// Only its photos are shown (or are about to be).
    pub shown: bool,
}

/// What the menu is built from, taken when it opens.
#[derive(Debug, Clone)]
pub struct CollectionMenuState {
    pub language: String,
    /// The photo of the menu: a toggle chosen after another photo came on screen does nothing.
    pub photo: String,
    pub folder_epoch: i64,
    /// "Show only" can be offered.
    pub can_show: bool,
    /// The Quick Collection first, always.
    pub items: Vec<CollectionItem>,
    /// "Open all (every folder)" can be offered.
    pub open_all: bool,
    /// The Classic layout is on: opening a list switches to the workspace layout, which the entry says.
    pub classic: bool,
    /// A collection is shown across folders: it can be read again and left.
    pub list_shown: bool,
}

/// Rust-only (W9): the collections for the panel of the workspace.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CollectionList {
    pub folder_epoch: i64,
    /// "Show only" can be offered.
    pub can_show: bool,
    /// The Quick Collection first, always; `member` is never set.
    pub items: Vec<CollectionItem>,
    /// A collection is shown across folders: it can be read again and left.
    pub list_shown: bool,
}

/// What an entry of the submenu does.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CollectionAction {
    Toggle(String),
    /// `None`: all photos again.
    Show(Option<String>),
    /// Every photo of the collection, from all folders.
    OpenAll(String),
    /// Read the shown list again.
    RunAgain,
    /// From the shown list back to the folder.
    LeaveList,
    New,
    Rename(String),
    Delete(String),
}

/// The entries to append to the right-click menu, and what each command id of them does.
#[derive(Debug, Default)]
pub struct CollectionMenu {
    pub items: Vec<MenuItemModel>,
    pub actions: Vec<(String, CollectionAction)>,
}

impl CollectionMenu {
    pub fn action(&self, id: &str) -> Option<&CollectionAction> {
        self.actions
            .iter()
            .find_map(|(other, action)| (other == id).then_some(action))
    }
}

pub(crate) fn is_quick(name: &str) -> bool {
    eq_ignore_case(name, QUICK_COLLECTION)
}

/// The name on screen: the Quick Collection in the UI language, any other as the user typed it.
pub fn display_name(name: &str, language: &str) -> String {
    if is_quick(name) {
        text_for(language, FeatureText::QuickCollection)
    } else {
        shorten(name)
    }
}

fn item(id: String, kind: MenuItemKind, text: String) -> MenuItemModel {
    MenuItemModel {
        id,
        kind,
        text: text.clone(),
        shortcut_text: None,
        is_enabled: true,
        is_checked: false,
        children: Vec::new(),
        automation_name: Some(text),
    }
}

/// One submenu with an entry per listed collection; `None` when there is none. At most [`MAX_VALUES`] are listed, the
/// ticked ones even above it.
fn list(
    menu: &mut CollectionMenu,
    state: &CollectionMenuState,
    (name, title): (&str, FeatureText<'_>),
    mut entry: impl FnMut(&CollectionItem) -> Option<(String, bool, CollectionAction)>,
) -> Option<MenuItemModel> {
    let mut children = Vec::new();
    let mut left_out = 0;
    for (position, collection) in state.items.iter().enumerate() {
        let Some((text, ticked, action)) = entry(collection) else {
            continue;
        };
        if position >= MAX_VALUES && !ticked {
            left_out += 1;
            continue;
        }
        let id = format!("{SUBMENU_ID}.{name}.{position}");
        menu.actions.push((id.clone(), action));
        let mut child = item(id, MenuItemKind::Toggle, text);
        child.is_checked = ticked;
        children.push(child);
    }
    if left_out > 0 {
        let text = text_for(&state.language, FeatureText::MoreValues { count: left_out });
        let mut note = item(format!("{SUBMENU_ID}.{name}.More"), MenuItemKind::Command, text);
        note.is_enabled = false;
        children.push(note);
    }
    if children.is_empty() {
        return None;
    }
    let text = text_for(&state.language, title);
    let mut submenu = item(format!("{SUBMENU_ID}.{name}"), MenuItemKind::Submenu, text);
    submenu.is_checked = children.iter().any(|child| child.is_checked);
    submenu.children = children;
    Some(submenu)
}

/// The submenu "Open all (every folder)", one command per collection.
fn add_open_all(menu: &mut CollectionMenu, children: &mut Vec<MenuItemModel>, state: &CollectionMenuState) {
    let language = state.language.as_str();
    let submenu = list(menu, state, ("OpenAll", FeatureText::ShowOnly), |collection| {
        let text = display_name(&collection.name, language);
        Some((text, false, CollectionAction::OpenAll(collection.name.clone())))
    });
    let Some(mut submenu) = submenu else {
        return;
    };
    let mut title = workspace_texts::text_for(language, WorkspaceText::OpenAll);
    if state.classic {
        title.push_str(if is_vietnamese(language) {
            " - bố cục không gian làm việc"
        } else {
            " - in the workspace layout"
        });
    }
    submenu.automation_name = Some(title.clone());
    submenu.text = title;
    // Commands, not ticks.
    for child in &mut submenu.children {
        if child.is_enabled {
            child.kind = MenuItemKind::Command;
        }
    }
    children.push(submenu);
}

/// A separator and the submenu. The key is shown only where it toggles now (a key the user bound keeps its meaning,
/// and edit mode ignores it).
pub fn entries(state: &CollectionMenuState, settings: &AppSettings, route: RouteState) -> CollectionMenu {
    let router = ShortcutRouter::from_settings(&settings.shortcuts, &settings.actions);
    // The submenu is built only with a collection store.
    let route = RouteState {
        collections_enabled: true,
        ..route
    };
    let routed = router.try_resolve(KeyId::B, KeyId::NONE, KeyModifiers::NONE, route);
    let quick_key = (routed == Some(ReviewCommand::TOGGLE_QUICK_COLLECTION)).then(|| display_key_name("B"));

    let language = state.language.as_str();
    let mut menu = CollectionMenu::default();
    let mut children = Vec::new();

    // A shown list with nothing left to show has no photo to add.
    let add = list(&mut menu, state, ("Add", FeatureText::AddOrRemove), |collection| {
        (!state.photo.is_empty()).then(|| {
            let action = CollectionAction::Toggle(collection.name.clone());
            (display_name(&collection.name, language), collection.member, action)
        })
    });
    if let Some(mut add) = add {
        // The Quick Collection is the first one.
        if let Some(first) = add.children.first_mut() {
            first.shortcut_text = quick_key;
        }
        children.push(add);
    }
    if state.can_show {
        children.extend(list(&mut menu, state, ("Show", FeatureText::ShowOnly), |collection| {
            let text = format!(
                "{} ({})",
                display_name(&collection.name, language),
                collection.in_folder
            );
            let target = (!collection.shown).then(|| collection.name.clone());
            Some((text, collection.shown, CollectionAction::Show(target)))
        }));
    }

    if state.open_all {
        add_open_all(&mut menu, &mut children, state);
    }
    if state.list_shown {
        let entries = [
            ("RunAgain", WorkspaceText::RunAgain, CollectionAction::RunAgain),
            ("LeaveList", WorkspaceText::BackToFolder, CollectionAction::LeaveList),
        ];
        for (name, text, action) in entries {
            let id = format!("{SUBMENU_ID}.{name}");
            menu.actions.push((id.clone(), action));
            let text = workspace_texts::text_for(language, text);
            children.push(item(id, MenuItemKind::Command, text));
        }
    }

    children.push(separator(format!("Separator.{SUBMENU_ID}.New")));
    let id = format!("{SUBMENU_ID}.New");
    menu.actions.push((id.clone(), CollectionAction::New));
    let text = text_for(language, FeatureText::NewCollection);
    children.push(item(id, MenuItemKind::Command, text));

    type Own = fn(String) -> CollectionAction;
    let owned: [(&str, FeatureText<'static>, Own); 2] = [
        ("Rename", FeatureText::RenameCollection, CollectionAction::Rename),
        ("Delete", FeatureText::DeleteCollection, CollectionAction::Delete),
    ];
    for (name, title, action) in owned {
        let submenu = list(&mut menu, state, (name, title), |collection| {
            (!is_quick(&collection.name)).then(|| {
                let text = display_name(&collection.name, language);
                (text, false, action(collection.name.clone()))
            })
        });
        if let Some(mut submenu) = submenu {
            // Commands, not ticks.
            for child in &mut submenu.children {
                if child.is_enabled {
                    child.kind = MenuItemKind::Command;
                }
            }
            children.push(submenu);
        }
    }

    let title = text_for(language, FeatureText::Collections);
    let mut top = item(SUBMENU_ID.to_owned(), MenuItemKind::Submenu, title);
    top.is_checked = state.items.iter().any(|collection| collection.shown);
    top.children = children;
    menu.items = vec![separator(format!("Separator.{SUBMENU_ID}")), top];
    menu
}
