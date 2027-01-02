//! Port of `PhotoReview.App.Shared/Presenters/SettingsPresenter.cs`, shortcut helpers of the Shortcuts page: `ZoomShortcutSummary` (lines 207 to 221) and `CaptureShortcut` (lines 223 to 229).
//! Contract: `contracts/W8-10e.md`. Both are STATIC in C#, so they are associated functions without `self`.

use std::collections::BTreeMap;

use pr_core::settings::shortcuts::{ReviewAction, ShortcutMappings, canonicalize};

use super::load::SettingsPresenter;
use crate::input::key_id::KeyId;
use crate::presenters::settings_field_map::FieldContext;
use crate::services::shortcut_key_name::{is_reserved, try_parse};

/// The eight zoom shortcuts in display order: label key, `ShortcutMappings` property name.
const ZOOM_LINES: [(&str, &str); 8] = [
    ("settings.shortcut.clickZoom", "ClickZoom"),
    ("settings.shortcut.toggleFit", "ToggleFit"),
    ("settings.shortcut.zoomActualSize", "ZoomActualSize"),
    ("settings.shortcut.zoomIn", "ZoomIn"),
    ("settings.shortcut.zoomOut", "ZoomOut"),
    ("settings.shortcut.fitWidth", "FitWidth"),
    ("settings.shortcut.fitWidth2", "FitWidth2"),
    ("settings.shortcut.fitHeight", "FitHeight"),
];

/// Rust-only: a feature on a fixed key that the router gives up when the user binds that key.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FixedFeature {
    Rating,
    QuickCollection,
    Grid,
    Loupe,
    Develop,
    Survey,
    SurveyMark,
    SurveyDrop,
    SelectAll,
    PasteSelection,
    TopBar,
    FilmStrip,
    LeftPanel,
    RightPanel,
    KeyList,
    SecondScreen,
    /// The comma key also takes `Ctrl+,`, which opens Settings.
    VideoBackAndSettings,
    VideoForward,
    VideoMute,
    BeforeAfter,
    SpotTool,
    ValueStep,
    ValueChoice,
    PickFilter,
    Crop,
    ZoomToggle,
    MaskOverlay,
    EditRedo,
    PlayPause,
}

fn fixed_feature_of(key: KeyId) -> Option<FixedFeature> {
    use FixedFeature as F;
    Some(match key {
        KeyId::P | KeyId::X | KeyId::U => F::Rating,
        KeyId::D0
        | KeyId::D1
        | KeyId::D2
        | KeyId::D3
        | KeyId::D4
        | KeyId::D5
        | KeyId::D6
        | KeyId::D7
        | KeyId::D8
        | KeyId::D9 => F::Rating,
        KeyId::B => F::QuickCollection,
        KeyId::G => F::Grid,
        KeyId::E => F::Loupe,
        KeyId::D => F::Develop,
        KeyId::N => F::Survey,
        KeyId::S => F::SurveyMark,
        KeyId::BACK => F::SurveyDrop,
        KeyId::A => F::SelectAll,
        KeyId::V => F::PasteSelection,
        KeyId::F5 => F::TopBar,
        KeyId::F6 => F::FilmStrip,
        KeyId::F7 => F::LeftPanel,
        KeyId::F8 => F::RightPanel,
        KeyId::F1 => F::KeyList,
        KeyId::F12 => F::SecondScreen,
        KeyId::OEM_COMMA => F::VideoBackAndSettings,
        KeyId::OEM_PERIOD => F::VideoForward,
        KeyId::OEM2 => F::VideoMute,
        KeyId::OEM5 | KeyId::OEM102 => F::BeforeAfter,
        KeyId::Q => F::SpotTool,
        KeyId::OEM_OPEN_BRACKETS | KeyId::OEM_CLOSE_BRACKETS => F::ValueStep,
        KeyId::UP | KeyId::DOWN => F::ValueChoice,
        KeyId::L => F::PickFilter,
        KeyId::R => F::Crop,
        KeyId::Z => F::ZoomToggle,
        KeyId::O => F::MaskOverlay,
        KeyId::Y => F::EditRedo,
        KeyId::SPACE => F::PlayPause,
        _ => return None,
    })
}

/// Rust-only: the keys the user bound (a binding or an action that no longer has its default key) that turn a built-in
/// feature off, as `(canonical key name, feature)`, each key once. The defaults give nothing.
pub fn shadowed_keys(shortcuts: &ShortcutMappings, actions: &[ReviewAction]) -> Vec<(String, FixedFeature)> {
    let defaults = ShortcutMappings::default();
    let default_actions = ReviewAction::defaults(&|_| String::new(), "");
    let bindings = ShortcutMappings::PROPERTY_NAMES
        .iter()
        // A legacy alias no command reads.
        .filter(|property| **property != "MoveToFolder2")
        .filter_map(|property| Some((shortcuts.get(property)?, defaults.get(property))));
    let actions = actions.iter().enumerate().map(|(index, action)| {
        let default = default_actions.get(index).map(|default| default.shortcut.as_str());
        (action.shortcut.as_str(), default)
    });
    let mut found: Vec<(String, FixedFeature)> = Vec::new();
    for (bound, default) in bindings.chain(actions) {
        let name = canonicalize(Some(bound));
        if name.is_empty() || name == canonicalize(default) {
            continue;
        }
        let Some(feature) = try_parse(Some(&name)).and_then(fixed_feature_of) else {
            continue;
        };
        if !found.iter().any(|(other, _)| *other == name) {
            found.push((name, feature));
        }
    }
    found
}

impl SettingsPresenter {
    /// C# static `ZoomShortcutSummary(shortcutTexts)`: the zoom card's read-only list of the eight zoom shortcuts as typed. Eight
    /// C# static `ZoomShortcutSummary(shortcutTexts)`: eight lines joined with `"\r\n"`, each `"{label}: {key}"`, `key` = the typed text TRIMMED, or
    /// `settings.zoomShortcuts.none` when missing or blank. Order: ClickZoom, ToggleFit, ZoomActualSize, ZoomIn, ZoomOut, FitWidth, FitWidth2, FitHeight.
    pub fn zoom_shortcut_summary(shortcut_texts: &BTreeMap<String, String>, ctx: &FieldContext<'_>) -> String {
        let key = |property: &str| match shortcut_texts.get(property) {
            Some(text) if !text.trim().is_empty() => text.trim().to_owned(),
            _ => ctx.texts.get("settings.zoomShortcuts.none"),
        };
        ZOOM_LINES
            .iter()
            .map(|(label, property)| format!("{}: {}", ctx.texts.get(label), key(property)))
            .collect::<Vec<_>>()
            .join("\r\n")
    }

    /// C# static `CaptureShortcut(key, keyName)`: the shortcut capture box. `None` when the key must not be swallowed
    /// (`services::shortcut_key_name::is_reserved(key)`: Tab, Escape, the modifiers, IME and dead-char markers keep focus movement and
    /// Esc-cancel); else `Some(pr_core::settings::shortcuts::canonicalize(Some(key_name)))`. `key_name` is the platform's name for the
    /// key AFTER an IME's `ImeProcessed` was replaced by the real key (the caller's job).
    pub fn capture_shortcut(key: KeyId, key_name: &str) -> Option<String> {
        if is_reserved(key) {
            None
        } else {
            Some(canonicalize(Some(key_name)))
        }
    }
}
