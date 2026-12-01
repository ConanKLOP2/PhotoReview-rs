//! Rust-only (no C# counterpart): the Windows side of the appearance (theme) option.
//!
//! * [`RegistrySystemTheme`]: reads `HKCU\Software\Microsoft\Windows\CurrentVersion\Themes\Personalize\AppsUseLightTheme` (through the
//!   existing safe registry reader of `recycle_bin_settings`, so no `unsafe` here) for `ThemeChoice::IosAuto`.
//! * [`load_and_apply`]: start-up step: reads `appearance.json` (lenient, default `IosAuto`) and makes the resolved theme active before the first
//!   window exists.
//! * [`apply_and_save`]: what the Settings combo does: make the choice active, write `appearance.json`.
//! * `is_immersive_color_set` and `on_system_setting_changed`: `WM_SETTINGCHANGE` "ImmersiveColorSet" re-resolves `IosAuto`.
//! * `repaint_all_windows`: the windows of the UI thread get the light/dark title bar of the new theme and are invalidated (painted by the message loop).
//!   (The main window's overlay rebuilds itself through `pr_app::theme::on_changed`, see `shell_overlay::main_window`; native dialogs read the
//!   palette at paint time and rebuild their brushes on the next colour message.)
//!
//! The file is only ever written with the choice name; paths are never logged (they hold the user name).

use std::io;

use pr_app::theme::{self, SystemThemeSource, Theme, ThemeChoice};
use pr_core::app_paths::AppPaths;
use pr_core::io::physical::PhysicalFileSystem;
use pr_core::settings::appearance;

use crate::recycle_bin_settings::{RegistryHive, RegistryValue, read_registry_value};

/// The registry key of the Windows personalization settings (under `HKEY_CURRENT_USER`).
pub const PERSONALIZE_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize";
/// The DWORD under [`PERSONALIZE_KEY`]: non-zero = apps use the light theme.
pub const APPS_USE_LIGHT_THEME: &str = "AppsUseLightTheme";
/// The `lParam` text of `WM_SETTINGCHANGE` when the user switches Windows between light and dark.
pub const IMMERSIVE_COLOR_SET: &str = "ImmersiveColorSet";

/// A registry read to the light/dark answer (pure): a DWORD is light when non-zero; a missing value, another type or an error is "cannot tell".
pub fn light_from_registry(value: io::Result<Option<RegistryValue>>) -> Option<bool> {
    match value {
        Ok(Some(RegistryValue::Dword(v))) => Some(v != 0),
        _ => None,
    }
}

/// The real Windows light/dark state.
#[derive(Debug, Clone, Copy, Default)]
pub struct RegistrySystemTheme;

impl SystemThemeSource for RegistrySystemTheme {
    fn apps_use_light_theme(&self) -> Option<bool> {
        light_from_registry(read_registry_value(
            RegistryHive::CurrentUser,
            PERSONALIZE_KEY,
            APPS_USE_LIGHT_THEME,
        ))
    }
}

/// Start-up: reads `appearance.json` next to `config.json` (missing, unreadable or invalid = `IosAuto`), resolves it with the real Windows state
/// and makes it the active theme. Returns the theme now in force. Call before the first window is created.
pub fn load_and_apply(paths: &AppPaths) -> Theme {
    let choice = appearance::load(&PhysicalFileSystem, &appearance::appearance_path(paths));
    theme::apply_choice(choice, &RegistrySystemTheme)
}

/// The Settings combo: makes `choice` active (the change handlers fire) and writes `appearance.json` (cheap and atomic). The theme is active even
/// when the write fails; the error is returned for the caller to log without a path.
pub fn apply_and_save(paths: &AppPaths, choice: ThemeChoice) -> (Theme, io::Result<()>) {
    let theme = theme::apply_choice(choice, &RegistrySystemTheme);
    // Every open window re-applies its frame (dark/light bar, colours, corners) for the new theme.
    repaint_all_windows();
    let saved = appearance::save(&PhysicalFileSystem, &appearance::appearance_path(paths), choice);
    (theme, saved)
}

/// Whether the `lParam` text of a `WM_SETTINGCHANGE` is the light/dark switch (ordinal, case-insensitive).
pub fn is_immersive_color_set(text: &str) -> bool {
    text.trim_end_matches('\0').eq_ignore_ascii_case(IMMERSIVE_COLOR_SET)
}

