//! Port of `PhotoReview.Shell.Win32/Dialogs/Native/NativeDialogChrome.cs` (156 lines, baseline `d92d6aae`). Unit W8-18d. Contract: `contracts/W8-18d.md`.
//!
//! The dark look of the native dialogs, independent of the system theme: the title bar (`DWMWA_USE_IMMERSIVE_DARK_MODE`, through
//! `host::main_window::windowing::apply_title_bar`), every control loses its visual style (`SetWindowTheme("", "")` = classic look) and is then hand-painted with
//! the `Dark.*` palette by the chrome painter (W8-18l..18n). The dialog background, static text and edit boxes are coloured by the `WM_CTLCOLOR*` answers of the
//! dialog itself (W8-18h..18k). Never fails: a missing function leaves the classic look.
//!
//! Rust-only difference (PARITY `X-dialogs-scrollbar-theme`, ADR-D-2026-12-07-dialog-scroll-bar-theme): the controls that own a scroll bar (and the drop-down list
//! of a combo box) are NOT left classic: they get the documented-name theme of [`scroll_theme_for`] (`DarkMode_Explorer` for the dark themes, `Explorer` for iOS
//! light) so the scroll bar matches the dialog. The control body is still coloured by `WM_CTLCOLOR*`, owner draw or `LVM_SETBKCOLOR` (a list view is guarded so that only its scroll bars take the theme,
//! [`ChromeOs::keep_list_view_body`]). In high-contrast mode, and
//! with a `ChromeOs` whose `scroll_theme` is `None`, every call is the C# one.
//!
//! Three C# items: `INativeDialogChrome` (trait `NativeDialogChrome`), `DialogColors` (COLORREFs of the dark palette) and `DarkDialogChrome`.
//!
//! Seams (D-W8B5-202): the C# `DarkDialogChrome` calls the static `NativeDialogChromePainter` and three OS helpers. Rust cannot name the painter (W8-18l, a later
//! unit that depends on this one), so the painter is the trait `ChromePainter`, implemented by the painter group; the OS helpers are the trait `ChromeOs`
//! (precedent: `host::message_loop::LoopOs`), so the whole decision logic is tested without a window.
use std::fmt;
use std::rc::Rc;

use super::template::DialogControlClass;
use crate::win32::comctl::common_controls::{def_subclass_proc, remove_window_subclass, set_window_subclass};
use crate::win32::structs::Hwnd;

/// A child control that was created (C# `DialogChromeControl(Hwnd, Class)`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DialogChromeControl {
    /// The control window.
    pub hwnd: Hwnd,
    /// Its class.
    pub class: DialogControlClass,
}

/// C# `INativeDialogChrome`: the dark-mode seam of a dialog. The production implementation is `DarkDialogChrome`; tests record the calls to check the "dark
/// flags" without looking at pixels. Called EXACTLY ONCE per dialog, at `WM_INITDIALOG`.
pub trait NativeDialogChrome {
    /// C# `Apply(dialog, controls)`: title bar, dialog subclass, and the theme + painter of every control.
    fn apply(&self, dialog: Hwnd, controls: &[DialogChromeControl]);

    /// C# `ApplyControls(dialog, controls)` (default interface method): controls created AFTER `apply` (the Settings pages create theirs lazily): only the
    /// control theme and painter, never the title bar. The default calls `apply` (what the test recorder wants).
    fn apply_controls(&self, dialog: Hwnd, controls: &[DialogChromeControl]) {
        self.apply(dialog, controls)
    }

    /// Rust-only: the theme changed while the dialog is open: re-apply the scroll-bar theme of `controls` (never a painter, never the title bar). The default
    /// does nothing.
    fn retheme_scroll_bars(&self, controls: &[DialogChromeControl]) {
        let _ = controls;
    }

    /// Rust-only: the `COLORREF` of the track of a themed scroll bar control now, for the `WM_CTLCOLORSCROLLBAR` brush; `None` = the C# window brush.
    fn scroll_track_color(&self) -> Option<u32> {
        None
    }
}

