//! Rust-only, no C# counterpart (`docs/LIGHTROOM-PLAN.md`, E5; ADR-D-2026-12-22): the "Quick edit" submenu of the
//! right-click menu. It is appended after the C# items and the other Rust submenus, so the C# menu stays as it is.
//!
//! Presets and copy/paste are offered here only, in edit mode: they have no key. With photos selected, paste and the
//! presets are offered for all of them.

use pr_core::edit::preset::{Preset, PresetValues};
use pr_core::settings::app_settings::AppSettings;

use crate::coordinators::export::QUALITY_CHOICES;
use crate::coordinators::merge::{MergeOptions, OutputSize};
use crate::input::key_id::KeyId;
use crate::input::primitives::KeyModifiers;
use crate::input::review_command::ReviewCommand;
use crate::input::shortcut_router::{RouteState, ShortcutRouter, WorkspaceKeys};
use crate::localization::feature_texts::{FeatureText, text_for};
use crate::localization::merge_texts;
use crate::localization::workspace_texts::{self, WorkspaceText};
use crate::menus::builder::{display_key_name, separator};
use crate::menus::library::{MAX_VALUES, shorten};
use crate::menus::model::{MenuItemKind, MenuItemModel};

/// Id of the submenu; every id inside it starts with this and a dot.
pub const SUBMENU_ID: &str = "QuickEdit";

/// What the menu is built from, taken when it opens.
#[derive(Debug, Clone)]
pub struct EditMenuState {
    pub language: String,
    /// The photo of the menu: a choice made after another photo came on screen does nothing.
    pub photo: String,
    pub folder_epoch: i64,
    /// Edit mode is open.
    pub editing: bool,
    /// The recipe of the photo is read and can be changed; outside edit mode: photos are selected.
    pub ready: bool,
    /// The recipe can be changed and something was copied.
    pub can_paste: bool,
    /// A preset store is connected.
    pub presets_enabled: bool,
    pub presets: Vec<Preset>,
    /// "Blend exposures"; `None` adds nothing.
    pub merge: Option<MergeMenuState>,
}

/// The "Blend exposures" entries.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MergeMenuState {
    /// The selected photos can be blended now.
    pub can_run: bool,
    /// A blend is under way: it can be cancelled.
    pub running: bool,
    pub options: MergeOptions,
}

/// What an entry of "Blend exposures" does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MergeAction {
    Run,
    Cancel,
    Align,
    ReduceMoving,
    Size(OutputSize),
    Quality(i32),
}

/// What an entry of the submenu does.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EditAction {
    /// Opens or closes edit mode.
    Toggle,
    /// Turns the photo by this many quarter turns clockwise.
    Turn(i32),
    Copy,
    Paste,
    SavePreset,
    /// The values as the menu showed them.
    ApplyPreset(PresetValues),
    Merge(MergeAction),
}

/// The entries to append to the right-click menu, and what each command id of them does.
#[derive(Debug, Default)]
pub struct EditMenu {
    pub items: Vec<MenuItemModel>,
    pub actions: Vec<(String, EditAction)>,
}

impl EditMenu {
    pub fn action(&self, id: &str) -> Option<&EditAction> {
        self.actions
            .iter()
            .find_map(|(other, action)| (other == id).then_some(action))
    }
}

fn item(id: String, kind: MenuItemKind, text: String, enabled: bool) -> MenuItemModel {
    MenuItemModel {
        id,
        kind,
        text: text.clone(),
        shortcut_text: None,
        is_enabled: enabled,
        is_checked: false,
        children: Vec::new(),
        automation_name: Some(text),
    }
}

fn command(
    menu: &mut EditMenu,
    name: &str,
    kind: MenuItemKind,
    text: String,
    enabled: bool,
    action: EditAction,
) -> MenuItemModel {
    let id = format!("{SUBMENU_ID}.{name}");
    menu.actions.push((id.clone(), action));
    item(id, kind, text, enabled)
}

/// The presets, at most [`MAX_VALUES`] of them; `None` without one.
fn apply_menu(menu: &mut EditMenu, state: &EditMenuState) -> Option<MenuItemModel> {
    if state.presets.is_empty() {
        return None;
    }
    let mut children = Vec::new();
    for (position, preset) in state.presets.iter().take(MAX_VALUES).enumerate() {
        children.push(command(
            menu,
            &format!("Apply.{position}"),
            MenuItemKind::Command,
            shorten(&preset.name),
            state.ready,
            EditAction::ApplyPreset(preset.values),
        ));
    }
    let left_out = state.presets.len().saturating_sub(MAX_VALUES);
    if left_out > 0 {
        let text = text_for(&state.language, FeatureText::MoreValues { count: left_out });
        let id = format!("{SUBMENU_ID}.Apply.More");
        children.push(item(id, MenuItemKind::Command, text, false));
    }
    let text = text_for(&state.language, FeatureText::ApplyPreset);
    let mut submenu = item(format!("{SUBMENU_ID}.Apply"), MenuItemKind::Submenu, text, true);
    submenu.children = children;
    Some(submenu)
}

