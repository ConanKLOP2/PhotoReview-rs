//! Port of `PhotoReview.Shell.Win32/Overlay/ToolsMenu.cs`: the `IOverlayCommands` seam the toolbar calls, and the
//! Tools menu (`â‹®` button) model and dispatch.
//!
//! Pure: no window, no `windows` crate. The Win32 host that shows the menu is `pr_platform_win::shell_overlay`.
//!
//! Traps: an unknown or absent id is `false` and calls nothing; a duplicate-removal id with no images is `true` and
//! calls nothing; ids are ordinal (case-sensitive); the async C# commands are sync in Rust: the trait method submits
//! work and returns, the host reports completion through `UiDispatcher`.

use crate::localization::assistant_texts;
use crate::localization::feature_texts::{FeatureText, text_for};
use crate::localization::workspace_texts::{self, WorkspaceText};
use crate::menus::builder::{build_tools_menu, separator};
use crate::menus::model::{MenuItemKind, MenuItemModel};

/// C# `ToolsMenu.Recovery`: `"Tools.Recovery"`.
pub const RECOVERY: &str = "Tools.Recovery";
/// C# `ToolsMenu.Diagnostics`: `"Tools.Diagnostics"`.
pub const DIAGNOSTICS: &str = "Tools.Diagnostics";
/// C# `ToolsMenu.Benchmark`: `"Tools.Benchmark"`.
pub const BENCHMARK: &str = "Tools.Benchmark";
/// C# `ToolsMenu.ClearCache`: `"Tools.ClearCache"`.
pub const CLEAR_CACHE: &str = "Tools.ClearCache";
/// C# `ToolsMenu.RemoveNumberedDuplicates`: `"Tools.RemoveNumberedDuplicates"`.
pub const REMOVE_NUMBERED_DUPLICATES: &str = "Tools.RemoveNumberedDuplicates";
/// C# `ToolsMenu.RemoveOriginalDuplicates`: `"Tools.RemoveOriginalDuplicates"`.
pub const REMOVE_ORIGINAL_DUPLICATES: &str = "Tools.RemoveOriginalDuplicates";

/// The six Tools menu ids in XAML order (C# `ToolsMenu.Build` order, test `ToolsMenu_BuildGivesTheSixToolsItemsInXamlOrder`).
pub const TOOLS_IDS: [&str; 6] = [
    RECOVERY,
    DIAGNOSTICS,
    BENCHMARK,
    CLEAR_CACHE,
    REMOVE_NUMBERED_DUPLICATES,
    REMOVE_ORIGINAL_DUPLICATES,
];

/// C# `IOverlayCommands`: the commands the toolbar and the Tools menu call. The shell implements it by bridging to
/// `MainViewModel` (tests use a fake). In C# the async members return `Task` and the caller wraps them "guarded"
/// (errors to the log and the status line, like `RunGuardedAsync`). In Rust every member is synchronous: an async
/// command submits its work to the worker pool and returns; the implementation reports failures through the same
/// guarded path and completes on the UI thread.
pub trait OverlayCommands {
    /// C# `OpenFolderAsync()`: open the folder picker and load the chosen folder.
    fn open_folder(&mut self);

    /// C# `ShowSettings()`: open the settings dialog (modal, synchronous in C#).
    fn show_settings(&mut self);

    /// C# `FitAsync()`: the Fit command (same path as key F).
    fn fit(&mut self);

    /// C# `ShowSkippedFiles()`: open the skipped-files list.
    fn show_skipped_files(&mut self);

    /// C# `ShowRecovery()`: open the Recovery window.
    fn show_recovery(&mut self);

    /// C# `ShowDiagnostics()`: open the Diagnostics window.
    fn show_diagnostics(&mut self);

    /// C# `ShowBenchmark()`: open the Benchmark window.
    fn show_benchmark(&mut self);

    /// C# `ClearCacheAsync()`: clear the image cache.
    fn clear_cache(&mut self);

    /// C# `RemoveDuplicatesAsync(bool numbered)`: remove duplicates; `numbered = true` removes the numbered copies
    /// (`REMOVE_NUMBERED_DUPLICATES`), `false` the originals (`REMOVE_ORIGINAL_DUPLICATES`).
    fn remove_duplicates(&mut self, numbered: bool);

    /// Rust-only (R5b): `(rating on, UI language code)` for the on/off entry; `None` shows no entry.
    fn rating_switch(&mut self) -> Option<(bool, String)> {
        None
    }

