//! Rust-only, no C# counterpart (`docs/LIGHTROOM-PLAN.md`, E5): the production [`WatermarkRaster`]: a line of text
//! through DirectWrite on a software Direct2D target over a WIC bitmap, or a picture file through the given decoder and
//! the WIC scaler. The picture file is only read.

use std::fmt;
use std::io::Read;
use std::path::Path;
use std::sync::Arc;

use pr_core::abstractions::{FileSystem, SourceReadPriority};
use pr_core::edit::export_settings::{Watermark, WatermarkSource};
use pr_imaging::decode_types::{DecodeBox, DecodeRequest, PlatformImage, SourceBytes};
use pr_imaging::decoder_traits::ImageDecoder;
use pr_imaging::pixels::{PixelBuffer, PixelLayout};
use pr_imaging::watermark::{WatermarkRaster, margin_pixels, picture_size, text_em};
use windows::Win32::Graphics::Direct2D::Common::{D2D1_ALPHA_MODE_PREMULTIPLIED, D2D1_COLOR_F, D2D1_PIXEL_FORMAT};
use windows::Win32::Graphics::Direct2D::{
    D2D1_DRAW_TEXT_OPTIONS_NONE, D2D1_FEATURE_LEVEL_DEFAULT, D2D1_RENDER_TARGET_PROPERTIES,
    D2D1_RENDER_TARGET_TYPE_SOFTWARE, D2D1_RENDER_TARGET_USAGE_NONE, D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE,
};
use windows::Win32::Graphics::DirectWrite::IDWriteTextLayout;
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
use windows::Win32::Graphics::Imaging::{WICBitmapCacheOnLoad, WICDecodeMetadataCacheOnDemand};
use windows_numerics::Vector2;

use super::interop::{Com, ComStream, WicError, create_decoder_from_stream, create_factory, get_frame, guids};
use super::scaler::resize;
use crate::gfx::{d2d, dwrite};

/// The largest picture file taken for a watermark.
pub const MAX_PICTURE_BYTES: u64 = 20 * 1024 * 1024;
/// The most pixels of a watermark picture.
pub const MAX_PICTURE_PIXELS: u64 = 40_000_000;

const FONT: &str = "Segoe UI";

/// See the module documentation.
pub struct WicWatermarkRaster {
    file_system: Arc<dyn FileSystem>,
    decoder: Arc<dyn ImageDecoder>,
}

impl fmt::Debug for WicWatermarkRaster {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("WicWatermarkRaster").finish_non_exhaustive()
    }
}

/// The colour of a letter: white or black, opaque.
fn colour(white: bool) -> D2D1_COLOR_F {
    let level = if white { 1.0 } else { 0.0 };
    D2D1_COLOR_F {
        r: level,
        g: level,
        b: level,
        a: 1.0,
    }
}

/// A laid-out line and the size of the overlay that holds it with its shadow.
struct Line {
    layout: IDWriteTextLayout,
    /// Of the shadow; 0 without one.
    offset: f32,
    width: f32,
    height: f32,
}

fn lay_out(text: &str, em: f32, shadow: bool) -> Result<Line, String> {
    let factory = dwrite::create_factory().map_err(|error| error.to_string())?;
    let format = dwrite::create_text_format(&factory, FONT, false, em, "en-us").map_err(|error| error.to_string())?;
    let layout =
        dwrite::create_text_layout(&factory, text, &format, dwrite::UNBOUNDED).map_err(|error| error.to_string())?;
    let metrics = dwrite::layout_metrics(&layout).map_err(|error| error.to_string())?;
    let offset = if shadow { (em / 16.0).max(1.0) } else { 0.0 };
    Ok(Line {
        layout,
        offset,
        width: metrics.width + offset,
        height: metrics.height + offset,
    })
}

