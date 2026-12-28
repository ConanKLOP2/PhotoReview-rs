//! Rust-only (no C# counterpart): drawing a printed page.
//!
//! A [`Page`] of the layout becomes one opaque sRGB [`PixelLayout::Bgr32`] bitmap on white: the pictures (cropped as
//! the slot says, scaled by WIC, turned clockwise for a quarter turn), then the texts (Segoe UI through DirectWrite on
//! a software Direct2D target, as the watermark), then the cut lines. One page buffer and one photo are in memory at a
//! time. The layout must have been arranged with the aspects of the pictures the source gives (with their edits); a
//! picture of another shape is stretched to its slot.

use std::fmt;

use pr_app::coordinators::reduced_picture::{PagePicture, ReducedPictureError};
use pr_core::output::layout::{ImageSlot, Line, Page, Rect, TextAlign, TextRole, TextSlot, effective_dpi};
use pr_core::output::layout::{MAX_PAGE_MM, MIN_PAGE_MM};
use pr_core::sync::CancelToken;
use pr_imaging::pixels::{PixelBuffer, PixelLayout, apply_orientation};
use windows::Win32::Graphics::Direct2D::Common::{D2D1_ALPHA_MODE_PREMULTIPLIED, D2D1_COLOR_F, D2D1_PIXEL_FORMAT};
use windows::Win32::Graphics::Direct2D::{
    D2D1_DRAW_TEXT_OPTIONS_NONE, D2D1_FEATURE_LEVEL_DEFAULT, D2D1_RENDER_TARGET_PROPERTIES,
    D2D1_RENDER_TARGET_TYPE_SOFTWARE, D2D1_RENDER_TARGET_USAGE_NONE, D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE, ID2D1Factory1,
};
use windows::Win32::Graphics::DirectWrite::{
    DWRITE_LINE_SPACING_METHOD_UNIFORM, DWRITE_TEXT_ALIGNMENT_CENTER, DWRITE_TEXT_ALIGNMENT_LEADING,
    DWRITE_TEXT_ALIGNMENT_TRAILING, DWRITE_WORD_WRAPPING_NO_WRAP, IDWriteFactory,
};
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
use windows::Win32::Graphics::Imaging::WICBitmapCacheOnLoad;
use windows_numerics::Vector2;

use crate::gfx::{d2d, dwrite, extras};
use crate::wic::interop::{Com, WicError, create_factory, guids};
use crate::wic::scaler::resize;

/// The most pixels of one page.
pub const MAX_PAGE_PIXELS: i64 = 120_000_000;
/// Below this many dots of the photo per printed inch it is reported.
pub const LOW_DPI: f64 = 150.0;

const FONT: &str = "Segoe UI";
/// Width of a cut line.
const CUT_LINE_MM: f64 = 0.1;
/// Grey level of a cut line.
const CUT_LINE_GREY: u8 = 128;

/// What became of one photo of the page.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PhotoReport {
    /// Index of the photo in the list of the layout.
    pub photo: usize,
    /// Only the preview of a RAW was drawn.
    pub preview_only: bool,
    /// Some slot prints it below [`LOW_DPI`].
    pub low_dpi: bool,
    /// Why its slots are left white. The caller decides whether such a page is used.
    pub failed: Option<ReducedPictureError>,
}

/// A drawn page.
#[derive(Debug)]
pub struct ComposedPage {
    pub pixels: PixelBuffer,
    /// One report for each photo, in the order of its first slot.
    pub photos: Vec<PhotoReport>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ComposeError {
    Canceled,
    /// The page would have more than [`MAX_PAGE_PIXELS`]; `largest_dpi` still fits.
    TooLarge {
        largest_dpi: u32,
    },
    Draw(String),
}

impl fmt::Display for ComposeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Canceled => f.write_str("the page was canceled"),
            Self::TooLarge { largest_dpi } => write!(f, "the page is too large above {largest_dpi} dpi"),
            Self::Draw(detail) => write!(f, "the page could not be drawn: {detail}"),
        }
    }
}

impl std::error::Error for ComposeError {}

