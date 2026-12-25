//! Noise reduction and sharpening, which look at neighbouring pixels and so run over the painted buffer (Rust-only). A
//! stub that changes nothing: lane D1 fills it.

use pr_core::sync::CancelToken;

use crate::pixels::{PixelBuffer, PixelBufferError};

use super::{Detail, RenderScale};

/// What [`DetailPlan::apply`] needs of a [`Detail`] at one scale.
#[derive(Debug)]
pub struct DetailPlan(());

impl DetailPlan {
    /// `None` when `detail` changes nothing at `scale`.
    pub fn of(_detail: &Detail, _scale: RenderScale) -> Option<Self> {
        None
    }

    /// Over the whole of `buffer`, in place. After `cancel` the buffer may be incomplete.
    pub fn apply(&self, _buffer: &mut PixelBuffer, _cancel: &CancelToken) -> Result<(), PixelBufferError> {
        Ok(())
    }
}
