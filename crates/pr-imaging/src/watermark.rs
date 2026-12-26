//! Rust-only, no C# counterpart (`docs/LIGHTROOM-PLAN.md`, E5): where the watermark of an export goes and how its
//! overlay is drawn over the picture. Pure: the overlay itself comes from a [`WatermarkRaster`].
//!
//! Every length is a share of the shorter side of the picture, so that a watermark looks the same on a landscape and a
//! portrait photo of one size.

use pr_core::edit::export_settings::{Watermark, WatermarkAnchor};

use crate::develop::raw_base::RgbU16;
use crate::pixels::{PixelBuffer, PixelBufferError};

/// Makes the overlay of a watermark: premultiplied BGRA ([`crate::pixels::PixelLayout::Pbgra32`]).
pub trait WatermarkRaster: Send + Sync {
    /// The overlay of `mark` for a picture of `width` x `height`. It may read a file: call it on a worker only. `Err`:
    /// why nothing can be drawn.
    fn raster(&self, mark: &Watermark, width: i32, height: i32) -> Result<PixelBuffer, String>;
}

/// `value * multiplier / divisor`, rounded half up, of numbers that are not negative.
fn scaled(value: i32, multiplier: i32, divisor: i32) -> i32 {
    let divisor = i64::from(divisor.max(1));
    let product = i64::from(value.max(0)).saturating_mul(i64::from(multiplier.max(0)));
    i32::try_from(product.saturating_add(divisor / 2) / divisor).unwrap_or(i32::MAX)
}

/// The margin of `percent` in pixels; 0 when it would leave no room between the margins.
pub fn margin_pixels(width: i32, height: i32, percent: i32) -> i32 {
    let side = width.min(height);
    let margin = scaled(side, percent, 100);
    if margin.saturating_mul(2) < side { margin } else { 0 }
}

/// The height of the letters of a text of `percent`, in pixels; a smaller text could not be read.
pub fn text_em(width: i32, height: i32, percent: i32) -> f32 {
    (width.min(height) as f32 * percent as f32 / 100.0).max(6.0)
}

/// The size of a `source` picture as a watermark: `percent` of the shorter side wide, in its own shape, made smaller
/// until it fits between the margins; at least 1 x 1.
pub fn picture_size(width: i32, height: i32, percent: i32, margin_percent: i32, source: (i32, i32)) -> (i32, i32) {
    let margin = margin_pixels(width, height, margin_percent);
    let room = (
        width.saturating_sub(margin.saturating_mul(2)).max(1),
        height.saturating_sub(margin.saturating_mul(2)).max(1),
    );
    let (source_width, source_height) = (source.0.max(1), source.1.max(1));
    let mut wide = scaled(width.min(height), percent, 100).max(1);
    let mut high = scaled(wide, source_height, source_width).max(1);
    if wide > room.0 || high > room.1 {
        let width_binds = i64::from(room.0) * i64::from(source_height) <= i64::from(room.1) * i64::from(source_width);
        if width_binds {
            wide = room.0;
            high = scaled(room.0, source_height, source_width);
        } else {
            high = room.1;
            wide = scaled(room.1, source_width, source_height);
        }
    }
    (wide.clamp(1, room.0), high.clamp(1, room.1))
}

/// The top left corner of an `overlay` on a `picture`, both (width, height); negative when the overlay is larger.
pub fn origin(anchor: WatermarkAnchor, picture: (i32, i32), overlay: (i32, i32), margin: i32) -> (i32, i32) {
    use WatermarkAnchor as A;
    let near = margin;
    let middle = |span: i32, size: i32| span.saturating_sub(size) / 2;
    let far = |span: i32, size: i32| span.saturating_sub(size).saturating_sub(margin);
    let x = match anchor {
        A::TopLeft | A::MiddleLeft | A::BottomLeft => near,
        A::TopCenter | A::Center | A::BottomCenter => middle(picture.0, overlay.0),
        A::TopRight | A::MiddleRight | A::BottomRight => far(picture.0, overlay.0),
    };
    let y = match anchor {
        A::TopLeft | A::TopCenter | A::TopRight => near,
        A::MiddleLeft | A::Center | A::MiddleRight => middle(picture.1, overlay.1),
        A::BottomLeft | A::BottomCenter | A::BottomRight => far(picture.1, overlay.1),
    };
    (x, y)
}

/// The columns or rows of an overlay of `size` at `at` that lie on a picture of `room`, in `i64` so that no offset
/// overflows.
fn on_picture(at: i32, size: i32, room: i32) -> (i64, i64) {
    let from = (-i64::from(at)).max(0);
    let to = (i64::from(room) - i64::from(at)).min(i64::from(size));
    (from, to.max(from))
}

