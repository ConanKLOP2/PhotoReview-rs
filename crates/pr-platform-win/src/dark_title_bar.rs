//! Port of `PhotoReview.Platform.Windows/WindowsDarkTitleBar.cs`; accepts a raw HWND and has no UI dependency.

use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering};

use windows::Win32::Foundation::{ERROR_MOD_NOT_FOUND, FreeLibrary, HWND};
use windows::Win32::System::LibraryLoader::{GetProcAddress, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW};
use windows::core::w;

use pr_app::theme::{self, Theme};

const DWMWA_USE_IMMERSIVE_DARK_MODE_LEGACY: i32 = 19;
const DWMWA_USE_IMMERSIVE_DARK_MODE: i32 = 20;
const DWMWA_CAPTION_COLOR: i32 = 35;

type DwmSetWindowAttributeFn = unsafe extern "system" fn(HWND, u32, *const core::ffi::c_void, u32) -> i32;

static DWM_SET_WINDOW_ATTRIBUTE: OnceLock<Option<DwmSetWindowAttributeFn>> = OnceLock::new();

fn dwm_set_window_attribute() -> Option<DwmSetWindowAttributeFn> {
    *DWM_SET_WINDOW_ATTRIBUTE.get_or_init(|| {
        // SAFETY: the DLL name is a static NUL-terminated UTF-16 string.
        let module = match unsafe { LoadLibraryExW(w!("dwmapi.dll"), None, LOAD_LIBRARY_SEARCH_SYSTEM32) } {
            Ok(module) => module,
            Err(error) if win32_error_code(&error) == ERROR_MOD_NOT_FOUND.0 => return None,
            Err(error) => panic!("loading dwmapi.dll failed: {error}"),
        };
        // SAFETY: the module handle is valid and the export name is a static NUL-terminated ANSI string.
        let Some(address) = (unsafe { GetProcAddress(module, windows::core::s!("DwmSetWindowAttribute")) }) else {
            // A valid loaded module can return null here only when the requested export is missing; C# catches that.
            // SAFETY: the loaded module is not retained because the required export is absent.
            let _ = unsafe { FreeLibrary(module) };
            return None;
        };
        // SAFETY: dwmapi documents this export as (HWND, DWORD, LPCVOID, DWORD) -> HRESULT.
        Some(unsafe { std::mem::transmute::<unsafe extern "system" fn() -> isize, DwmSetWindowAttributeFn>(address) })
    })
}

fn win32_error_code(error: &windows::core::Error) -> u32 {
    (error.code().0 as u32) & 0xFFFF
}

/// DWM attributes for the app's native dark title bar and caption color.
#[derive(Debug, Clone, Copy, Default)]
pub struct WindowsDarkTitleBar;

impl WindowsDarkTitleBar {
    /// Enables immersive dark mode, trying the current and legacy attribute IDs. Unsupported OS versions return false.
    pub fn try_enable_dark_mode(handle: HWND) -> bool {
        if handle.0.is_null() {
            return false;
        }
        let enabled = 1i32;
        Self::try_set(handle, DWMWA_USE_IMMERSIVE_DARK_MODE, &enabled)
            || Self::try_set(handle, DWMWA_USE_IMMERSIVE_DARK_MODE_LEGACY, &enabled)
    }

    /// Sets the DWM caption color, in COLORREF BGR format (`0x00BBGGRR`).
    pub fn try_set_caption_color(handle: HWND, color_bgr: u32) -> bool {
        if handle.0.is_null() {
            return false;
        }
        Self::try_set(handle, DWMWA_CAPTION_COLOR, &color_bgr)
    }

    fn try_set<T>(handle: HWND, attribute: i32, value: &T) -> bool {
        let Some(function) = dwm_set_window_attribute() else {
            return false;
        };
        // SAFETY: `value` points to a live scalar of exactly the size supplied; DWM accepts raw HWND attributes.
        unsafe {
            function(
                handle,
                attribute as u32,
                (value as *const T).cast(),
                std::mem::size_of::<T>() as u32,
            ) == 0
        }
    }
}

// ---- Rust-only: the window chrome of a theme (pure decision table + the Windows build probe) -----------------------------------------------------

