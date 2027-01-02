//! Rust-only (no C# counterpart): the texts of "Recent folders", in English and Vietnamese.

use super::{fixed, pick_with as pick};

pub fn menu(code: &str) -> String {
    fixed(code, "Recent folders", "Thư mục gần đây")
}

pub fn clear(code: &str) -> String {
    fixed(code, "Clear list", "Xóa danh sách")
}

/// The line of the empty screen that names the folder shown last.
pub fn hint(code: &str, folder: &str) -> String {
    pick(
        code,
        || format!("Last folder: {folder} (right-click > Recent folders)"),
        || format!("Thư mục gần nhất: {folder} (chuột phải > Thư mục gần đây)"),
    )
}

pub fn missing(code: &str, folder: &str) -> String {
    pick(
        code,
        || format!("The folder is not there any more and was taken off the list: {folder}"),
        || format!("Thư mục không còn nữa nên đã bỏ khỏi danh sách: {folder}"),
    )
}

pub fn subfolder_hint(code: &str, key: &str) -> String {
    pick(
        code,
        || format!("Press Ctrl+{key} to choose one of them (the dialog starts here)"),
        || format!("Nhấn Ctrl+{key} để chọn một thư mục con (hộp chọn mở ngay tại đây)"),
    )
}
