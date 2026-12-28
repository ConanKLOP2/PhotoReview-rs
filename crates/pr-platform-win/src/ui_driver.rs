//! Test helper (feature `test-support`): posts input messages to a window that lives on ANOTHER thread (or process) of the same desktop. The Rust twin of what the C# integration tests did with `User32.PostMessage`/`SendMessage` from the test thread (`ShellRun.RequestClose`, `InputHarness.SendMouse`, `ShellProcessTests.CloseWindow`).
//! Only `PostMessageW`: the caller never blocks on the UI thread. No `SetForegroundWindow`, no `SendInput` (tests never steal the user's focus or move the real cursor). Every function returns `false` when the OS refused (stale handle, other desktop) and never panics. All `unsafe` is here, each block with a `// SAFETY:` comment.
use windows::Win32::Foundation::{HWND, LPARAM, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    BI_RGB, BITMAPINFO, BITMAPINFOHEADER, ClientToScreen, CreateCompatibleBitmap, CreateCompatibleDC, DIB_RGB_COLORS,
    DeleteDC, DeleteObject, GetDC, GetDIBits, HBITMAP, HGDIOBJ, ReleaseDC, SelectObject,
};
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Input::KeyboardAndMouse::{IsWindowEnabled, MAPVK_VK_TO_VSC, MapVirtualKeyW};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{BOOL, PCWSTR};

use crate::shell_second::window::SECOND_SCREEN_MARK;
use crate::win32::api::user32;

fn native(hwnd: Hwnd) -> HWND {
    HWND(hwnd as *mut _)
}
fn point(x: i32, y: i32) -> LPARAM {
    LPARAM(((x as u16 as u32) | ((y as u16 as u32) << 16)) as isize)
}
fn post(hwnd: Hwnd, message: u32, w: usize, l: LPARAM) -> bool {
    if hwnd == 0 {
        return false;
    }
    // SAFETY: Posting copies scalar message data; Windows validates the handle.
    unsafe { PostMessageW(Some(native(hwnd)), message, WPARAM(w), l).is_ok() }
}

struct Search {
    pid: u32,
    owner: Hwnd,
    found: Hwnd,
}
unsafe extern "system" fn find_window(hwnd: HWND, param: LPARAM) -> BOOL {
    // SAFETY: EnumWindows/EnumThreadWindows invoke this synchronously with our live Search pointer.
    let search = unsafe { &mut *(param.0 as *mut Search) };
    let mut pid = 0;
    // SAFETY: The enumerated HWND is inspected only; pid points to live stack storage.
    unsafe {
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
        let owner = GetWindow(hwnd, GW_OWNER).unwrap_or_default();
        // The second screen's window is unowned too; it is never the main window.
        if IsWindowVisible(hwnd).as_bool()
            && owner.0 as isize == search.owner
            && (search.pid == 0 || search.pid == pid)
            && !user32::has_window_mark(hwnd.0 as isize, SECOND_SCREEN_MARK)
        {
            search.found = hwnd.0 as isize;
            return BOOL(0);
        }
    }
    BOOL(1)
}
fn main_window(pid: u32) -> Option<Hwnd> {
    let mut search = Search {
        pid,
        owner: 0,
        found: 0,
    };
    // SAFETY: Search outlives the synchronous enumeration and callback.
    let _ = unsafe { EnumWindows(Some(find_window), LPARAM(&mut search as *mut _ as isize)) };
    (search.found != 0).then_some(search.found)
}

use crate::win32::structs::Hwnd;

/// `WM_KEYDOWN` (`down`) or `WM_KEYUP` for `virtual_key`: `lParam` = repeat count 1, the scan code from `MapVirtualKeyW(vk, MAPVK_VK_TO_VSC)` in bits 16..23, extended-key bit 24 for
/// the arrow, Home/End/PageUp/PageDown/Insert/Delete keys, previous-state bit 30 and transition bit 31 set on key-up. Modifier keys are NOT simulated (the shell reads `GetKeyState`).
pub fn post_key(hwnd: Hwnd, virtual_key: u16, down: bool) -> bool {
    // SAFETY: MapVirtualKeyW reads no caller memory.
    let scan = unsafe { MapVirtualKeyW(u32::from(virtual_key), MAPVK_VK_TO_VSC) } & 0xff;
    let extended = matches!(virtual_key, 0x21..=0x28 | 0x2d | 0x2e);
    let bits = 1 | (scan << 16) | (u32::from(extended) << 24) | if down { 0 } else { 0xc0000000 };
    post(
        hwnd,
        if down { WM_KEYDOWN } else { WM_KEYUP },
        usize::from(virtual_key),
        LPARAM(bits as isize),
    )
}