/// `DWMWA_WINDOW_CORNER_PREFERENCE` (Windows 11).
pub const DWMWA_WINDOW_CORNER_PREFERENCE: u32 = 33;
/// `DWMWA_TEXT_COLOR` (Windows 11): the caption text colour, a `COLORREF`.
pub const DWMWA_TEXT_COLOR: u32 = 36;
/// `DWMWA_SYSTEMBACKDROP_TYPE` (Windows 11 build 22621 and later).
pub const DWMWA_SYSTEMBACKDROP_TYPE: u32 = 38;
/// `DWMWCP_DEFAULT`: the corner preference the system picks (what a window that never set one has).
pub const DWMWCP_DEFAULT: u32 = 0;
/// `DWMSBT_AUTO`: the system decides the backdrop (what a window that never set one has).
pub const DWMSBT_AUTO: u32 = 0;
/// `DWMWCP_ROUND`: rounded corners.
pub const DWMWCP_ROUND: u32 = 2;
/// `DWMSBT_MAINWINDOW`: Mica.
pub const DWMSBT_MAINWINDOW: u32 = 2;
/// `DWMSBT_TRANSIENTWINDOW`: Acrylic.
pub const DWMSBT_TRANSIENTWINDOW: u32 = 3;
/// `DWMWA_COLOR_DEFAULT`: lets the system draw the caption (used when a system backdrop is on).
pub const DWMWA_COLOR_DEFAULT: u32 = 0xFFFF_FFFF;
/// First Windows 11 build: corner preference, caption and text colours exist from here.
pub const BUILD_WINDOWS_11: u32 = 22000;
/// First build with `DWMWA_SYSTEMBACKDROP_TYPE` (Windows 11 22H2).
pub const BUILD_SYSTEM_BACKDROP: u32 = 22621;
/// The caption colour of `ClassicDark`, the C# `TitleBar.CaptionColorBgr` (`Dark.Window` #171717 as a `COLORREF`).
pub const CLASSIC_CAPTION_BGR: u32 = 0x0017_1717;

/// The system material behind the frame. Off by default: it only shows where the frame is drawn by DWM, and a theme never needs it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum BackdropMaterial {
    #[default]
    None,
    Mica,
    Acrylic,
}

/// What to ask DWM for one window. Every item except `immersive_dark` is best effort: DWM refuses what the build does not know and
/// the result is ignored.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ChromePlan {
    /// `DWMWA_USE_IMMERSIVE_DARK_MODE`: true for every dark theme, false for `IosLight`.
    pub immersive_dark: bool,
    /// `DWMWA_CAPTION_COLOR` as a `COLORREF`.
    pub caption_bgr: u32,
    /// `DWMWA_TEXT_COLOR`; `None` = leave it (a fresh `ClassicDark`, and builds before Windows 11).
    pub text_bgr: Option<u32>,
    /// `DWMWA_WINDOW_CORNER_PREFERENCE`; `None` = leave it.
    pub corner: Option<u32>,
    /// `DWMWA_SYSTEMBACKDROP_TYPE`; `None` = leave it.
    pub backdrop: Option<u32>,
}

impl ChromePlan {
    /// The best-effort attribute writes, in the order they are made.
    pub fn best_effort_calls(&self) -> Vec<(u32, u32)> {
        let mut calls = vec![(DWMWA_CAPTION_COLOR as u32, self.caption_bgr)];
        if let Some(text) = self.text_bgr {
            calls.push((DWMWA_TEXT_COLOR, text));
        }
        if let Some(corner) = self.corner {
            calls.push((DWMWA_WINDOW_CORNER_PREFERENCE, corner));
        }
        if let Some(backdrop) = self.backdrop {
            calls.push((DWMWA_SYSTEMBACKDROP_TYPE, backdrop));
        }
        calls
    }
}

/// `0xAARRGGBB` to a `COLORREF` (`0x00BBGGRR`).
pub const fn argb_to_bgr(argb: u32) -> u32 {
    ((argb & 0xFF) << 16) | (argb & 0xFF00) | ((argb >> 16) & 0xFF)
}

/// The chrome of `theme` on Windows `build` (the build number, 0 when unknown) for a window no iOS plan was ever applied to. `ClassicDark` is
/// exactly today's: dark bar and the C# caption colour on every build, nothing else. The iOS themes take caption and text colours from their
/// `Dark.Window` and `Dark.Text` keys, round corners (Windows 11 and later) and, only when asked for, a system backdrop (build 22621 and later;
/// the caption is then left to the system).
pub fn chrome_plan(theme: Theme, build: u32, backdrop: BackdropMaterial) -> ChromePlan {
    chrome_plan_after(theme, build, backdrop, false)
}

static IOS_CHROME_APPLIED: AtomicBool = AtomicBool::new(false);

/// True once a non-`ClassicDark` plan was applied to any window of this process (so DWM may still hold its text colour, corner and backdrop).
pub fn ios_chrome_applied() -> bool {
    IOS_CHROME_APPLIED.load(Ordering::Acquire)
}

/// Records that `plan_theme` was applied; only a non-`ClassicDark` theme sets the flag (it is never cleared: the windows are not tracked).
pub fn note_chrome_applied(plan_theme: Theme) {
    if plan_theme != Theme::ClassicDark {
        IOS_CHROME_APPLIED.store(true, Ordering::Release);
    }
}