/// C# `DialogColors`: `COLORREF` values (`0x00BBGGRR`) of the dark palette (`pr_app::overlay::palette`, the same table as the overlay).
#[derive(Debug, Clone, Copy)]
pub struct DialogColors;

impl DialogColors {
    /// `Dark.Window` (C# `Window`).
    pub fn window() -> u32 {
        Self::from_key("Dark.Window").unwrap_or(0)
    }

    /// `Dark.Input` (C# `Input`).
    pub fn input() -> u32 {
        Self::from_key("Dark.Input").unwrap_or(0)
    }

    /// `Dark.WindowText` (C# `Text`).
    pub fn text() -> u32 {
        Self::from_key("Dark.WindowText").unwrap_or(0)
    }

    /// `Dark.TextStrong` (C# `TextStrong`).
    pub fn text_strong() -> u32 {
        Self::from_key("Dark.TextStrong").unwrap_or(0)
    }

    /// `Dark.TextSecondary` (C# `TextSecondary`).
    pub fn text_secondary() -> u32 {
        Self::from_key("Dark.TextSecondary").unwrap_or(0)
    }

    /// `Dark.Warning` (C# `Warning`).
    pub fn warning() -> u32 {
        Self::from_key("Dark.Warning").unwrap_or(0)
    }

    /// C# `FromKey(key)` with the C# `KeyNotFoundException` turned into `None` (as `overlay::palette::get`): the colour of a `Dark.*` key as a `COLORREF`.
    ///
    /// Divergence from C# (P-XX, accessibility): while a Windows high-contrast theme is on, the answer is the user's system colour for the role of the key
    /// (see [`system_color_index`]) instead of the fixed dark value. The key must still exist in the palette.
    pub fn from_key(key: &str) -> Option<u32> {
        if crate::win32::high_contrast::is_high_contrast() {
            return Self::from_key_with_system(key, Some(&crate::win32::high_contrast::sys_color));
        }
        Self::from_key_with_system(key, None)
    }

    /// [`from_key`](Self::from_key) with the system colours injected: `system = None` is the dark palette (the C# value), `Some(get_sys_color)` maps the key to
    /// its `COLOR_*` role and returns `get_sys_color(index)`. `None` for a key that is not in the palette.
    pub fn from_key_with_system(key: &str, system: Option<&dyn Fn(i32) -> u32>) -> Option<u32> {
        let color = pr_app::overlay::palette::get(key)?;
        if let Some(get_sys_color) = system {
            return Some(get_sys_color(system_color_index(key)));
        }
        Some(Self::to_color_ref(color.r, color.g, color.b))
    }

    /// C# `ToColorRef(r, g, b)`: `round(r * 255) | round(g * 255) << 8 | round(b * 255) << 16`. `r * 255` is a single-precision product, the rounding is
    /// `Math.Round` (to even), the cast to `uint` is the C# one.
    pub fn to_color_ref(r: f32, g: f32, b: f32) -> u32 {
        fn channel(value: f32) -> u32 {
            ((value * 255.0_f32) as f64).round_ties_even() as u32
        }
        channel(r) | (channel(g) << 8) | (channel(b) << 16)
    }
}

/// `COLOR_WINDOW`.
pub const COLOR_WINDOW: i32 = 5;
/// `COLOR_WINDOWTEXT`.
pub const COLOR_WINDOWTEXT: i32 = 8;
/// `COLOR_HIGHLIGHT`.
pub const COLOR_HIGHLIGHT: i32 = 13;
/// `COLOR_BTNFACE`.
pub const COLOR_BTNFACE: i32 = 15;