fn draw_error(error: impl fmt::Display) -> ComposeError {
    ComposeError::Draw(error.to_string())
}

fn com_error(error: windows_core::Error) -> ComposeError {
    draw_error(WicError::from_windows(&error))
}

fn check(cancel: &CancelToken) -> Result<(), ComposeError> {
    if cancel.is_canceled() {
        Err(ComposeError::Canceled)
    } else {
        Ok(())
    }
}

/// Width and height in pixels of a page of `sheet` (millimetres) at `dpi`.
pub fn page_pixels(sheet: Rect, dpi: u32) -> Result<(i32, i32), ComposeError> {
    if !sheet.w.is_finite() || !sheet.h.is_finite() {
        return Err(ComposeError::Draw("the page has no size".to_owned()));
    }
    let (w, h) = (
        sheet.w.clamp(MIN_PAGE_MM, MAX_PAGE_MM),
        sheet.h.clamp(MIN_PAGE_MM, MAX_PAGE_MM),
    );
    // The casts saturate, and such a page is refused.
    let size = |dpi: u32| {
        let side = |mm: f64| ((mm * f64::from(dpi) / 25.4).round() as i32).max(1);
        (side(w), side(h))
    };
    let fits = |dpi: u32| {
        let (width, height) = size(dpi);
        i64::from(width).saturating_mul(i64::from(height)) <= MAX_PAGE_PIXELS
    };
    let dpi = dpi.max(1);
    if fits(dpi) {
        return Ok(size(dpi));
    }
    let inches = (w / 25.4) * (h / 25.4);
    let mut largest = ((MAX_PAGE_PIXELS as f64 / inches).sqrt().floor() as u32).max(1);
    while largest > 1 && !fits(largest) {
        largest -= 1;
    }
    while fits(largest.saturating_add(1)) {
        largest += 1;
    }
    Err(ComposeError::TooLarge { largest_dpi: largest })
}

/// A rectangle of the page in pixels.
#[derive(Debug, Clone, Copy)]
struct PixelRect {
    x: i32,
    y: i32,
    w: i32,
    h: i32,
}

/// Millimetres to pixels of one page.
#[derive(Debug, Clone, Copy)]
struct Scale {
    per_mm: f64,
    width: i32,
    height: i32,
}

impl Scale {
    fn at(self, mm: f64) -> i32 {
        // The cast saturates and turns NaN into 0.
        (mm * self.per_mm).round() as i32
    }

    /// At least one pixel, and no larger than the page.
    fn rect(self, rect: Rect) -> PixelRect {
        let (x, y) = (self.at(rect.x), self.at(rect.y));
        PixelRect {
            x,
            y,
            w: self.at(rect.x + rect.w).saturating_sub(x).clamp(1, self.width),
            h: self.at(rect.y + rect.h).saturating_sub(y).clamp(1, self.height),
        }
    }
}

/// The size the cropped picture of `slot` is scaled to before it is turned.
fn unturned(slot: &ImageSlot, target: PixelRect) -> (i32, i32) {
    if slot.quarter_turn {
        (target.h, target.w)
    } else {
        (target.w, target.h)
    }
}

/// The longest side the picture needs so that the cropped part of no slot is enlarged.
fn longest_side(slots: &[&ImageSlot], scale: Scale) -> i32 {
    slots
        .iter()
        .map(|slot| {
            let (w, h) = unturned(slot, scale.rect(slot.rect));
            let need = |pixels: i32, part: f64| (f64::from(pixels) / part.clamp(1e-6, 1.0)).ceil() as i32;
            need(w, slot.crop.w).max(need(h, slot.crop.h))
        })
        .max()
        .unwrap_or(1)
}

