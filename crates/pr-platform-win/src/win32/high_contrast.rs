//! Windows high-contrast detection and system colours (new, no C# counterpart; P-XX, UI finding #35): `SystemParametersInfoW(SPI_GETHIGHCONTRAST)` and
//! `GetSysColor`. The native dialogs use them (through `dialogs::native::chrome::DialogColors`) to paint with the user's system colours instead of the fixed
//! `Dark.*` palette while a high-contrast theme is on.

use core::ffi::c_void;

use windows::Win32::Graphics::Gdi::{GetSysColor, SYS_COLOR_INDEX};
use windows::Win32::UI::Accessibility::{HCF_HIGHCONTRASTON, HIGHCONTRASTW};
use windows::Win32::UI::WindowsAndMessaging::{
    SPI_GETHIGHCONTRAST, SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS, SystemParametersInfoW,
};

/// `true` while a Windows high-contrast theme is active. `false` when the query fails.
pub fn is_high_contrast() -> bool {
    let mut info = HIGHCONTRASTW {
        cbSize: core::mem::size_of::<HIGHCONTRASTW>() as u32,
        ..Default::default()
    };
    // SAFETY: `info` is a live, writable `HIGHCONTRASTW` whose `cbSize` is set as `SPI_GETHIGHCONTRAST` requires; `uiParam` repeats that size and the pointer
    // is not kept after the call.
    let ok = unsafe {
        SystemParametersInfoW(
            SPI_GETHIGHCONTRAST,
            info.cbSize,
            Some(core::ptr::from_mut(&mut info).cast::<c_void>()),
            SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
        )
    }
    .is_ok();
    ok && (info.dwFlags.0 & HCF_HIGHCONTRASTON.0) != 0
}

/// `GetSysColor(index)`: the `COLORREF` (`0x00BBGGRR`) of a `COLOR_*` index; `0` for an invalid index (the OS answer).
pub fn sys_color(index: i32) -> u32 {
    // SAFETY: `GetSysColor` takes a plain index and has no pointer arguments.
    unsafe { GetSysColor(SYS_COLOR_INDEX(index)) }
}