/// `WM_MOUSEWHEEL`: `wParam` = `delta` (120 per notch) in the high word, `lParam` = the SCREEN position of the client point `(client_x, client_y)` (`ClientToScreen`, then `x` low word, `y`
/// high word; the shell converts back), as the OS posts it.
pub fn post_mouse_wheel(hwnd: Hwnd, client_x: i32, client_y: i32, delta: i16) -> bool {
    let mut screen = POINT {
        x: client_x,
        y: client_y,
    };
    // SAFETY: screen is writable and lives through this call; Windows validates hwnd.
    if !unsafe { ClientToScreen(native(hwnd), &mut screen) }.as_bool() {
        return false;
    }
    post(
        hwnd,
        WM_MOUSEWHEEL,
        (delta as u16 as usize) << 16,
        point(screen.x, screen.y),
    )
}

/// `WM_MOUSEMOVE` at the client point (pixels), no button flags.
pub fn post_mouse_move(hwnd: Hwnd, client_x: i32, client_y: i32) -> bool {
    post_mouse_move_with_buttons(hwnd, client_x, client_y, false)
}

/// `WM_LBUTTONDOWN` (`down`, `wParam` = `MK_LBUTTON`) or `WM_LBUTTONUP` (`wParam` 0) at the client point (pixels).
pub fn post_left_button(hwnd: Hwnd, client_x: i32, client_y: i32, down: bool) -> bool {
    post(
        hwnd,
        if down { WM_LBUTTONDOWN } else { WM_LBUTTONUP },
        usize::from(down),
        point(client_x, client_y),
    )
}

/// `WM_CLOSE`: what the title-bar close button posts.
pub fn post_close(hwnd: Hwnd) -> bool {
    post(hwnd, WM_CLOSE, 0, LPARAM(0))
}

/// .NET `Process.CloseMainWindow()`: enumerates the top-level windows (`EnumWindows`), takes the first VISIBLE one with no owner whose `GetWindowThreadProcessId` process id is `pid`, and posts
/// `WM_CLOSE` to it. `false` when the process has no such window yet (the caller retries on its own bound, no sleep inside).
pub fn close_main_window_of_process(pid: u32) -> bool {
    main_window(pid).is_some_and(post_close)
}

/// The first VISIBLE unowned top-level window of process `pid` (the one [`close_main_window_of_process`] closes), or `None` when the process has none yet. Used by the startup box test
/// (`startup_unanswered_owner_native`), where the unowned window is the TaskDialog of the "app already running" message.
pub fn main_window_of_process(pid: u32) -> Option<Hwnd> {
    main_window(pid)
}

/// finds the main window of process `pid` exactly as [`close_main_window_of_process`] does and asks it for its icons with `SendMessageTimeoutW(WM_GETICON,
/// ICON_BIG / ICON_SMALL, SMTO_ABORTIFHUNG, 5000 ms)` (called from the TEST thread, which is not the window's thread, so the message is delivered and answered normally). Returns
/// `Some((big_is_set, small_is_set))` (a non-zero icon handle each); `None` when the process has no such window yet or the call timed out (the caller retries on its own bound).
pub fn main_window_icons_of_process(pid: u32) -> Option<(bool, bool)> {
    let hwnd = native(main_window(pid)?);
    let mut icons = [0usize; 2];
    for (slot, kind) in icons.iter_mut().zip([ICON_BIG, ICON_SMALL]) {
        // SAFETY: WM_GETICON returns a handle, with no borrowed message payload. slot lives through the bounded call.
        if unsafe {
            SendMessageTimeoutW(
                hwnd,
                WM_GETICON,
                WPARAM(kind as usize),
                LPARAM(0),
                SMTO_ABORTIFHUNG,
                5000,
                Some(slot),
            )
        }
        .0 == 0
        {
            return None;
        }
    }
    Some((icons[0] != 0, icons[1] != 0))
}

/// `WM_MOUSEMOVE` at the client point with the left button reported as held (`wParam = MK_LBUTTON` when `left_down`): a thumb drag between a `post_left_button(down)` and a `post_left_button(up)`.
pub fn post_mouse_move_with_buttons(hwnd: Hwnd, client_x: i32, client_y: i32, left_down: bool) -> bool {
    post(hwnd, WM_MOUSEMOVE, usize::from(left_down), point(client_x, client_y))
}