/// [`chrome_plan`] with the process history: `ios_applied` says an iOS plan was applied before. Then `ClassicDark` also hands the text colour,
/// the corner preference (Windows 11) and the backdrop (22H2) back to the system, so a window that left an iOS theme looks like a fresh one.
/// With `ios_applied == false` this is exactly [`chrome_plan`] (the C# calls).
pub fn chrome_plan_after(theme: Theme, build: u32, backdrop: BackdropMaterial, ios_applied: bool) -> ChromePlan {
    if theme == Theme::ClassicDark {
        let win11 = ios_applied && build >= BUILD_WINDOWS_11;
        return ChromePlan {
            immersive_dark: true,
            caption_bgr: CLASSIC_CAPTION_BGR,
            text_bgr: win11.then_some(DWMWA_COLOR_DEFAULT),
            corner: win11.then_some(DWMWCP_DEFAULT),
            backdrop: (ios_applied && build >= BUILD_SYSTEM_BACKDROP).then_some(DWMSBT_AUTO),
        };
    }
    let colour = |key: &str, fallback: u32| theme::tables::argb(theme, key).map_or(fallback, argb_to_bgr);
    let win11 = build >= BUILD_WINDOWS_11;
    let backdrop = match backdrop {
        BackdropMaterial::Mica if build >= BUILD_SYSTEM_BACKDROP => Some(DWMSBT_MAINWINDOW),
        BackdropMaterial::Acrylic if build >= BUILD_SYSTEM_BACKDROP => Some(DWMSBT_TRANSIENTWINDOW),
        _ => None,
    };
    let (window_fallback, text_fallback) = if theme.is_light() {
        (0x00FF_FFFF, 0)
    } else {
        (0, 0x00FF_FFFF)
    };
    ChromePlan {
        immersive_dark: !theme.is_light(),
        caption_bgr: if backdrop.is_some() {
            DWMWA_COLOR_DEFAULT
        } else {
            colour("Dark.Window", window_fallback)
        },
        text_bgr: win11.then(|| colour("Dark.Text", text_fallback)),
        corner: win11.then_some(DWMWCP_ROUND),
        backdrop,
    }
}