    /// Rust-only (R5b): switch rating on or off.
    fn toggle_rating(&mut self) {}

    /// Rust-only (R7b): whether ratings are also written into JPEG files; `None` shows no entry.
    fn jpeg_switch(&mut self) -> Option<bool> {
        None
    }

    /// Rust-only (R7b): switch writing into JPEG files on or off.
    fn toggle_jpeg_xmp(&mut self) {}

    /// Rust-only (W5): `(workspace layout on, UI language code)` for the layout entry; `None` shows no entry.
    fn layout_switch(&mut self) -> Option<(bool, String)> {
        None
    }

    /// Rust-only (W5): change between the Classic and the workspace layout.
    fn toggle_layout(&mut self) {}

    /// Rust-only: `(save CPU and RAM on, UI language code)` for its entry; `None` shows no entry.
    fn low_resource_switch(&mut self) -> Option<(bool, String)> {
        None
    }

    /// Rust-only: switch "save CPU and RAM" on or off.
    fn toggle_low_resource(&mut self) {}

    /// Rust-only: `(Basic mode on, UI language code)` for its entry; `None` shows no entry.
    fn basic_switch(&mut self) -> Option<(bool, String)> {
        None
    }

    /// Rust-only: switch Basic mode on or off.
    fn toggle_basic(&mut self) {}

    /// Rust-only: the UI language code while assistant access may be on; `None` shows no entry.
    fn assistant_off_switch(&mut self) -> Option<String> {
        None
    }

    /// Rust-only: switch assistant access off.
    fn turn_assistant_off(&mut self) {}
}

/// C# `ToolsMenu.Build(bool hasImages)`: the menu model (`ContextMenuModelBuilder.BuildToolsMenu`). The six
/// items are enabled; the two duplicate items are disabled when there are no images (C# `hasImages` rule of the
/// builder). Ids are exactly `TOOLS_IDS`, in that order.
pub fn build(has_images: bool) -> Vec<MenuItemModel> {
    build_tools_menu(has_images)
}

/// Rust-only (R5b): the on/off entry of the rating feature, not one of the C# items.
pub const TOGGLE_RATING: &str = "Tools.Rating";

/// Rust-only (R5b): a separator and the on/off entry, appended to [`build`] when a rating writer is connected.
pub fn rating_entries(enabled: bool, language_code: &str) -> [MenuItemModel; 2] {
    let text = text_for(language_code, FeatureText::RatingSwitch);
    [
        separator("Separator.Tools.Rating".to_owned()),
        MenuItemModel {
            id: TOGGLE_RATING.to_owned(),
            kind: MenuItemKind::Toggle,
            text: text.clone(),
            shortcut_text: None,
            is_enabled: true,
            is_checked: enabled,
            children: Vec::new(),
            automation_name: Some(text),
        },
    ]
}

/// Rust-only (R7b): the on/off entry for writing into JPEG files, not one of the C# items.
pub const TOGGLE_JPEG_XMP: &str = "Tools.RatingJpeg";

/// Rust-only (R7b): the entry that follows [`rating_entries`]; it can be used only while rating is on.
pub fn jpeg_entry(rating_on: bool, checked: bool, language_code: &str) -> MenuItemModel {
    let text = text_for(language_code, FeatureText::JpegSwitch);
    MenuItemModel {
        id: TOGGLE_JPEG_XMP.to_owned(),
        kind: MenuItemKind::Toggle,
        text: text.clone(),
        shortcut_text: None,
        is_enabled: rating_on,
        is_checked: checked,
        children: Vec::new(),
        automation_name: Some(text),
    }
}

/// Rust-only: the "save CPU and RAM" entry, not one of the C# items.
pub const TOGGLE_LOW_RESOURCE: &str = "Tools.SaveCpuAndRam";

/// Rust-only: a separator and the "save CPU and RAM" switch, appended to [`build`] when the workspace settings (which
/// keep it) are connected, in both layouts.
pub fn low_resource_entries(enabled: bool, language_code: &str) -> [MenuItemModel; 2] {
    let text = text_for(language_code, FeatureText::LowResourceSwitch);
    [
        separator("Separator.Tools.SaveCpuAndRam".to_owned()),
        MenuItemModel {
            id: TOGGLE_LOW_RESOURCE.to_owned(),
            kind: MenuItemKind::Toggle,
            text: text.clone(),
            shortcut_text: None,
            is_enabled: true,
            is_checked: enabled,
            children: Vec::new(),
            automation_name: Some(text),
        },
    ]
}

