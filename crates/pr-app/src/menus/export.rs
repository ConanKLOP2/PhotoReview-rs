//! Rust-only, no C# counterpart (`docs/LIGHTROOM-PLAN.md`, E6): the "Export" submenu of the right-click menu. It is
//! appended after the C# items and the other Rust-only submenus, so the C# menu stays as it is.

use pr_core::edit::export_format::ExportFormat;
use pr_core::edit::export_settings::ExportPreset;
use pr_core::settings::app_settings::AppSettings;

use crate::coordinators::export::{ExportOptions, LONG_SIDE_CHOICES, QUALITY_CHOICES};
use crate::input::key_id::KeyId;
use crate::input::primitives::KeyModifiers;
use crate::input::review_command::ReviewCommand;
use crate::input::shortcut_router::{RouteState, ShortcutRouter};
use crate::localization::export_texts;
use crate::localization::feature_texts::{ExportText, FeatureText, text_for};
use crate::menus::builder::separator;
use crate::menus::model::{MenuItemKind, MenuItemModel};

/// Id of the submenu; every id inside it starts with this and a dot.
pub const SUBMENU_ID: &str = "Export";
/// Id of the entry that exports the photo the menu was opened on.
pub const RUN_ID: &str = "Export.Run";
/// Id of the entry that opens the options dialog for the photo the menu was opened on.
pub const OPTIONS_ID: &str = "Export.Options";
/// Id of the entry that selects the photo the menu was opened on in Explorer.
pub const SHOW_ID: &str = "Export.ShowInExplorer";
const OPEN_FOLDER_ID: &str = "Export.OpenFolder";
const WATERMARK_ID: &str = "Export.Watermark";
const CANCEL_ID: &str = "Export.Cancel";
const FORMAT_PREFIX: &str = "Export.Format.";
const QUALITY_PREFIX: &str = "Export.Quality.";
const LONG_SIDE_PREFIX: &str = "Export.LongSide.";
const PRESET_PREFIX: &str = "Export.Preset.";

/// What the menu is built from, taken when it opens.
#[derive(Debug, Clone)]
pub struct ExportMenuState {
    pub language: String,
    pub options: ExportOptions,
    /// The saved export presets; with none the menu has no entry for them.
    pub presets: Vec<ExportPreset>,
    /// A watermark is set up, switched on or off.
    pub watermark_set_up: bool,
    /// An export is running: it can be cancelled, not started.
    pub running: bool,
    /// Explorer can be started: the two entries that open it are offered.
    pub explorer: bool,
    /// Something was exported: its folder can be opened.
    pub export_folder: bool,
}

/// What an entry of the submenu does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExportMenuAction {
    Run,
    /// Opens the options dialog.
    Options,
    /// Switches the set up watermark on or off.
    Watermark,
    Cancel,
    /// Selects the photo in Explorer.
    ShowPhoto,
    /// Opens the folder of the last export.
    OpenFolder,
    Format(ExportFormat),
    Quality(i32),
    LongestSide(Option<i32>),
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

