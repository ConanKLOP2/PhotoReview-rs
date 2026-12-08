//! Port of `NativeDialog.cs` lines 802 to 817 (`DrawOwnerItem`) and the colouring cases of `HandleMessage` (lines 591 to 599 `WM_SETCURSOR`, 639 to 666 the
//! `WM_CTLCOLOR*` family), plus the creation of the two brushes of `InitializeDialog` (lines 981 and 982), baseline `d92d6aae`. Unit W8-18k.
//! Contract: `contracts/W8-18k.md`.
//!
//! The dark look of the dialog itself: the background and the text of every control kind come from the `WM_CTLCOLOR*` answers (the controls lost their visual
//! style, `chrome.rs`), owner-draw list boxes are painted by `ListBoxControl::draw_item`, and a busy dialog shows the wait cursor everywhere.
use std::cell::{Cell, RefCell};

use super::core::{ListItemText, NativeDialog};
use crate::dialogs::native::chrome::DialogColors;
use crate::dialogs::native::controls::basic::ListBoxControl;
use crate::win32::structs::{Hdc, Hgdi, Hwnd, Lparam, Lresult, Wparam};
use crate::win32::{api::user32, dialog_native};
use windows::Win32::UI::Controls::DRAWITEMSTRUCT;

const _: () = {
    assert!(std::mem::size_of::<DRAWITEMSTRUCT>() == 64);
    assert!(std::mem::offset_of!(DRAWITEMSTRUCT, CtlID) == 4);
    assert!(std::mem::offset_of!(DRAWITEMSTRUCT, itemID) == 8);
    assert!(std::mem::offset_of!(DRAWITEMSTRUCT, hwndItem) == 24);
};

/// C# `IdcWait` = `IDC_WAIT` (`32514`).
pub const IDC_WAIT: i32 = 32514;

/// The two solid brushes (C# `_windowBrush`, `_inputBrush`); created at `WM_INITDIALOG`, deleted by `cleanup`.
pub(super) struct DrawState {
    /// C# `_windowBrush`: `DialogColors::window()`.
    pub(super) window_brush: Cell<Hgdi>,
    /// C# `_inputBrush`: `DialogColors::input()`.
    pub(super) input_brush: Cell<Hgdi>,
    /// Rust-only: the `COLORREF` each brush was made from; a theme change makes the next `WM_CTLCOLOR*` rebuild the brush (see `current_brush`).
    pub(super) window_brush_color: Cell<u32>,
    pub(super) input_brush_color: Cell<u32>,
    /// Rust-only: the brush behind a themed scroll bar control (`NativeDialogChrome::scroll_track_color`) and its colour; made on first use.
    pub(super) scroll_brush: Cell<Hgdi>,
    pub(super) scroll_brush_color: Cell<u32>,
    /// Rust-only: the registration with `pr_app::theme::on_changed` that posts [`WM_THEME_CHANGED`] to the dialog; dropped when the dialog is torn down.
    pub(super) theme_subscription: RefCell<Option<pr_app::theme::ChangeSubscription>>,
}

/// Rust-only: `WM_APP + 0x57`, posted to a dialog when the active theme changed (from any thread); the dialog then repaints with the new palette.
pub const WM_THEME_CHANGED: u32 = 0x8000 + 0x57;

impl DrawState {
    /// Both `0`.
    #[cfg_attr(not(test), allow(dead_code))] // `NativeDialog::with_chrome` initialises the cells inline
    pub(super) fn new() -> Self {
        Self {
            window_brush: Cell::new(0),
            input_brush: Cell::new(0),
            window_brush_color: Cell::new(0),
            input_brush_color: Cell::new(0),
            scroll_brush: Cell::new(0),
            scroll_brush_color: Cell::new(0),
            theme_subscription: RefCell::new(None),
        }
    }
}

/// Rust-only: invalidates `hwnd`, its frame and every child (painted later by the message loop). A window that vanished is skipped.
fn redraw_tree(hwnd: Hwnd) {
    use windows::Win32::Foundation::HWND;
    use windows::Win32::Graphics::Gdi::{RDW_ALLCHILDREN, RDW_ERASE, RDW_FRAME, RDW_INVALIDATE, RedrawWindow};
    // SAFETY: a window handle value (the call fails harmlessly for a stale one); a null rectangle and region invalidate the whole window, which the message
    // loop paints later, never re-entrantly from this handler.
    let _ = unsafe {
        RedrawWindow(
            Some(HWND(hwnd as *mut core::ffi::c_void)),
            None,
            None,
            RDW_ERASE | RDW_FRAME | RDW_INVALIDATE | RDW_ALLCHILDREN,
        )
    };
}

