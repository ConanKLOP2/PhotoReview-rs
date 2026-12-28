//! Rust-only (no C# counterpart): the print dialog of Windows.
//!
//! [`show_print_dialog`] runs `PrintDlgExW` modally over the owner on the UI thread and returns owned copies of what the
//! user chose, which a worker prints with (see `print_spool`). Like the other system dialogs (`file_dialog`), its modal
//! loop is Windows' own. Page ranges are off: the app prints all its pages.

use windows::Win32::Foundation::{GlobalFree, HGLOBAL, HWND};
use windows::Win32::Graphics::Gdi::DeleteDC;
use windows::Win32::System::Memory::{GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalSize, GlobalUnlock};
use windows::Win32::UI::Controls::Dialogs::{
    PD_HIDEPRINTTOFILE, PD_NOCURRENTPAGE, PD_NOPAGENUMS, PD_NOSELECTION, PD_RESULT_PRINT, PD_RETURNIC,
    PD_USEDEVMODECOPIESANDCOLLATE, PRINTDLGEXW, PRINTPAGERANGE, PrintDlgExW, START_PAGE_GENERAL,
};
use windows::Win32::UI::Input::KeyboardAndMouse::GetActiveWindow;

use super::print_spool::{DeviceGeometry, PrintError, device_geometry};
use crate::win32::structs::Hwnd;

/// Bytes of `DEVMODEW` up to and including `dmFields`: the least a usable structure holds.
const DEVMODE_MIN: usize = 76;
/// `DM_COPIES` in `dmFields`.
const DM_COPIES: u32 = 0x100;

/// Copies of the two structures the dialog returns; pass them back to reopen it with the same choice.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PrinterSettings {
    /// `DEVMODEW` with the driver's extra data; empty means the driver's defaults.
    pub devmode: Vec<u8>,
    /// `DEVNAMES` with its strings.
    pub devnames: Vec<u8>,
}

/// The printer the user chose and the page it reports for those settings.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PrinterChoice {
    pub name: String,
    /// The driver name of `DEVNAMES` (normally `winspool`).
    pub driver: String,
    pub settings: PrinterSettings,
    pub geometry: DeviceGeometry,
    /// Copies the user asked for. The driver makes them from `settings`: do not send the pages again.
    pub copies: u32,
}

/// The names inside a `DEVNAMES` block.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeviceNames {
    pub driver: String,
    pub device: String,
}

fn word_at(bytes: &[u8], offset: usize) -> Option<u16> {
    let pair = bytes.get(offset..offset.checked_add(2)?)?;
    Some(u16::from_le_bytes([pair[0], pair[1]]))
}

/// The NUL terminated UTF-16 string starting `offset` characters into `bytes`.
fn string_at(bytes: &[u8], offset: u16) -> Option<String> {
    let tail = bytes.get(usize::from(offset) * 2..)?;
    let units: Vec<u16> = tail
        .chunks_exact(2)
        .map(|pair| u16::from_le_bytes([pair[0], pair[1]]))
        .take_while(|&unit| unit != 0)
        .collect();
    Some(String::from_utf16_lossy(&units))
}

/// Reads the driver and device names of a `DEVNAMES` block; `None` when the block is too short or names no device.
pub fn parse_devnames(bytes: &[u8]) -> Option<DeviceNames> {
    let driver = string_at(bytes, word_at(bytes, 0)?)?;
    let device = string_at(bytes, word_at(bytes, 2)?)?;
    (!device.is_empty()).then_some(DeviceNames { driver, device })
}

/// Whether `bytes` holds all the `dmSize + dmDriverExtra` bytes that a `DEVMODEW` claims for itself.
pub fn devmode_is_complete(bytes: &[u8]) -> bool {
    let (Some(size), Some(extra)) = (word_at(bytes, 68), word_at(bytes, 70)) else {
        return false;
    };
    usize::from(size) >= DEVMODE_MIN && usize::from(size) + usize::from(extra) <= bytes.len()
}

/// `dmCopies` of a `DEVMODEW`, 1 when the structure does not set it.
pub fn devmode_copies(bytes: &[u8]) -> u32 {
    let fields = match (word_at(bytes, 72), word_at(bytes, 74)) {
        (Some(low), Some(high)) => u32::from(low) | (u32::from(high) << 16),
        _ => 0,
    };
    if fields & DM_COPIES == 0 {
        return 1;
    }
    // `dmCopies` is a signed 16-bit field; a driver's 0 or negative value means one copy.
    word_at(bytes, 86).map_or(1, |raw| u32::try_from(raw as i16).map_or(1, |copies| copies.max(1)))
}

