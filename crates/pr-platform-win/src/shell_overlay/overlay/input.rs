//! `ShellOverlay` part 5, press/release, wheel, keyboard, button clicks and the Tools menu. Port of `ShellOverlay.cs` lines 304 to 425, 516 to 584 and 629 to 658.
//! The press/release state machine is all here (`PointerDown` and `PointerUp` share `_pointerDown` and `_pressed`). `OverlayCommands` is synchronous, so C# `RunGuarded`
//! and `ObserveFailure` have no twin: a command that can fail reports through its own implementation.

use pr_app::input::primitives::PointD;
use pr_app::overlay::element::ElementNode;
use pr_app::overlay::tools_menu;

use super::state::{OverlayButton, ShellOverlay};
use crate::shell_overlay::messages::OverlayInput;
use crate::shell_overlay::native::{VK_ESCAPE, VK_RETURN, VK_SPACE, VK_TAB};

/// The toolbar buttons in Tab order (`ToolbarPanel::buttons`).
const TOOLBAR_ORDER: [OverlayButton; 4] = [
    OverlayButton::OpenFolder,
    OverlayButton::Settings,
    OverlayButton::Fit,
    OverlayButton::Tools,
];

impl ShellOverlay {
    /// C# `PointerDown(point)` (lines 308 to 332): `false` after dispose. No hit: `clear_keyboard_focus()` and `false` (the image gets the click). A hit (button
    /// OR panel): `clear_keyboard_focus()`, `pointer_down = true`; when the hit is an ENABLED button: it becomes `pressed` and `is_pressed = true`, `request_render`.
    /// Returns `true` (swallowed), also for a panel or a disabled button.
    pub fn pointer_down(&self, point: PointD) -> bool {
        if self.is_disposed() {
            return false;
        }
        if !self.hit_test(point) {
            self.clear_keyboard_focus();
            return false;
        }
        self.clear_keyboard_focus();
        let hit_button = self.hit_button(point);
        let pressed = {
            let mut state = self.state.borrow_mut();
            state.pointer_down = true;
            match hit_button {
                Some(button) => match state.button_mut(button) {
                    Some(element) if element.is_enabled => {
                        element.is_pressed = true;
                        state.pressed = Some(button);
                        true
                    }
                    _ => false,
                },
                None => false,
            }
        };
        if pressed {
            (self.request_render)();
        }
        true
    }

    /// C# `PointerUp(point)` (lines 337 to 357): `false` after dispose or when no press is held. Else `pointer_down = false`; a pressed button is released
    /// (`is_pressed = false`, `request_render`) and, when the topmost hit at `point` is still THAT button, its click is dispatched (`dispatch_click`); returns `true`
    /// (the release belongs to the overlay, also after a panel press or a release outside the button).
    pub fn pointer_up(&self, point: PointD) -> bool {
        let pressed = {
            let mut state = self.state.borrow_mut();
            if state.disposed || !state.pointer_down {
                return false;
            }
            state.pointer_down = false;
            let pressed = state.pressed.take();
            if let Some(button) = pressed
                && let Some(element) = state.button_mut(button)
            {
                element.is_pressed = false;
            }
            pressed
        };
        if let Some(button) = pressed {
            (self.request_render)();
            if self.hit_button(point) == Some(button) {
                self.click_button(button);
            }
        }
        true
    }

    /// C# `PointerCancel()` (lines 360 to 369): capture was lost. Clears `pointer_down` and the pressed button (`is_pressed = false`, `request_render`); no click.
    /// Not guarded by `disposed` (C# did not).
    pub fn pointer_cancel(&self) {
        let had_pressed = {
            let mut state = self.state.borrow_mut();
            state.pointer_down = false;
            match state.pressed.take() {
                Some(button) => {
                    if let Some(element) = state.button_mut(button) {
                        element.is_pressed = false;
                    }
                    true
                }
                None => false,
            }
        };
        if had_pressed {
            (self.request_render)();
        }
    }