/// The system colour role (`COLOR_*` index) a `Dark.*` key plays in high-contrast mode: backgrounds and panels -> `COLOR_WINDOW`; buttons -> `COLOR_BTNFACE`;
/// accent and selection -> `COLOR_HIGHLIGHT`; every border, grid line and all text (including the muted shades, which a high-contrast theme must not dim) ->
/// `COLOR_WINDOWTEXT`, so text and lines always contrast with the backgrounds the theme chose.
pub fn system_color_index(key: &str) -> i32 {
    match key {
        "Dark.Window"
        | "Dark.Input"
        | "Dark.Panel"
        | "Dark.Surface"
        | "Dark.Backdrop"
        | "Dark.Canvas"
        | "Dark.Tooltip"
        | "Dark.RowAlt"
        | "Dark.Overlay"
        | "Dark.ScrollTrack"
        | "Dark.SuccessBackground"
        | "Dark.ErrorBackground" => COLOR_WINDOW,
        "Dark.Button" | "Dark.ButtonHover" | "Dark.ButtonPressed" => COLOR_BTNFACE,
        "Dark.Accent" | "Dark.AccentHover" | "Dark.Selection" => COLOR_HIGHLIGHT,
        _ => COLOR_WINDOWTEXT,
    }
}

/// The painter of the hand-drawn controls (C# static `NativeDialogChromePainter`, W8-18l..18n). Implemented by the painter group; the chrome only decides WHICH
/// controls get it.
pub trait ChromePainter {
    /// C# `AttachDialog(dialog)`: subclass the dialog so the custom draw of its list views is corrected (idempotent). `false` when it could not be attached.
    fn attach_dialog(&self, dialog: Hwnd) -> bool;

    /// C# `Attach(hwnd, KindFor(hwnd, class))`: attach the hand painter chosen for this control (by class and current window style; idempotent). `false` for
    /// the kind `None` (no hand painter) or when it could not be attached.
    fn attach_control(&self, hwnd: Hwnd, class: DialogControlClass) -> bool;

    /// C# `Attach(header, ChromePaintKind.HeaderFiller)`: the list view header, whose leftover area right of the last column is repainted dark.
    fn attach_header_filler(&self, header: Hwnd) -> bool;
}

/// The OS queries and effects of `DarkDialogChrome` that are not `SetWindowTheme` (`SetWindowTheme` is the closure `SetThemeFn`).
pub trait ChromeOs {
    /// C# `TitleBar.Apply(dialog)`: dark title bar (result = whether the OS took the dark-mode attribute; information only).
    fn apply_title_bar(&self, dialog: Hwnd) -> bool;

    /// C# `ComboBoxControl.ListWindow(combo)`: the drop-down list window of a combo box, `0` when it cannot be read.
    fn combo_list_window(&self, combo: Hwnd) -> Hwnd;

    /// C# `User32.SendMessage(listView, LVM_GETHEADER, 0, 0)`: the header window of a list view, `0` when none.
    fn list_view_header(&self, list_view: Hwnd) -> Hwnd;

    /// Rust-only: the `GWL_STYLE` of a control (`0` when unknown), for [`wants_scroll_theme`].
    fn window_style(&self, hwnd: Hwnd) -> u32 {
        let _ = hwnd;
        0
    }

    /// Rust-only: the theme name for the scroll bars now, `None` = leave them classic (the C# behaviour, also the default of this trait).
    fn scroll_theme(&self) -> Option<&'static str> {
        None
    }

    /// Rust-only: makes a list view ignore later `WM_THEMECHANGED`, so a scroll theme set afterwards draws only its scroll bars and the body stays classic.
    /// Called after the classic call and before the scroll theme. The default does nothing.
    fn keep_list_view_body(&self, list_view: Hwnd) {
        let _ = list_view;
    }
}

/// The real `ChromeOs`: `host::main_window::windowing::apply_title_bar(dialog, None)`, `chrome::combo_list_window`, and `LVM_GETHEADER` through
/// `win32::dialog_native::user32::send_message`.
#[derive(Debug, Clone, Copy, Default)]
pub struct Win32ChromeOs;

impl ChromeOs for Win32ChromeOs {
    fn apply_title_bar(&self, dialog: Hwnd) -> bool {
        crate::host::main_window::windowing::apply_title_bar(dialog, None)
    }

    fn combo_list_window(&self, combo: Hwnd) -> Hwnd {
        combo_list_window(combo)
    }