/// `WM_COMMAND` with `wParam = command_id` (`IDOK` 1, `IDCANCEL` 2, a control id) and `lParam = 0` posted to a dialog.
pub fn post_command(dialog: Hwnd, command_id: u16) -> bool {
    post(dialog, WM_COMMAND, usize::from(command_id), LPARAM(0))
}

/// `TDM_CLICK_BUTTON` (`WM_USER + 102`) with `wParam = button_id` posted to a `TaskDialogIndirect` window: the documented way to press one of its common buttons (`IDYES` 6, `IDNO` 7, `IDOK` 1...).
/// A plain `WM_COMMAND` closes only the default button of such a dialog.
pub fn post_task_dialog_button(dialog: Hwnd, button_id: u16) -> bool {
    post(dialog, WM_USER + 102, usize::from(button_id), LPARAM(0))
}

/// The first VISIBLE window of the thread that owns `owner` whose `GetWindow(GW_OWNER)` is `owner` (`EnumThreadWindows` of the thread from `GetWindowThreadProcessId(owner)`); `None` when there is none.
pub fn first_window_owned_by(owner: Hwnd) -> Option<Hwnd> {
    // SAFETY: Only queries the owner thread; no output pointer is needed.
    let thread = unsafe { GetWindowThreadProcessId(native(owner), None) };
    if thread == 0 {
        return None;
    }
    let mut search = Search {
        pid: 0,
        owner,
        found: 0,
    };
    // SAFETY: Search outlives the synchronous enumeration and callback.
    let _ = unsafe { EnumThreadWindows(thread, Some(find_window), LPARAM(&mut search as *mut _ as isize)) };
    (search.found != 0).then_some(search.found)
}

/// `IsWindowEnabled` (a modal dialog disables its owner).
pub fn is_window_enabled(hwnd: Hwnd) -> bool {
    // SAFETY: Query only; Windows validates the handle.
    unsafe { IsWindowEnabled(native(hwnd)).as_bool() }
}

/// `SetDlgItemTextW(dialog, item_id, text)`; `false` when the OS refused.
pub fn set_dialog_item_text(dialog: Hwnd, item_id: i32, text: &str) -> bool {
    if text.contains('\0') {
        return false;
    }
    let wide: Vec<u16> = text.encode_utf16().chain(Some(0)).collect();
    // SAFETY: wide is NUL-terminated and lives through the synchronous copy into the dialog control.
    unsafe { SetDlgItemTextW(native(dialog), item_id, PCWSTR(wide.as_ptr())).is_ok() }
}

/// `IsWindowEnabled(GetDlgItem(dialog, item_id))`; `false` when the control does not exist (the Benchmark "Cancel run" button is enabled while a run is in flight).
pub fn is_dialog_item_enabled(dialog: Hwnd, item_id: i32) -> bool {
    // SAFETY: Query only; Windows validates both handles.
    unsafe {
        GetDlgItem(Some(native(dialog)), item_id)
            .map(|item| IsWindowEnabled(item).as_bool())
            .unwrap_or(false)
    }
}

struct CountOwned {
    owner: Hwnd,
    count: usize,
}
unsafe extern "system" fn count_owned(hwnd: HWND, param: LPARAM) -> BOOL {
    // SAFETY: EnumThreadWindows invokes this synchronously with our live CountOwned pointer.
    let search = unsafe { &mut *(param.0 as *mut CountOwned) };
    // SAFETY: The enumerated HWND is inspected only.
    unsafe {
        let owner = GetWindow(hwnd, GW_OWNER).unwrap_or_default();
        if IsWindowVisible(hwnd).as_bool() && owner.0 as isize == search.owner {
            search.count += 1;
        }
    }
    BOOL(1)
}

/// How many visible windows of the thread of `owner` have `owner` as their `GW_OWNER` (the C# `OwnedWindows(uiThread, main).Count`).
pub fn count_windows_owned_by(owner: Hwnd) -> usize {
    // SAFETY: Only queries the owner thread.
    let thread = unsafe { GetWindowThreadProcessId(native(owner), None) };
    if thread == 0 {
        return 0;
    }
    let mut search = CountOwned { owner, count: 0 };
    // SAFETY: search outlives the synchronous enumeration and callback.
    let _ = unsafe { EnumThreadWindows(thread, Some(count_owned), LPARAM(&mut search as *mut _ as isize)) };
    search.count
}