    /// Test seam: C# tests set `ButtonElement.IsEnabled = false` directly; the overlay never disables a button itself, so a test needs this
    /// to exercise the disabled-button branch of [`pointer_down`](Self::pointer_down).
    #[doc(hidden)]
    pub fn set_button_enabled_for_tests(&self, button: OverlayButton, enabled: bool) {
        if let Some(element) = self.state.borrow_mut().button_mut(button) {
            element.is_enabled = enabled;
        }
    }

    /// C# `IsPointerDown`: the left press is held by the overlay (button or panel).
    pub fn is_pointer_down(&self) -> bool {
        self.state.borrow().pointer_down
    }

    /// C# `PressedButton`: the pressed button; `None` when the press landed on a panel.
    pub fn pressed_button(&self) -> Option<OverlayButton> {
        self.state.borrow().pressed
    }

    /// C# `Wheel(point)` (lines 381 to 385): `note_activity()` (even when the wheel is not over the overlay), then `hit_test(point)`: true = an overlay panel takes
    /// the wheel (it does not reach the image).
    pub fn wheel(&self, point: PointD) -> bool {
        self.note_activity();
        self.hit_test(point)
    }

    /// C# `KeyDown(virtualKey, shift, isAutoRepeat)` (lines 393 to 425): `false` after dispose. `note_info_activity()` first (every key is activity). `VK_ESCAPE` with the toolbar focused (not in C#): clears the focus, `true`. `VK_TAB`:
    /// auto-repeat returns `toolbar.has_keyboard_focus()` without moving; otherwise `toolbar.move_focus(!shift)`, `apply_toolbar_visibility()`, `request_render`,
    /// then `true` only while a button still holds the focus (C# always returned `true`). `VK_SPACE` or `VK_RETURN` with a focused toolbar button: click it unless auto-repeat, `true`. Anything else `false` (the image handles it).
    pub fn key_down(&self, virtual_key: i32, shift: bool, is_auto_repeat: bool) -> bool {
        if self.is_disposed() {
            return false;
        }
        self.note_info_activity();
        if virtual_key == VK_TAB && self.state.borrow().workspace {
            return false; // the workspace toggles its panels with Tab
        }
        if virtual_key == VK_TAB {
            if is_auto_repeat {
                return self.has_keyboard_focus();
            }
            // DIVERGENCE from C# (accessibility; C# swallowed this Tab): the Tab that moves the focus out of the toolbar
            // is no longer swallowed, so the image (and Tab in the rest of the shell) gets it and the user is never stuck with an invisible focus.
            let still_inside = {
                let mut state = self.state.borrow_mut();
                state.toolbar_mut().is_some_and(|toolbar| toolbar.move_focus(!shift))
            };
            self.apply_toolbar_visibility();
            (self.request_render)();
            return still_inside;
        }
        if virtual_key == VK_ESCAPE && self.has_keyboard_focus() {
            // New: Escape hands the keyboard back to the image (and un-focuses the toolbar), so Space/Enter/shortcuts work again.
            self.clear_keyboard_focus();
            return true;
        }
        if virtual_key == VK_SPACE || virtual_key == VK_RETURN {
            let focused = {
                let state = self.state.borrow();
                state
                    .toolbar()
                    .and_then(|toolbar| toolbar.focused_index())
                    .and_then(|index| TOOLBAR_ORDER.get(index).copied())
            };
            if let Some(button) = focused {
                if !is_auto_repeat {
                    self.click_button(button);
                }
                return true;
            }
        }
        false
    }

    /// C# `ButtonElement.Click()` followed by the subscription of the constructor: the element gate (`IsEnabled && IsVisible && Opacity > 0`) is
    /// `ButtonElement::click`; the click is dispatched after the state borrow is released.
    fn click_button(&self, button: OverlayButton) {
        let mut clicked = false;
        {
            let mut state = self.state.borrow_mut();
            if let Some(element) = state.button_mut(button) {
                element.click(&mut |_id| clicked = true);
            }
        }
        if clicked {
            self.dispatch_click(button);
        }
    }