/// The part `crop` (fractions) of `picture`; `None` when that is all of it.
fn cropped(picture: &PixelBuffer, crop: Rect) -> Result<Option<PixelBuffer>, ComposeError> {
    let part = |from: f64, size: f64, side: i32| {
        let start = ((from * f64::from(side)).round() as i32).clamp(0, side.saturating_sub(1).max(0));
        let length = ((size * f64::from(side)).round() as i32).clamp(1, side.saturating_sub(start).max(1));
        (start, length)
    };
    let (x, w) = part(crop.x, crop.w, picture.width());
    let (y, h) = part(crop.y, crop.h, picture.height());
    if (x, y, w, h) == (0, 0, picture.width(), picture.height()) {
        return Ok(None);
    }
    let mut out = PixelBuffer::allocate(w, h, picture.layout()).map_err(draw_error)?;
    let from = usize::try_from(x).unwrap_or(0) * 4;
    let count = usize::try_from(w).unwrap_or(0) * 4;
    for row in 0..h {
        let source = picture.get_row(y + row).map_err(draw_error)?;
        let source = source
            .get(from..from + count)
            .ok_or_else(|| ComposeError::Draw("the crop leaves the picture".to_owned()))?;
        out.get_row_mut(row).map_err(draw_error)?.copy_from_slice(source);
    }
    Ok(Some(out))
}

/// `picture` over `page` with its top left corner at `(x, y)`; what lies outside the page is dropped.
fn blit(page: &mut PixelBuffer, picture: &PixelBuffer, x: i32, y: i32) -> Result<(), ComposeError> {
    let opaque = picture.layout() == PixelLayout::Bgr32;
    let skip_x = x.saturating_neg().max(0);
    let skip_y = y.saturating_neg().max(0);
    let width = picture.width().min(page.width().saturating_sub(x)) - skip_x;
    let height = picture.height().min(page.height().saturating_sub(y));
    if width <= 0 {
        return Ok(());
    }
    let from = usize::try_from(skip_x).unwrap_or(0) * 4;
    let to = usize::try_from(x.saturating_add(skip_x)).unwrap_or(0) * 4;
    let count = usize::try_from(width).unwrap_or(0) * 4;
    for row in skip_y..height {
        let source = picture.get_row(row).map_err(draw_error)?;
        let target = page.get_row_mut(y + row).map_err(draw_error)?;
        let (Some(source), Some(target)) = (source.get(from..from + count), target.get_mut(to..to + count)) else {
            continue;
        };
        for (source, target) in source.chunks_exact(4).zip(target.chunks_exact_mut(4)) {
            // The colour is premultiplied; the fourth byte of an opaque picture means nothing.
            let through = if opaque { 0 } else { u32::from(u8::MAX - source[3]) };
            for (out, &colour) in target.iter_mut().zip(source).take(3) {
                let under = (u32::from(*out) * through + 127) / 255;
                *out = colour.saturating_add(u8::try_from(under).unwrap_or(u8::MAX));
            }
        }
    }
    Ok(())
}

fn draw_photo(
    page: &mut PixelBuffer,
    picture: &PixelBuffer,
    slot: &ImageSlot,
    scale: Scale,
) -> Result<(), ComposeError> {
    if slot.rect.w <= 0.0 || slot.rect.h <= 0.0 {
        return Ok(());
    }
    let target = scale.rect(slot.rect);
    let (w, h) = unturned(slot, target);
    let part = cropped(picture, slot.crop)?;
    let mut scaled = resize(part.as_ref().unwrap_or(picture), w, h).map_err(draw_error)?;
    drop(part);
    if slot.quarter_turn {
        // EXIF orientation 6: a quarter turn clockwise.
        scaled = apply_orientation(scaled, 6).map_err(|failed| draw_error(failed.error))?;
    }
    blit(page, &scaled, target.x, target.y)
}

/// What draws the texts of one page.
struct Writer {
    direct2d: ID2D1Factory1,
    directwrite: IDWriteFactory,
}

impl Writer {
    fn new() -> Result<Self, ComposeError> {
        Ok(Self {
            direct2d: d2d::create_factory(0).map_err(draw_error)?,
            directwrite: dwrite::create_factory().map_err(draw_error)?,
        })
    }

