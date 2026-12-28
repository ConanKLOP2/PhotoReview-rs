//! Rust-only (no C# counterpart): the texts of web galleries, in English and Vietnamese.

use super::{fixed, pick_with as pick};

pub fn name(code: &str) -> String {
    fixed(code, "Web gallery", "Thư viện web")
}

pub fn menu(code: &str) -> String {
    fixed(code, "Web gallery…", "Tạo thư viện web…")
}

pub fn open_folder(code: &str) -> String {
    fixed(code, "Open web gallery folder", "Mở thư mục thư viện web")
}

/// The question without a selection.
pub fn all_shown(code: &str, photos: usize) -> String {
    pick(
        code,
        || {
            let noun = if photos == 1 { "photo" } else { "photos" };
            format!("No photos are selected. Make a web gallery of all {photos} shown {noun}?")
        },
        || format!("Chưa chọn ảnh nào. Tạo thư viện web từ cả {photos} ảnh đang hiển thị?"),
    )
}

pub fn title_label(code: &str) -> String {
    fixed(code, "Title", "Tiêu đề")
}

pub fn destination_label(code: &str) -> String {
    fixed(code, "Destination folder", "Thư mục đích")
}

pub fn size_label(code: &str) -> String {
    fixed(code, "Large pictures", "Cỡ ảnh lớn")
}

pub fn captions_label(code: &str) -> String {
    fixed(
        code,
        "Captions (title, caption or file name)",
        "Chú thích (tiêu đề, mô tả hoặc tên tệp)",
    )
}

pub fn choose_destination(code: &str) -> String {
    fixed(code, "Choose the destination folder.", "Hãy chọn thư mục đích.")
}

pub fn create(code: &str) -> String {
    fixed(code, "Create", "Tạo")
}

pub fn close(code: &str) -> String {
    fixed(code, "Close", "Đóng")
}

pub fn next(code: &str) -> String {
    fixed(code, "Next", "Ảnh sau")
}

pub fn previous(code: &str) -> String {
    fixed(code, "Previous", "Ảnh trước")
}

pub fn progress(code: &str, done: usize, total: usize) -> String {
    pick(
        code,
        || format!("Web gallery: {done} of {total} (Esc stops)"),
        || format!("Thư viện web: {done}/{total} (Esc để dừng)"),
    )
}

pub fn ready(code: &str, photos: usize, folder: &str) -> String {
    pick(
        code,
        || {
            let noun = if photos == 1 { "photo" } else { "photos" };
            format!("Web gallery ready: {photos} {noun} in \"{folder}\".")
        },
        || format!("Đã tạo thư viện web: {photos} ảnh trong \"{folder}\"."),
    )
}

pub fn skipped(code: &str, photos: usize) -> String {
    pick(
        code,
        || format!("Could not be added: {photos}."),
        || format!("Không thêm được: {photos} ảnh."),
    )
}

pub fn from_preview(code: &str, photos: usize) -> String {
    pick(
        code,
        || format!("RAW made from the preview: {photos}."),
        || format!("RAW dùng ảnh xem trước: {photos}."),
    )
}

pub fn stacked_left(code: &str, photos: usize) -> String {
    pick(
        code,
        || format!("Left out in collapsed stacks: {photos}."),
        || format!("Không gồm {photos} ảnh nằm trong chồng đang gộp."),
    )
}

pub fn canceled(code: &str) -> String {
    fixed(code, "Web gallery cancelled.", "Đã huỷ tạo thư viện web.")
}

pub fn list_changed(code: &str) -> String {
    fixed(
        code,
        "The photos changed meanwhile; no web gallery was made.",
        "Danh sách ảnh đã thay đổi; chưa tạo thư viện web.",
    )
}

pub fn no_destination(code: &str) -> String {
    fixed(
        code,
        "The destination folder does not exist; no web gallery was made.",
        "Thư mục đích không tồn tại; chưa tạo thư viện web.",
    )
}

pub fn no_photo(code: &str) -> String {
    fixed(
        code,
        "None of the photos could be used; no web gallery was made.",
        "Không dùng được ảnh nào; chưa tạo thư viện web.",
    )
}

pub fn failed(code: &str, reason: &str) -> String {
    pick(
        code,
        || format!("The web gallery could not be written: {reason}"),
        || format!("Không ghi được thư viện web: {reason}"),
    )
}

pub fn open_failed(code: &str, reason: &str) -> String {
    pick(
        code,
        || format!("The folder could not be opened: {reason}"),
        || format!("Không mở được thư mục: {reason}"),
    )
}