    /// The five `Clicked` subscriptions of the C# constructor, by id: `OpenFolder` -> `commands.open_folder()`, `Settings` -> `show_settings()`,
    /// `Fit` -> `fit()`, `Tools` -> `show_tools_menu()`, `ViewList` -> `show_skipped_files()`. A command is called with NO `RefCell` borrow of the state held; the
    /// commands cell is taken with `try_borrow_mut` and a re-entrant call (a command that triggers another click) is dropped.
    pub(super) fn dispatch_click(&self, button: OverlayButton) {
        if button == OverlayButton::Tools {
            self.show_tools_menu();
            return;
        }
        let Ok(mut commands) = self.commands.try_borrow_mut() else {
            return;
        };
        match button {
            OverlayButton::OpenFolder => commands.open_folder(),
            OverlayButton::Settings => commands.show_settings(),
            OverlayButton::Fit => commands.fit(),
            OverlayButton::ViewList => commands.show_skipped_files(),
            OverlayButton::Tools => {}
        }
    }

    /// C# `ShowToolsMenu()` (lines 518 to 572). Nothing when the menu is already open or there is no menu host (a re-entrant click while open is ignored).
    /// Anchor = `client_origin_on_screen_dip()` (default `(0, 0)`) plus `(tools.x, tools.y + tools.height)` of the Tools button. Then: `tools_open = true`, the
    /// button `is_checked = true`, `apply_toolbar_visibility()` (the toolbar must not hide); `menus.show(tools_menu::build(has_images), anchor)` with NO borrow held
    /// (the call is modal and messages are processed inside it); whatever happens, afterwards `tools_open = false`, `is_checked = false`,
    /// `apply_toolbar_visibility()`, `request_render`. An `Err` of `show` goes to `on_menu_failed(&*error)` (else `on_command_failed("Tools menu", &error.to_string())`) and counts as
    /// "nothing chosen". A chosen id (not after dispose) runs `tools_menu::execute(id, commands, has_images)`.
    pub(super) fn show_tools_menu(&self) {
        self.tools_menu(None);
    }

    /// Rust-only (W5): the Tools menu at `anchor` (screen DIP), for a button that is not the toolbar's.
    pub fn show_tools_menu_at(&self, anchor: PointD) {
        if !self.is_disposed() {
            self.tools_menu(Some(anchor));
        }
    }

    /// Rust-only (W5): runs what a click on the toolbar's `button` runs, for the workspace's own buttons.
    pub fn invoke(&self, button: OverlayButton) {
        if !self.is_disposed() {
            self.dispatch_click(button);
        }
    }

