//! Rust-only (no C# counterpart): sending pages to a printer.
//!
//! [`GdiPrintTarget`] belongs to a worker thread: it creates its device context in [`PrintTarget::start`] and keeps it,
//! so it is not `Send`; build it on the worker from the [`PrinterChoice`] (which is). A composed page stands for the
//! whole paper, so it is stretched over the physical page and the device clips what lies outside the printable area.
//! The page is sRGB and the printer manages colour (the driver's colour settings are left as they are).
//!
//! The paper's orientation is the one of the dialog's settings: compose for [`DeviceGeometry::paper_mm`]. A page that
//! is wide on tall paper, or the reverse, is refused instead of being printed squeezed.
//!
//! For a printer on a file port ("Microsoft Print to PDF") and no output file, Windows shows its own save prompt from
//! inside [`PrintTarget::start`], on the worker; cancelling it is [`PrintError::Cancelled`].

use std::fmt;
use std::path::{Path, PathBuf};

use pr_imaging::pixels::PixelBuffer;
use windows::Win32::Foundation::ERROR_CANCELLED;
use windows::Win32::Graphics::Gdi::{
    BI_RGB, BITMAPINFO, BITMAPINFOHEADER, CreateDCW, DEVMODEW, DIB_RGB_COLORS, DeleteDC, GDI_ERROR,
    GET_DEVICE_CAPS_INDEX, GetDeviceCaps, HALFTONE, HDC, HORZRES, LOGPIXELSX, LOGPIXELSY, PHYSICALHEIGHT,
    PHYSICALOFFSETX, PHYSICALOFFSETY, PHYSICALWIDTH, SRCCOPY, SetBrushOrgEx, SetStretchBltMode, StretchDIBits, VERTRES,
};
use windows::Win32::Storage::Xps::{AbortDoc, DOCINFOW, EndDoc, EndPage, StartDocW, StartPage};
use windows::core::PCWSTR;

use super::print_dialog::{PrinterChoice, aligned_devmode};

/// Largest block of source bytes handed to the device in one call.
pub const MAX_BAND_BYTES: usize = 16 << 20;

/// Upper bound of a page side in device pixels; anything larger is a broken driver (A0 at 4800 dpi is about 224 000).
pub const MAX_DEVICE_PIXELS: i32 = 1 << 20;

const MM_PER_INCH: f64 = 25.4;

/// Why printing failed. The text is English detail; the caller words the message for the user.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PrintError {
    /// The print dialog of Windows failed.
    Dialog(String),
    /// No device context for this printer: it was removed, renamed or is not reachable.
    PrinterUnavailable(String),
    /// The driver reported sizes or settings that cannot be used.
    BadDevice(String),
    /// The page cannot be sent (disposed, or wider than one band).
    BadPage(&'static str),
    /// A GDI call failed.
    Gdi { call: &'static str, detail: String },
    /// The call does not fit the state of the job (no job started, or it has ended).
    NotOpen,
    /// The file the job would be written to exists already.
    OutputExists(PathBuf),
    /// The user cancelled the prompt of Windows; not a failure to report.
    Cancelled,
}

impl fmt::Display for PrintError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Dialog(detail) => write!(f, "The print dialog failed: {detail}"),
            Self::PrinterUnavailable(name) => write!(f, "The printer \"{name}\" is not available."),
            Self::BadDevice(detail) => write!(f, "The printer driver reported unusable settings: {detail}"),
            Self::BadPage(reason) => write!(f, "The page cannot be printed: {reason}"),
            Self::Gdi { call, detail } => write!(f, "Printing failed in {call}: {detail}"),
            Self::NotOpen => f.write_str("No print job is open."),
            Self::OutputExists(path) => write!(f, "The file exists already: {}", path.display()),
            Self::Cancelled => f.write_str("The print job was cancelled."),
        }
    }
}

impl std::error::Error for PrintError {}

/// Sizes of a printer page in device pixels, as the driver reports them for the chosen orientation.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct DeviceGeometry {
    /// The physical paper.
    pub page_width: i32,
    pub page_height: i32,
    /// From the paper's top left corner to the device origin (the start of the printable area).
    pub offset_x: i32,
    pub offset_y: i32,
    pub printable_width: i32,
    pub printable_height: i32,
    pub dpi_x: i32,
    pub dpi_y: i32,
}