/// The entries to append to the right-click menu. `Ctrl+E` is named only where it exports now.
pub fn entries(state: &ExportMenuState, settings: &AppSettings, route: RouteState) -> Vec<MenuItemModel> {
    let text = |text| text_for(&state.language, FeatureText::Export(text));

    let run_text = match state.options.format {
        ExportFormat::Jpeg => text(ExportText::Run),
        ExportFormat::Png8 | ExportFormat::Png16 => export_texts::run_png(&state.language),
        ExportFormat::Tiff8 | ExportFormat::Tiff16 => export_texts::run_tiff(&state.language),
        ExportFormat::Dng => export_texts::run_dng(&state.language),
        ExportFormat::JpegHdr => export_texts::run_jpeg_hdr(&state.language),
    };
    let mut run = item(RUN_ID.to_owned(), MenuItemKind::Command, run_text);
    let router = ShortcutRouter::from_settings(&settings.shortcuts, &settings.actions);
    let routed = router.try_resolve(KeyId::E, KeyId::NONE, KeyModifiers::CONTROL, route);
    run.shortcut_text = (routed == Some(ReviewCommand::EXPORT_JPEG)).then(|| "Ctrl+E".to_owned());
    run.is_enabled = !state.running;
    let mut options = item(
        OPTIONS_ID.to_owned(),
        MenuItemKind::Command,
        export_texts::with_options(&state.language),
    );
    options.is_enabled = !state.running;
    let mut watermark = item(
        WATERMARK_ID.to_owned(),
        MenuItemKind::Toggle,
        export_texts::watermark_toggle(&state.language),
    );
    watermark.is_enabled = state.watermark_set_up && state.options.format.takes_mark();
    watermark.is_checked = state.options.watermark.is_some();
    let mut cancel = item(CANCEL_ID.to_owned(), MenuItemKind::Command, text(ExportText::Cancel));
    cancel.is_enabled = state.running;

    let mut format = item(
        "Export.FormatMenu".to_owned(),
        MenuItemKind::Submenu,
        export_texts::format_menu(&state.language),
    );
    format.children = ExportFormat::ALL
        .iter()
        .map(|&value| {
            let mut entry = item(
                format!("{FORMAT_PREFIX}{}", value.key()),
                MenuItemKind::Toggle,
                export_texts::format_name(value).to_owned(),
            );
            entry.is_checked = state.options.format == value;
            entry
        })
        .collect();
    if state.options.format.sixteen() {
        let mut note = item(
            "Export.Format16Note".to_owned(),
            MenuItemKind::Command,
            export_texts::sixteen_menu_note(&state.language),
        );
        note.is_enabled = false;
        format.children.push(note);
    }

    let mut quality = item(
        "Export.QualityMenu".to_owned(),
        MenuItemKind::Submenu,
        text(ExportText::Quality),
    );
    quality.is_enabled = state.options.format.uses_quality();
    // A value from a preset or the file that the list does not have is shown after it.
    let other_quality = Some(state.options.quality).filter(|value| !QUALITY_CHOICES.contains(value));
    quality.children = QUALITY_CHOICES
        .into_iter()
        .chain(other_quality)
        .map(|value| {
            let mut entry = item(
                format!("{QUALITY_PREFIX}{value}"),
                MenuItemKind::Toggle,
                value.to_string(),
            );
            entry.is_checked = state.options.quality == value;
            entry
        })
        .collect();

    let mut long_side = item(
        "Export.LongSideMenu".to_owned(),
        MenuItemKind::Submenu,
        text(ExportText::LongestSide),
    );
    long_side.is_enabled = state.options.format.takes_size();
    let other_side = Some(state.options.longest_side).filter(|side| !LONG_SIDE_CHOICES.contains(side));
    long_side.children = LONG_SIDE_CHOICES
        .into_iter()
        .chain(other_side)
        .map(|side| {
            let label = side.map_or_else(|| text(ExportText::OriginalSize), |side| format!("{side} px"));
            let mut entry = item(
                format!("{LONG_SIDE_PREFIX}{}", side.unwrap_or(0)),
                MenuItemKind::Toggle,
                label,
            );
            entry.is_checked = state.options.longest_side == side;
            entry
        })
        .collect();

    let mut menu = item(SUBMENU_ID.to_owned(), MenuItemKind::Submenu, text(ExportText::Menu));
    menu.children = vec![
        run,
        options,
        watermark,
        cancel,
        separator("Separator.Export.Options".to_owned()),
        format,
        quality,
        long_side,
    ];
    if state.explorer {
        let show = item(
            SHOW_ID.to_owned(),
            MenuItemKind::Command,
            export_texts::show_photo(&state.language),
        );
        let mut open = item(
            OPEN_FOLDER_ID.to_owned(),
            MenuItemKind::Command,
            export_texts::open_export_folder(&state.language),
        );
        open.is_enabled = state.export_folder;
        menu.children
            .extend([separator("Separator.Export.Explorer".to_owned()), show, open]);
    }
    if !state.presets.is_empty() {
        let mut presets = item(
            "Export.PresetMenu".to_owned(),
            MenuItemKind::Submenu,
            export_texts::presets_menu(&state.language),
        );
        presets.children = state
            .presets
            .iter()
            .enumerate()
            .map(|(index, preset)| {
                let mut entry = item(
                    format!("{PRESET_PREFIX}{index}"),
                    MenuItemKind::Toggle,
                    preset.name.clone(),
                );
                entry.is_checked = state.options == preset.options;
                entry
            })
            .collect();
        menu.children.push(presets);
    }
    vec![separator("Separator.Export".to_owned()), menu]
}

/// The place in [`ExportMenuState::presets`] of a preset entry. The one who showed the menu keeps the names it was
/// built from: the list may change while it is open.
pub fn preset_index(id: &str) -> Option<usize> {
    id.strip_prefix(PRESET_PREFIX)?.parse().ok()
}

/// What the entry `id` does; `None` for every other id and for a value the menu does not offer.
pub fn action(id: &str) -> Option<ExportMenuAction> {
    if id == RUN_ID {
        return Some(ExportMenuAction::Run);
    }
    if id == OPTIONS_ID {
        return Some(ExportMenuAction::Options);
    }
    if id == WATERMARK_ID {
        return Some(ExportMenuAction::Watermark);
    }
    if id == CANCEL_ID {
        return Some(ExportMenuAction::Cancel);
    }
    if id == SHOW_ID {
        return Some(ExportMenuAction::ShowPhoto);
    }
    if id == OPEN_FOLDER_ID {
        return Some(ExportMenuAction::OpenFolder);
    }
    if let Some(key) = id.strip_prefix(FORMAT_PREFIX) {
        return ExportFormat::parse(key).map(ExportMenuAction::Format);
    }
    if let Some(text) = id.strip_prefix(QUALITY_PREFIX) {
        return QUALITY_CHOICES
            .iter()
            .find(|value| value.to_string() == text)
            .map(|&value| ExportMenuAction::Quality(value));
    }
    let text = id.strip_prefix(LONG_SIDE_PREFIX)?;
    LONG_SIDE_CHOICES
        .iter()
        .find(|side| side.unwrap_or(0).to_string() == text)
        .map(|&side| ExportMenuAction::LongestSide(side))
}
