//! Pointer input controller.
//!
//! Port of `PhotoReview.App.Shared/Input/PointerInputController.cs`, split over four modules by method
//! boundary. One struct, [`PointerInputController`], defined in `wheel`; the other
//! files add `impl PointerInputController` blocks.

pub mod click_zoom;
pub mod pan;
pub mod viewer;
pub mod wheel;
pub mod zoom;

pub use pan::PointerRelease;
pub use viewer::PointerViewer;
pub use wheel::{CompareWheel, PointerCommands, PointerContext, PointerInputController};
pub use zoom::{PointerContinuation, PointerStep, ZoomAction};
