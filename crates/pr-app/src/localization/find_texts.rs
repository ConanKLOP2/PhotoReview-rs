//! Rust-only (no C# counterpart): the texts of "Find by file name" and of the kept sort and filter, in English and
//! Vietnamese.

use super::fixed;

pub fn menu(code: &str) -> String {
    fixed(code, "Find by file name...", "Tìm theo tên tệp...")
}

pub fn title(code: &str) -> String {
    fixed(code, "Find by file name", "Tìm theo tên tệp")
}

pub fn label(code: &str) -> String {
    fixed(
        code,
        "Parts of file names, separated by spaces or commas (empty: every name)",
        "Một phần tên tệp, cách nhau bằng dấu cách hoặc dấu phẩy (để trống: mọi tên)",
    )
}

pub fn keep_view(code: &str) -> String {
    fixed(
        code,
        "Keep sort and filter for every folder",
        "Giữ sắp xếp và bộ lọc cho mọi thư mục",
    )
}

pub fn reading_for_kept_view(code: &str) -> String {
    fixed(
        code,
        "Reading photo information for the kept sort and filter...",
        "Đang đọc thông tin ảnh cho sắp xếp và bộ lọc đã giữ...",
    )
}