/// Draws the premultiplied `overlay` with its top left corner at (`x`, `y`) at `opacity` percent, clipped to the
/// picture. The fourth byte of the picture stays. The picture gets a new id.
pub fn composite(
    picture: &mut PixelBuffer,
    overlay: &PixelBuffer,
    x: i32,
    y: i32,
    opacity: i32,
) -> Result<(), PixelBufferError> {
    let opacity = u32::try_from(opacity.clamp(0, 100)).unwrap_or(0);
    let faded = |value: u8| (u32::from(value) * opacity + 50) / 100;
    picture.renew_id();
    let (left, right) = on_picture(x, overlay.width(), picture.width());
    let (top, bottom) = on_picture(y, overlay.height(), picture.height());
    if left == right {
        return Ok(());
    }
    // All within the overlay and, moved by the offset, within the picture: neither negative nor above `i32::MAX / 4`.
    let bytes = |column: i64| usize::try_from(column).unwrap_or(0) * 4;
    let columns = bytes(left)..bytes(right);
    let targets = bytes(left + i64::from(x))..bytes(right + i64::from(x));
    for row in top..bottom {
        let from = overlay.get_row(i32::try_from(row).unwrap_or(i32::MAX))?;
        let to = picture.get_row_mut(i32::try_from(row + i64::from(y)).unwrap_or(i32::MAX))?;
        let (Some(from), Some(to)) = (from.get(columns.clone()), to.get_mut(targets.clone())) else {
            continue;
        };
        for (source, target) in from.chunks_exact(4).zip(to.chunks_exact_mut(4)) {
            let through = 255 - faded(source[3]).min(255);
            for (channel, &value) in target.iter_mut().zip(source).take(3) {
                let mixed = faded(value) + (u32::from(*channel) * through + 127) / 255;
                *channel = u8::try_from(mixed).unwrap_or(u8::MAX);
            }
        }
    }
    Ok(())
}

/// [`composite`] of the overlay of `mark` at its anchor.
pub fn stamp(picture: &mut PixelBuffer, overlay: &PixelBuffer, mark: &Watermark) -> Result<(), PixelBufferError> {
    let size = (picture.width(), picture.height());
    let margin = margin_pixels(size.0, size.1, mark.margin);
    let (x, y) = origin(mark.anchor, size, (overlay.width(), overlay.height()), margin);
    composite(picture, overlay, x, y, mark.opacity)
}

/// [`stamp`] on a picture of 16 bits a channel: the same formula with every value of the overlay times 257.
pub fn stamp16(picture: &mut RgbU16, overlay: &PixelBuffer, mark: &Watermark) -> Result<(), PixelBufferError> {
    let size = (picture.width(), picture.height());
    let margin = margin_pixels(size.0, size.1, mark.margin);
    let (x, y) = origin(mark.anchor, size, (overlay.width(), overlay.height()), margin);
    let opacity = u64::try_from(mark.opacity.clamp(0, 100)).unwrap_or(0);
    let faded = |value: u8| (u64::from(value) * 257 * opacity + 50) / 100;
    let (left, right) = on_picture(x, overlay.width(), size.0);
    let (top, bottom) = on_picture(y, overlay.height(), size.1);
    if left == right {
        return Ok(());
    }
    // As in `composite`: all within the overlay and, moved by the offset, within the picture.
    let at = |value: i64| usize::try_from(value).unwrap_or(0);
    let columns = at(left) * 4..at(right) * 4;
    let targets = at(left + i64::from(x)) * 3..at(right + i64::from(x)) * 3;
    let line = at(i64::from(size.0)) * 3;
    for row in top..bottom {
        let from = overlay.get_row(i32::try_from(row).unwrap_or(i32::MAX))?;
        let start = at(row + i64::from(y)) * line;
        let to = picture.data_mut().get_mut(start + targets.start..start + targets.end);
        let (Some(from), Some(to)) = (from.get(columns.clone()), to) else {
            continue;
        };
        for (source, target) in from.chunks_exact(4).zip(to.chunks_exact_mut(3)) {
            let through = 65_535 - faded(source[3]).min(65_535);
            // The overlay is BGRA, the picture red, green, blue.
            for (channel, &value) in target.iter_mut().zip(source[..3].iter().rev()) {
                let mixed = faded(value) + (u64::from(*channel) * through + 32_767) / 65_535;
                *channel = u16::try_from(mixed).unwrap_or(u16::MAX);
            }
        }
    }
    Ok(())
}
