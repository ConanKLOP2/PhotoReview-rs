//! Rust-only, no C# counterpart (`docs/LIGHTROOM-PLAN.md`, E6): the "Export" submenu of the right-click menu. It is
//! appended after the C# items and the other Rust-only submenus, so the C# menu stays as it is.

use pr_core::edit::export_format::ExportFormat;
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
const CANCEL_ID: &str = "Export.Cancel";
const FORMAT_PREFIX: &str = "Export.Format.";
const QUALITY_PREFIX: &str = "Export.Quality.";
const LONG_SIDE_PREFIX: &str = "Export.LongSide.";

/// What the menu is built from, taken when it opens.
#[derive(Debug, Clone)]
pub struct ExportMenuState {
    pub language: String,
    pub options: ExportOptions,
    /// An export is running: it can be cancelled, not started.
    pub running: bool,
}

/// What an entry of the submenu does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExportMenuAction {
    Run,
    Cancel,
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
    };
    let mut run = item(RUN_ID.to_owned(), MenuItemKind::Command, run_text);
    let router = ShortcutRouter::from_settings(&settings.shortcuts, &settings.actions);
    let routed = router.try_resolve(KeyId::E, KeyId::NONE, KeyModifiers::CONTROL, route);
    run.shortcut_text = (routed == Some(ReviewCommand::EXPORT_JPEG)).then(|| "Ctrl+E".to_owned());
    run.is_enabled = !state.running;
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
            export_texts::sixteen_note(&state.language),
        );
        note.is_enabled = false;
        format.children.push(note);
    }

    let mut quality = item(
        "Export.QualityMenu".to_owned(),
        MenuItemKind::Submenu,
        text(ExportText::Quality),
    );
    quality.is_enabled = state.options.format == ExportFormat::Jpeg;
    quality.children = QUALITY_CHOICES
        .iter()
        .map(|&value| {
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
    long_side.children = LONG_SIDE_CHOICES
        .iter()
        .map(|&side| {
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
        cancel,
        separator("Separator.Export.Options".to_owned()),
        format,
        quality,
        long_side,
    ];
    vec![separator("Separator.Export".to_owned()), menu]
}

/// What the entry `id` does; `None` for every other id and for a value the menu does not offer.
pub fn action(id: &str) -> Option<ExportMenuAction> {
    if id == RUN_ID {
        return Some(ExportMenuAction::Run);
    }
    if id == CANCEL_ID {
        return Some(ExportMenuAction::Cancel);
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
