//! Port of `NativeDialog.cs` lines 974-1028 (`InitializeDialog`, `FirstTabStop`) and 1055-1074 (`CenterSingleLineEdits`).
//! `WM_INITDIALOG` makes a dialog usable: DPI, brushes, controls and chrome, fonts, default button, first layout, initial focus; Tab, Enter and Esc stay with `IsDialogMessage`.
use super::core::NativeDialog;
use crate::dialogs::native::chrome::DialogChromeControl;
use crate::dialogs::native::edit_centering;
use crate::dialogs::native::template::{DialogControlClass, DialogItem};
use crate::host::icons;
use crate::win32::structs::Hwnd;
use crate::win32::{api::user32, dialog_native};

/// `WS_TABSTOP` test of `FirstTabStop` (pure): `(style & 0x00010000) != 0`.
pub fn is_tab_stop(style: u32) -> bool {
    style & 0x0001_0000 != 0
}

/// `WS_DISABLED` bit of a window style.
const WS_DISABLED: u32 = 0x0800_0000;

/// Candidate test of `first_tab_stop` (pure). DIVERGENCE (owner-confirmed): the C# `FirstTabStop` tests only `WS_TABSTOP`, so a disabled first
/// control takes the initial `SetFocus` (which fails and leaves no focus). Here a control with `WS_DISABLED` is skipped.
pub fn is_focusable_tab_stop(style: u32) -> bool {
    is_tab_stop(style) && style & WS_DISABLED == 0
}

impl NativeDialog {
    /// C# `InitializeDialog(hwnd)` (lines 976 to 1014), the `WM_INITDIALOG` handler. Steps, in order (the order is observable: hooks see a half-built dialog):
    /// 1. `modal.hwnd = hwnd`; `metrics.dpi = dpi_for(owner != 0 ? owner : hwnd)`; `host::icons::apply(hwnd, dpi)` (the app icon of the title bar and Alt+Tab).
    /// 2. `create_brushes()`: the window brush and the input brush.
    /// 3. `items = content.items()`. For each item in order: `child = get_dlg_item(hwnd, item.id)`; when non-zero: a `ListView` is `hook_list_view(child)` (`events.rs`),
    ///    the child joins `controls.children`, and `DialogChromeControl { hwnd: child, class }` joins the chrome list.
    /// 4. `apply_fonts()`; `chrome.apply(hwnd, &chrome_list)` (EXACTLY once); `center_single_line_edits(hwnd, &items)`.
    /// 5. `SendMessage(hwnd, DM_SETDEFID, default_button_id, 0)`; `content.on_initialized(self)`.
    /// 6. `size = content.preferred_client_size(self)`; `place_initially(size)`; `laid_out = true`; `run_layout()`.
    /// 7. `focus = initial_focus_id != 0 ? get_dlg_item(hwnd, initial_focus_id) : first_tab_stop()`; non-zero -> `set_focus(focus)`.
    ///
    /// The router answers `0` (FALSE: the focus was set by hand).
    pub(super) fn initialize_dialog(&self, hwnd: Hwnd) {
        self.inner.modal.hwnd.set(hwnd);
        let owner = self.inner.modal.owner.get();
        let dpi = Self::dpi_for(if owner != 0 { owner } else { hwnd });
        self.inner.metrics.dpi.set(dpi);
        let _ = icons::apply(hwnd, dpi);
        self.create_brushes();
        let items = self.inner.content.items();
        let mut chrome = Vec::new();
        for item in &items {
            let child = dialog_native::user32::get_dlg_item(hwnd, item.id);
            if child == 0 {
                continue;
            }
            if item.class == DialogControlClass::ListView {
                self.hook_list_view(child);
            }
            self.inner.controls.children.borrow_mut().push(child);
            chrome.push(DialogChromeControl {
                hwnd: child,
                class: item.class,
            });
        }
        self.apply_fonts();
        self.inner
            .controls
            .chrome_controls
            .borrow_mut()
            .extend_from_slice(&chrome);
        self.inner.chrome.apply(hwnd, &chrome);
        self.center_single_line_edits(hwnd, &items);
        // SAFETY: DM_SETDEFID carries only an integer control ID and no pointers.
        unsafe {
            dialog_native::user32::send_message(
                hwnd,
                dialog_native::DM_SETDEFID,
                self.inner.content.default_button_id() as usize,
                0,
            )
        };
        self.inner.content.on_initialized(self);
        let (width, height) = self.inner.content.preferred_client_size(self);
        self.place_initially(width, height);
        self.inner.modal.laid_out.set(true);
        self.run_layout();
        let focus = if self.inner.content.initial_focus_id() != 0 {
            dialog_native::user32::get_dlg_item(hwnd, self.inner.content.initial_focus_id())
        } else {
            self.first_tab_stop()
        };
        if focus != 0 {
            let _ = dialog_native::user32::set_focus(focus);
        }
    }

    /// C# `FirstTabStop()` (lines 1016 to 1028): the first registered child whose style has `WS_TABSTOP` and not `WS_DISABLED` (DIVERGENCE, see
    /// `is_focusable_tab_stop`; `get_window_long_ptr(child, GWL_STYLE) as u32`); `0` when none.
    pub(super) fn first_tab_stop(&self) -> Hwnd {
        let children = self.inner.controls.children.borrow().clone();
        children
            .into_iter()
            .find(|&child| is_focusable_tab_stop(user32::get_window_long_ptr(child, -16) as u32))
            .unwrap_or(0)
    }

    /// C# `CenterSingleLineEdits(hwnd)` (lines 1059 to 1074): for each item of class `Edit` WITHOUT `ES_MULTILINE` (`4`) whose control exists:
    /// `edit_centering::attach(edit)`. A multi-line box honours `EM_SETRECT` and is laid out by its dialog.
    pub(super) fn center_single_line_edits(&self, hwnd: Hwnd, items: &[DialogItem]) {
        for item in items {
            if item.class == DialogControlClass::Edit && item.style & dialog_native::ES_MULTILINE == 0 {
                let edit = dialog_native::user32::get_dlg_item(hwnd, item.id);
                if edit != 0 {
                    let _ = edit_centering::attach(edit);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{is_focusable_tab_stop, is_tab_stop};

    // WS_TABSTOP alone is a stop; WS_DISABLED removes it (deliberate difference from the C#).
    #[test]
    fn disabled_tab_stops_are_skipped() {
        assert!(is_focusable_tab_stop(0x0001_0000));
        assert!(is_focusable_tab_stop(0x5001_0000));
        assert!(!is_focusable_tab_stop(0x0801_0000));
        assert!(!is_focusable_tab_stop(0x0800_0000));
        assert!(!is_focusable_tab_stop(0));
        assert!(is_tab_stop(0x0801_0000), "the C# rule is unchanged");
    }
}
