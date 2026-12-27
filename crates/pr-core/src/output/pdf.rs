//! Rust-only (no C# counterpart): the PDF file of a photo book.
//!
//! One page holds one JPEG, stored as it is (`DCTDecode`) and drawn over the whole page. Text on a page is therefore
//! part of the picture and cannot be selected: that is the documented limit. Pages are written as they come, so the
//! book is never held in memory. The file carries no date and no path.

use std::fmt::{self, Write as _};
use std::io::{self, Write};

use crate::edit::srgb_icc::srgb_icc;

/// Largest file written: just under 2 GiB, so that every offset fits a signed 32-bit reader.
pub const MAX_BYTES: u64 = i32::MAX as u64;
const POINTS_PER_MM: f64 = 72.0 / 25.4;
/// Page sides PDF readers accept, in points (PDF 1.7, annex C).
const POINTS_RANGE: std::ops::RangeInclusive<f64> = 3.0..=14_400.0;
// Object numbers of the parts every file has.
const CATALOG: usize = 1;
const PAGES: usize = 2;
const INFO: usize = 3;
const ICC: usize = 4;

#[derive(Debug)]
pub enum PdfError {
    /// The page would take the file past its size limit; nothing of it was written.
    TooLarge,
    /// A page size or picture that cannot be written, a book without pages, or a writer whose earlier write failed.
    Invalid(&'static str),
    Io(io::Error),
}

impl fmt::Display for PdfError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::TooLarge => f.write_str("the PDF file would be too large"),
            Self::Invalid(why) => f.write_str(why),
            Self::Io(error) => error.fmt(f),
        }
    }
}

impl std::error::Error for PdfError {}

impl From<io::Error> for PdfError {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

/// Writes one PDF file: [`PdfWriter::begin`], then [`PdfWriter::page`] for each page, then [`PdfWriter::finish`].
/// After [`PdfError::Io`] the file is broken and the caller removes it.
pub struct PdfWriter<'a> {
    out: &'a mut dyn Write,
    limit: u64,
    written: u64,
    /// Where each object starts; object `n` is at index `n - 1`.
    offsets: Vec<u64>,
    pages: Vec<usize>,
    failed: bool,
}

impl fmt::Debug for PdfWriter<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PdfWriter")
            .field("written", &self.written)
            .field("pages", &self.pages.len())
            .finish_non_exhaustive()
    }
}

impl<'a> PdfWriter<'a> {
    pub fn begin(out: &'a mut dyn Write, title: &str) -> Result<Self, PdfError> {
        Self::begin_with_limit(out, title, MAX_BYTES)
    }

    /// [`PdfWriter::begin`] with a smaller size limit than [`MAX_BYTES`].
    pub fn begin_with_limit(out: &'a mut dyn Write, title: &str, limit: u64) -> Result<Self, PdfError> {
        let header: &[u8] = b"%PDF-1.7\n%\xE2\xE3\xCF\xD3\n";
        let catalog = format!("{CATALOG} 0 obj\n<< /Type /Catalog /Pages {PAGES} 0 R >>\nendobj\n");
        let mut hex = String::from("FEFF");
        for unit in title.encode_utf16() {
            // Writing to a String cannot fail.
            let _ = write!(hex, "{unit:04X}");
        }
        let info = format!("{INFO} 0 obj\n<< /Title <{hex}> /Producer (PhotoReview) >>\nendobj\n");
        let profile = srgb_icc();
        let icc_head = format!(
            "{ICC} 0 obj\n<< /N 3 /Alternate /DeviceRGB /Length {} >>\nstream\n",
            profile.len()
        );
        let icc_tail: &[u8] = b"\nendstream\nendobj\n";

        let catalog_at = header.len() as u64;
        let info_at = catalog_at + catalog.len() as u64;
        let icc_at = info_at + info.len() as u64;
        let end = icc_at + (icc_head.len() + profile.len() + icc_tail.len()) as u64;
        let limit = limit.min(MAX_BYTES);
        if end + tail_reserve(0, ICC) > limit {
            return Err(PdfError::TooLarge);
        }
        let mut writer = Self {
            out,
            limit,
            written: 0,
            offsets: vec![catalog_at, 0, info_at, icc_at],
            pages: Vec::new(),
            failed: false,
        };
        writer.emit(header)?;
        writer.emit(catalog.as_bytes())?;
        writer.emit(info.as_bytes())?;
        writer.emit(icc_head.as_bytes())?;
        writer.emit(&profile)?;
        writer.emit(icc_tail)?;
        Ok(writer)
    }