/// Rust-only: whether a brush made from `made_from` still fits the colour now wanted (pure; a brush that does not exist yet never fits).
pub(super) fn brush_is_current(brush: Hgdi, made_from: u32, wanted: u32) -> bool {
    brush != 0 && made_from == wanted
}

/// The colours and the brush a `WM_CTLCOLOR*` message asks for (pure decision of `HandleMessage` lines 275 to 302).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CtlColor {
    /// `WM_CTLCOLORDLG`: only the brush (the window brush); no colour call.
    DialogBackground,
    /// `WM_CTLCOLORBTN`, `WM_CTLCOLORMSGBOX`, `WM_CTLCOLORSCROLLBAR`: text `DialogColors::text()`, background `window()`, window brush.
    Button,
    /// `WM_CTLCOLORSTATIC` of a STATIC: text `content.static_text_color(id)`, background `window()`, window brush.
    Static,
    /// `WM_CTLCOLORSTATIC` of a read-only EDIT: text `content.static_text_color(id)`, background `input()`, INPUT brush.
    ReadOnlyEdit,
    /// `WM_CTLCOLOREDIT`, `WM_CTLCOLORLISTBOX`: text `text_strong()`, background `input()`, input brush.
    Input,
}

/// Which colouring a message gets (pure): `WM_CTLCOLORDLG` (`0x0136`) -> `DialogBackground`; `0x0135`, `0x0132`, `0x0137` -> `Button`; `0x0138` -> `ReadOnlyEdit`
/// when `control_is_edit` else `Static`; `0x0133`, `0x0134` -> `Input`; any other message -> `None`.
pub fn ctl_color_kind(message: u32, control_is_edit: bool) -> Option<CtlColor> {
    match message {
        dialog_native::WM_CTLCOLORDLG => Some(CtlColor::DialogBackground),
        dialog_native::WM_CTLCOLORBTN | dialog_native::WM_CTLCOLORMSGBOX | dialog_native::WM_CTLCOLORSCROLLBAR => {
            Some(CtlColor::Button)
        }
        dialog_native::WM_CTLCOLORSTATIC => Some(if control_is_edit {
            CtlColor::ReadOnlyEdit
        } else {
            CtlColor::Static
        }),
        dialog_native::WM_CTLCOLOREDIT | dialog_native::WM_CTLCOLORLISTBOX => Some(CtlColor::Input),
        _ => None,
    }
}

impl NativeDialog {
    /// Creates `window_brush` and `input_brush` (`create_solid_brush(DialogColors::window())` and `input()`), the two lines at the start of `InitializeDialog`
    /// (called by `initialize_dialog`, 18j, right after the icon).
    pub(super) fn create_brushes(&self) {
        let draw = &self.inner.draw;
        let window = DialogColors::window();
        draw.window_brush.set(dialog_native::gdi32::create_solid_brush(window));
        draw.window_brush_color.set(window);
        let input = DialogColors::input();
        draw.input_brush.set(dialog_native::gdi32::create_solid_brush(input));
        draw.input_brush_color.set(input);
        self.subscribe_theme_changes();
    }

    /// Rust-only: registers for theme changes; the handler only posts [`WM_THEME_CHANGED`] to this dialog (it may run on any thread). A dialog that is
    /// already subscribed keeps its registration.
    fn subscribe_theme_changes(&self) {
        let hwnd = self.hwnd();
        let mut slot = self.inner.draw.theme_subscription.borrow_mut();
        if hwnd == 0 || slot.is_some() {
            return;
        }
        *slot = Some(pr_app::theme::on_changed(move || {
            // SAFETY: no pointer travels in the message (both parameters are 0); posting to a window that is gone fails harmlessly.
            let _ = unsafe { user32::post_message(hwnd, WM_THEME_CHANGED, 0, 0) };
        }));
    }

    /// Rust-only: `WM_THEME_CHANGED`: the tooltip takes the colours of the new theme, the scroll bars take its theme, the content may re-apply the colours it set by message (list view
    /// grids), the title bar follows the theme and the whole window tree is repainted (the hand painter and the `WM_CTLCOLOR*` answers read the palette at
    /// paint time; the brushes are rebuilt by `current_brush`).
    pub(super) fn on_theme_changed(&self) {
        let hwnd = self.hwnd();
        if hwnd == 0 {
            return;
        }
        self.apply_tooltip_colors();
        // A copy: `SetWindowTheme` sends messages, so no borrow may be held across it.
        let controls = self.inner.controls.chrome_controls.borrow().clone();
        self.inner.chrome.retheme_scroll_bars(&controls);
        self.inner.content.on_theme_changed(self);
        let _ = crate::host::main_window::windowing::apply_title_bar(hwnd, None);
        // Rust-only (P-494): the side padding of the iOS edit boxes depends on the theme, so their frames are recalculated.
        for control in self.inner.controls.chrome_controls.borrow().clone() {
            if control.class == crate::dialogs::native::template::DialogControlClass::Edit {
                crate::dialogs::native::edit_centering::refresh(control.hwnd);
            }
        }
        redraw_tree(hwnd);
    }

