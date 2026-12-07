//! Native test of the capture helpers of `ui_driver` (feature `test-support`): `capture_window_bgra`, `set_window_client_size`, `move_window_to`, `window_rect_of`. They are what the UI
//! review runs (`pr-shell/tests/ui_review_main_shots.rs`) use to take a picture of a shell window that nobody activates.
//! Run: `cargo test -p pr-platform-win --features test-support --test ui_driver_capture_native -- --include-ignored`.
#![cfg(all(windows, feature = "test-support"))]

#[path = "common/dialogs_painter_fixture.rs"]
mod painter;

use pr_platform_win::ui_driver;
use pr_platform_win::win32::api::user32::get_client_rect;

#[test]
#[ignore = "native: needs desktop"]
fn client_size_move_and_capture_agree() {
    painter::on_sta(|| {
        let owner = painter::OwnerWindow::new();
        assert!(ui_driver::set_window_client_size(owner.hwnd, 300, 200));
        let client = get_client_rect(owner.hwnd).expect("client rect");
        assert_eq!((client.right - client.left, client.bottom - client.top), (300, 200));
        assert!(
            !ui_driver::set_window_client_size(owner.hwnd, 0, 200),
            "an empty client is refused"
        );

        assert!(ui_driver::move_window_to(owner.hwnd, -19000, -18000));
        let (left, top, right, bottom) = ui_driver::window_rect_of(owner.hwnd).expect("window rect");
        assert_eq!((left, top), (-19000, -18000));

        let (width, height, bgra) = ui_driver::capture_window_bgra(owner.hwnd).expect("capture");
        assert_eq!((width as i32, height as i32), (right - left, bottom - top));
        assert_eq!(bgra.len(), width as usize * height as usize * 4);
        assert!(
            bgra.iter().any(|&byte| byte != 0),
            "the printed window is not all black"
        );
    });
}

#[test]
#[ignore = "native: needs desktop"]
fn a_stale_handle_is_refused_without_a_panic() {
    assert!(ui_driver::capture_window_bgra(0).is_none());
    assert!(!ui_driver::set_window_client_size(0, 100, 100));
    assert!(!ui_driver::move_window_to(0, 0, 0));
    assert!(ui_driver::window_rect_of(0).is_none());
}