    /// `text` in black on a transparent overlay of `width` x `height`, each of its lines cut with an ellipsis where
    /// it does not fit.
    fn overlay(
        &self,
        text: &str,
        width: i32,
        height: i32,
        em: f32,
        align: TextAlign,
    ) -> Result<PixelBuffer, ComposeError> {
        let format = dwrite::create_text_format(&self.directwrite, FONT, false, em, "en-us").map_err(draw_error)?;
        let alignment = match align {
            TextAlign::Left => DWRITE_TEXT_ALIGNMENT_LEADING,
            TextAlign::Center => DWRITE_TEXT_ALIGNMENT_CENTER,
            TextAlign::Right => DWRITE_TEXT_ALIGNMENT_TRAILING,
        };
        // SAFETY: `format` is a live owned interface used on this thread; the arguments are constants and numbers.
        unsafe {
            format
                .SetTextAlignment(alignment)
                .and_then(|()| format.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP))
                // The line height the layout reserves for a text.
                .and_then(|()| format.SetLineSpacing(DWRITE_LINE_SPACING_METHOD_UNIFORM, em * 1.2, em * 0.95))
        }
        .map_err(com_error)?;
        // The casts of the sizes are exact enough for any page that fits the limit.
        let layout = dwrite::create_text_layout(&self.directwrite, text, &format, width as f32).map_err(draw_error)?;
        extras::set_character_ellipsis_trimming(&self.directwrite, &layout).map_err(draw_error)?;

        let mut overlay = PixelBuffer::allocate(width, height, PixelLayout::Pbgra32).map_err(draw_error)?;
        let factory = create_factory().map_err(draw_error)?;
        // SAFETY: `factory` is a live interface; the format GUID is a constant that outlives the call.
        let bitmap = Com::adopt(unsafe {
            factory.CreateBitmap(
                width.unsigned_abs(),
                height.unsigned_abs(),
                &guids::PIXEL_FORMAT_32BPP_PBGRA,
                WICBitmapCacheOnLoad,
            )
        })
        .map_err(draw_error)?;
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
        // SAFETY: `bitmap` and `direct2d` are live interfaces used on this thread; `properties` outlives the call.
        let target = unsafe { self.direct2d.CreateWicBitmapRenderTarget(&*bitmap, &properties) }.map_err(com_error)?;
        let black = D2D1_COLOR_F {
            r: 0.0,
            g: 0.0,
            b: 0.0,
            a: 1.0,
        };
        // SAFETY: `target` is a live interface; the colour is a local that outlives the call.
        let ink = unsafe { target.CreateSolidColorBrush(&black, None) }.map_err(com_error)?;
        // SAFETY: `target`, the brush and the layout are live and used on this thread; every draw call lies between
        // `BeginDraw` and `EndDraw`, whose result carries their failures. A null clear colour is transparent black.
        unsafe {
            target.SetTextAntialiasMode(D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE);
            target.BeginDraw();
            target.Clear(None);
            target.DrawTextLayout(Vector2 { X: 0.0, Y: 0.0 }, &layout, &ink, D2D1_DRAW_TEXT_OPTIONS_NONE);
            target.EndDraw(None, None)
        }
        .map_err(com_error)?;
        drop(target);

        let stride = overlay.stride().unsigned_abs();
        let bytes = overlay.bytes_mut().map_err(draw_error)?;
        // SAFETY: `bytes` is exactly `stride * height` writable bytes of the size of `bitmap`; a null rect is all of it.
        unsafe { bitmap.CopyPixels(std::ptr::null(), stride, bytes) }.map_err(com_error)?;
        Ok(overlay)
    }
}

fn draw_texts(
    page: &mut PixelBuffer,
    slots: &[TextSlot],
    texts: &dyn Fn(TextRole) -> Option<String>,
    scale: Scale,
    dpi: u32,
    cancel: &CancelToken,
) -> Result<(), ComposeError> {
    let mut writer = None;
    for slot in slots {
        check(cancel)?;
        let Some(text) = texts(slot.role).filter(|text| !text.is_empty()) else {
            continue;
        };
        let writer = match &mut writer {
            Some(writer) => writer,
            none => none.insert(Writer::new()?),
        };
        let target = scale.rect(slot.rect);
        // Points to pixels of the page.
        let em = (slot.size_pt * f64::from(dpi) / 72.0).max(1.0) as f32;
        let overlay = writer.overlay(&text, target.w, target.h, em, slot.align)?;
        blit(page, &overlay, target.x, target.y)?;
    }
    Ok(())
}

