//! Rust-only (no C# counterpart): the thumbnail of a video file, as the shell draws it for Explorer. Nothing is decoded
//! by this program; the calls run on the [`ShellWorkers`], so never on the UI thread.

use std::sync::Arc;

use pr_app::video::{VideoFailure, VideoFrame, VideoThumbnailSource};
use windows::Win32::Foundation::SIZE;
use windows::Win32::Graphics::Gdi::{
    BI_RGB, BITMAP, BITMAPINFO, BITMAPINFOHEADER, CreateCompatibleDC, DIB_RGB_COLORS, DeleteDC, DeleteObject,
    GetDIBits, GetObjectW, HBITMAP, HGDIOBJ,
};
use windows::Win32::UI::Shell::{
    IShellItemImageFactory, SHCreateItemFromParsingName, SIIGBF_BIGGERSIZEOK, SIIGBF_THUMBNAILONLY,
};
use windows::core::PCWSTR;

use super::info::{ShellWorkers, askable, shell_path};

/// The largest side asked for, and four times it the largest a handler's bitmap may have.
const MAX_ASKED_SIDE: u32 = 4096;

/// A GDI bitmap this module owns.
struct OwnedBitmap(HBITMAP);

impl Drop for OwnedBitmap {
    fn drop(&mut self) {
        // SAFETY: the handle is owned by this value, selected into no DC, and not used after this.
        let _ = unsafe { DeleteObject(HGDIOBJ(self.0.0)) };
    }
}

/// The pixels of `bitmap` as opaque top-down BGRA.
fn bitmap_pixels(bitmap: &OwnedBitmap) -> Option<(u32, u32, Vec<u8>)> {
    let mut shape = BITMAP::default();
    let size = i32::try_from(size_of::<BITMAP>()).ok()?;
    // SAFETY: the bitmap is live and `shape` is writable for exactly `size` bytes.
    let got = unsafe { GetObjectW(HGDIOBJ(bitmap.0.0), size, Some(std::ptr::from_mut(&mut shape).cast())) };
    if got == 0 {
        return None;
    }
    let limit = MAX_ASKED_SIDE * 4;
    let side = |value: u32| (1..=limit).contains(&value).then_some(value);
    let width = side(u32::try_from(shape.bmWidth).ok()?)?;
    let height = side(shape.bmHeight.unsigned_abs())?;
    let mut pixels = vec![0u8; usize::try_from(u64::from(width) * u64::from(height) * 4).ok()?];
    let mut layout = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: u32::try_from(size_of::<BITMAPINFOHEADER>()).ok()?,
            biWidth: i32::try_from(width).ok()?,
            // Negative: rows top down.
            biHeight: -i32::try_from(height).ok()?,
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        ..Default::default()
    };
    // SAFETY: a memory DC of the screen; deleted below.
    let dc = unsafe { CreateCompatibleDC(None) };
    if dc.is_invalid() {
        return None;
    }
    // SAFETY: the bitmap is selected into no DC, `layout` describes a top-down 32-bit buffer and `pixels` holds
    // width * height * 4 bytes, which is what `height` lines of it take.
    let lines = unsafe {
        GetDIBits(
            dc,
            bitmap.0,
            0,
            height,
            Some(pixels.as_mut_ptr().cast()),
            &mut layout,
            DIB_RGB_COLORS,
        )
    };
    // SAFETY: the DC was created above and nothing was selected into it.
    let _ = unsafe { DeleteDC(dc) };
    if u32::try_from(lines).ok()? != height {
        return None;
    }
    for pixel in pixels.chunks_exact_mut(4) {
        pixel[3] = 255;
    }
    Some((width, height, pixels))
}

/// The size of a picture of `width` x `height` with neither side longer than `max_side` (both at least 1).
fn fitted(width: u32, height: u32, max_side: u32) -> (u32, u32) {
    let longer = width.max(height);
    if longer <= max_side {
        return (width, height);
    }
    let scaled = |side: u32| {
        let value = u64::from(side) * u64::from(max_side) / u64::from(longer);
        u32::try_from(value).unwrap_or(max_side).max(1)
    };
    (scaled(width), scaled(height))
}