    /// Adds a page of `width_mm` x `height_mm` filled with `jpeg`, a three-channel sRGB JPEG of
    /// `px_width` x `px_height` pixels.
    pub fn page(
        &mut self,
        width_mm: f64,
        height_mm: f64,
        jpeg: &[u8],
        px_width: u32,
        px_height: u32,
    ) -> Result<(), PdfError> {
        self.check_usable()?;
        let width = width_mm * POINTS_PER_MM;
        let height = height_mm * POINTS_PER_MM;
        if !POINTS_RANGE.contains(&width) || !POINTS_RANGE.contains(&height) {
            return Err(PdfError::Invalid("the page size is out of range"));
        }
        if px_width == 0 || px_height == 0 || !jpeg.starts_with(&[0xFF, 0xD8]) {
            return Err(PdfError::Invalid("the page picture is not a JPEG"));
        }
        let page = self.offsets.len() + 1;
        let content = page + 1;
        let image = page + 2;
        let page_object = format!(
            "{page} 0 obj\n<< /Type /Page /Parent {PAGES} 0 R /MediaBox [0 0 {width:.4} {height:.4}] \
             /Resources << /XObject << /Im0 {image} 0 R >> >> /Contents {content} 0 R >>\nendobj\n"
        );
        let drawing = format!("q {width:.4} 0 0 {height:.4} 0 0 cm /Im0 Do Q");
        let content_object = format!(
            "{content} 0 obj\n<< /Length {} >>\nstream\n{drawing}\nendstream\nendobj\n",
            drawing.len()
        );
        let image_head = format!(
            "{image} 0 obj\n<< /Type /XObject /Subtype /Image /Width {px_width} /Height {px_height} \
             /ColorSpace [/ICCBased {ICC} 0 R] /BitsPerComponent 8 /Filter /DCTDecode /Length {} >>\nstream\n",
            jpeg.len()
        );
        let image_tail: &[u8] = b"\nendstream\nendobj\n";

        let content_at = self.written + page_object.len() as u64;
        let image_at = content_at + content_object.len() as u64;
        let end = image_at + (image_head.len() + jpeg.len() + image_tail.len()) as u64;
        if end + tail_reserve(self.pages.len() + 1, image) > self.limit {
            return Err(PdfError::TooLarge);
        }
        self.offsets.extend([self.written, content_at, image_at]);
        self.pages.push(page);
        self.emit(page_object.as_bytes())?;
        self.emit(content_object.as_bytes())?;
        self.emit(image_head.as_bytes())?;
        self.emit(jpeg)?;
        self.emit(image_tail)
    }

    /// Writes the page tree, the cross-reference table and the trailer, and flushes.
    pub fn finish(mut self) -> Result<(), PdfError> {
        self.check_usable()?;
        if self.pages.is_empty() {
            return Err(PdfError::Invalid("a PDF file needs a page"));
        }
        let mut kids = String::new();
        for page in &self.pages {
            // Writing to a String cannot fail.
            let _ = write!(kids, "{page} 0 R ");
        }
        let tree = format!(
            "{PAGES} 0 obj\n<< /Type /Pages /Count {} /Kids [ {kids}] >>\nendobj\n",
            self.pages.len()
        );
        self.offsets[PAGES - 1] = self.written;
        self.emit(tree.as_bytes())?;

        let table_at = self.written;
        let size = self.offsets.len() + 1;
        // Every entry is 20 bytes, as the format demands.
        let mut table = format!("xref\n0 {size}\n0000000000 65535 f \n");
        for offset in &self.offsets {
            let _ = writeln!(table, "{offset:010} 00000 n ");
        }
        let _ = write!(
            table,
            "trailer\n<< /Size {size} /Root {CATALOG} 0 R /Info {INFO} 0 R >>\nstartxref\n{table_at}\n%%EOF\n"
        );
        self.emit(table.as_bytes())?;
        self.out.flush()?;
        Ok(())
    }

    fn check_usable(&self) -> Result<(), PdfError> {
        if self.failed {
            return Err(PdfError::Invalid("an earlier write of the PDF file failed"));
        }
        Ok(())
    }

    fn emit(&mut self, bytes: &[u8]) -> Result<(), PdfError> {
        if let Err(error) = self.out.write_all(bytes) {
            self.failed = true;
            return Err(error.into());
        }
        self.written += bytes.len() as u64;
        Ok(())
    }
}

/// Room kept for what [`PdfWriter::finish`] adds: page tree, cross-reference table and trailer (rounded up).
fn tail_reserve(pages: usize, objects: usize) -> u64 {
    512 + 16 * pages as u64 + 20 * (objects as u64 + 1)
}
