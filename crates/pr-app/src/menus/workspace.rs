//! Rust-only, no C# counterpart (`docs/WORKSPACE-PLAN.md`): the entry of the right-click menu that leaves the workspace,
//! so that the keyboard (Menu key, Shift+F10) can do it too. Classic gets no entry: its menu stays the C# one.

use crate::localization::workspace_texts::{WorkspaceText, text_for};
use crate::menus::builder::separator;
use crate::menus::model::{MenuItemKind, MenuItemModel};

pub const CLASSIC_ID: &str = "Workspace.Classic";

/// The entries to append to the right-click menu of the workspace.
pub fn entries(language: &str) -> Vec<MenuItemModel> {
    let text = text_for(language, WorkspaceText::SwitchToClassic);
    vec![
        separator("Separator.Workspace".to_owned()),
        MenuItemModel {
            id: CLASSIC_ID.to_owned(),
            kind: MenuItemKind::Command,
            text: text.clone(),
            shortcut_text: None,
            is_enabled: true,
            is_checked: false,
            children: Vec::new(),
            automation_name: Some(text),
        },
    ]
}
