//! Rust-only (no C# counterpart): the texts of the second screen, in English and Vietnamese.

use super::fixed;

pub fn name(code: &str) -> String {
    fixed(code, "Second screen", "Màn hình phụ")
}

pub fn open(code: &str) -> String {
    fixed(code, "Show the second screen", "Mở màn hình phụ")
}

pub fn loupe(code: &str) -> String {
    fixed(code, "Current photo", "Ảnh đang xem")
}

pub fn locked_mode(code: &str) -> String {
    fixed(code, "Locked photo", "Ảnh đã khóa")
}

pub fn compare(code: &str) -> String {
    fixed(code, "Compare with the locked photo", "So sánh với ảnh đã khóa")
}

pub fn grid(code: &str) -> String {
    fixed(code, "Grid", "Lưới")
}

pub fn full_screen(code: &str) -> String {
    fixed(code, "Full screen", "Toàn màn hình")
}

pub fn next_monitor(code: &str) -> String {
    fixed(code, "Next monitor", "Màn hình kế tiếp")
}

pub fn follow_zoom(code: &str) -> String {
    fixed(code, "Follow the main zoom", "Theo mức phóng của cửa sổ chính")
}

pub fn caption(code: &str) -> String {
    fixed(code, "Show the caption", "Hiện chú thích")
}

pub fn lock(code: &str) -> String {
    fixed(code, "Lock this photo", "Khóa ảnh này")
}

/// The word of the caption.
pub fn locked(code: &str) -> String {
    fixed(code, "Locked", "Đã khóa")
}

pub fn no_photo(code: &str) -> String {
    fixed(code, "No photo to show", "Không có ảnh để hiển thị")
}

pub fn nothing_to_lock(code: &str) -> String {
    fixed(code, "There is no single photo to lock", "Không có một ảnh đơn để khóa")
}

pub fn refused(code: &str) -> String {
    fixed(
        code,
        "The second screen shows a locked photo; use the main window",
        "Màn hình phụ đang hiện ảnh đã khóa; hãy dùng cửa sổ chính",
    )
}

pub fn open_failed(code: &str) -> String {
    fixed(
        code,
        "The second screen could not be opened",
        "Không mở được màn hình phụ",
    )
}

pub fn monitor_gone(code: &str) -> String {
    fixed(
        code,
        "The monitor of the second screen is not connected",
        "Màn hình của cửa sổ phụ không còn được kết nối",
    )
}