    /// Rust-only: drops the theme subscription (teardown).
    pub(super) fn unsubscribe_theme_changes(&self) {
        drop(self.inner.draw.theme_subscription.borrow_mut().take());
    }

    /// Rust-only: the brush for `wanted`, rebuilt first when the active theme (or a high-contrast switch) changed the colour since it was made. An
    /// old brush is deleted only after the new one exists; a failed creation keeps the old brush (a wrong colour is better than none).
    fn current_brush(brush: &Cell<Hgdi>, made_from: &Cell<u32>, wanted: u32) -> Hgdi {
        if brush_is_current(brush.get(), made_from.get(), wanted) {
            return brush.get();
        }
        let fresh = dialog_native::gdi32::create_solid_brush(wanted);
        if fresh == 0 {
            return brush.get();
        }
        let old = brush.replace(fresh);
        made_from.set(wanted);
        if old != 0 {
            let _ = dialog_native::gdi32::delete_object(old);
        }
        fresh
    }

    /// C# `DrawOwnerItem(drawItem)` (lines 802 to 817), the `WM_DRAWITEM` case; `true` = handled (the router answers `1`). `lparam == 0` -> `false`. `lparam` is
    /// a `*const DRAWITEMSTRUCT` (SAFETY: valid for the message). `id = ctlID`, `item_id = itemID as i32` (`-1` for an empty list or the area below the last row),
    /// `control = hwndItem`. `item = item_id >= 0 ? content.list_item_text(self, id, item_id) : ListItemText::default()`; `font = control != 0 ?
    /// WM_GETFONT(control) : 0`; `ListBoxControl::draw_item(&draw, &item.text, item.badge.as_deref(), font, dx(4), subtitle, badge_color)` where `subtitle` and
    /// `badge_color` come from the hooks only for `item_id >= 0`. All hooks run with no borrow held.
    pub(super) fn draw_owner_item(&self, lparam: Lparam) -> bool {
        if lparam == 0 {
            return false;
        }
        // SAFETY: WM_DRAWITEM supplies a valid DRAWITEMSTRUCT for the duration of this synchronous call.
        let draw = unsafe { &*(lparam as *const DRAWITEMSTRUCT) };
        let id = draw.CtlID as i32;
        let item_id = draw.itemID as i32;
        let control = draw.hwndItem.0 as Hwnd;
        // Rust-only: the rows of a sideways-scrolling list are drawn from their cells.
        if item_id >= 0
            && let Some(cells) = self.inner.content.list_row_cells(self, id, item_id)
        {
            let font = if control != 0 {
                // SAFETY: WM_GETFONT has no pointer arguments; control comes from this DRAWITEMSTRUCT.
                unsafe { dialog_native::user32::send_message(control, dialog_native::WM_GETFONT, 0, 0) }
            } else {
                0
            };
            let extent = if control != 0 {
                // SAFETY: LB_GETHORIZONTALEXTENT has no arguments; control comes from this DRAWITEMSTRUCT.
                unsafe {
                    dialog_native::user32::send_message(
                        control,
                        crate::win32::control_constants::LB_GETHORIZONTALEXTENT,
                        0,
                        0,
                    ) as i32
                }
            } else {
                0
            };
            let pad = crate::dialogs::native::painter::look::row_pad_x(
                &crate::dialogs::native::painter::look::Look::active(),
                self.dx(4),
            );
            ListBoxControl::draw_line(draw, &cells, extent, font, pad);
            return true;
        }
        let item = if item_id >= 0 {
            self.inner.content.list_item_text(self, id, item_id)
        } else {
            ListItemText::default()
        };
        let font = if control != 0 {
            // SAFETY: WM_GETFONT has no pointer arguments; control comes from this DRAWITEMSTRUCT.
            unsafe { dialog_native::user32::send_message(control, dialog_native::WM_GETFONT, 0, 0) }
        } else {
            0
        };
        let subtitle = (item_id >= 0)
            .then(|| self.inner.content.list_item_subtitle(self, id, item_id))
            .flatten();
        let badge_color = (item_id >= 0)
            .then(|| self.inner.content.list_item_badge_color(self, id, item_id))
            .flatten();
        ListBoxControl::draw_item(
            draw,
            &item.text,
            item.badge.as_deref(),
            font,
            // Rust-only: the iOS themes pad the rows by `padding_scale`; classic stays `dx(4)`.
            crate::dialogs::native::painter::look::row_pad_x(
                &crate::dialogs::native::painter::look::Look::active(),
                self.dx(4),
            ),
            subtitle.as_deref(),
            badge_color,
        );
        true
    }

