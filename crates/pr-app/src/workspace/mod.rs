//! Rust-only (no C# counterpart): the pure parts of the workspace layout (ADR-D-2026-12-24, `docs/WORKSPACE-PLAN.md`):
//! layout geometry, the panel scene, the pointer state machine, grid and filmstrip geometry and the palette.
//! No window, file or GPU access.

pub mod frame;
pub mod interact;
pub mod layout;
pub mod palette;
pub mod scene;
pub mod strip;

use crate::input::primitives::{PointD, RectD};

/// The grid is not painted yet: until it is (step W8, which flips this), no key, button or Esc enters the Grid view and
/// no Grid button is shown.
pub const GRID_AVAILABLE: bool = false;

/// Half-open hit test (left and top edges inside, right and bottom outside), so a shared edge belongs to one part.
/// [`RectD::contains`] is closed on all four sides and would give both.
pub(crate) fn covers(r: RectD, p: PointD) -> bool {
    (r.x..r.right()).contains(&p.x) && (r.y..r.bottom()).contains(&p.y)
}