    fn window_style(&self, hwnd: Hwnd) -> u32 {
        crate::win32::api::user32::get_window_long_ptr(hwnd, crate::win32::messages::GWL_STYLE) as u32
    }

    fn scroll_theme(&self) -> Option<&'static str> {
        scroll_theme_for(pr_app::theme::active(), crate::win32::high_contrast::is_high_contrast())
    }

    fn keep_list_view_body(&self, list_view: Hwnd) {
        if list_view != 0 {
            // SAFETY: `keep_body_proc` is a `'static` SUBCLASSPROC that uses no reference data and removes itself at `WM_NCDESTROY`.
            let _ = unsafe { set_window_subclass(list_view, keep_body_proc, KEEP_BODY_SUBCLASS_ID, 0) };
        }
    }

    fn list_view_header(&self, list_view: Hwnd) -> Hwnd {
        if list_view == 0 {
            return 0;
        }
        // SAFETY: LVM_GETHEADER takes no pointer arguments.
        unsafe {
            crate::win32::dialog_native::user32::send_message(
                list_view,
                crate::win32::control_constants::LVM_GETHEADER,
                0,
                0,
            ) as Hwnd
        }
    }
}

/// The subclass id of [`keep_body_proc`] ("PRLV").
const KEEP_BODY_SUBCLASS_ID: usize = 0x5052_4C56;

/// Swallows `WM_THEMECHANGED` of a list view. `SetWindowTheme(DarkMode_Explorer / Explorer)` on a list view would otherwise restyle its whole body (column
/// divider lines over the empty area, its own selection box instead of the `Dark.Selection` fill of the custom draw); the scroll bars are non-client and take
/// the new theme anyway. The list view keeps the "no theme" state of the classic call made before.
///
/// # Safety
/// Only the OS calls it, as the subclass procedure installed by `Win32ChromeOs::keep_list_view_body`.
unsafe extern "system" fn keep_body_proc(
    hwnd: Hwnd,
    message: u32,
    wparam: usize,
    lparam: isize,
    id: usize,
    _ref_data: usize,
) -> isize {
    const WM_THEMECHANGED: u32 = 0x031A;
    const WM_NCDESTROY: u32 = 0x0082;
    if message == WM_THEMECHANGED {
        return 0;
    }
    if message == WM_NCDESTROY {
        remove_window_subclass(hwnd, keep_body_proc, id);
    }
    // SAFETY: called from a subclass procedure with its own message parameters.
    unsafe { def_subclass_proc(hwnd, message, wparam, lparam) }
}

/// The drop-down list window of a combo box (`GetComboBoxInfo`, field `hwndList`), `0` for `combo == 0` or when the call fails. The single implementation:
/// `ComboBoxControl::list_window` (W8-18f) forwards here.
pub fn combo_list_window(combo: Hwnd) -> Hwnd {
    if combo == 0 {
        return 0;
    }
    crate::win32::comctl::user32::get_combo_box_info(combo).map_or(0, |info| info.hwndList.0 as isize)
}

/// C# `DarkDialogChrome.ClassicTheme`: `""` = no theme (classic look). BOTH the sub-app name and the sub-id list are empty; an empty app name alone falls back
/// to the light default theme.
pub const CLASSIC_THEME: &str = "";

/// C# `DarkDialogChrome.ThemeFor(controlClass)`: `Some(CLASSIC_THEME)` for Button, Edit, ListBox, ScrollBar, ComboBox, ListView, Progress and Trackbar (they
/// have a hand painter or a flat border); `None` = leave alone (Static: its text is coloured by `WM_CTLCOLORSTATIC`).
pub fn theme_for(class: DialogControlClass) -> Option<&'static str> {
    match class {
        DialogControlClass::Static => None,
        _ => Some(CLASSIC_THEME),
    }
}

/// C# `DarkDialogChrome.ThemeForControl(hwnd, controlClass)`: today only the class matters; the signature stays so the Settings pages can call it.
pub fn theme_for_control(hwnd: Hwnd, class: DialogControlClass) -> Option<&'static str> {
    let _ = hwnd;
    theme_for(class)
}

