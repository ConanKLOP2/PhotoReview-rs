//! Rust-only, no C# counterpart: the "Recent folders" submenu of the right-click menu, after the C# items.

use crate::localization::recent_texts;
use crate::menus::builder::separator;
use crate::menus::model::{MenuItemKind, MenuItemModel};

/// Id of the submenu; every id inside it starts with this and a dot.
pub const SUBMENU_ID: &str = "Recent";

/// Most characters of a path in the menu.
const MAX_PATH_CHARS: usize = 60;

/// What the menu is built from, taken when it opens.
#[derive(Debug, Clone, Default)]
pub struct RecentMenuState {
    pub language: String,
    /// The newest first.
    pub folders: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RecentAction {
    Open(String),
    Clear,
}

/// The entries to append to the right-click menu, and what each command id of them does.
#[derive(Debug, Default)]
pub struct RecentMenu {
    pub items: Vec<MenuItemModel>,
    pub actions: Vec<(String, RecentAction)>,
}

impl RecentMenu {
    pub fn action(&self, id: &str) -> Option<&RecentAction> {
        self.actions
            .iter()
            .find_map(|(other, action)| (other == id).then_some(action))
    }
}

/// The end of a long path: the folder's own name is what tells two apart.
pub(crate) fn path_label(folder: &str) -> String {
    let length = folder.chars().count();
    if length <= MAX_PATH_CHARS {
        return folder.to_owned();
    }
    let end: String = folder.chars().skip(length - MAX_PATH_CHARS).collect();
    format!("…{end}")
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

/// A separator and the submenu.
pub fn entries(state: &RecentMenuState) -> RecentMenu {
    let mut menu = RecentMenu::default();
    let mut children = Vec::new();
    for (position, folder) in state.folders.iter().enumerate() {
        let id = format!("{SUBMENU_ID}.{position}");
        menu.actions.push((id.clone(), RecentAction::Open(folder.clone())));
        children.push(item(id, MenuItemKind::Command, path_label(folder)));
    }
    children.push(separator(format!("Separator.{SUBMENU_ID}.Clear")));
    let id = format!("{SUBMENU_ID}.Clear");
    menu.actions.push((id.clone(), RecentAction::Clear));
    let text = recent_texts::clear(&state.language);
    children.push(item(id, MenuItemKind::Command, text));

    let mut top = item(
        SUBMENU_ID.to_owned(),
        MenuItemKind::Submenu,
        recent_texts::menu(&state.language),
    );
    top.children = children;
    menu.items = vec![separator(format!("Separator.{SUBMENU_ID}")), top];
    menu
}