/// Cut lines are horizontal or vertical.
fn draw_line(page: &mut PixelBuffer, line: &Line, scale: Scale) -> Result<(), ComposeError> {
    let thick = scale.at(CUT_LINE_MM).max(1);
    let span = |a: f64, b: f64, limit: i32| {
        let (from, to) = (scale.at(a.min(b)), scale.at(a.max(b)));
        let from = from.saturating_sub(thick / 2);
        let to = to.saturating_sub(thick / 2).max(from.saturating_add(thick));
        (from.clamp(0, limit), to.clamp(0, limit))
    };
    let (left, right) = span(line.x1, line.x2, page.width());
    let (top, bottom) = span(line.y1, line.y2, page.height());
    let from = usize::try_from(left).unwrap_or(0) * 4;
    let to = usize::try_from(right).unwrap_or(0) * 4;
    for row in top..bottom {
        if let Some(pixels) = page.get_row_mut(row).map_err(draw_error)?.get_mut(from..to) {
            for pixel in pixels.chunks_exact_mut(4) {
                pixel[..3].fill(CUT_LINE_GREY);
            }
        }
    }
    Ok(())
}

/// Draws `page` of a sheet of `sheet` millimetres at `dpi`.
///
/// `pictures` is asked once for each photo of the page, with the longest side its slots need; a photo it cannot give
/// is reported and left white, never drawn some other way. `texts` gives the string of a text slot, `None` for none.
/// Call it on a worker only.
pub fn compose(
    sheet: Rect,
    page: &Page,
    dpi: u32,
    pictures: &mut dyn FnMut(usize, i32) -> Result<PagePicture, ReducedPictureError>,
    texts: &dyn Fn(TextRole) -> Option<String>,
    cancel: &CancelToken,
) -> Result<ComposedPage, ComposeError> {
    check(cancel)?;
    let (width, height) = page_pixels(sheet, dpi)?;
    let dpi = dpi.max(1);
    let scale = Scale {
        per_mm: f64::from(dpi) / 25.4,
        width,
        height,
    };
    let mut pixels = PixelBuffer::allocate(width, height, PixelLayout::Bgr32).map_err(draw_error)?;
    pixels.bytes_mut().map_err(draw_error)?.fill(u8::MAX);

    let mut photos: Vec<PhotoReport> = Vec::new();
    for first in &page.images {
        let photo = first.photo;
        if photos.iter().any(|report| report.photo == photo) {
            continue;
        }
        check(cancel)?;
        let slots: Vec<&ImageSlot> = page.images.iter().filter(|slot| slot.photo == photo).collect();
        let picture = pictures(photo, longest_side(&slots, scale));
        check(cancel)?;
        let mut report = PhotoReport {
            photo,
            preview_only: false,
            low_dpi: false,
            failed: None,
        };
        match picture {
            Ok(picture) => {
                let full = (
                    u32::try_from(picture.original_width).unwrap_or(0),
                    u32::try_from(picture.original_height).unwrap_or(0),
                );
                report.preview_only = picture.preview_only;
                report.low_dpi = slots.iter().any(|slot| effective_dpi(slot, full.0, full.1) < LOW_DPI);
                for slot in slots {
                    draw_photo(&mut pixels, &picture.pixels, slot, scale)?;
                }
            }
            Err(ReducedPictureError::Canceled) => return Err(ComposeError::Canceled),
            Err(failure) => report.failed = Some(failure),
        }
        photos.push(report);
    }

    draw_texts(&mut pixels, &page.texts, texts, scale, dpi, cancel)?;
    for line in &page.lines {
        draw_line(&mut pixels, line, scale)?;
    }
    check(cancel)?;
    Ok(ComposedPage { pixels, photos })
}
