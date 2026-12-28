//! Rust-only (no C# counterpart): the colour profile of a display.
//!
//! Both functions ask the system, which reads the registry and may wait: call them from a worker.
//!
//! "No profile" and every error mean sRGB. With automatic colour management of Windows on, a program that asks the
//! legacy way is answered with sRGB and Windows converts by itself, so nothing is converted twice.

use std::ffi::{OsString, c_void};
use std::os::windows::ffi::OsStringExt;
use std::path::PathBuf;

use windows::Win32::Foundation::HWND;
use windows::Win32::Graphics::Gdi::{
    CreateDCW, DeleteDC, GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFO, MONITORINFOEXW, MonitorFromWindow,
};
use windows::Win32::UI::ColorSystem::{GetColorDirectoryW, GetICMProfileW};
use windows::core::{PCWSTR, PWSTR};

/// Room for a path, in UTF-16 units.
const PATH_UNITS: u32 = 1024;

/// The path up to the first NUL; `None` when it is empty.
fn path_of(units: &[u16]) -> Option<PathBuf> {
    let length = units.iter().position(|&unit| unit == 0).unwrap_or(units.len());
    let units = units.get(..length).filter(|units| !units.is_empty())?;
    Some(PathBuf::from(OsString::from_wide(units)))
}

/// The monitor that holds most of the window `hwnd` (its `HMONITOR`, 0 when unknown) and the ICC file the system
/// uses for it.
#[must_use]
pub fn profile_of(hwnd: isize) -> (isize, Option<PathBuf>) {
    // SAFETY: any value is allowed as the window handle; a stale one gives the nearest monitor.
    let monitor = unsafe { MonitorFromWindow(HWND(hwnd as *mut c_void), MONITOR_DEFAULTTONEAREST) };
    let key = monitor.0 as isize;
    let mut info = MONITORINFOEXW::default();
    info.monitorInfo.cbSize = u32::try_from(size_of::<MONITORINFOEXW>()).unwrap_or(0);
    // SAFETY: `info` is a writable MONITORINFOEXW whose `cbSize` names that layout; it starts with a MONITORINFO.
    let known = unsafe { GetMonitorInfoW(monitor, (&raw mut info).cast::<MONITORINFO>()) };
    if !known.as_bool() {
        return (key, None);
    }
    let device = PCWSTR(info.szDevice.as_ptr());
    // SAFETY: `device` is the NUL terminated name the system just wrote into `info`, which outlives the call.
    let dc = unsafe { CreateDCW(device, device, PCWSTR::null(), None) };
    if dc.is_invalid() {
        return (key, None);
    }
    let mut units = [0_u16; PATH_UNITS as usize];
    let mut length = PATH_UNITS;
    // SAFETY: `dc` is the context made above; `units` holds the `length` units the call may write.
    let found = unsafe { GetICMProfileW(dc, &raw mut length, Some(PWSTR(units.as_mut_ptr()))) };
    // SAFETY: `dc` was made by `CreateDCW` above and is deleted once. A failure would only leak it.
    let _ = unsafe { DeleteDC(dc) };
    (key, found.as_bool().then(|| path_of(&units)).flatten())
}

/// The folder Windows keeps colour profiles in.
#[must_use]
pub fn colour_folder() -> Option<PathBuf> {
    let mut units = [0_u16; PATH_UNITS as usize];
    // In bytes, unlike the other calls.
    let mut bytes = PATH_UNITS * 2;
    // SAFETY: `units` holds the `bytes` bytes the call may write; a null machine name means this computer.
    let found = unsafe { GetColorDirectoryW(PCWSTR::null(), Some(PWSTR(units.as_mut_ptr())), &raw mut bytes) };
    found.as_bool().then(|| path_of(&units)).flatten()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_path_ends_at_the_first_nul_and_an_empty_one_is_none() {
        let units: Vec<u16> = "a.icm\0junk".encode_utf16().collect();
        assert_eq!(path_of(&units), Some(PathBuf::from("a.icm")));
        assert_eq!(path_of(&[0, 1]), None);
        assert_eq!(path_of(&[]), None);
    }
}