impl DeviceGeometry {
    /// Refuses what a broken driver may report: 0 dpi, a 0 or absurd size, an offset outside the paper.
    pub fn validate(self) -> Result<Self, PrintError> {
        let side = |value: i32| (1..=MAX_DEVICE_PIXELS).contains(&value);
        let ok = side(self.page_width)
            && side(self.page_height)
            && side(self.printable_width)
            && side(self.printable_height)
            && side(self.dpi_x)
            && side(self.dpi_y)
            && (0..self.page_width).contains(&self.offset_x)
            && (0..self.page_height).contains(&self.offset_y);
        if ok {
            Ok(self)
        } else {
            Err(PrintError::BadDevice(format!("{self:?}")))
        }
    }

    /// Width and height of the paper in millimetres.
    pub fn paper_mm(&self) -> (f64, f64) {
        (mm(self.page_width, self.dpi_x), mm(self.page_height, self.dpi_y))
    }

    /// Width and height of the printable area in millimetres.
    pub fn printable_mm(&self) -> (f64, f64) {
        (
            mm(self.printable_width, self.dpi_x),
            mm(self.printable_height, self.dpi_y),
        )
    }

    /// Left and top margin the device cannot print on, in millimetres.
    pub fn offset_mm(&self) -> (f64, f64) {
        (mm(self.offset_x, self.dpi_x), mm(self.offset_y, self.dpi_y))
    }

    /// Whether a page of `width` x `height` pixels is not turned against the paper (a square fits both ways).
    pub fn orientation_matches(&self, width: i32, height: i32) -> bool {
        let turned = (width > height && self.page_width < self.page_height)
            || (width < height && self.page_width > self.page_height);
        !turned
    }

    /// Where the whole paper lies in device coordinates, whose origin is the start of the printable area.
    pub fn page_destination(&self) -> DestRect {
        DestRect {
            x: self.offset_x.saturating_neg(),
            y: self.offset_y.saturating_neg(),
            width: self.page_width,
            height: self.page_height,
        }
    }
}

fn mm(pixels: i32, dpi: i32) -> f64 {
    if dpi <= 0 {
        return 0.0;
    }
    f64::from(pixels) * MM_PER_INCH / f64::from(dpi)
}

/// A rectangle in device coordinates.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DestRect {
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
}

/// Rows `src_y .. src_y + src_rows` of the page and the device rows they go to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Band {
    pub src_y: i32,
    pub src_rows: i32,
    pub dest_y: i32,
    pub dest_height: i32,
}

/// Splits a page of `width` x `height` 32-bit pixels into bands of at most [`MAX_BAND_BYTES`]. Neighbouring bands share
/// their device edge, so the destination has no gap and no overlap.
pub fn bands(width: i32, height: i32, dest: DestRect) -> Result<Vec<Band>, PrintError> {
    let row_bytes = usize::try_from(width)
        .ok()
        .and_then(|w| w.checked_mul(4))
        .filter(|&bytes| bytes > 0)
        .ok_or(PrintError::BadPage("it has no width"))?;
    if height <= 0 {
        return Err(PrintError::BadPage("it has no height"));
    }
    if row_bytes > MAX_BAND_BYTES {
        return Err(PrintError::BadPage("one row is larger than a band"));
    }
    // At most MAX_BAND_BYTES / 4, so it fits.
    let rows = (MAX_BAND_BYTES / row_bytes) as i32;
    let edge = |src_y: i32| {
        // At most `dest.height`, because `src_y <= height`.
        let below = i64::from(src_y) * i64::from(dest.height) / i64::from(height);
        dest.y.saturating_add(below as i32)
    };
    let mut result = Vec::new();
    let mut src_y = 0;
    while src_y < height {
        let src_rows = rows.min(height - src_y);
        let top = edge(src_y);
        result.push(Band {
            src_y,
            src_rows,
            dest_y: top,
            dest_height: edge(src_y + src_rows) - top,
        });
        src_y += src_rows;
    }
    Ok(result)
}

