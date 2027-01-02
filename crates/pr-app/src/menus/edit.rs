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
use crate::localization::cull_texts;
use crate::localization::develop_texts;
use crate::localization::feature_texts::{FeatureText, text_for};
use crate::localization::merge_texts;
use crate::localization::settings_xmp_texts;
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
    /// "Paste lens correction" is offered (the workspace layout), enabled as paste is.
    pub lens_paste: bool,
    /// A preset store is connected.
    pub presets_enabled: bool,
    pub presets: Vec<Preset>,
    /// "Blend exposures", "Make panorama" and "Merge to HDR"; `None` adds nothing.
    pub merge: Option<MergeMenuState>,
    /// "Save settings to XMP" and its switch; `None` adds nothing.
    pub settings_xmp: Option<SettingsXmpMenu>,
}

/// The entries of "Save settings to XMP".
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SettingsXmpMenu {
    /// The switch is on: the two commands are listed.
    pub on: bool,
    /// The photo is in edit mode with its values read.
    pub can_save: bool,
}

/// The entries of "Blend exposures", "Make panorama" and "Merge to HDR".
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MergeMenuState {
    /// The selected photos can be blended now.
    pub can_run: bool,
    /// The selected photos can be joined into a panorama now.
    pub can_join: bool,
    /// The selected photos are RAWs that can be merged to HDR now.
    pub can_hdr: bool,
    /// A blend or a panorama is under way: it can be cancelled.
    pub running: bool,
    /// What is under way is a panorama.
    pub joining: bool,
    /// What is under way is an HDR merge.
    pub merging_hdr: bool,
    pub options: MergeOptions,
}

/// What an entry of "Blend exposures", "Make panorama" or "Merge to HDR" does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MergeAction {
    Run,
    Panorama,
    Hdr,
    Cancel,
    Trim,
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
    /// Classic: shows the unedited photo, or the edited one again.
    BeforeAfter,
    /// Light and colour from the photo itself; with photos selected, from each of them.
    Auto,
    /// Turns the photo by this many quarter turns clockwise.
    Turn(i32),
    Copy,
    Paste,
    /// Only the lens corrections of the copied photo.
    PasteLens,
    /// Only the crop and straighten angle of the copied photo.
    PasteGeometry,
    SavePreset,
    /// The values as the menu showed them.
    ApplyPreset(PresetValues),
    /// Gives the preset the values of the photo, after a question.
    UpdatePreset(Preset),
    /// Asks for a new name of the preset.
    RenamePreset(Preset),
    /// Removes the preset, after a question.
    DeletePreset(Preset),
    Merge(MergeAction),
    ToggleSettingsXmp,
    SaveSettingsXmp,
    RemoveSettingsXmp,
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