// SAFETY: the declaration matches user32 `BOOL PrintWindow(HWND, HDC, UINT)`; it is declared here because the `Win32_Storage_Xps` feature that carries it is not enabled.
unsafe extern "system" {
    fn PrintWindow(hwnd: HWND, hdc: windows::Win32::Graphics::Gdi::HDC, flags: u32) -> BOOL;
}

/// `PW_RENDERFULLCONTENT`: also prints DirectComposition / flip-model swap-chain content.
const PW_RENDERFULLCONTENT: u32 = 2;

/// The top-level window of `hwnd` (`GetAncestor(GA_ROOT)`), `hwnd` itself when that fails.
fn root_window(hwnd: Hwnd) -> HWND {
    // SAFETY: Query only; Windows validates the handle.
    let root = unsafe { GetAncestor(native(hwnd), GA_ROOT) };
    if root.0.is_null() { native(hwnd) } else { root }
}

/// Screenshot of the whole top-level window of `hwnd` (frame included) with `PrintWindow(PW_RENDERFULLCONTENT)` into a memory bitmap: `(width, height, bgra)` with `width * height * 4`
/// bytes, top-down, rows without padding; the alpha byte is whatever GDI left (usually 0). `None` when the window has no area or a GDI call failed. `PrintWindow` answers black for a window
/// that is not shown, so the caller shows it first (without activation); a window moved far outside every monitor still prints.
pub fn capture_window_bgra(hwnd: Hwnd) -> Option<(u32, u32, Vec<u8>)> {
    let top = root_window(hwnd);
    let mut rect = RECT::default();
    // SAFETY: rect is writable and lives through the call; Windows validates the handle.
    unsafe { GetWindowRect(top, &mut rect) }.ok()?;
    let (width, height) = (rect.right - rect.left, rect.bottom - rect.top);
    if width <= 0 || height <= 0 {
        return None;
    }
    let mut pixels = vec![0u8; width as usize * height as usize * 4];
    let mut info = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: width,
            biHeight: -height,
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        ..Default::default()
    };
    // SAFETY: the screen DC, the memory DC and the bitmap are created and released inside this block (every early exit frees what exists);
    // the bitmap is deselected before GetDIBits; info describes a top-down 32-bit buffer and pixels holds width * height * 4 bytes.
    let copied = unsafe {
        let screen = GetDC(None);
        let memory = CreateCompatibleDC(Some(screen));
        let bitmap: HBITMAP = CreateCompatibleBitmap(screen, width, height);
        let mut lines = 0;
        if !memory.is_invalid() && !bitmap.is_invalid() {
            let old = SelectObject(memory, HGDIOBJ(bitmap.0));
            let printed = PrintWindow(top, memory, PW_RENDERFULLCONTENT).as_bool();
            SelectObject(memory, old);
            if printed {
                lines = GetDIBits(
                    memory,
                    bitmap,
                    0,
                    height as u32,
                    Some(pixels.as_mut_ptr().cast()),
                    &mut info,
                    DIB_RGB_COLORS,
                );
            }
        }
        if !bitmap.is_invalid() {
            let _ = DeleteObject(HGDIOBJ(bitmap.0));
        }
        if !memory.is_invalid() {
            let _ = DeleteDC(memory);
        }
        ReleaseDC(None, screen);
        lines
    };
    (copied == height).then_some((width as u32, height as u32, pixels))
}

/// Resizes the top-level window of `hwnd` so that its CLIENT area is `client_w` x `client_h` pixels at the window's own dpi (`GetDpiForWindow`); see
/// [`set_window_client_size_for_dpi`].
pub fn set_window_client_size(hwnd: Hwnd, client_w: i32, client_h: i32) -> bool {
    // SAFETY: Query only; Windows validates the handle.
    let dpi = unsafe { GetDpiForWindow(native(hwnd)) };
    set_window_client_size_for_dpi(hwnd, client_w, client_h, if dpi == 0 { 96 } else { dpi })
}

