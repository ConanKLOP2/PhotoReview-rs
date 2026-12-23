//! Port of `PhotoReview.Shell.Win32/Overlay/LayerElement.cs`: a one-cell `Grid` without background. Children stack on
//! top of each other, each aligned by itself inside the whole cell.
//!
//! Layer opacity and `IsHitTestVisible` apply to every child (the info overlay's
//! auto-hide touches only these two properties of the layer, Q-R34); a child's `Visibility` is never changed.
//!
//! Measure is the max over ALL children (collapsed ones give zero); `find_at` never returns the layer itself (an empty cell is click-through),
//! children are hit-tested topmost first (reverse order); `release_resources` recurses.

use crate::input::primitives::{PointD, RectD, SizeD};
use crate::services::render::DrawContext;

use super::contracts::{OverlayElement, OverlayLayoutContext};
use super::element::{ElementBase, ElementNode, net_max};

/// Rust-only: the room left between two boxes that would overlap.
const STACK_GAP: f64 = 4.0;

/// C# `LayerElement`: a `Grid` cell whose children overlap. Children are kept in insertion order (later = drawn on top).
#[derive(Debug)]
pub struct LayerElement {
    base: ElementBase,
    children: Vec<Box<dyn ElementNode>>,
}

impl LayerElement {
    /// C# `LayerElement(string id)`: hit-test visible (the C# base default). Panics on an empty id (see `ElementBase::new`).
    pub fn new(id: &str) -> Self {
        Self {
            base: ElementBase::new(id, true),
            children: Vec::new(),
        }
    }

    /// C# `Children` (`IReadOnlyList`), insertion order.
    pub fn children(&self) -> &[Box<dyn ElementNode>] {
        &self.children
    }

    /// C# `Add(child)`: appends and returns `self` for chaining. `child` is never null in Rust (`Box`).
    pub fn add(&mut self, child: Box<dyn ElementNode>) -> &mut Self {
        self.children.push(child);
        self
    }

    /// Typed access to the child at `index`: `None` when the index is out of range or the child is not a `T` (same rules
    /// as `PanelElement::child`). Rust-side addition; the C# code reads `Children[i]` and casts.
    pub fn child<T: ElementNode + 'static>(&self, index: usize) -> Option<&T> {
        self.children.get(index)?.as_any().downcast_ref::<T>()
    }

    /// Typed mutable access to the child at `index`; same rules as [`LayerElement::child`].
    pub fn child_mut<T: ElementNode + 'static>(&mut self, index: usize) -> Option<&mut T> {
        self.children.get_mut(index)?.as_any_mut().downcast_mut::<T>()
    }
}

impl ElementNode for LayerElement {
    fn as_any(&self) -> &dyn std::any::Any {
        self
    }

    fn as_any_mut(&mut self) -> &mut dyn std::any::Any {
        self
    }

    fn base(&self) -> &ElementBase {
        &self.base
    }

    fn base_mut(&mut self) -> &mut ElementBase {
        &mut self.base
    }

    /// C# `MeasureCore`: `width = max` of the children's `measure(available, ctx)` widths and `height = max` of their heights.
    /// Each child is measured with the same `available` and is stored as its own `DesiredSize`. Starts at `0` (so no
    /// children gives `(0, 0)`). Uses NaN-propagating max.
    fn measure_core(&mut self, available: SizeD, context: &OverlayLayoutContext<'_>) -> SizeD {
        let mut width = 0.0;
        let mut height = 0.0;
        for child in &mut self.children {
            let size = child.measure(available, context);
            width = net_max(width, size.width);
            height = net_max(height, size.height);
        }
        SizeD { width, height }
    }

    /// C# `ArrangeChildren`: every child, including collapsed ones, is `arrange_in(self.bounds(), ctx)`. Then
    /// (Rust-only) a child that overlaps a visible sibling named in its `stacks_below` is arranged again below it.
    fn arrange_children(&mut self, context: &OverlayLayoutContext<'_>) {
        let bounds = self.base.bounds();
        for child in &mut self.children {
            child.arrange_in(bounds, context);
        }
        for index in 0..self.children.len() {
            let below = self.children[index].base().stacks_below;
            let mut shift = 0.0;
            for &id in below {
                let Some(over) = self
                    .children
                    .iter()
                    .find(|child| child.base().id() == id && child.base().is_visible)
                    .map(|child| child.base().bounds())
                else {
                    continue;
                };
                let child = &mut self.children[index];
                let own = child.base().bounds();
                let overlaps = child.base().is_visible
                    && own.x < over.right()
                    && over.x < own.right()
                    && own.y < over.bottom()
                    && over.y < own.bottom();
                if overlaps {
                    shift += over.bottom() + STACK_GAP - own.y;
                    let slot = RectD {
                        y: bounds.y + shift,
                        ..bounds
                    };
                    child.arrange_in(slot, context);
                }
            }
        }
    }

    /// C# `RenderCore`: every child in insertion order. The layer's own opacity push is done by the blanket `render`.
    fn render_core(&self, dc: &mut dyn DrawContext) {
        for child in &self.children {
            child.render(dc);
        }
    }

    /// C# `FindAt` override: `None` when the layer is hidden, hit-test disabled, opacity `<= 0`, or `bounds` does not contain
    /// `point`. Otherwise the first `Some` from the children in REVERSE order (topmost first). The layer itself is never
    /// returned.
    fn find_at(&self, point: PointD) -> Option<&dyn ElementNode> {
        let base = &self.base;
        if !base.is_visible || !base.is_hit_test_visible || base.opacity() <= 0.0 || !base.bounds().contains(point) {
            return None;
        }
        self.children.iter().rev().find_map(|child| child.find_at(point))
    }

    /// C# `Find` override: `self` when the id matches, else the first match in children order (depth-first).
    fn find(&self, id: &str) -> Option<&dyn ElementNode> {
        if self.base.id() == id {
            return Some(self);
        }
        self.children.iter().find_map(|child| child.find(id))
    }

    /// C# `ReleaseResources` override: forwards to every child.
    fn release_resources(&mut self) {
        for child in &mut self.children {
            child.release_resources();
        }
    }
}