/// Rust-only: the theme that draws the scroll bars of a dialog: `None` in high contrast (the system look must win), `DarkMode_Explorer` for the dark themes,
/// `Explorer` for iOS light. Only documented `SetWindowTheme` is used with these names (no uxtheme ordinal); a Windows without `DarkMode_Explorer` keeps a
/// light bar.
pub fn scroll_theme_for(theme: pr_app::theme::Theme, high_contrast: bool) -> Option<&'static str> {
    if high_contrast {
        None
    } else if theme.is_light() {
        Some("Explorer")
    } else {
        Some("DarkMode_Explorer")
    }
}

/// Rust-only: the track colour of the scroll bar that [`scroll_theme_for`] names (grey, so `COLORREF` and RGB agree). The themed `SCROLLBAR` control fills
/// part of its track with the `WM_CTLCOLORSCROLLBAR` brush, so that brush must have this colour or the bar looks broken into pieces.
pub fn scroll_track_color_for(theme_name: &str) -> u32 {
    if theme_name == "Explorer" {
        0x00F0_F0F0
    } else {
        0x0017_1717
    }
}

/// Rust-only: whether a control owns a scroll bar that the theme of [`scroll_theme_for`] should draw. `ScrollBar`, `ListView` and `ListBox` always: a list box
/// without `LBS_DISABLENOSCROLL` loses `WS_VSCROLL` at creation and gets it back only when the rows overflow, long after the chrome ran. An `Edit` when its
/// style has `WS_VSCROLL` / `WS_HSCROLL`, or is multi-line with `ES_AUTOVSCROLL` or `ES_READONLY` (its bar may be hidden for now, or shown later: the Recovery
/// path boxes). Everything else: no.
pub fn wants_scroll_theme(class: DialogControlClass, style: u32) -> bool {
    const SCROLL_STYLES: u32 = 0x0020_0000 | 0x0010_0000; // WS_VSCROLL | WS_HSCROLL
    const MULTILINE: u32 = 0x0004; // ES_MULTILINE
    const MAY_SCROLL: u32 = 0x0040 | 0x0800; // ES_AUTOVSCROLL | ES_READONLY
    match class {
        DialogControlClass::ScrollBar | DialogControlClass::ListView | DialogControlClass::ListBox => true,
        DialogControlClass::Edit => style & SCROLL_STYLES != 0 || (style & MULTILINE != 0 && style & MAY_SCROLL != 0),
        _ => false,
    }
}

/// C# `Action<nint, string, string?>`: `(control, sub_app_name, sub_id_list)` for `SetWindowTheme`. The default (`DarkDialogChrome::new`) is
/// `win32::dialog_native::uxtheme::set_window_theme(hwnd, Some(app), ids)` with the `Err` ignored; tests pass a recorder.
pub type SetThemeFn = Box<dyn Fn(Hwnd, &str, Option<&str>)>;

/// C# `DarkDialogChrome : INativeDialogChrome`.
pub struct DarkDialogChrome {
    set_theme: SetThemeFn,
    painter: Rc<dyn ChromePainter>,
    os: Rc<dyn ChromeOs>,
}

impl DarkDialogChrome {
    /// C# `new DarkDialogChrome()` (and `Instance`): real `SetWindowTheme`, real `Win32ChromeOs`, with the production painter given by the caller.
    pub fn new(painter: Rc<dyn ChromePainter>) -> Self {
        Self {
            set_theme: Box::new(|hwnd, app, ids| {
                let _ = crate::win32::dialog_native::uxtheme::set_window_theme(hwnd, Some(app), ids);
            }),
            painter,
            os: Rc::new(Win32ChromeOs),
        }
    }

    /// C# `internal DarkDialogChrome(Action<nint, string, string?> setTheme)` plus the two seams.
    pub fn with_seams(painter: Rc<dyn ChromePainter>, set_theme: SetThemeFn, os: Rc<dyn ChromeOs>) -> Self {
        Self { set_theme, painter, os }
    }
}

impl fmt::Debug for DarkDialogChrome {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DarkDialogChrome").finish_non_exhaustive()
    }
}