    fn tools_menu(&self, anchor: Option<PointD>) {
        let Some(menus) = self.menus.clone() else {
            return;
        };
        let (bar, has_images) = {
            let mut state = self.state.borrow_mut();
            if state.tools_open {
                return;
            }
            let Some(bar) = state.toolbar().map(|toolbar| toolbar.tools().base().bounds()) else {
                return;
            };
            state.tools_open = true;
            if let Some(tools) = state.button_mut(OverlayButton::Tools) {
                tools.is_checked = true;
            }
            (bar, state.model.has_images)
        };
        let anchor = anchor.unwrap_or_else(|| {
            let origin = self
                .client_origin_on_screen_dip
                .as_ref()
                .map_or_else(PointD::default, |origin| origin());
            PointD {
                x: origin.x + bar.x,
                y: origin.y + bar.y + bar.height,
            }
        });
        self.apply_toolbar_visibility();

        let mut items = tools_menu::build(has_images);
        let basic = self
            .commands
            .try_borrow_mut()
            .ok()
            .and_then(|mut commands| commands.basic_switch());
        // Basic mode: the C# items, "save CPU and RAM" (speed, not a feature) and the way back.
        let extras = !matches!(basic, Some((true, _)));
        let switch = self
            .commands
            .try_borrow_mut()
            .ok()
            .and_then(|mut commands| commands.rating_switch());
        if let Some((enabled, language)) = switch.filter(|_| extras) {
            items.extend(tools_menu::rating_entries(enabled, &language));
            let jpeg = self
                .commands
                .try_borrow_mut()
                .ok()
                .and_then(|mut commands| commands.jpeg_switch());
            if let Some(checked) = jpeg {
                items.push(tools_menu::jpeg_entry(enabled, checked, &language));
            }
        }
        let low_resource = self
            .commands
            .try_borrow_mut()
            .ok()
            .and_then(|mut commands| commands.low_resource_switch());
        if let Some((enabled, language)) = low_resource {
            items.extend(tools_menu::low_resource_entries(enabled, &language));
        }
        let layout = self
            .commands
            .try_borrow_mut()
            .ok()
            .and_then(|mut commands| commands.layout_switch());
        if let Some((workspace_on, language)) = layout.filter(|_| extras) {
            items.extend(tools_menu::layout_entries(workspace_on, &language));
        }
        let assistant = self
            .commands
            .try_borrow_mut()
            .ok()
            .and_then(|mut commands| commands.assistant_off_switch());
        if let Some(language) = assistant {
            items.extend(tools_menu::assistant_entries(&language));
        }
        if let Some((enabled, language)) = basic {
            items.extend(tools_menu::basic_entries(enabled, &language));
        }
        let chosen = match menus.show(&items, anchor) {
            Ok(chosen) => chosen,
            Err(error) => {
                if let Some(on_menu_failed) = &self.on_menu_failed {
                    on_menu_failed(&*error);
                } else if let Some(on_command_failed) = &self.on_command_failed {
                    on_command_failed("Tools menu", &error.to_string());
                }
                None
            }
        };

        {
            let mut state = self.state.borrow_mut();
            state.tools_open = false;
            if let Some(tools) = state.button_mut(OverlayButton::Tools) {
                tools.is_checked = false;
            }
        }
        self.apply_toolbar_visibility();
        (self.request_render)();

        if self.is_disposed() {
            return;
        }
        if let Some(id) = chosen
            && let Ok(mut commands) = self.commands.try_borrow_mut()
        {
            tools_menu::execute(Some(&id), &mut **commands, has_images);
        }
    }

    /// C# `ClearKeyboardFocus()` (lines 576 to 584): when the toolbar holds the keyboard: `clear_focus()`, `apply_toolbar_visibility()`, `request_render`.
    pub(super) fn clear_keyboard_focus(&self) {
        let cleared = {
            let mut state = self.state.borrow_mut();
            match state.toolbar_mut() {
                Some(toolbar) if toolbar.has_keyboard_focus() => {
                    toolbar.clear_focus();
                    true
                }
                _ => false,
            }
        };
        if cleared {
            self.apply_toolbar_visibility();
            (self.request_render)();
        }
    }
}

/// The message handler's view of the overlay (`OverlayInput`): each method forwards to the inherent method of the same name.
impl OverlayInput for ShellOverlay {
    fn pointer_moved(&self, point: PointD) {
        ShellOverlay::pointer_moved(self, point);
    }

    fn pointer_left(&self) {
        ShellOverlay::pointer_left(self);
    }

    fn pointer_down(&self, point: PointD) -> bool {
        ShellOverlay::pointer_down(self, point)
    }

    fn pointer_up(&self, point: PointD) -> bool {
        ShellOverlay::pointer_up(self, point)
    }

    fn pointer_cancel(&self) {
        ShellOverlay::pointer_cancel(self);
    }

    fn is_pointer_down(&self) -> bool {
        ShellOverlay::is_pointer_down(self)
    }

    fn wheel(&self, point: PointD) -> bool {
        ShellOverlay::wheel(self, point)
    }

    fn key_down(&self, virtual_key: i32, shift: bool, is_auto_repeat: bool) -> bool {
        ShellOverlay::key_down(self, virtual_key, shift, is_auto_repeat)
    }
}
