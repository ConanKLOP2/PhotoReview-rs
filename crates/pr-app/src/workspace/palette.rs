//! Rust-only (no C# counterpart): the fixed dark grey colours of the workspace (ADR-D-2026-12-24). The Appearance
//! setting and `Theme` are neither read nor changed.

use crate::viewport::render_geometry::{ColorF, color_from_rgb};

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct WorkspacePalette {
    /// Behind the photo.
    pub canvas: ColorF,
    /// The top bar, the toolbar and the strips at the sides: darker than the panels, so that the parts stand apart.
    pub bar: ColorF,
    /// Side panels and the filmstrip.
    pub panel: ColorF,
    pub text: ColorF,
    /// Selected and active items.
    pub accent: ColorF,
    /// The fills of a button of a side panel.
    pub button: ColorF,
    pub button_hover: ColorF,
    pub button_pressed: ColorF,
    pub button_active: ColorF,
    pub button_active_hover: ColorF,
    /// The fills of the main button of a panel, and the progress bar.
    pub primary: ColorF,
    pub primary_hover: ColorF,
    pub primary_pressed: ColorF,
    pub primary_text: ColorF,
    /// The text on an active fill, which [`Self::text`] does not stand out from enough, and a slider knob in use.
    pub bright: ColorF,
}

impl Default for WorkspacePalette {
    fn default() -> Self {
        let grey = |level: u8| color_from_rgb(level, level, level, 0xFF);
        Self {
            canvas: color_from_rgb(0x2B, 0x2B, 0x2B, 0xFF),
            bar: color_from_rgb(0x1E, 0x1E, 0x1E, 0xFF),
            panel: color_from_rgb(0x38, 0x38, 0x38, 0xFF),
            text: color_from_rgb(0xD0, 0xD0, 0xD0, 0xFF),
            accent: color_from_rgb(0x8A, 0x8A, 0x8A, 0xFF),
            button: grey(0x48),
            button_hover: grey(0x56),
            button_pressed: grey(0x2E),
            button_active: grey(0x66),
            button_active_hover: grey(0x72),
            primary: grey(0xB4),
            primary_hover: grey(0xC6),
            primary_pressed: grey(0x98),
            primary_text: grey(0x1E),
            bright: grey(0xFF),
        }
    }
}
