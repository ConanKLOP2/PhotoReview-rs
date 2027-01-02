//! Rust-only (no C# counterpart): the texts of "Find by file name", in English and Vietnamese.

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