/// `WM_SETTINGCHANGE` with `lparam_text`: when it is "ImmersiveColorSet" and the choice is `IosAuto`, re-resolves it against the registry; the
/// windows are repainted when the theme changed. Returns the new theme in that case.
pub fn on_system_setting_changed(lparam_text: &str) -> Option<Theme> {
    if !is_immersive_color_set(lparam_text) {
        return None;
    }
    let changed = theme::reresolve_for_system_change(&RegistrySystemTheme);
    if changed.is_some() {
        repaint_all_windows();
    }
    changed
}

/// The text `lparam` of a `WM_SETTINGCHANGE` points to; `None` for 0 or text that is not valid UTF-16. Only meaningful when `wParam` is 0 (a
/// broadcast of a named setting); callers check that first.
pub fn lparam_text(lparam: isize) -> Option<String> {
    if lparam == 0 {
        return None;
    }
    // SAFETY: for WM_SETTINGCHANGE with wParam 0, lParam is 0 or a pointer to a NUL-terminated UTF-16 string that stays valid for the duration of
    // this synchronous message; the caller only calls this from the handler of that message.
    unsafe { windows::core::PCWSTR(lparam as *const u16).to_string().ok() }
}

/// Gives every top-level window of the calling (UI) thread the title bar of the active theme and invalidates it with all its children. Windows
/// that vanish while walking are skipped. UI thread only.
pub fn repaint_all_windows() {
    use windows::Win32::Foundation::{HWND, LPARAM};
    use windows::Win32::Graphics::Gdi::{RDW_ALLCHILDREN, RDW_ERASE, RDW_FRAME, RDW_INVALIDATE, RedrawWindow};
    use windows::Win32::System::Threading::GetCurrentThreadId;
    use windows::Win32::UI::WindowsAndMessaging::EnumThreadWindows;
    use windows::core::BOOL;

    // SAFETY: an `EnumThreadWindows` callback with the `WNDENUMPROC` signature; it only uses the `hwnd` the OS hands it (the calls below validate it),
    // ignores `lparam` and returns a plain `BOOL`.
    unsafe extern "system" fn visit(hwnd: HWND, _lparam: LPARAM) -> BOOL {
        let handle = hwnd.0 as isize;
        let _ = crate::host::main_window::windowing::apply_title_bar(handle, None);
        // SAFETY: `hwnd` is a window handle EnumThreadWindows just handed out; a null rectangle and region invalidate the whole window (painted later by the message loop,
        // never re-entrantly from a dialog handler), and the call fails harmlessly when the window is destroyed in the meantime.
        let _ = unsafe {
            RedrawWindow(
                Some(hwnd),
                None,
                None,
                RDW_ERASE | RDW_FRAME | RDW_INVALIDATE | RDW_ALLCHILDREN,
            )
        };
        BOOL(1)
    }

    // SAFETY: the callback is an `extern "system"` function with no captured state and the thread id is the caller's own.
    let _ = unsafe { EnumThreadWindows(GetCurrentThreadId(), Some(visit), LPARAM(0)) };
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn light_from_registry_maps_dwords_and_everything_else_to_unknown() {
        assert_eq!(light_from_registry(Ok(Some(RegistryValue::Dword(1)))), Some(true));
        assert_eq!(light_from_registry(Ok(Some(RegistryValue::Dword(0)))), Some(false));
        assert_eq!(light_from_registry(Ok(Some(RegistryValue::Dword(7)))), Some(true));
        assert_eq!(light_from_registry(Ok(Some(RegistryValue::Other))), None);
        assert_eq!(light_from_registry(Ok(None)), None);
        assert_eq!(light_from_registry(Err(io::Error::other("denied"))), None);
    }

    #[test]
    fn immersive_color_set_is_matched_ordinally_ignoring_case_and_the_terminator() {
        assert!(is_immersive_color_set("ImmersiveColorSet"));
        assert!(is_immersive_color_set("immersivecolorset\0"));
        assert!(!is_immersive_color_set("Environment"));
        assert!(!is_immersive_color_set(""));
        assert!(!is_immersive_color_set("ImmersiveColorSet2"));
    }

    #[test]
    fn a_setting_change_that_is_not_the_colour_set_does_nothing() {
        assert_eq!(on_system_setting_changed("intl"), None);
    }

    // The registry read is the real one: only the shape of the answer is checked, not the user's setting.
    #[test]
    #[ignore = "native: reads the real HKCU Personalize key"]
    fn registry_system_theme_reads_without_failing() {
        let _ = RegistrySystemTheme.apps_use_light_theme();
    }
}