/// The submenu "Blend exposures": the command, its cancel and its session options.
fn merge_menu(menu: &mut EditMenu, language: &str, state: MergeMenuState) -> MenuItemModel {
    let mut entry = |name: &str, kind: MenuItemKind, text: String, enabled: bool, action: MergeAction| {
        let name = format!("Merge.{name}");
        command(menu, &name, kind, text, enabled, EditAction::Merge(action))
    };
    let run = entry(
        "Run",
        MenuItemKind::Command,
        merge_texts::run(language),
        state.can_run,
        MergeAction::Run,
    );
    let cancel = entry(
        "Cancel",
        MenuItemKind::Command,
        merge_texts::cancel(language),
        state.running,
        MergeAction::Cancel,
    );
    let mut align = entry(
        "Align",
        MenuItemKind::Toggle,
        merge_texts::align(language),
        true,
        MergeAction::Align,
    );
    align.is_checked = state.options.align;
    let mut moving = entry(
        "ReduceMoving",
        MenuItemKind::Toggle,
        merge_texts::reduce_moving(language),
        true,
        MergeAction::ReduceMoving,
    );
    moving.is_checked = state.options.reduce_moving;
    let sizes: Vec<MenuItemModel> = [OutputSize::Megapixels16, OutputSize::Megapixels40]
        .into_iter()
        .map(|size| {
            let megapixels = size.max_pixels() / 1_000_000;
            let mut choice = entry(
                &format!("Size.{megapixels}"),
                MenuItemKind::Toggle,
                merge_texts::megapixels(language, megapixels),
                true,
                MergeAction::Size(size),
            );
            choice.is_checked = state.options.size == size;
            choice
        })
        .collect();
    let qualities: Vec<MenuItemModel> = QUALITY_CHOICES
        .into_iter()
        .map(|quality| {
            let mut choice = entry(
                &format!("Quality.{quality}"),
                MenuItemKind::Toggle,
                quality.to_string(),
                true,
                MergeAction::Quality(quality),
            );
            choice.is_checked = state.options.quality == quality;
            choice
        })
        .collect();
    let submenu = |name: &str, text: String, children: Vec<MenuItemModel>| {
        let id = format!("{SUBMENU_ID}.Merge{name}");
        let mut submenu = item(id, MenuItemKind::Submenu, text, true);
        submenu.children = children;
        submenu
    };
    let size = submenu(".SizeMenu", merge_texts::size_menu(language), sizes);
    let quality = submenu(".QualityMenu", merge_texts::quality_menu(language), qualities);
    let options = separator(format!("Separator.{SUBMENU_ID}.Merge"));
    let children = vec![run, cancel, options, align, moving, size, quality];
    submenu("", merge_texts::title(language), children)
}

/// The key that does what the "edit mode" entry does: in Classic `E` toggles; in the workspace `D` opens Develop and `E`
/// goes back to Loupe. `None` when the user bound that key to something else.
fn mode_key(editing: bool, settings: &AppSettings, workspace: WorkspaceKeys) -> Option<String> {
    let router = ShortcutRouter::from_settings(&settings.shortcuts, &settings.actions);
    let mut route = RouteState::new(false, true);
    route.workspace = workspace;
    let (key, name, command) = match (workspace, editing) {
        (WorkspaceKeys::Off, _) => (KeyId::E, "E", ReviewCommand::TOGGLE_EDIT),
        (_, true) => (KeyId::E, "E", ReviewCommand::SHOW_LOUPE),
        (_, false) => (KeyId::D, "D", ReviewCommand::SHOW_DEVELOP),
    };
    let routed = router.try_resolve(key, KeyId::NONE, KeyModifiers::NONE, route);
    (routed == Some(command)).then(|| display_key_name(name))
}

/// A separator and the submenu. The key is shown only where it still toggles (a key the user bound keeps its meaning);
/// `route` says which layout's keys are on.
pub fn entries(state: &EditMenuState, settings: &AppSettings, route: RouteState) -> EditMenu {
    let key = mode_key(state.editing, settings, route.workspace);

    let text = |text: FeatureText<'_>| text_for(&state.language, text);
    let mut menu = EditMenu::default();
    let mut mode = command(
        &mut menu,
        "Mode",
        MenuItemKind::Toggle,
        text(FeatureText::EditModeEntry),
        true,
        EditAction::Toggle,
    );
    mode.shortcut_text = key;
    mode.is_checked = state.editing;
    let mut children = vec![mode];

    if state.editing {
        children.push(separator(format!("Separator.{SUBMENU_ID}.Values")));
        for (name, label, turns) in [
            ("RotateLeft", WorkspaceText::RotateLeft, -1),
            ("RotateRight", WorkspaceText::RotateRight, 1),
        ] {
            children.push(command(
                &mut menu,
                name,
                MenuItemKind::Command,
                workspace_texts::text_for(&state.language, label),
                state.ready,
                EditAction::Turn(turns),
            ));
        }
        children.push(command(
            &mut menu,
            "Copy",
            MenuItemKind::Command,
            text(FeatureText::CopyEdit),
            state.ready,
            EditAction::Copy,
        ));
        children.push(command(
            &mut menu,
            "Paste",
            MenuItemKind::Command,
            text(FeatureText::PasteEdit),
            state.can_paste,
            EditAction::Paste,
        ));
        if state.presets_enabled {
            children.push(command(
                &mut menu,
                "SavePreset",
                MenuItemKind::Command,
                text(FeatureText::SavePreset),
                state.ready,
                EditAction::SavePreset,
            ));
            children.extend(apply_menu(&mut menu, state));
        }
    } else if state.ready {
        // A selection: what acts on all of it.
        children.push(separator(format!("Separator.{SUBMENU_ID}.Values")));
        children.push(command(
            &mut menu,
            "Paste",
            MenuItemKind::Command,
            text(FeatureText::PasteEdit),
            state.can_paste,
            EditAction::Paste,
        ));
        if state.presets_enabled {
            children.extend(apply_menu(&mut menu, state));
        }
    }

    if let Some(merge) = state.merge {
        children.push(merge_menu(&mut menu, &state.language, merge));
    }

    let title = text(FeatureText::QuickEdit);
    let mut top = item(SUBMENU_ID.to_owned(), MenuItemKind::Submenu, title, true);
    top.is_checked = state.editing;
    top.children = children;
    menu.items = vec![separator(format!("Separator.{SUBMENU_ID}")), top];
    menu
}
