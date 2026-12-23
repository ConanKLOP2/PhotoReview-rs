//! Rust-only, no C# counterpart (`docs/LIGHTROOM-PLAN.md`, R5b): the rating, flag and label badge of the photo on screen,
//! top right under the zoom indicator. Built like the capture-pair badge; hidden when its text is empty.

use pr_core::metadata::{Flag, Label, XmpMetadata};

use crate::input::primitives::{PointD, SizeD};
use crate::localization::feature_texts::{FeatureText, text_for};
use crate::overlay::capture_badge;
use crate::overlay::contracts::OverlayLayoutContext;
use crate::overlay::element::{
    ElementBase, ElementNode, OverlayHorizontalAlignment, OverlayThickness, OverlayVerticalAlignment,
};
use crate::overlay::look::{self, PanelShape};
use crate::overlay::model::OverlayModel;
use crate::overlay::panel::{PanelElement, text_element};
use crate::overlay::text::TextElement;
use crate::overlay::zoom_indicator;
use crate::services::render::surface::DrawContext;
use crate::services::render::text::TextStyle;

/// Element id of the badge.
pub const PANEL_ID: &str = "MetadataBadge";
/// Element id of its text.
pub const TEXT_ID: &str = "MetadataBadgeText";

/// What the badge says: stars, flag, label; empty when none is set (no stars, unflagged and no label count as unset).
pub fn badge_text(values: &XmpMetadata, language_code: &str) -> String {
    let word = |text| text_for(language_code, text);
    let mut parts = Vec::new();
    if let Some(stars) = values
        .rating
        .map(pr_core::metadata::Rating::stars)
        .filter(|&stars| stars > 0)
    {
        parts.push("★".repeat(usize::from(stars)));
    }
    match values.flag {
        Some(Flag::Picked) => parts.push(format!("⚑ {}", word(FeatureText::Picked))),
        Some(Flag::Rejected) => parts.push(format!("✕ {}", word(FeatureText::Rejected))),
        Some(Flag::Unflagged) | None => {}
    }
    if let Some(label) = &values.label {
        let name = match label {
            Label::Red => word(FeatureText::Red),
            Label::Yellow => word(FeatureText::Yellow),
            Label::Green => word(FeatureText::Green),
            Label::Blue => word(FeatureText::Blue),
            Label::Custom(text) => text.clone(),
        };
        parts.push(format!("● {name}"));
    }
    parts.join("  ")
}

/// The badge. `panel` holds the text as child 0.
#[derive(Debug)]
pub struct MetadataBadge {
    panel: PanelElement,
}

impl Default for MetadataBadge {
    fn default() -> Self {
        Self::new()
    }
}

impl MetadataBadge {
    /// Hidden until a model with a text is applied.
    pub fn new() -> Self {
        let theme = crate::theme::active();
        let mut panel = PanelElement::new(PANEL_ID);
        {
            let base = panel.base_mut();
            base.horizontal_alignment = OverlayHorizontalAlignment::Right;
            base.vertical_alignment = OverlayVerticalAlignment::Top;
            base.margin = OverlayThickness::new(
                look::scale_length(theme, 8.0),
                look::capture_badge_top(theme),
                look::scale_length(theme, 8.0),
                look::scale_length(theme, 8.0),
            );
            base.is_visible = false;
            // A narrow window or a large font: the badge takes the next row instead of covering these.
            base.stacks_below = &[zoom_indicator::PANEL_ID, capture_badge::PANEL_ID];
        }
        panel.padding = look::scale_padding(theme, OverlayThickness::symmetric(6.0, 4.0));
        panel.corner_radius = look::panel_radius(theme, PanelShape::Pill, 4.0);
        panel.add(Box::new(text_element(TEXT_ID)));
        Self { panel }
    }

    /// The text element (child 0).
    pub fn text(&self) -> Option<&TextElement> {
        self.panel.child::<TextElement>(0)
    }

    /// Visible when the model has a badge text.
    pub fn apply(&mut self, model: &OverlayModel) {
        self.panel.base_mut().is_visible = !model.metadata_badge_text.is_empty();
        if let Some(text) = self.panel.child_mut::<TextElement>(0) {
            text.set_text(&model.metadata_badge_text);
            text.set_style(TextStyle {
                font_family: "Segoe UI".to_owned(),
                font_size_dip: model.font_size,
                ..TextStyle::default()
            });
        }
    }
}

impl ElementNode for MetadataBadge {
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
