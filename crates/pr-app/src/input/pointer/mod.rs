//! Pointer input controller.
//!
//! Port of `PhotoReview.App.Shared/Input/PointerInputController.cs` (672 lines), split over four modules by method
//! boundary (contracts `W8-05g.md` and `W8-05h.md`). One struct, [`PointerInputController`], defined in `wheel`; the other
//! files add `impl PointerInputController` blocks.

pub mod click_zoom;
pub mod pan;
pub mod viewer;
pub mod wheel;
pub mod zoom;

pub use pan::PointerRelease;
pub use viewer::PointerViewer;
pub use wheel::{PointerCommands, PointerContext, PointerInputController};
pub use zoom::{PointerContinuation, PointerStep, ZoomAction};