/// `AdjustWindowRectExForDpi` of the window's own style and extended style for a client rectangle of `client_w` x `client_h` pixels, then `SetWindowPos(0, 0, width, height,
/// SWP_NOMOVE | SWP_NOACTIVATE | SWP_NOZORDER)`: the window keeps its position and z-order and is never activated. `dpi` is the dpi the frame is computed for (a test that fakes a dpi change
/// passes the faked one). The window's minimum track size still applies. `false` when the OS refused.
pub fn set_window_client_size_for_dpi(hwnd: Hwnd, client_w: i32, client_h: i32, dpi: u32) -> bool {
    if client_w <= 0 || client_h <= 0 {
        return false;
    }
    let window = root_window(hwnd);
    // SAFETY: Query only; Windows validates the handle.
    let (style, ex_style) = unsafe {
        (
            GetWindowLongW(window, GWL_STYLE) as u32,
            GetWindowLongW(window, GWL_EXSTYLE) as u32,
        )
    };
    let mut rect = RECT {
        left: 0,
        top: 0,
        right: client_w,
        bottom: client_h,
    };
    if crate::win32::api::user32::adjust_window_rect_ex_for_dpi(&mut rect, style, false, ex_style, dpi).is_err() {
        return false;
    }
    // SAFETY: Scalar arguments only; Windows validates the handle.
    unsafe {
        SetWindowPos(
            window,
            None,
            0,
            0,
            rect.right - rect.left,
            rect.bottom - rect.top,
            SWP_NOMOVE | SWP_NOACTIVATE | SWP_NOZORDER,
        )
    }
    .is_ok()
}

/// Moves the top-level window of `hwnd` to the screen position `(x, y)` (`SetWindowPos`, size and z-order kept, never activated): a review run parks the window far outside every monitor.
pub fn move_window_to(hwnd: Hwnd, x: i32, y: i32) -> bool {
    // SAFETY: Scalar arguments only; Windows validates the handle.
    unsafe {
        SetWindowPos(
            root_window(hwnd),
            None,
            x,
            y,
            0,
            0,
            SWP_NOSIZE | SWP_NOACTIVATE | SWP_NOZORDER,
        )
    }
    .is_ok()
}

/// The window rectangle `(left, top, right, bottom)` in screen pixels of the top-level window of `hwnd`.
pub fn window_rect_of(hwnd: Hwnd) -> Option<(i32, i32, i32, i32)> {
    let mut rect = RECT::default();
    // SAFETY: rect is writable and lives through the call; Windows validates the handle.
    unsafe { GetWindowRect(root_window(hwnd), &mut rect) }.ok()?;
    Some((rect.left, rect.top, rect.right, rect.bottom))
}

/// Sends (synchronously, so call it on the window's own thread) a `WM_DPICHANGED` for `new_dpi` to the window with the suggested rectangle that keeps the CLIENT size of the window
/// in DIP: the window's current client pixel size is scaled by `new_dpi` / the dpi in force before and grown by the frame for `new_dpi`, at the current top-left. It fakes the monitor
/// change of a 150 % or 200 % screen: the shell lays out and renders at the new scale, while the OS keeps the real dpi. `false` when the window or the frame computation failed.
pub fn send_dpi_changed(hwnd: Hwnd, old_dpi: u32, new_dpi: u32) -> bool {
    if old_dpi == 0 || new_dpi == 0 {
        return false;
    }
    let window = root_window(hwnd);
    let mut client = RECT::default();
    let mut frame = RECT::default();
    // SAFETY: both RECTs are writable and live through the calls; Windows validates the handle.
    if unsafe { GetClientRect(window, &mut client) }.is_err() || unsafe { GetWindowRect(window, &mut frame) }.is_err() {
        return false;
    }
    // SAFETY: Query only; Windows validates the handle.
    let (style, ex_style) = unsafe {
        (
            GetWindowLongW(window, GWL_STYLE) as u32,
            GetWindowLongW(window, GWL_EXSTYLE) as u32,
        )
    };
    let scale = |pixels: i32| (f64::from(pixels) * f64::from(new_dpi) / f64::from(old_dpi)).round() as i32;
    let mut suggested = RECT {
        left: 0,
        top: 0,
        right: scale(client.right - client.left),
        bottom: scale(client.bottom - client.top),
    };
    if crate::win32::api::user32::adjust_window_rect_ex_for_dpi(&mut suggested, style, false, ex_style, new_dpi)
        .is_err()
    {
        return false;
    }
    let (width, height) = (suggested.right - suggested.left, suggested.bottom - suggested.top);
    suggested = RECT {
        left: frame.left,
        top: frame.top,
        right: frame.left + width,
        bottom: frame.top + height,
    };
    let wparam = WPARAM(usize::from(new_dpi as u16) | (usize::from(new_dpi as u16) << 16));
    // SAFETY: suggested lives through the synchronous SendMessageW, as WM_DPICHANGED requires of its lParam RECT; the window procedure copies it before returning.
    unsafe {
        SendMessageW(
            window,
            WM_DPICHANGED,
            Some(wparam),
            Some(LPARAM(&mut suggested as *mut RECT as isize)),
        )
    };
    true
}
