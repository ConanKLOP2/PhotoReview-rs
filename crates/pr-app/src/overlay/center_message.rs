//! Rust-only overlay element (no C# counterpart; UI findings #6 and #8): a message centred in the image area.
//!
//! It shows the reason why the canvas is empty: the image error after a failed present (the previous image is cleared on
//! purpose), "no supported images", a failed folder open, or, with no folder open, a short hint on how to open one. The text
//! comes from `OverlayModel::center_message_text`; empty text hides the panel. It is the last child of the info layer, so
//! the indices of the C# panels (status 0, folder info 1, zoom 2, capture badge 3) do not move.

use crate::input::primitives::{PointD, SizeD};
use crate::overlay::contracts::OverlayLayoutContext;
use crate::overlay::element::{
    ElementBase, ElementNode, OverlayHorizontalAlignment, OverlayThickness, OverlayVerticalAlignment,
};
use crate::overlay::look::{self, PanelShape};
use crate::overlay::model::OverlayModel;
use crate::overlay::palette;
use crate::overlay::panel::{PanelElement, dark_color, text_element};
use crate::overlay::text::TextElement;
use crate::services::render::surface::DrawContext;
use crate::services::render::text::TextStyle;

/// Panel id.
pub const PANEL_ID: &str = "CenterMessagePanel";
/// Text id.
pub const TEXT_ID: &str = "CenterMessageText";
/// Widest the message gets (DIP); longer text wraps.
pub const MAX_WIDTH: f64 = 640.0;
/// The message is a bit larger than the info font so it reads as the main content of an empty view.
pub const FONT_SIZE_EXTRA: f64 = 4.0;

/// Rust-only (PARITY `D-ui-empty-drop-hint`): the second line of the empty state, telling that a folder or photo can be dropped on the
/// window. The catalogs have no key for it and are synced from C#, so the text lives here, like `theme::texts`: Vietnamese for a `vi`
/// code, English for every other language.
pub fn drop_hint(language_code: &str) -> &'static str {
    let primary = language_code.trim().split(['-', '_']).next().unwrap_or("");
    if primary.eq_ignore_ascii_case("vi") {
        "hoặc kéo thả thư mục hay ảnh vào cửa sổ"
    } else {
        "or drop a folder or photo on the window"
    }
}

/// The centred message panel; child 0 is the text.
#[derive(Debug)]
pub struct CenterMessagePanel {
    panel: PanelElement,
}

impl Default for CenterMessagePanel {
    fn default() -> Self {
        Self::new()
    }
}

impl CenterMessagePanel {
    /// Centred both ways, margin 24, padding (16, 10), corner radius 6, hidden until a model with text is applied.
    pub fn new() -> Self {
        let mut panel = PanelElement::new(PANEL_ID);
        {
            let base = panel.base_mut();
            base.horizontal_alignment = OverlayHorizontalAlignment::Center;
            base.vertical_alignment = OverlayVerticalAlignment::Center;
            base.margin = look::scale_margin(crate::theme::active(), OverlayThickness::uniform(24.0));
            base.max_width = MAX_WIDTH;
            base.is_visible = false;
        }
        let theme = crate::theme::active();
        panel.padding = look::scale_padding(theme, OverlayThickness::symmetric(16.0, 10.0));
        panel.corner_radius = look::panel_radius(theme, PanelShape::Card, 6.0);
        // No trimming: the text wraps, so a long path or reason stays readable.
        panel.add(Box::new(text_element(TEXT_ID)));
        Self { panel }
    }

    /// The message text element (the shell reads `Bounds`).
    pub fn text(&self) -> Option<&TextElement> {
        self.panel.child::<TextElement>(0)
    }

    /// `IsVisible = !center_message_text.is_empty()`; the background (error or overlay); the text and its style (Segoe UI,
    /// `font_size + 4`).
    pub fn apply(&mut self, model: &OverlayModel) {
        self.panel.base_mut().is_visible = !model.center_message_text.is_empty();
        self.panel.background = if model.status_is_error {
            dark_color("Dark.ErrorBackground")
        } else {
            palette::overlay()
        };
        if let Some(text) = self.panel.child_mut::<TextElement>(0) {
            text.set_text(&model.center_message_text);
            text.set_style(TextStyle {
                font_family: "Segoe UI".to_owned(),
                font_size_dip: model.font_size + FONT_SIZE_EXTRA,
                ..TextStyle::default()
            });
        }
    }
}

impl ElementNode for CenterMessagePanel {
    fn as_any(&self) -> &dyn std::any::Any {
        self
    }

    fn as_any_mut(&mut self) -> &mut dyn std::any::Any {
        self
    }

    fn base(&self) -> &ElementBase {
        self.panel.base()
    }

    fn base_mut(&mut self) -> &mut ElementBase {
        self.panel.base_mut()
    }

    fn measure_core(&mut self, available: SizeD, ctx: &OverlayLayoutContext<'_>) -> SizeD {
        self.panel.measure_core(available, ctx)
    }

    fn arrange_children(&mut self, ctx: &OverlayLayoutContext<'_>) {
        self.panel.arrange_children(ctx);
    }

    fn render_core(&self, dc: &mut dyn DrawContext) {
        self.panel.render_core(dc);
    }

    fn find_at(&self, point: PointD) -> Option<&dyn ElementNode> {
        self.panel.find_at(point)
    }

    fn find(&self, id: &str) -> Option<&dyn ElementNode> {
        self.panel.find(id)
    }

    fn release_resources(&mut self) {
        self.panel.release_resources();
    }
}