/// Puts the Before/After switch behind the edit mode entry of `menu`; `before` = the unedited photo shows.
pub fn add_before_after(menu: &mut EditMenu, language: &str, before: bool) {
    let mut entry = command(
        menu,
        "BeforeAfter",
        MenuItemKind::Toggle,
        cull_texts::before_after(language),
        true,
        EditAction::BeforeAfter,
    );
    entry.is_checked = before;
    let id = format!("{SUBMENU_ID}.Mode");
    for submenu in &mut menu.items {
        if let Some(at) = submenu.children.iter().position(|child| child.id == id) {
            submenu.children.insert(at + 1, entry);
            return;
        }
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

/// "Paste lens correction"; `None` where it is not offered.
fn paste_lens(menu: &mut EditMenu, state: &EditMenuState) -> Option<MenuItemModel> {
    state.lens_paste.then(|| {
        let text = text_for(&state.language, FeatureText::PasteLens);
        command(
            menu,
            "PasteLens",
            MenuItemKind::Command,
            text,
            state.can_paste,
            EditAction::PasteLens,
        )
    })
}

/// "Paste crop and straighten", enabled as paste is.
fn paste_geometry(menu: &mut EditMenu, state: &EditMenuState) -> MenuItemModel {
    let text = develop_texts::paste_geometry(&state.language);
    command(
        menu,
        "PasteGeometry",
        MenuItemKind::Command,
        text,
        state.can_paste,
        EditAction::PasteGeometry,
    )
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
            EditAction::ApplyPreset(preset.values.clone()),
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

/// "Manage presets": per preset (at most [`MAX_VALUES`]) its update, rename and delete; `None` without one.
fn manage_menu(menu: &mut EditMenu, state: &EditMenuState) -> Option<MenuItemModel> {
    if state.presets.is_empty() {
        return None;
    }
    let language = &state.language;
    let mut children = Vec::new();
    for (position, preset) in state.presets.iter().take(MAX_VALUES).enumerate() {
        let entries = [
            (
                "Update",
                develop_texts::update_preset(language),
                state.ready,
                EditAction::UpdatePreset(preset.clone()),
            ),
            (
                "Rename",
                develop_texts::rename_preset(language),
                true,
                EditAction::RenamePreset(preset.clone()),
            ),
            (
                "Delete",
                develop_texts::delete_preset(language),
                true,
                EditAction::DeletePreset(preset.clone()),
            ),
        ];
        let entries = entries
            .into_iter()
            .map(|(name, text, enabled, action)| {
                let name = format!("Presets.{position}.{name}");
                command(menu, &name, MenuItemKind::Command, text, enabled, action)
            })
            .collect();
        children.push(submenu(&format!("Presets.{position}"), shorten(&preset.name), entries));
    }
    Some(submenu("Presets", develop_texts::manage_presets(language), children))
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
        state.running && !state.joining && !state.merging_hdr,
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
    let options = separator(format!("Separator.{SUBMENU_ID}.Merge"));
    let [size, quality] = output_menus(menu, language, state.options, "Merge");
    let children = vec![run, cancel, options, align, moving, size, quality];
    submenu("Merge", merge_texts::title(language), children)
}

fn submenu(name: &str, text: String, children: Vec<MenuItemModel>) -> MenuItemModel {
    let id = format!("{SUBMENU_ID}.{name}");
    let mut submenu = item(id, MenuItemKind::Submenu, text, true);
    submenu.children = children;
    submenu
}

/// "Output size" and "JPEG quality" of the submenu `name`. Both submenus change the same two options.
fn output_menus(menu: &mut EditMenu, language: &str, options: MergeOptions, name: &str) -> [MenuItemModel; 2] {
    let mut choice = |id: String, text: String, checked: bool, action: MergeAction| {
        let mut entry = command(menu, &id, MenuItemKind::Toggle, text, true, EditAction::Merge(action));
        entry.is_checked = checked;
        entry
    };
    let sizes: Vec<MenuItemModel> = [OutputSize::Megapixels16, OutputSize::Megapixels40]
        .into_iter()
        .map(|size| {
            let megapixels = size.max_pixels() / 1_000_000;
            choice(
                format!("{name}.Size.{megapixels}"),
                merge_texts::megapixels(language, megapixels),
                options.size == size,
                MergeAction::Size(size),
            )
        })
        .collect();
    let qualities: Vec<MenuItemModel> = QUALITY_CHOICES
        .into_iter()
        .map(|quality| {
            choice(
                format!("{name}.Quality.{quality}"),
                quality.to_string(),
                options.quality == quality,
                MergeAction::Quality(quality),
            )
        })
        .collect();
    [
        submenu(&format!("{name}.SizeMenu"), merge_texts::size_menu(language), sizes),
        submenu(
            &format!("{name}.QualityMenu"),
            merge_texts::quality_menu(language),
            qualities,
        ),
    ]
}

/// The submenu "Make panorama": the command, its cancel and its session options.
fn panorama_menu(menu: &mut EditMenu, language: &str, state: MergeMenuState) -> MenuItemModel {
    let run = command(
        menu,
        "Pano.Run",
        MenuItemKind::Command,
        merge_texts::panorama::run(language),
        state.can_join,
        EditAction::Merge(MergeAction::Panorama),
    );
    let cancel = command(
        menu,
        "Pano.Cancel",
        MenuItemKind::Command,
        merge_texts::panorama::cancel(language),
        state.running && state.joining,
        EditAction::Merge(MergeAction::Cancel),
    );
    let mut trim = command(
        menu,
        "Pano.Trim",
        MenuItemKind::Toggle,
        merge_texts::panorama::trim(language),
        true,
        EditAction::Merge(MergeAction::Trim),
    );
    trim.is_checked = state.options.trim;
    let options = separator(format!("Separator.{SUBMENU_ID}.Pano"));
    let [size, quality] = output_menus(menu, language, state.options, "Pano");
    let children = vec![run, cancel, options, trim, size, quality];
    submenu("Pano", merge_texts::panorama::title(language), children)
}

/// The submenu "Merge to HDR": the command, its cancel and the options it shares with the blend.
fn hdr_menu(menu: &mut EditMenu, language: &str, state: MergeMenuState) -> MenuItemModel {
    let run = command(
        menu,
        "Hdr.Run",
        MenuItemKind::Command,
        merge_texts::hdr::run(language),
        state.can_hdr,
        EditAction::Merge(MergeAction::Hdr),
    );
    let cancel = command(
        menu,
        "Hdr.Cancel",
        MenuItemKind::Command,
        merge_texts::hdr::cancel(language),
        state.running && state.merging_hdr,
        EditAction::Merge(MergeAction::Cancel),
    );
    let mut align = command(
        menu,
        "Hdr.Align",
        MenuItemKind::Toggle,
        merge_texts::align(language),
        true,
        EditAction::Merge(MergeAction::Align),
    );
    align.is_checked = state.options.align;
    let mut moving = command(
        menu,
        "Hdr.ReduceMoving",
        MenuItemKind::Toggle,
        merge_texts::reduce_moving(language),
        true,
        EditAction::Merge(MergeAction::ReduceMoving),
    );
    moving.is_checked = state.options.reduce_moving;
    let options = separator(format!("Separator.{SUBMENU_ID}.Hdr"));
    let children = vec![run, cancel, options, align, moving];
    submenu("Hdr", merge_texts::hdr::title(language), children)
}

/// The switch of "Save settings to XMP" and, with it on, its two commands.
fn settings_xmp_entries(menu: &mut EditMenu, language: &str, state: SettingsXmpMenu) -> Vec<MenuItemModel> {
    let mut switch = command(
        menu,
        "Xmp.Switch",
        MenuItemKind::Toggle,
        settings_xmp_texts::switch(language),
        true,
        EditAction::ToggleSettingsXmp,
    );
    switch.is_checked = state.on;
    let mut entries = vec![separator(format!("Separator.{SUBMENU_ID}.Xmp")), switch];
    if state.on {
        entries.push(command(
            menu,
            "Xmp.Save",
            MenuItemKind::Command,
            settings_xmp_texts::save(language),
            state.can_save,
            EditAction::SaveSettingsXmp,
        ));
        entries.push(command(
            menu,
            "Xmp.Remove",
            MenuItemKind::Command,
            settings_xmp_texts::remove(language),
            true,
            EditAction::RemoveSettingsXmp,
        ));
    }
    entries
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
            "Auto",
            MenuItemKind::Command,
            workspace_texts::text_for(&state.language, WorkspaceText::AutoTone),
            state.ready,
            EditAction::Auto,
        ));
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
        children.extend(paste_lens(&mut menu, state));
        children.push(paste_geometry(&mut menu, state));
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
            children.extend(manage_menu(&mut menu, state));
        }
    } else if state.ready {
        // A selection: what acts on all of it.
        children.push(separator(format!("Separator.{SUBMENU_ID}.Values")));
        children.push(command(
            &mut menu,
            "Auto",
            MenuItemKind::Command,
            workspace_texts::text_for(&state.language, WorkspaceText::AutoSelected),
            true,
            EditAction::Auto,
        ));
        children.push(command(
            &mut menu,
            "Paste",
            MenuItemKind::Command,
            text(FeatureText::PasteEdit),
            state.can_paste,
            EditAction::Paste,
        ));
        children.extend(paste_lens(&mut menu, state));
        children.push(paste_geometry(&mut menu, state));
        if state.presets_enabled {
            children.extend(apply_menu(&mut menu, state));
        }
    }

    if let Some(xmp) = state.settings_xmp {
        children.extend(settings_xmp_entries(&mut menu, &state.language, xmp));
    }

    if let Some(merge) = state.merge {
        children.push(merge_menu(&mut menu, &state.language, merge));
        children.push(panorama_menu(&mut menu, &state.language, merge));
        children.push(hdr_menu(&mut menu, &state.language, merge));
    }

    let title = text(FeatureText::QuickEdit);
    let mut top = item(SUBMENU_ID.to_owned(), MenuItemKind::Submenu, title, true);
    top.is_checked = state.editing;
    top.children = children;
    menu.items = vec![separator(format!("Separator.{SUBMENU_ID}")), top];
    menu
}
