//! Rust-only (no C# counterpart): the fixed dark grey colours of the workspace (ADR-D-2026-12-24). The Appearance
//! setting and `Theme` are neither read nor changed.

use crate::viewport::render_geometry::{ColorF, color_from_rgb};

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct WorkspacePalette {
    /// Behind the photo.
    pub canvas: ColorF,
    /// Bars and panels.
    pub panel: ColorF,
    pub text: ColorF,
    /// Selected and active items.
    pub accent: ColorF,
}

impl Default for WorkspacePalette {
    fn default() -> Self {
        Self {
            canvas: color_from_rgb(0x2B, 0x2B, 0x2B, 0xFF),
            panel: color_from_rgb(0x38, 0x38, 0x38, 0xFF),
            text: color_from_rgb(0xD0, 0xD0, 0xD0, 0xFF),
            accent: color_from_rgb(0x8A, 0x8A, 0x8A, 0xFF),
        }
    }
}