/// The Windows build number (`RtlGetVersion`, which does not lie to an app without a compatibility manifest); 0 when the call fails. Read once.
pub fn windows_build() -> u32 {
    use windows::Wdk::System::SystemServices::RtlGetVersion;
    use windows::Win32::System::SystemInformation::OSVERSIONINFOW;

    static BUILD: OnceLock<u32> = OnceLock::new();
    *BUILD.get_or_init(|| {
        let mut info = OSVERSIONINFOW {
            dwOSVersionInfoSize: std::mem::size_of::<OSVERSIONINFOW>() as u32,
            ..Default::default()
        };
        // SAFETY: `info` is a live local whose size field is set, as `RtlGetVersion` requires; it only writes the structure.
        let status = unsafe { RtlGetVersion(&mut info) };
        if status.is_ok() { info.dwBuildNumber } else { 0 }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classic_dark_chrome_is_the_csharp_one_on_every_build() {
        for build in [0, 19045, 22000, 22621, 26100] {
            for backdrop in [
                BackdropMaterial::None,
                BackdropMaterial::Mica,
                BackdropMaterial::Acrylic,
            ] {
                let plan = chrome_plan(Theme::ClassicDark, build, backdrop);
                assert!(plan.immersive_dark);
                assert_eq!(plan.best_effort_calls(), vec![(35, 0x0017_1717)]);
            }
        }
    }

    #[test]
    fn classic_dark_after_an_ios_plan_hands_text_corner_and_backdrop_back_to_the_system() {
        // Windows 11 22H2+: all three are reset, after the caption colour.
        let plan = chrome_plan_after(Theme::ClassicDark, 22631, BackdropMaterial::None, true);
        assert_eq!(
            plan.best_effort_calls(),
            vec![(35, 0x0017_1717), (36, DWMWA_COLOR_DEFAULT), (33, 0), (38, 0)]
        );
        // 21H2: no backdrop attribute yet.
        let plan = chrome_plan_after(Theme::ClassicDark, 22000, BackdropMaterial::None, true);
        assert_eq!(
            plan.best_effort_calls(),
            vec![(35, 0x0017_1717), (36, DWMWA_COLOR_DEFAULT), (33, 0)]
        );
        // Windows 10 and unknown builds: nothing to reset.
        for build in [0, 19045] {
            let plan = chrome_plan_after(Theme::ClassicDark, build, BackdropMaterial::None, true);
            assert_eq!(plan.best_effort_calls(), vec![(35, 0x0017_1717)]);
        }
        // A fresh window is unchanged on every build.
        for build in [0, 19045, 22000, 22621, 26100] {
            assert_eq!(
                chrome_plan_after(Theme::ClassicDark, build, BackdropMaterial::None, false),
                chrome_plan(Theme::ClassicDark, build, BackdropMaterial::None)
            );
        }
        // The iOS plans do not depend on the history.
        assert_eq!(
            chrome_plan_after(Theme::IosDark, 22631, BackdropMaterial::None, true),
            chrome_plan(Theme::IosDark, 22631, BackdropMaterial::None)
        );
    }

    #[test]
    fn ios_chrome_decision_table_per_theme_and_build() {
        // Windows 10: only the dark/light bar and the caption colour (DWM refuses the rest, so it is not even asked).
        let light10 = chrome_plan(Theme::IosLight, 19045, BackdropMaterial::Mica);
        assert!(!light10.immersive_dark);
        assert_eq!((light10.text_bgr, light10.corner, light10.backdrop), (None, None, None));
        assert_eq!(light10.caption_bgr, 0x00FF_FFFF);
        // Windows 11 21H2: rounded corners and text colour, no backdrop yet.
        let light11 = chrome_plan(Theme::IosLight, 22000, BackdropMaterial::Mica);
        assert_eq!(light11.corner, Some(DWMWCP_ROUND));
        assert_eq!(light11.text_bgr, Some(0x0000_0000));
        assert_eq!(light11.backdrop, None);
        // 22H2: Mica / Acrylic when asked, caption handed back to the system.
        let mica = chrome_plan(Theme::IosDark, 22621, BackdropMaterial::Mica);
        assert_eq!(
            (mica.backdrop, mica.caption_bgr),
            (Some(DWMSBT_MAINWINDOW), DWMWA_COLOR_DEFAULT)
        );
        let acrylic = chrome_plan(Theme::IosDark, 26100, BackdropMaterial::Acrylic);
        assert_eq!(acrylic.backdrop, Some(DWMSBT_TRANSIENTWINDOW));
        // Not asked: no backdrop on any build; the dark theme keeps the dark bar and its own window colour.
        let dark = chrome_plan(Theme::IosDark, 26100, BackdropMaterial::None);
        assert!(dark.immersive_dark);
        assert_eq!(dark.backdrop, None);
        assert_eq!((dark.caption_bgr, dark.text_bgr), (0x0000_0000, Some(0x00FF_FFFF)));
        assert_eq!(
            dark.best_effort_calls(),
            vec![(35, 0), (36, 0x00FF_FFFF), (33, DWMWCP_ROUND)]
        );
    }

    #[test]
    fn argb_to_bgr_swaps_red_and_blue() {
        assert_eq!(argb_to_bgr(0xFF11_2233), 0x0033_2211);
        assert_eq!(argb_to_bgr(0xFF17_1717), CLASSIC_CAPTION_BGR);
    }

    #[test]
    #[ignore = "native: RtlGetVersion on the machine running the test"]
    fn windows_build_is_read_from_the_os() {
        assert!(windows_build() >= 10240);
    }

    #[test]
    fn only_missing_library_error_uses_false_fallback() {
        // C# twin: WindowsDarkTitleBar.TrySet catches DllNotFoundException only.
        let missing = windows::core::Error::from_hresult(windows::core::HRESULT(0x8007_007E_u32 as i32));
        let access_denied = windows::core::Error::from_hresult(windows::core::HRESULT(0x8007_0005_u32 as i32));
        assert_eq!(win32_error_code(&missing), ERROR_MOD_NOT_FOUND.0);
        assert_ne!(win32_error_code(&access_denied), ERROR_MOD_NOT_FOUND.0);
    }

    #[test]
    fn null_hwnd_is_rejected_without_calling_dwm() {
        // C# twins: LibraryImportInteropTests.DwmCalls_OnNullHandle_ReturnFalse and
        // PlatformPrimitivesTests.WindowsDarkTitleBarEnablesDarkModeOnARealHandle.
        let null = HWND::default();
        assert!(!WindowsDarkTitleBar::try_enable_dark_mode(null));
        assert!(!WindowsDarkTitleBar::try_set_caption_color(null, 0x00171717));
    }

    #[test]
    #[ignore = "native: DWM HWND attribute call"]
    fn bogus_hwnd_fails_closed() {
        // C# twin: LibraryImportInteropTests.DwmCalls_OnNullHandle_ReturnFalse (bogus-handle assertions).
        let invalid = HWND(0x7FFF0usize as *mut _);
        assert!(!WindowsDarkTitleBar::try_enable_dark_mode(invalid));
        assert!(!WindowsDarkTitleBar::try_set_caption_color(invalid, 0x00171717));
    }
}
