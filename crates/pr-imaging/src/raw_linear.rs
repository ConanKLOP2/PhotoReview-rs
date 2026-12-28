//! 16-bit linear RAW sensor data: the type and the decoder seam (Rust only, no C# twin).
//!
//! The trait lives here because `pr-app` does not depend on `pr-libraw`, which implements it.

use pr_core::edit::blob_store::BlobKey;
use pr_core::sync::CancelToken;

use crate::decode_types::DecodeRequest;
use crate::decoder_traits::DecodeError;
use crate::develop::ProfileState;

/// What the decoder does with highlights where some, but not all, colour channels are clipped.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum HighlightMode {
    /// Every channel is cut at the clip level of the sensor (LibRaw highlight mode 0).
    Clip,
    /// Clipped and unclipped channels are blended, keeping the data above white (LibRaw highlight mode 2).
    Blend,
}

/// How [`LinearRawDecoder::decode_linear_with`] decodes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct LinearOptions {
    pub highlight: HighlightMode,
    /// The white level is the one of the camera or file, never adapted to the brightest sample of this picture, so
    /// that the frames of a bracket share one scale.
    pub fixed_white: bool,
}

/// The `NotSupported` text of a decoder that cannot keep the white level fixed.
pub const FIXED_WHITE_UNAVAILABLE_MESSAGE: &str = "This RAW decoder cannot keep the white level fixed.";

/// A demosaiced RAW photo in linear light, sRGB primaries, camera white balance, orientation applied.
#[derive(Debug, Clone, PartialEq)]
pub struct LinearImage {
    /// Pixels per row.
    pub width: i32,
    /// Rows.
    pub height: i32,
    /// `width x height x 3` samples, row by row, in R, G, B order.
    pub rgb: Vec<u16>,
    /// `sample / 65535 * scale` is the linear value with `1.0` = display white. Above `1.0` is recoverable highlight
    /// data; `1.0` for [`HighlightMode::Clip`]. A DNG written by this app also has its baseline exposure in here.
    pub scale: f32,
}

/// The stored denoised picture of a RAW (`crate::ai::base_file`) and how much of it shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Denoise {
    pub base: BlobKey,
    /// `0..=100`.
    pub strength: u8,
}

impl Denoise {
    /// The part of `noise` that changes the sensor data: a strength of 0 reads nothing.
    #[must_use]
    pub fn visible(noise: Option<Self>) -> Option<Self> {
        noise.filter(|noise| noise.strength > 0)
    }
}

/// Why no denoised picture was mixed in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DenoisedError {
    Canceled,
    /// Missing, damaged, or not made from data of this size and highlight mode: the detail, for the log.
    Unusable(String),
}

/// Where the denoised pictures are stored.
pub trait DenoisedSource: Send + Sync {
    /// Mixes the picture of `noise` into `image`, which was decoded with `highlight`. After an error the image is to
    /// be thrown away. Reads files: call it on a worker only.
    fn mix(
        &self,
        noise: Denoise,
        image: &mut LinearImage,
        highlight: HighlightMode,
        cancel: &CancelToken,
    ) -> Result<(), DenoisedError>;
}

/// A decoder that can give the sensor data of a RAW file.
pub trait LinearRawDecoder: Send + Sync {
    /// Decodes `request` at FULL size: the target box of the request is ignored, the caller reduces the result. Takes
    /// seconds; `cancel` is observed throughout (`Err(DecodeError::Canceled)`). `Err(DecodeError::NotSupported)` when
    /// the loaded runtime cannot be configured for linear output: there is no 8-bit substitute.
    fn decode_linear(
        &self,
        request: &DecodeRequest,
        highlight: HighlightMode,
        cancel: &CancelToken,
    ) -> Result<LinearImage, DecodeError>;

    /// [`Self::decode_linear`] with every option. A decoder that does not override this cannot keep the white level
    /// fixed and answers `Err(DecodeError::NotSupported)` for `fixed_white`.
    fn decode_linear_with(
        &self,
        request: &DecodeRequest,
        options: LinearOptions,
        cancel: &CancelToken,
    ) -> Result<LinearImage, DecodeError> {
        if options.fixed_white {
            return Err(DecodeError::NotSupported {
                message: FIXED_WHITE_UNAVAILABLE_MESSAGE.to_owned(),
                user_text: None,
                inner_hresult: None,
            });
        }
        self.decode_linear(request, options.highlight, cancel)
    }

    /// The lens profile the file of `request` carries, for its decoded `width` x `height` picture. Reads the header of
    /// the file: call it on a worker only.
    fn lens_profile(&self, _request: &DecodeRequest, _width: i32, _height: i32) -> ProfileState {
        ProfileState::None
    }
}