/// An aligned copy of `devmode` for the APIs that take a `DEVMODEW` pointer; `Ok(None)` when it is empty.
pub(super) fn aligned_devmode(devmode: &[u8]) -> Result<Option<Vec<u64>>, PrintError> {
    if devmode.is_empty() {
        return Ok(None);
    }
    if !devmode_is_complete(devmode) {
        return Err(PrintError::BadDevice("incomplete printer settings".to_owned()));
    }
    let words = devmode
        .chunks(8)
        .map(|chunk| {
            let mut word = [0u8; 8];
            word[..chunk.len()].copy_from_slice(chunk);
            u64::from_ne_bytes(word)
        })
        .collect();
    Ok(Some(words))
}

/// Shows the print dialog over `owner` (required by Windows). `Ok(None)` when the user cancels or only applies settings.
/// `previous` reopens with the last choice of this session; if Windows refuses it (the printer is gone), the dialog
/// opens with the default printer instead.
pub fn show_print_dialog(owner: Hwnd, previous: Option<&PrinterSettings>) -> Result<Option<PrinterChoice>, PrintError> {
    let mut range = PRINTPAGERANGE {
        nFromPage: 1,
        nToPage: 1,
    };
    let mut dialog = open_dialog(owner, previous, &mut range);
    if dialog.is_err() && previous.is_some() {
        dialog = open_dialog(owner, None, &mut range);
    }
    let dialog = dialog?;
    if dialog.0.dwResultAction != PD_RESULT_PRINT {
        return Ok(None);
    }
    let settings = PrinterSettings {
        devmode: copy_global(dialog.0.hDevMode),
        devnames: copy_global(dialog.0.hDevNames),
    };
    let names =
        parse_devnames(&settings.devnames).ok_or_else(|| PrintError::BadDevice("no printer name".to_owned()))?;
    if dialog.0.hDC.is_invalid() {
        return Err(PrintError::PrinterUnavailable(names.device));
    }
    Ok(Some(PrinterChoice {
        geometry: device_geometry(dialog.0.hDC)?,
        copies: devmode_copies(&settings.devmode),
        name: names.device,
        driver: names.driver,
        settings,
    }))
}

/// [`show_print_dialog`] over the window of this thread that is active now, for a caller that holds no handle.
pub fn show_print_dialog_on_active_window(
    previous: Option<&PrinterSettings>,
) -> Result<Option<PrinterChoice>, PrintError> {
    // SAFETY: reads which window of the calling thread is active; it takes and dereferences nothing.
    let owner = unsafe { GetActiveWindow() };
    if owner.0.is_null() {
        return Err(PrintError::Dialog("no window of the app is active".to_owned()));
    }
    show_print_dialog(owner.0 as Hwnd, previous)
}

/// Owns what the dialog allocated or was given: both global blocks and the information context.
struct DialogData(PRINTDLGEXW);

impl Drop for DialogData {
    fn drop(&mut self) {
        for handle in [self.0.hDevMode, self.0.hDevNames] {
            if !handle.0.is_null() {
                // SAFETY: the block belongs to this value (allocated here or by the dialog) and is freed once. The
                // wrapper reports the success value NULL as an error, so the result says nothing.
                let _ = unsafe { GlobalFree(Some(handle)) };
            }
        }
        if !self.0.hDC.is_invalid() {
            // SAFETY: the context was returned to this value by `PrintDlgExW` and is deleted once.
            let _ = unsafe { DeleteDC(self.0.hDC) };
        }
    }
}

fn open_dialog(
    owner: Hwnd,
    previous: Option<&PrinterSettings>,
    range: &mut PRINTPAGERANGE,
) -> Result<DialogData, PrintError> {
    let mut dialog = DialogData(PRINTDLGEXW {
        lStructSize: size_of::<PRINTDLGEXW>() as u32,
        hwndOwner: HWND(owner as *mut std::ffi::c_void),
        hDevMode: previous.map_or_else(HGLOBAL::default, |settings| new_global(&settings.devmode)),
        hDevNames: previous.map_or_else(HGLOBAL::default, |settings| new_global(&settings.devnames)),
        Flags: PD_NOPAGENUMS
            | PD_NOSELECTION
            | PD_NOCURRENTPAGE
            | PD_USEDEVMODECOPIESANDCOLLATE
            | PD_HIDEPRINTTOFILE
            | PD_RETURNIC,
        nMaxPageRanges: 1,
        lpPageRanges: range,
        nMinPage: 1,
        nMaxPage: 1,
        nCopies: 1,
        nStartPage: START_PAGE_GENERAL,
        ..Default::default()
    });
    // SAFETY: the structure is fully initialised with its own size; `range` outlives the call and has the one element
    // `nMaxPageRanges` announces; the two handles are NULL or moveable blocks owned by `dialog`.
    unsafe { PrintDlgExW(&mut dialog.0) }.map_err(|error| PrintError::Dialog(error.message()))?;
    Ok(dialog)
}