fn draw_text(
    mark: &Watermark,
    text: &str,
    white: bool,
    shadow: bool,
    width: i32,
    height: i32,
) -> Result<PixelBuffer, String> {
    let margin = margin_pixels(width, height, mark.margin);
    let room = width.saturating_sub(margin.saturating_mul(2)).max(1) as f32;
    let em = text_em(width, height, mark.size);
    let mut line = lay_out(text, em, shadow)?;
    if line.width > room {
        line = lay_out(text, (em * room / line.width).max(1.0), shadow)?;
    }
    // The casts saturate, and an overlay too large for memory fails its allocation.
    let size = (line.width.ceil().max(1.0) as i32, line.height.ceil().max(1.0) as i32);
    let mut overlay = PixelBuffer::allocate(size.0, size.1, PixelLayout::Pbgra32).map_err(|error| error.to_string())?;

    let com = |error: windows_core::Error| WicError::from_windows(&error).to_string();
    let factory = create_factory().map_err(|error| error.to_string())?;
    // SAFETY: `factory` is a live interface; the format GUID is a constant that outlives the call.
    let bitmap = Com::adopt(unsafe {
        factory.CreateBitmap(
            size.0.unsigned_abs(),
            size.1.unsigned_abs(),
            &guids::PIXEL_FORMAT_32BPP_PBGRA,
            WICBitmapCacheOnLoad,
        )
    })
    .map_err(|error| error.to_string())?;
    let properties = D2D1_RENDER_TARGET_PROPERTIES {
        r#type: D2D1_RENDER_TARGET_TYPE_SOFTWARE,
        pixelFormat: D2D1_PIXEL_FORMAT {
            format: DXGI_FORMAT_B8G8R8A8_UNORM,
            alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
        },
        dpiX: d2d::BASE_DPI,
        dpiY: d2d::BASE_DPI,
        usage: D2D1_RENDER_TARGET_USAGE_NONE,
        minLevel: D2D1_FEATURE_LEVEL_DEFAULT,
    };
    let direct2d = d2d::create_factory(0).map_err(|error| error.to_string())?;
    // SAFETY: `bitmap` and `direct2d` are live interfaces used on this thread; `properties` outlives the call.
    let target = unsafe { direct2d.CreateWicBitmapRenderTarget(&*bitmap, &properties) }.map_err(com)?;
    // SAFETY: `target` is a live interface; the colour is a temporary that outlives the call.
    let letters = unsafe { target.CreateSolidColorBrush(&colour(white), None) }.map_err(com)?;
    // SAFETY: as above.
    let behind = unsafe { target.CreateSolidColorBrush(&colour(!white), None) }.map_err(com)?;
    // SAFETY: `target`, the brushes and the layout are live and used on this thread; every draw call lies between
    // `BeginDraw` and `EndDraw`, whose result carries their failures. A null clear colour is transparent black.
    unsafe {
        target.SetTextAntialiasMode(D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE);
        target.BeginDraw();
        target.Clear(None);
        if shadow {
            let at = Vector2 {
                X: line.offset,
                Y: line.offset,
            };
            target.DrawTextLayout(at, &line.layout, &behind, D2D1_DRAW_TEXT_OPTIONS_NONE);
        }
        let at = Vector2 { X: 0.0, Y: 0.0 };
        target.DrawTextLayout(at, &line.layout, &letters, D2D1_DRAW_TEXT_OPTIONS_NONE);
        target.EndDraw(None, None)
    }
    .map_err(com)?;
    drop(target);

    let stride = overlay.stride().unsigned_abs();
    let bytes = overlay.bytes_mut().map_err(|error| error.to_string())?;
    // SAFETY: `bytes` is exactly `stride * height` writable bytes of the size of `bitmap`; a null rect is all of it.
    unsafe { bitmap.CopyPixels(std::ptr::null(), stride, bytes) }.map_err(com)?;
    Ok(overlay)
}

