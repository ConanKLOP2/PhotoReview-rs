//! The "Open in External Editor" menu entry (C# `ContextMenuModelBuilder.ExternalEditorItem`). With no editor the entry stays the single command; with one or more it is a submenu.
//! The builder arm `ContextMenuItemId::ExternalEditor` in `menus::builder` calls [`external_editor_item`].

use crate::menus::builder::{command, separator};
use crate::menus::model::{ContextMenuBuildContext, MenuItemKind, MenuItemModel};
use pr_core::settings::external_editors::ExternalEditors;
use pr_l10n::tr;

/// C# `ExternalEditorOpenPrefix`: id of one editor entry is `"ExternalEditor.Open." + editor.id`. The shell controller parses the same text
/// (`pr_platform_win::shell_menus::controller::EXTERNAL_EDITOR_OPEN_PREFIX`; a test compares the two).
pub const EXTERNAL_EDITOR_OPEN_PREFIX: &str = "ExternalEditor.Open.";
/// C# `ExternalEditorAddId`: the "Add more editors..." entry.
pub const EXTERNAL_EDITOR_ADD_ID: &str = "ExternalEditor.Add";
/// C# `ExternalEditorSetDefaultId`: the "Set default editor..." entry.
pub const EXTERNAL_EDITOR_SET_DEFAULT_ID: &str = "ExternalEditor.SetDefault";
/// The separator before the two fixed entries (`Separator("Separator.ExternalEditor")`).
pub const EXTERNAL_EDITOR_SEPARATOR_ID: &str = "Separator.ExternalEditor";

/// C# `ExternalEditorItem(context)`.
///
/// `editors = ExternalEditors::effective(settings)`. Empty: the single command `ExternalEditor` (enabled). Otherwise a submenu `"ExternalEditor"` whose children are, in order:
/// one toggle per editor (id `EXTERNAL_EDITOR_OPEN_PREFIX + editor.id`; shortcut only on the default editor and only when not blank; enabled = `context.has_image`;
/// checked = the effective default, an unknown id = the first), the separator, the always-enabled Add command, and the always-enabled Set default command.
pub fn external_editor_item(context: &ContextMenuBuildContext<'_>) -> MenuItemModel {
    let settings = context.settings;
    let editors = ExternalEditors::effective(settings);
    let mut item = command(
        "ExternalEditor",
        tr::main_menu_open_in_external_editor(),
        None,
        tr::main_menu_open_in_external_editor_automation_name(),
        true,
    );
    if editors.is_empty() {
        return item;
    }
    let default_id = ExternalEditors::effective_default(settings).map(|editor| editor.id);
    let mut children = Vec::with_capacity(editors.len() + 3);
    for editor in editors {
        let is_default = default_id.as_deref() == Some(editor.id.as_str());
        let name = editor.display_name();
        let mut child = command(
            &format!("{EXTERNAL_EDITOR_OPEN_PREFIX}{}", editor.id),
            name.clone(),
            is_default.then_some(settings.shortcuts.open_in_default_editor.as_str()),
            tr::main_menu_external_editor_item_automation_name(name.as_str()),
            context.has_image,
        );
        child.kind = MenuItemKind::Toggle;
        child.is_checked = is_default;
        children.push(child);
    }
    children.push(separator(EXTERNAL_EDITOR_SEPARATOR_ID.to_owned()));
    children.push(command(
        EXTERNAL_EDITOR_ADD_ID,
        tr::main_menu_external_editor_add(),
        None,
        tr::main_menu_external_editor_add_automation_name(),
        true,
    ));
    children.push(command(
        EXTERNAL_EDITOR_SET_DEFAULT_ID,
        tr::main_menu_external_editor_set_default(),
        None,
        tr::main_menu_external_editor_set_default_automation_name(),
        true,
    ));
    item.kind = MenuItemKind::Submenu;
    item.children = children;
    item
}