    /// The `WM_CTLCOLOR*` cases: `Some(brush)` is the router's return value (the OS reads it as the brush handle), `None` = not a colour message. `kind =
    /// ctl_color_kind(message, is_edit(lparam))` (the edit test only for `WM_CTLCOLORSTATIC`); then `set_text_color(wparam as Hdc, ..)` and `set_bk_color(..)` as the
    /// kind says, and the brush. `wparam` is the control's DC.
    pub(super) fn on_ctl_color(&self, message: u32, wparam: Wparam, lparam: Lparam) -> Option<Lresult> {
        let is_edit = message == dialog_native::WM_CTLCOLORSTATIC && Self::is_edit(lparam as Hwnd);
        let kind = ctl_color_kind(message, is_edit)?;
        let dc = wparam as Hdc;
        let draw = &self.inner.draw;
        if message == dialog_native::WM_CTLCOLORSCROLLBAR
            && let Some(track) = self.inner.chrome.scroll_track_color()
        {
            dialog_native::gdi32::set_bk_color(dc, track);
            return Some(Self::current_brush(&draw.scroll_brush, &draw.scroll_brush_color, track) as Lresult);
        }
        let window_brush = Self::current_brush(&draw.window_brush, &draw.window_brush_color, DialogColors::window());
        let input_brush = Self::current_brush(&draw.input_brush, &draw.input_brush_color, DialogColors::input());
        let brush = match kind {
            CtlColor::DialogBackground => window_brush,
            CtlColor::Button => {
                dialog_native::gdi32::set_text_color(dc, DialogColors::text());
                dialog_native::gdi32::set_bk_color(dc, DialogColors::window());
                window_brush
            }
            CtlColor::Static | CtlColor::ReadOnlyEdit => {
                let id = dialog_native::user32::get_dlg_ctrl_id(lparam as Hwnd);
                let text = self.inner.content.static_text_color(self, id);
                dialog_native::gdi32::set_text_color(dc, text);
                let (background, brush) = if kind == CtlColor::ReadOnlyEdit {
                    (DialogColors::input(), input_brush)
                } else {
                    (DialogColors::window(), window_brush)
                };
                dialog_native::gdi32::set_bk_color(dc, background);
                brush
            }
            CtlColor::Input => {
                dialog_native::gdi32::set_text_color(dc, DialogColors::text_strong());
                dialog_native::gdi32::set_bk_color(dc, DialogColors::input());
                input_brush
            }
        };
        Some(brush as Lresult)
    }

    /// The `WM_SETCURSOR` case (lines 591 to 599): `content.wait_cursor()` -> `set_cursor(load_system_cursor(IDC_WAIT))` (an `Err` keeps the cursor),
    /// `SetWindowLongPtr(hwnd, DWLP_MSGRESULT, 1)` and answer `1`; else `0` (default processing).
    pub(super) fn on_set_cursor(&self, hwnd: Hwnd) -> Lresult {
        if !self.inner.content.wait_cursor() {
            return 0;
        }
        if let Ok(cursor) = user32::load_system_cursor(IDC_WAIT) {
            user32::set_cursor(cursor);
        }
        // SAFETY: DWLP_MSGRESULT is the dialog's result slot; the WM_SETCURSOR answer is the integer 1.
        unsafe { user32::set_window_long_ptr(hwnd, dialog_native::DWLP_MSGRESULT, 1) };
        1
    }
}

#[cfg(test)]
mod tests {
    use super::DrawState;

    // C#: NativeDialog.InitializeDialog starts with no owned brushes.
    #[test]
    fn draw_state_starts_empty() {
        let state = DrawState::new();
        assert_eq!(state.window_brush.get(), 0);
        assert_eq!(state.input_brush.get(), 0);
    }

    // Rust-only: the theme-changed message must not collide with the WM_APP messages other dialogs use (settings 0x35/0x36, benchmark 0x42/0x43, recovery 1).
    #[test]
    fn theme_changed_message_is_a_private_wm_app_message_of_its_own() {
        use crate::win32::messages::WM_APP;
        assert_eq!(super::WM_THEME_CHANGED, WM_APP + 0x57);
        for taken in [0x35, 0x36, 0x42, 0x43, 1] {
            assert_ne!(super::WM_THEME_CHANGED, WM_APP + taken);
        }
        const { assert!(super::WM_THEME_CHANGED < 0xC000) }; // inside the WM_APP range
    }

    // Rust-only: a brush follows the colour it was made from.
    #[test]
    fn brush_is_current_only_when_it_exists_and_has_the_wanted_colour() {
        assert!(super::brush_is_current(5, 0x11, 0x11));
        assert!(!super::brush_is_current(5, 0x11, 0x22), "colour changed (theme switch)");
        assert!(!super::brush_is_current(0, 0x11, 0x11), "no brush yet");
    }
}