impl DarkDialogChrome {
    /// The scroll theme name when this control should get it, `None` = the classic (C#) call.
    fn scroll_theme_of(&self, control: &DialogChromeControl) -> Option<&'static str> {
        let name = self.os.scroll_theme()?;
        wants_scroll_theme(control.class, self.os.window_style(control.hwnd)).then_some(name)
    }
}

impl NativeDialogChrome for DarkDialogChrome {
    /// C# `Apply`: `os.apply_title_bar(dialog)`; `painter.attach_dialog(dialog)`; then the same as `apply_controls`.
    fn apply(&self, dialog: Hwnd, controls: &[DialogChromeControl]) {
        let _ = self.os.apply_title_bar(dialog);
        let _ = self.painter.attach_dialog(dialog);
        self.apply_controls(dialog, controls);
    }

    /// C# `ApplyControls` = `ApplyControlThemes`: per control in order: `set_theme(hwnd, theme, Some(theme))` when `theme_for_control` is `Some`; then
    /// `painter.attach_control(hwnd, class)`; then the parts: ComboBox -> its drop-down list window (when non-zero): `set_theme(list, "", Some(""))`;
    /// ListView -> its header (when non-zero): `set_theme(header, "", Some(""))` then `painter.attach_header_filler(header)`.
    fn apply_controls(&self, dialog: Hwnd, controls: &[DialogChromeControl]) {
        let _ = dialog;
        for control in controls {
            let scroll = self.scroll_theme_of(control);
            // A list view gets the classic call first (it drops the theme data it opened at creation) and only then the guarded scroll theme.
            let list_view = control.class == DialogControlClass::ListView;
            if (scroll.is_none() || list_view)
                && let Some(theme) = theme_for_control(control.hwnd, control.class)
            {
                (self.set_theme)(control.hwnd, theme, Some(theme));
            }
            if let Some(name) = scroll {
                if list_view {
                    self.os.keep_list_view_body(control.hwnd);
                }
                (self.set_theme)(control.hwnd, name, None);
            }
            let _ = self.painter.attach_control(control.hwnd, control.class);
            match control.class {
                DialogControlClass::ComboBox => {
                    let list = self.os.combo_list_window(control.hwnd);
                    if list != 0 {
                        match self.os.scroll_theme() {
                            Some(name) => (self.set_theme)(list, name, None),
                            None => (self.set_theme)(list, CLASSIC_THEME, Some(CLASSIC_THEME)),
                        }
                    }
                }
                DialogControlClass::ListView => {
                    let header = self.os.list_view_header(control.hwnd);
                    if header != 0 {
                        (self.set_theme)(header, CLASSIC_THEME, Some(CLASSIC_THEME));
                        let _ = self.painter.attach_header_filler(header);
                    }
                }
                _ => {}
            }
        }
    }

    fn scroll_track_color(&self) -> Option<u32> {
        self.os.scroll_theme().map(scroll_track_color_for)
    }

    /// Per control that [`wants_scroll_theme`], and per combo drop-down list: the theme of `os.scroll_theme()`, or back to classic when it is now `None`.
    /// Headers, buttons and the other controls are not touched.
    fn retheme_scroll_bars(&self, controls: &[DialogChromeControl]) {
        let name = self.os.scroll_theme();
        let apply = |hwnd: Hwnd| match name {
            Some(name) => (self.set_theme)(hwnd, name, None),
            None => (self.set_theme)(hwnd, CLASSIC_THEME, Some(CLASSIC_THEME)),
        };
        for control in controls {
            if control.class == DialogControlClass::ComboBox {
                let list = self.os.combo_list_window(control.hwnd);
                if list != 0 {
                    apply(list);
                }
            } else if wants_scroll_theme(control.class, self.os.window_style(control.hwnd)) {
                // Also for a list view that had no scroll theme yet (high contrast was on when the dialog opened).
                if control.class == DialogControlClass::ListView && name.is_some() {
                    self.os.keep_list_view_body(control.hwnd);
                }
                apply(control.hwnd);
            }
        }
    }
}