/// A printer job: `start`, one `page` per sheet, `finish`. `abort` (or dropping) cancels what was sent.
pub trait PrintTarget {
    fn start(&mut self, title: &str) -> Result<(), PrintError>;
    fn page(&mut self, page: &PixelBuffer) -> Result<(), PrintError>;
    fn finish(&mut self) -> Result<(), PrintError>;
    fn abort(&mut self);
}

/// The GDI calls of a job, so that tests can run the job against a fake.
pub trait GdiApi: fmt::Debug {
    /// Creates the device context and reads its sizes.
    fn open(&mut self, choice: &PrinterChoice) -> Result<DeviceGeometry, PrintError>;
    fn start_doc(&mut self, title: &str, output: Option<&Path>) -> Result<(), PrintError>;
    fn start_page(&mut self) -> Result<(), PrintError>;
    /// Stretches `pixels` (`band.src_rows` top-down BGRX rows of `width` pixels) over the band's device rows.
    fn draw(&mut self, dest: DestRect, band: Band, width: i32, pixels: &[u8]) -> Result<(), PrintError>;
    fn end_page(&mut self) -> Result<(), PrintError>;
    fn end_doc(&mut self) -> Result<(), PrintError>;
    fn abort_doc(&mut self);
    /// Releases the device context.
    fn close(&mut self);
}

#[derive(Debug, Clone, Copy)]
enum JobState {
    Idle,
    Open(DeviceGeometry),
    Ended,
}

/// One print job on a printer. Any error aborts the job, and nothing is sent after that.
#[derive(Debug)]
pub struct GdiPrintTarget<G: GdiApi = Win32Gdi> {
    choice: PrinterChoice,
    output: Option<PathBuf>,
    device: G,
    state: JobState,
}

impl GdiPrintTarget<Win32Gdi> {
    pub fn new(choice: PrinterChoice) -> Self {
        Self::with_device(choice, Win32Gdi::default())
    }
}

impl<G: GdiApi> GdiPrintTarget<G> {
    pub fn with_device(choice: PrinterChoice, device: G) -> Self {
        Self {
            choice,
            output: None,
            device,
            state: JobState::Idle,
        }
    }

    /// Writes the job to `path` instead of the printer's port (the native test). `start` refuses an existing file.
    #[must_use]
    pub fn with_output_file(mut self, path: &Path) -> Self {
        self.output = Some(path.to_path_buf());
        self
    }

    fn send(&mut self, geometry: DeviceGeometry, page: &PixelBuffer) -> Result<(), PrintError> {
        let pixels = page.bytes().map_err(|_| PrintError::BadPage("it was disposed"))?;
        let width = page.width();
        if !geometry.orientation_matches(width, page.height()) {
            return Err(PrintError::BadPage("its orientation does not match the paper"));
        }
        let dest = geometry.page_destination();
        let plan = bands(width, page.height(), dest)?;
        // Cannot overflow: `bands` accepted the width.
        let stride = width as usize * 4;
        self.device.start_page()?;
        for band in plan {
            // A page far larger than the device leaves bands without a device row.
            if band.dest_height == 0 {
                continue;
            }
            let start = (band.src_y as usize).saturating_mul(stride);
            let end = start.saturating_add((band.src_rows as usize).saturating_mul(stride));
            let rows = pixels
                .get(start..end)
                .ok_or(PrintError::BadPage("its pixels are missing"))?;
            self.device.draw(dest, band, width, rows)?;
        }
        self.device.end_page()
    }
}

impl<G: GdiApi> PrintTarget for GdiPrintTarget<G> {
    fn start(&mut self, title: &str) -> Result<(), PrintError> {
        if !matches!(self.state, JobState::Idle) {
            return Err(PrintError::NotOpen);
        }
        self.state = JobState::Ended;
        if let Some(path) = self.output.as_deref().filter(|path| path.exists()) {
            return Err(PrintError::OutputExists(path.to_path_buf()));
        }
        let geometry = self.device.open(&self.choice)?;
        if let Err(error) = self.device.start_doc(title, self.output.as_deref()) {
            self.device.close();
            return Err(error);
        }
        self.state = JobState::Open(geometry);
        Ok(())
    }

    fn page(&mut self, page: &PixelBuffer) -> Result<(), PrintError> {
        let JobState::Open(geometry) = self.state else {
            return Err(PrintError::NotOpen);
        };
        let result = self.send(geometry, page);
        if result.is_err() {
            self.abort();
        }
        result
    }