/// Width and height of the picture in `bytes`, from its header.
fn stored_size(bytes: SourceBytes) -> Result<(u32, u32), WicError> {
    let factory = create_factory()?;
    let stream = ComStream::from_bytes(bytes);
    let decoder = create_decoder_from_stream(&factory, &stream.istream(), WICDecodeMetadataCacheOnDemand)?;
    let frame = get_frame(&decoder, 0)?;
    let (mut width, mut height) = (0_u32, 0_u32);
    // SAFETY: `frame` is a live interface; both out pointers are writable locals.
    unsafe { frame.GetSize(&raw mut width, &raw mut height) }.map_err(|error| WicError::from_windows(&error))?;
    Ok((width, height))
}

/// `pixels` as premultiplied BGRA; an opaque picture has no meaningful fourth byte.
fn with_alpha(pixels: PixelBuffer) -> Result<PixelBuffer, String> {
    if pixels.layout() == PixelLayout::Pbgra32 {
        return Ok(pixels);
    }
    let mut overlay = PixelBuffer::allocate(pixels.width(), pixels.height(), PixelLayout::Pbgra32)
        .map_err(|error| error.to_string())?;
    let from = pixels.bytes().map_err(|error| error.to_string())?;
    let to = overlay.bytes_mut().map_err(|error| error.to_string())?;
    for (source, target) in from.chunks_exact(4).zip(to.chunks_exact_mut(4)) {
        target.copy_from_slice(source);
        target[3] = u8::MAX;
    }
    Ok(overlay)
}

impl WicWatermarkRaster {
    /// `decoder` must give upright sRGB pixels, as the one of the export does.
    pub fn new(file_system: Arc<dyn FileSystem>, decoder: Arc<dyn ImageDecoder>) -> Self {
        Self { file_system, decoder }
    }

    /// The whole picture file, refused above [`MAX_PICTURE_BYTES`].
    fn file(&self, path: &str) -> Result<SourceBytes, String> {
        let unreadable = |error: std::io::Error| format!("the watermark picture cannot be read: {error}");
        let stream = self
            .file_system
            .open_read_shared(Path::new(path), 64 * 1024)
            .map_err(unreadable)?;
        let mut bytes = Vec::new();
        stream
            .take(MAX_PICTURE_BYTES + 1)
            .read_to_end(&mut bytes)
            .map_err(unreadable)?;
        if bytes.len() as u64 > MAX_PICTURE_BYTES {
            return Err("the watermark picture is larger than 20 MiB".to_owned());
        }
        Ok(Arc::from(bytes))
    }

    fn picture(&self, mark: &Watermark, path: &str, width: i32, height: i32) -> Result<PixelBuffer, String> {
        let bytes = self.file(path)?;
        let (stored_width, stored_height) = stored_size(Arc::clone(&bytes))
            .map_err(|error| format!("the watermark picture cannot be read: {error}"))?;
        if u64::from(stored_width) * u64::from(stored_height) > MAX_PICTURE_PIXELS {
            return Err("the watermark picture has more than 40 million pixels".to_owned());
        }
        let request = DecodeRequest::with_box(path, DecodeBox::UNBOUNDED)
            .with_priority(SourceReadPriority::Viewer)
            .with_bytes(bytes);
        let image = self
            .decoder
            .decode(&request)
            .map_err(|error| format!("the watermark picture cannot be read: {error}"))?;
        if image.is_degraded_fallback() {
            return Err("only a reduced watermark picture can be decoded".to_owned());
        }
        let PlatformImage::Pixels(pixels) = image.platform_image() else {
            return Err("the watermark picture has no pixels".to_owned());
        };
        let size = picture_size(width, height, mark.size, mark.margin, (pixels.width(), pixels.height()));
        let resized = resize(pixels, size.0, size.1).map_err(|error| error.to_string())?;
        with_alpha(resized)
    }
}

impl WatermarkRaster for WicWatermarkRaster {
    fn raster(&self, mark: &Watermark, width: i32, height: i32) -> Result<PixelBuffer, String> {
        match &mark.source {
            WatermarkSource::Text { text, white, shadow } => draw_text(mark, text, *white, *shadow, width, height),
            WatermarkSource::Image { path } => self.picture(mark, path, width, height),
        }
    }
}
