//! Rust-only hardening (SECURITY-REVIEW-2026-12-03 media-1), no C# source: the memory a progressive or multi-scan JPEG
//! needs for its full-size DCT coefficient buffers, whatever the scale of the output. The C# guards only count the
//! output bitmap. Used by the TurboJPEG decoder and by the WIC decoder (measured: WIC keeps these buffers too, also for
//! a scaled decode). PARITY: X-sec-turbojpeg-coefficient-admission, X-sec-wic-coefficient-admission.
//!
//! Pure and safe: a marker walk over any `Read + Seek` that reads only the headers in front of the first scan (segment
//! payloads other than the frame header are skipped by seeking). A slice already in memory is walked to its end
//! ([`scan_jpeg_slice`]); a source that still has to be read is walked for at most [`HEADER_SCAN_LIMIT`] bytes
//! ([`scan_jpeg_source`]), and a walk that ends there assumes the worst case instead of "no frame".

use std::io::{self, BufReader, Cursor, Read, Seek};

use crate::memory_headroom::{GUARD_THRESHOLD_BYTES, MemoryInfoSource, OUTPUT_PEAK_FACTOR, has_headroom};

/// Most of a source that is not in memory the walk goes through while looking for the first scan header (64 MiB).
pub const HEADER_SCAN_LIMIT: u64 = 64 * 1024 * 1024;

/// Read buffer of the walk.
const WALK_BUFFER_SIZE: usize = 4096;

/// Bytes of one 8x8 block of DCT coefficients (64 coefficients of 2 bytes).
const COEFFICIENT_BLOCK_BYTES: i64 = 128;

/// What the estimate needs from the frame and first scan headers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FrameLayout {
    progressive: bool,
    /// `(h, v)` sampling factors, one per component.
    sampling: Vec<(i64, i64)>,
    /// Component count of the first scan header, `None` when none was reached.
    scan_components: Option<usize>,
}

impl FrameLayout {
    /// Estimate of the full-size coefficient buffers for a frame of `width` x `height`. `0` for a single-scan JPEG (a
    /// sequential frame whose first scan carries every component). Saturating, never panics.
    pub fn coefficient_bytes(&self, width: i32, height: i32) -> i64 {
        let multi_scan = self.progressive || self.scan_components.is_some_and(|count| count < self.sampling.len());
        if !multi_scan {
            return 0;
        }
        let max_h = self.sampling.iter().map(|&(h, _)| h).max().unwrap_or(1);
        let max_v = self.sampling.iter().map(|&(_, v)| v).max().unwrap_or(1);
        // Blocks along one axis of a component: its subsampled size, padded to a whole number of MCUs.
        let blocks = |size: i32, factor: i64, max: i64| -> i64 {
            let samples = (i64::from(size.max(0)) * factor + max - 1) / max;
            let blocks = (samples + 7) / 8;
            (blocks + factor - 1) / factor * factor
        };
        self.sampling.iter().fold(0i64, |total, &(h, v)| {
            let bytes = blocks(width, h, max_h)
                .saturating_mul(blocks(height, v, max_v))
                .saturating_mul(COEFFICIENT_BLOCK_BYTES);
            total.saturating_add(bytes)
        })
    }
}

/// How a header walk ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HeaderScan {
    /// Not a JPEG, or its data ends (or reaches `EOI`) without a usable frame header.
    NoFrame,
    /// The frame header, with the first scan header when the data holds one.
    Frame(FrameLayout),
    /// [`HEADER_SCAN_LIMIT`] was reached before the first scan header: the layout to assume. A frame header already
    /// seen keeps its components and counts as multi-scan; without one it is a progressive 4:4:4 frame.
    LimitReached(FrameLayout),
}

impl HeaderScan {
    /// [`FrameLayout::coefficient_bytes`] of the found or assumed layout; `0` for [`HeaderScan::NoFrame`].
    pub fn coefficient_bytes(&self, width: i32, height: i32) -> i64 {
        match self {
            Self::NoFrame => 0,
            Self::Frame(layout) | Self::LimitReached(layout) => layout.coefficient_bytes(width, height),
        }
    }
}

/// The layout assumed for a walk that reached its limit, from the frame header seen so far (if any).
fn assumed_layout(seen: Option<FrameLayout>) -> FrameLayout {
    let sampling = seen.map_or_else(|| vec![(1, 1); 3], |frame| frame.sampling);
    FrameLayout {
        progressive: true,
        sampling,
        scan_components: None,
    }
}

/// [`HeaderScan::coefficient_bytes`] of an in-memory JPEG, walked to its end; `0` when no frame header is found.
pub fn coefficient_buffer_bytes(jpeg: &[u8], width: i32, height: i32) -> i64 {
    scan_jpeg_slice(jpeg).coefficient_bytes(width, height)
}

/// Admission of a decode that holds `coefficient_bytes` (> 0) next to an output of `buffer_length` bytes: both together
/// below [`GUARD_THRESHOLD_BYTES`] fit without reading `memory_info`; else ONE read and
/// `has_headroom(coefficients + OUTPUT_PEAK_FACTOR x buffer_length, total, load)`.
pub fn coefficients_have_headroom(
    buffer_length: i64,
    coefficient_bytes: i64,
    memory_info: &dyn MemoryInfoSource,
) -> bool {
    if coefficient_bytes.saturating_add(buffer_length) < GUARD_THRESHOLD_BYTES {
        return true;
    }
    let peak = coefficient_bytes.saturating_add(buffer_length.saturating_mul(OUTPUT_PEAK_FACTOR));
    let info = memory_info.read();
    has_headroom(peak, info.total_available, info.load)
}