    fn finish(&mut self) -> Result<(), PrintError> {
        if !matches!(self.state, JobState::Open(_)) {
            return Err(PrintError::NotOpen);
        }
        if let Err(error) = self.device.end_doc() {
            self.abort();
            return Err(error);
        }
        self.state = JobState::Ended;
        self.device.close();
        Ok(())
    }

    fn abort(&mut self) {
        if matches!(self.state, JobState::Open(_)) {
            self.device.abort_doc();
            self.device.close();
        }
        self.state = JobState::Ended;
    }
}

impl<G: GdiApi> Drop for GdiPrintTarget<G> {
    fn drop(&mut self) {
        self.abort();
    }
}

/// Reads the page sizes of a device or information context.
pub(super) fn device_geometry(hdc: HDC) -> Result<DeviceGeometry, PrintError> {
    let caps = |index: GET_DEVICE_CAPS_INDEX| {
        // SAFETY: `hdc` is a live context owned by the caller; the call only reads a number from it.
        unsafe { GetDeviceCaps(Some(hdc), index) }
    };
    DeviceGeometry {
        page_width: caps(PHYSICALWIDTH),
        page_height: caps(PHYSICALHEIGHT),
        offset_x: caps(PHYSICALOFFSETX),
        offset_y: caps(PHYSICALOFFSETY),
        printable_width: caps(HORZRES),
        printable_height: caps(VERTRES),
        dpi_x: caps(LOGPIXELSX),
        dpi_y: caps(LOGPIXELSY),
    }
    .validate()
}

fn wide(text: &str) -> Vec<u16> {
    text.chars()
        .map(|c| if c == '\0' { ' ' } else { c })
        .collect::<String>()
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect()
}

fn gdi_error(call: &'static str) -> PrintError {
    PrintError::Gdi {
        call,
        detail: windows::core::Error::from_thread().message(),
    }
}

/// The job calls of GDI report failure with a result of zero or less.
fn job_result(result: i32, call: &'static str) -> Result<(), PrintError> {
    if result > 0 { Ok(()) } else { Err(gdi_error(call)) }
}

/// `StartDoc` also fails when the user cancels the save prompt of a file port.
fn start_doc_error(error: &windows::core::Error) -> PrintError {
    if error.code() == ERROR_CANCELLED.to_hresult() {
        PrintError::Cancelled
    } else {
        PrintError::Gdi {
            call: "StartDoc",
            detail: error.message(),
        }
    }
}

/// [`GdiApi`] over a printer device context.
#[derive(Debug, Default)]
pub struct Win32Gdi {
    hdc: Option<HDC>,
}

impl Win32Gdi {
    fn hdc(&self) -> Result<HDC, PrintError> {
        self.hdc.ok_or(PrintError::NotOpen)
    }
}

impl GdiApi for Win32Gdi {
    fn open(&mut self, choice: &PrinterChoice) -> Result<DeviceGeometry, PrintError> {
        self.close();
        let devmode = aligned_devmode(&choice.settings.devmode)?;
        let devmode_ptr = devmode.as_ref().map(|words| words.as_ptr().cast::<DEVMODEW>());
        let driver = wide(&choice.driver);
        let device = wide(&choice.name);
        // SAFETY: the strings are NUL terminated and outlive the call; `devmode_ptr` points to an 8-byte aligned copy
        // that `aligned_devmode` checked to hold the `dmSize + dmDriverExtra` bytes the driver reads.
        let hdc = unsafe {
            CreateDCW(
                PCWSTR(driver.as_ptr()),
                PCWSTR(device.as_ptr()),
                PCWSTR::null(),
                devmode_ptr,
            )
        };
        if hdc.is_invalid() {
            return Err(PrintError::PrinterUnavailable(choice.name.clone()));
        }
        self.hdc = Some(hdc);
        device_geometry(hdc).inspect_err(|_| self.close())
    }