/// A moveable global copy of `bytes`; NULL (the dialog's own default) when empty or out of memory.
fn new_global(bytes: &[u8]) -> HGLOBAL {
    if bytes.is_empty() {
        return HGLOBAL::default();
    }
    // SAFETY: a plain allocation of `bytes.len()` bytes.
    let Ok(handle) = (unsafe { GlobalAlloc(GMEM_MOVEABLE, bytes.len()) }) else {
        return HGLOBAL::default();
    };
    // SAFETY: `handle` was just allocated and is not locked yet.
    let target = unsafe { GlobalLock(handle) };
    if target.is_null() {
        // SAFETY: the block is ours and nothing else refers to it.
        let _ = unsafe { GlobalFree(Some(handle)) };
        return HGLOBAL::default();
    }
    // SAFETY: the locked block holds at least `bytes.len()` bytes and does not overlap the Rust slice.
    unsafe { std::ptr::copy_nonoverlapping(bytes.as_ptr(), target.cast::<u8>(), bytes.len()) };
    // SAFETY: undoes the lock above; the "error" for a lock count of zero is expected.
    let _ = unsafe { GlobalUnlock(handle) };
    handle
}

/// An owned copy of a global block; empty for NULL.
fn copy_global(handle: HGLOBAL) -> Vec<u8> {
    if handle.0.is_null() {
        return Vec::new();
    }
    // SAFETY: `handle` is a live global block returned by the dialog.
    let size = unsafe { GlobalSize(handle) };
    // SAFETY: as above.
    let source = unsafe { GlobalLock(handle) };
    if source.is_null() {
        return Vec::new();
    }
    // SAFETY: the locked block is `size` readable bytes until the unlock below; it is copied at once.
    let bytes = unsafe { std::slice::from_raw_parts(source.cast::<u8>(), size) }.to_vec();
    // SAFETY: undoes the lock above.
    let _ = unsafe { GlobalUnlock(handle) };
    bytes
}

#[cfg(test)]
mod tests {
    use super::*;

    fn devnames(driver: &str, device: &str) -> Vec<u8> {
        let driver: Vec<u16> = driver.encode_utf16().chain([0]).collect();
        let device: Vec<u16> = device.encode_utf16().chain([0]).collect();
        // Four header words, then the strings; offsets count characters from the start.
        let device_offset = 4 + driver.len() as u16;
        [4, device_offset, 0, 0]
            .into_iter()
            .chain(driver)
            .chain(device)
            .flat_map(u16::to_le_bytes)
            .collect()
    }

    fn devmode(size: u16, extra: u16, fields: u32, copies: i16, len: usize) -> Vec<u8> {
        let mut bytes = vec![0u8; len];
        bytes[68..70].copy_from_slice(&size.to_le_bytes());
        bytes[70..72].copy_from_slice(&extra.to_le_bytes());
        bytes[72..76].copy_from_slice(&fields.to_le_bytes());
        bytes[86..88].copy_from_slice(&copies.to_le_bytes());
        bytes
    }

    #[test]
    fn devnames_give_driver_and_device() {
        let names = parse_devnames(&devnames("winspool", "Máy in 1")).expect("names");
        assert_eq!(names.driver, "winspool");
        assert_eq!(names.device, "Máy in 1");
    }

    #[test]
    fn devnames_that_are_short_or_name_no_device_are_refused() {
        assert_eq!(parse_devnames(&[]), None);
        assert_eq!(parse_devnames(&[4, 0]), None);
        assert_eq!(parse_devnames(&devnames("winspool", "")), None);
        assert_eq!(parse_devnames(&[200, 0, 200, 0]), None);
    }

    #[test]
    fn devmode_must_hold_what_it_claims() {
        // Without extra driver data.
        assert!(devmode_is_complete(&devmode(220, 0, 0, 0, 220)));
        assert!(devmode_is_complete(&devmode(220, 40, 0, 0, 260)));
        assert!(!devmode_is_complete(&devmode(220, 41, 0, 0, 260)));
        assert!(!devmode_is_complete(&devmode(70, 0, 0, 0, 220)));
        assert!(!devmode_is_complete(&[0u8; 60]));
    }

    #[test]
    fn copies_come_from_the_devmode_when_it_sets_them() {
        assert_eq!(devmode_copies(&devmode(220, 0, DM_COPIES, 3, 220)), 3);
        assert_eq!(devmode_copies(&devmode(220, 0, 0, 3, 220)), 1);
        assert_eq!(devmode_copies(&devmode(220, 0, DM_COPIES, -2, 220)), 1);
        assert_eq!(devmode_copies(&[]), 1);
    }

    #[test]
    fn aligned_devmode_keeps_the_bytes() {
        assert_eq!(aligned_devmode(&[]), Ok(None));
        assert!(aligned_devmode(&[1, 2, 3]).is_err());
        let bytes = devmode(220, 0, DM_COPIES, 2, 220);
        let words = aligned_devmode(&bytes).expect("complete").expect("some");
        let back: Vec<u8> = words.iter().flat_map(|word| word.to_ne_bytes()).collect();
        assert_eq!(&back[..bytes.len()], &bytes[..]);
    }
}