/// The headers of a JPEG already in memory, walked without a limit (there is nothing left to read). Never
/// [`HeaderScan::LimitReached`].
pub fn scan_jpeg_slice(jpeg: &[u8]) -> HeaderScan {
    scan(Cursor::new(jpeg), u64::MAX)
}

/// The headers of the JPEG that `source` holds from its current position, walked for at most [`HEADER_SCAN_LIMIT`]
/// bytes (skipped segments included). Read errors end the walk like the end of the data (the decoder meets them
/// itself).
pub fn scan_jpeg_source<R: Read + Seek>(source: R) -> HeaderScan {
    scan(source, HEADER_SCAN_LIMIT)
}

fn scan<R: Read + Seek>(source: R, limit: u64) -> HeaderScan {
    let mut walk = Walk {
        reader: BufReader::with_capacity(WALK_BUFFER_SIZE, source),
        walked: 0,
        limit,
        limit_reached: false,
    };
    let mut frame: Option<FrameLayout> = None;
    let complete = walk_headers(&mut walk, &mut frame);
    // Checked first: whatever the walk could not read past the limit is unknown, not absent.
    if walk.limit_reached {
        HeaderScan::LimitReached(assumed_layout(frame))
    } else if complete.is_some() {
        frame.map_or(HeaderScan::NoFrame, HeaderScan::Frame)
    } else {
        HeaderScan::NoFrame
    }
}

/// Fills `frame` with the frame and first scan headers. `None` when it is not a JPEG or the frame header is truncated.
///
/// Markers are found the way libjpeg's marker reader finds them: bytes that are no marker are skipped, so neither they
/// nor a segment with a length below 2 can hide the frame from the estimate. The walk stops at the first scan header,
/// at `EOI`, at the end of the data or at the walk's limit.
fn walk_headers<R: Read + Seek>(walk: &mut Walk<R>, frame: &mut Option<FrameLayout>) -> Option<()> {
    if walk.byte().ok()? != 0xFF || walk.byte().ok()? != 0xD8 {
        return None;
    }
    loop {
        let Ok(marker) = walk.next_marker() else {
            return Some(());
        };
        if marker == 0x01 || (0xD0..=0xD8).contains(&marker) {
            continue;
        }
        if marker == 0xD9 {
            return Some(());
        }
        let Ok(length) = walk.be16() else {
            return Some(());
        };
        let payload_length = length.saturating_sub(2);
        if marker == 0xDA {
            let layout = frame.as_mut()?;
            layout.scan_components = walk.byte().ok().map(usize::from);
            return Some(());
        }
        // SOF0..SOF15 without DHT (C4), JPG (C8) and DAC (CC).
        if frame.is_none() && (0xC0..=0xCF).contains(&marker) && !matches!(marker, 0xC4 | 0xC8 | 0xCC) {
            let payload = walk.bytes(payload_length).ok()?;
            let components = usize::from(*payload.get(5)?);
            let sampling = (0..components)
                .map(|index| {
                    let factors = *payload.get(7 + 3 * index)?;
                    Some((i64::from(factors >> 4).clamp(1, 4), i64::from(factors & 15).clamp(1, 4)))
                })
                .collect::<Option<Vec<_>>>()?;
            *frame = Some(FrameLayout {
                progressive: matches!(marker, 0xC2 | 0xC6 | 0xCA | 0xCE),
                sampling,
                scan_components: None,
            });
        } else if walk.skip(payload_length).is_err() {
            return Some(());
        }
    }
}

struct Walk<R: Read> {
    reader: BufReader<R>,
    /// Bytes passed so far, skipped segments included.
    walked: u64,
    /// Most bytes the walk may pass.
    limit: u64,
    /// Set once the walk needed a byte beyond `limit`.
    limit_reached: bool,
}

impl<R: Read + Seek> Walk<R> {
    fn advance(&mut self, count: usize) -> io::Result<()> {
        self.walked = self.walked.saturating_add(count as u64);
        if self.walked > self.limit {
            self.limit_reached = true;
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        Ok(())
    }

    fn byte(&mut self) -> io::Result<u8> {
        self.advance(1)?;
        let mut one = [0u8];
        self.reader.read_exact(&mut one)?;
        Ok(one[0])
    }

    fn be16(&mut self) -> io::Result<usize> {
        let high = self.byte()?;
        let low = self.byte()?;
        Ok(usize::from(u16::from_be_bytes([high, low])))
    }

    fn bytes(&mut self, count: usize) -> io::Result<Vec<u8>> {
        self.advance(count)?;
        let mut out = vec![0u8; count];
        self.reader.read_exact(&mut out)?;
        Ok(out)
    }

    fn skip(&mut self, count: usize) -> io::Result<()> {
        self.advance(count)?;
        // A segment length is a u16, so the cast cannot truncate.
        self.reader.seek_relative(count as i64)
    }

    /// The code of the next marker: skips non-`FF` bytes, `FF` fill bytes and stuffed `FF 00` pairs.
    fn next_marker(&mut self) -> io::Result<u8> {
        loop {
            while self.byte()? != 0xFF {}
            let mut code = self.byte()?;
            while code == 0xFF {
                code = self.byte()?;
            }
            if code != 0 {
                return Ok(code);
            }
        }
    }
}