    fn start_doc(&mut self, title: &str, output: Option<&Path>) -> Result<(), PrintError> {
        let hdc = self.hdc()?;
        let title = wide(title);
        let output = output.map(|path| wide(&path.to_string_lossy()));
        let info = DOCINFOW {
            cbSize: size_of::<DOCINFOW>() as i32,
            lpszDocName: PCWSTR(title.as_ptr()),
            lpszOutput: output.as_ref().map_or(PCWSTR::null(), |text| PCWSTR(text.as_ptr())),
            lpszDatatype: PCWSTR::null(),
            fwType: 0,
        };
        // SAFETY: `hdc` is live; `info` and the NUL terminated strings it points to outlive the call.
        if unsafe { StartDocW(hdc, &info) } > 0 {
            Ok(())
        } else {
            Err(start_doc_error(&windows::core::Error::from_thread()))
        }
    }

    fn start_page(&mut self) -> Result<(), PrintError> {
        let hdc = self.hdc()?;
        // SAFETY: `hdc` is a live printer context with an open document.
        job_result(unsafe { StartPage(hdc) }, "StartPage")?;
        // Set for every page: `StartPage` may reset the attributes of the context.
        // SAFETY: `hdc` is live; these only change drawing attributes, and no previous origin is asked for.
        unsafe {
            SetStretchBltMode(hdc, HALFTONE);
            let _ = SetBrushOrgEx(hdc, 0, 0, None);
        }
        Ok(())
    }

    fn draw(&mut self, dest: DestRect, band: Band, width: i32, pixels: &[u8]) -> Result<(), PrintError> {
        let hdc = self.hdc()?;
        let needed = usize::try_from(width)
            .ok()
            .zip(usize::try_from(band.src_rows).ok())
            .and_then(|(w, h)| w.checked_mul(h)?.checked_mul(4));
        if needed.is_none_or(|needed| pixels.len() < needed) {
            return Err(PrintError::BadPage("its pixels are missing"));
        }
        let info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: width,
                // Negative: the rows are top-down.
                biHeight: -band.src_rows,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        // SAFETY: `hdc` is live; `pixels` holds `src_rows` rows of `width` 32-bit pixels (checked above), which is what
        // `info` describes, and both outlive the call.
        let lines = unsafe {
            StretchDIBits(
                hdc,
                dest.x,
                band.dest_y,
                dest.width,
                band.dest_height,
                0,
                0,
                width,
                band.src_rows,
                Some(pixels.as_ptr().cast()),
                &info,
                DIB_RGB_COLORS,
                SRCCOPY,
            )
        };
        if lines == 0 || lines == GDI_ERROR {
            return Err(gdi_error("StretchDIBits"));
        }
        Ok(())
    }

    fn end_page(&mut self) -> Result<(), PrintError> {
        let hdc = self.hdc()?;
        // SAFETY: `hdc` is a live printer context with an open page.
        job_result(unsafe { EndPage(hdc) }, "EndPage")
    }

    fn end_doc(&mut self) -> Result<(), PrintError> {
        let hdc = self.hdc()?;
        // SAFETY: `hdc` is a live printer context with an open document.
        job_result(unsafe { EndDoc(hdc) }, "EndDoc")
    }

    fn abort_doc(&mut self) {
        if let Some(hdc) = self.hdc {
            // SAFETY: `hdc` is a live printer context; aborting is allowed in any state of its document.
            unsafe { AbortDoc(hdc) };
        }
    }

    fn close(&mut self) {
        if let Some(hdc) = self.hdc.take() {
            // SAFETY: this value created `hdc` with `CreateDCW` and gives it up here, so it is deleted once.
            let _ = unsafe { DeleteDC(hdc) };
        }
    }
}

impl Drop for Win32Gdi {
    fn drop(&mut self) {
        self.close();
    }
}

#[cfg(test)]
mod tests {
    use windows::Win32::Foundation::ERROR_ACCESS_DENIED;

    use super::*;

    #[test]
    fn a_cancelled_start_of_a_document_is_not_a_failure() {
        let error = |code: windows::core::HRESULT| windows::core::Error::from_hresult(code);
        assert_eq!(
            start_doc_error(&error(ERROR_CANCELLED.to_hresult())),
            PrintError::Cancelled
        );
        assert!(matches!(
            start_doc_error(&error(ERROR_ACCESS_DENIED.to_hresult())),
            PrintError::Gdi { call: "StartDoc", .. }
        ));
    }
}
