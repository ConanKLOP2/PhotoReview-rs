//! `pr_platform_win::gfx`: thin graphics interop helpers over `windows-rs`.
//!
//! Replaces `PhotoReview.Shell.Interop/Graphics/*` (1 186 lines of hand-written COM vtables plus 280 lines of helpers). The `windows`
//! crate generates every interface, so only the custom parts are ported.
//! All `unsafe` of the graphics layer lives in these files, each block with `// SAFETY:`.
//!
//! No `pr_app` type is used here; window handles cross the boundary as `HWND`
//! (callers convert from `isize` with `com::hwnd`).

pub mod com;
pub mod d2d;
pub mod d3d11;
pub mod dwrite;
pub mod dxgi;
pub mod extras;
pub mod guids;
pub mod lut;