/// Rust-only: switches assistant access (MCP) off, not one of the C# items.
pub const TURN_OFF_ASSISTANT: &str = "Tools.AssistantOff";

/// Rust-only: a separator and that entry. Also in Basic mode and in Classic, which have no Assistant panel.
pub fn assistant_entries(language_code: &str) -> [MenuItemModel; 2] {
    let text = assistant_texts::off_entry(language_code);
    [
        separator("Separator.Tools.Assistant".to_owned()),
        MenuItemModel {
            id: TURN_OFF_ASSISTANT.to_owned(),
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

/// Rust-only: the Basic mode entry, not one of the C# items.
pub const TOGGLE_BASIC: &str = "Tools.BasicMode";

/// Rust-only: a separator and the Basic mode switch, the last entries in either mode.
pub fn basic_entries(enabled: bool, language_code: &str) -> [MenuItemModel; 2] {
    let text = text_for(language_code, FeatureText::BasicModeSwitch);
    [
        separator("Separator.Tools.BasicMode".to_owned()),
        MenuItemModel {
            id: TOGGLE_BASIC.to_owned(),
            kind: MenuItemKind::Toggle,
            text: text.clone(),
            shortcut_text: None,
            is_enabled: true,
            is_checked: enabled,
            children: Vec::new(),
            automation_name: Some(text),
        },
    ]
}

/// Rust-only (W5): the layout entry, not one of the C# items.
pub const TOGGLE_LAYOUT: &str = "Tools.Layout";

/// Rust-only (W5): a separator and the entry that changes the layout, appended to [`build`] when the workspace settings
/// are connected. The text names the layout the entry leads to.
pub fn layout_entries(workspace_on: bool, language_code: &str) -> [MenuItemModel; 2] {
    let target = if workspace_on {
        WorkspaceText::SwitchToClassic
    } else {
        WorkspaceText::SwitchToWorkspace
    };
    let text = workspace_texts::text_for(language_code, target);
    [
        separator("Separator.Tools.Layout".to_owned()),
        MenuItemModel {
            id: TOGGLE_LAYOUT.to_owned(),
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

/// C# `ToolsMenu.Execute(string? id, IOverlayCommands commands, bool hasImages)`. Runs the command of item `id`:
/// - `RECOVERY` -> `commands.show_recovery()`; `DIAGNOSTICS` -> `show_diagnostics()`; `BENCHMARK` -> `show_benchmark()`;
/// - `CLEAR_CACHE` -> `clear_cache()`;
/// - `REMOVE_NUMBERED_DUPLICATES` -> `remove_duplicates(true)` when `has_images`, nothing otherwise;
/// - `REMOVE_ORIGINAL_DUPLICATES` -> `remove_duplicates(false)` when `has_images`, nothing otherwise.
///
/// Returns `true` when `id` is one of the six ids (including the no-op duplicate case), `false` for `None`
/// and any other id. Ordinal match only. Commands are never invoked for an unknown id.
pub fn execute(id: Option<&str>, commands: &mut dyn OverlayCommands, has_images: bool) -> bool {
    match id {
        Some(RECOVERY) => commands.show_recovery(),
        Some(DIAGNOSTICS) => commands.show_diagnostics(),
        Some(BENCHMARK) => commands.show_benchmark(),
        Some(CLEAR_CACHE) => commands.clear_cache(),
        Some(REMOVE_NUMBERED_DUPLICATES) => {
            if has_images {
                commands.remove_duplicates(true);
            }
        }
        Some(REMOVE_ORIGINAL_DUPLICATES) => {
            if has_images {
                commands.remove_duplicates(false);
            }
        }
        Some(TOGGLE_RATING) => commands.toggle_rating(),
        Some(TOGGLE_JPEG_XMP) => commands.toggle_jpeg_xmp(),
        Some(TOGGLE_LAYOUT) => commands.toggle_layout(),
        Some(TOGGLE_LOW_RESOURCE) => commands.toggle_low_resource(),
        Some(TOGGLE_BASIC) => commands.toggle_basic(),
        Some(TURN_OFF_ASSISTANT) => commands.turn_assistant_off(),
        _ => return false,
    }
    true
}
