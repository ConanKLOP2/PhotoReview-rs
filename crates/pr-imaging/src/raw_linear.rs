//! 16-bit linear RAW sensor data: the type and the decoder seam (Rust only, no C# twin).
//!
//! The trait lives here because `pr-app` does not depend on `pr-libraw`, which implements it.

use pr_core::edit::blob_store::BlobKey;
use pr_core::sync::CancelToken;

use crate::decode_types::DecodeRequest;
use crate::decoder_traits::DecodeError;
use crate::develop::ProfileState;
use crate::develop::camera_profile::read_profile;
use pr_core::camera_profile::CameraProfile;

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

/// The `NotSupported` text of a decoder that cannot give the colours of the camera itself.
pub const CAMERA_SPACE_UNAVAILABLE_MESSAGE: &str = "This RAW decoder cannot give the camera colours a profile needs.";

/// The `NotSupported` text of a DNG this app wrote asked for the colours of the camera: its samples are sRGB already,
/// although it names the camera of its source.
pub const OWN_DNG_CAMERA_SPACE_MESSAGE: &str = "This DNG holds sRGB colours, so a camera profile does not apply.";

/// Why a photo is not developed with its camera profile: the file in the blob store cannot be used.
pub const CAMERA_PROFILE_LOST: &str = "the camera profile of this edit is missing or damaged";
/// The stored noise reduction picture is in sRGB and cannot be mixed into camera colours.
pub const CAMERA_PROFILE_WITH_NOISE: &str = "a camera profile and AI noise reduction cannot be on together";
/// The start of the reason for a profile of another camera; the two cameras follow.
pub const CAMERA_PROFILE_OTHER: &str = "the camera profile is for another camera: ";

/// What belongs to sensor data in the colours of the camera ([`LinearRawDecoder::decode_camera`]).
#[derive(Debug, Clone, PartialEq)]
pub struct CameraTag {
    /// The white balance multipliers of the camera, red, green, blue.
    pub multipliers: [f32; 3],
    pub make: String,
    pub model: String,
}

/// A demosaiced RAW photo in linear light, sRGB primaries, camera white balance, orientation applied. The one of
/// [`LinearRawDecoder::decode_camera`] has the primaries of the camera instead.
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

    /// The bytes of the stored camera profile `key`. Reads a file: call it on a worker only.
    fn profile_bytes(&self, _key: BlobKey) -> Result<Vec<u8>, String> {
        Err(CAMERA_PROFILE_LOST.to_owned())
    }
}

/// The camera profile `key` of `source`, or [`CAMERA_PROFILE_LOST`]. Reads a file: call it on a worker only.
pub fn load_camera_profile(source: Option<&dyn DenoisedSource>, key: BlobKey) -> Result<CameraProfile, String> {
    source
        .and_then(|source| source.profile_bytes(key).ok())
        .and_then(|bytes| read_profile(&bytes).ok())
        .ok_or_else(|| CAMERA_PROFILE_LOST.to_owned())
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

    /// [`Self::decode_linear`] without the colour matrix of the camera, for a camera profile: the samples are white
    /// balanced camera values, and the tag says which camera and which white balance. A decoder that does not override
    /// this answers `Err(DecodeError::NotSupported)`.
    fn decode_camera(
        &self,
        _request: &DecodeRequest,
        _highlight: HighlightMode,
        _cancel: &CancelToken,
    ) -> Result<(LinearImage, CameraTag), DecodeError> {
        Err(DecodeError::NotSupported {
            message: CAMERA_SPACE_UNAVAILABLE_MESSAGE.to_owned(),
            user_text: None,
            inner_hresult: None,
        })
    }

    /// The lens profile the file of `request` carries, for its decoded `width` x `height` picture. Reads the header of
    /// the file: call it on a worker only.
    fn lens_profile(&self, _request: &DecodeRequest, _width: i32, _height: i32) -> ProfileState {
        ProfileState::None
    }

    /// The camera match of the file of `request`, whose sensor data is `image`
    /// ([`camera_exposure`](crate::develop::camera_match::camera_exposure) against its largest embedded JPEG):
    /// `Some(0)` without one; `None` on a failure that may pass (a busy file, no memory), so that it is measured again.
    /// Reads the file and decodes the JPEG: call it on a worker only.
    fn camera_exposure(&self, _request: &DecodeRequest, _image: &LinearImage) -> Option<i32> {
        Some(0)
    }
}

/// Measures the camera match `raw` still needs. `image` may be in the colours of the camera (a photo with a camera
/// profile): its white balance keeps greys grey, so its luminance is close enough, and no second decode is made.
pub fn fill_camera_match(
    decoder: &dyn LinearRawDecoder,
    request: &DecodeRequest,
    image: &LinearImage,
    raw: &mut pr_core::edit::recipe::RawRecipe,
) {
    if raw.needs_camera_match() {
        raw.base_exposure = decoder.camera_exposure(request, image);
    }
}