/// `pixels` (BGRA, `width` x `height`, no padding) averaged down to `to`, which is no larger on either side.
fn shrunk(pixels: &[u8], (width, height): (u32, u32), to: (u32, u32)) -> Vec<u8> {
    let span = |index: u32, from: u32, into: u32| {
        let at = |i: u32| (u64::from(i) * u64::from(from) / u64::from(into)) as usize;
        let start = at(index);
        start..at(index + 1).max(start + 1)
    };
    let mut out = Vec::with_capacity(to.0 as usize * to.1 as usize * 4);
    for y in 0..to.1 {
        for x in 0..to.0 {
            let mut sum = [0u64; 4];
            let mut count = 0u64;
            for row in span(y, height, to.1) {
                for column in span(x, width, to.0) {
                    let at = (row * width as usize + column) * 4;
                    for (total, byte) in sum.iter_mut().zip(&pixels[at..at + 4]) {
                        *total += u64::from(*byte);
                    }
                    count += 1;
                }
            }
            // An average of bytes fits a byte.
            out.extend(sum.map(|total| (total / count) as u8));
        }
    }
    out
}

fn read_thumbnail(path: &str, max_side: u32) -> Result<VideoFrame, VideoFailure> {
    let wide = shell_path(path);
    // SAFETY: `wide` is NUL-terminated and outlives the call; no bind context is passed.
    let item: IShellItemImageFactory =
        unsafe { SHCreateItemFromParsingName(PCWSTR(wide.as_ptr()), None) }.map_err(|_| VideoFailure::Unsupported)?;
    let asked = i32::try_from(max_side.min(MAX_ASKED_SIDE)).map_err(|_| VideoFailure::Unsupported)?;
    let size = SIZE { cx: asked, cy: asked };
    // Thumbnail only: a file without one must not come back as its file-type icon.
    // SAFETY: a live shell item of this thread; the bitmap returned is the caller's to delete.
    let bitmap = unsafe { item.GetImage(size, SIIGBF_THUMBNAILONLY | SIIGBF_BIGGERSIZEOK) }
        .map(OwnedBitmap)
        .map_err(|_| VideoFailure::Unsupported)?;
    let (width, height, mut pixels) = bitmap_pixels(&bitmap).ok_or(VideoFailure::Unsupported)?;
    let to = fitted(width, height, max_side);
    if to != (width, height) {
        pixels = shrunk(&pixels, (width, height), to);
    }
    Ok(VideoFrame {
        pixels: Arc::new(pixels),
        width: to.0,
        height: to.1,
        generation: 0,
    })
}

/// [`VideoThumbnailSource`] over the shell's thumbnail handlers.
#[derive(Debug)]
pub struct ShellVideoThumbnails {
    workers: Arc<ShellWorkers>,
}

impl ShellVideoThumbnails {
    pub fn new(workers: Arc<ShellWorkers>) -> Self {
        Self { workers }
    }
}

impl VideoThumbnailSource for ShellVideoThumbnails {
    /// [`VideoFailure::Unsupported`] when Windows has no thumbnail: the caller draws a placeholder. A file that is
    /// missing, cloud-only or not answered in time is [`VideoFailure::Io`].
    fn thumbnail(&self, path: &str, max_side: u32) -> Result<VideoFrame, VideoFailure> {
        if max_side == 0 {
            return Err(VideoFailure::Unsupported);
        }
        let owned = path.to_owned();
        self.workers
            .run(path, move || {
                if !askable(&owned) {
                    return Err(VideoFailure::Io);
                }
                read_thumbnail(&owned, max_side)
            })
            .unwrap_or(Err(VideoFailure::Io))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_picture_is_fitted_by_its_longer_side() {
        assert_eq!(fitted(1920, 1080, 256), (256, 144));
        assert_eq!(fitted(1080, 1920, 256), (144, 256));
        assert_eq!(fitted(100, 50, 256), (100, 50));
        assert_eq!(fitted(10_000, 1, 256), (256, 1));
    }

    #[test]
    fn shrinking_averages_each_block() {
        let dark = [10, 20, 30, 255];
        let rows = [
            [dark, dark, [0, 0, 0, 255], [4, 4, 4, 255]],
            [dark, dark, [8, 8, 8, 255], [12, 12, 12, 255]],
        ];
        let pixels: Vec<u8> = rows.iter().flatten().flatten().copied().collect();
        assert_eq!(shrunk(&pixels, (4, 2), (2, 1)), [10, 20, 30, 255, 6, 6, 6, 255]);
    }
}
