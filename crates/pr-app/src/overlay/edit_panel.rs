//! Rust-only, no C# counterpart (`docs/LIGHTROOM-PLAN.md`, E5; ADR-D-2026-12-22): the read-only panel of edit mode,
//! at the right edge: a title and the values. It takes no mouse input and is hidden outside edit mode.

use crate::input::primitives::{PointD, SizeD};
use crate::overlay::contracts::OverlayLayoutContext;
use crate::overlay::element::{
    ElementBase, ElementNode, OverlayHorizontalAlignment, OverlayThickness, OverlayVerticalAlignment,
};
use crate::overlay::look::{self, PanelShape};
use crate::overlay::model::OverlayModel;
use crate::overlay::panel::{PanelElement, text_element};
use crate::overlay::text::TextElement;
use crate::services::render::surface::DrawContext;
use crate::services::render::text::TextStyle;

/// Element id of the panel.
pub const PANEL_ID: &str = "EditPanel";
/// Element id of its title.
pub const TITLE_ID: &str = "EditPanelTitle";
/// Element ids of the value rows, from the top. There are more values than rows: the model says which are shown.
pub const ROW_IDS: [&str; 8] = [
    "EditPanelRow1",
    "EditPanelRow2",
    "EditPanelRow3",
    "EditPanelRow4",
    "EditPanelRow5",
    "EditPanelRow6",
    "EditPanelRow7",
    "EditPanelRow8",
];

/// The panel. `panel` holds the title as child 0 and the rows after it.
#[derive(Debug)]
pub struct EditPanel {
    panel: PanelElement,
}

impl Default for EditPanel {
    fn default() -> Self {
        Self::new()
    }
}

impl EditPanel {
    /// Hidden until a model with values is applied.
    pub fn new() -> Self {
        let theme = crate::theme::active();
        let mut panel = PanelElement::new(PANEL_ID);
        {
            let base = panel.base_mut();
            base.horizontal_alignment = OverlayHorizontalAlignment::Right;
            base.vertical_alignment = OverlayVerticalAlignment::Center;
            base.margin = look::scale_margin(theme, OverlayThickness::uniform(8.0));
            base.is_visible = false;
            base.is_hit_test_visible = false;
        }
        panel.padding = look::scale_padding(theme, OverlayThickness::symmetric(8.0, 6.0));
        panel.corner_radius = look::panel_radius(theme, PanelShape::Card, 4.0);
        for id in std::iter::once(TITLE_ID).chain(ROW_IDS) {
            panel.add(Box::new(text_element(id)));
        }
        Self { panel }
    }

    /// The title element.
    pub fn title(&self) -> Option<&TextElement> {
        self.panel.child::<TextElement>(0)
    }

    /// The row number `index` from the top.
    pub fn row(&self, index: usize) -> Option<&TextElement> {
        self.panel.child::<TextElement>(index.checked_add(1)?)
    }

    /// Visible when the model has the values of an edited photo.
    pub fn apply(&mut self, model: &OverlayModel) {
        self.panel.base_mut().is_visible = model.edit_panel.is_some();
        let Some(values) = &model.edit_panel else {
            return;
        };
        let style = TextStyle {
            font_family: "Segoe UI".to_owned(),
            font_size_dip: model.font_size,
            ..TextStyle::default()
        };
        let rows = (0..ROW_IDS.len()).map(|at| values.rows.get(at).map_or("", String::as_str));
        for (index, value) in std::iter::once(values.title.as_str()).chain(rows).enumerate() {
            if let Some(text) = self.panel.child_mut::<TextElement>(index) {
                text.set_text(value);
                text.set_style(style.clone());
            }
        }
    }
}

impl ElementNode for EditPanel {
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
