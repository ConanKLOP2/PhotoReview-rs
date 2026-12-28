//! Rust-only (no C# counterpart): the texts of places, in English and Vietnamese.

use super::{fixed, pick_with as pick};

pub fn panel(code: &str) -> String {
    fixed(code, "Places", "Địa điểm")
}

pub fn reading(code: &str) -> String {
    fixed(code, "Reading the location\u{2026}", "Đang đọc vị trí\u{2026}")
}

pub fn no_place(code: &str) -> String {
    fixed(code, "This photo has no location.", "Ảnh này không có vị trí.")
}

pub fn unreadable(code: &str) -> String {
    fixed(code, "The location could not be read.", "Không đọc được vị trí.")
}

pub fn altitude(code: &str, metres: f64) -> String {
    pick(
        code,
        || format!("Altitude: {metres:.0} m"),
        || format!("Độ cao: {metres:.0} m"),
    )
}

pub fn copy(code: &str) -> String {
    fixed(code, "Copy coordinates", "Sao chép tọa độ")
}

pub fn open_map(code: &str) -> String {
    fixed(
        code,
        "Open in OpenStreetMap (sends the coordinates)",
        "Mở trong OpenStreetMap (gửi tọa độ đi)",
    )
}

pub fn read_places(code: &str) -> String {
    fixed(code, "Read places", "Đọc vị trí")
}

pub fn stop(code: &str) -> String {
    fixed(code, "Stop", "Dừng")
}

pub fn progress(code: &str, done: usize, total: usize) -> String {
    pick(code, || format!("{done} of {total}"), || format!("{done}/{total}"))
}

pub fn counts(code: &str, with: usize, without: usize, unreadable: usize) -> String {
    pick(
        code,
        || format!("{with} with a location, {without} without, {unreadable} unreadable."),
        || format!("{with} ảnh có vị trí, {without} không có, {unreadable} không đọc được."),
    )
}

pub fn only_with_place(code: &str) -> String {
    fixed(code, "Only photos with a place", "Chỉ ảnh có vị trí")
}

pub fn row(name: &str, photos: usize) -> String {
    format!("{name} ({photos})")
}

pub fn more(code: &str, places: usize) -> String {
    pick(code, || format!("and {places} more"), || format!("và {places} nơi nữa"))
}

pub fn none_match(code: &str) -> String {
    fixed(
        code,
        "No photo in this list has a location.",
        "Không ảnh nào trong danh sách có vị trí.",
    )
}

pub fn hidden_by_filter(code: &str) -> String {
    fixed(
        code,
        "The filter hides the photos of this place.",
        "Bộ lọc đang ẩn các ảnh của nơi này.",
    )
}

pub fn copied(code: &str) -> String {
    fixed(code, "Coordinates copied.", "Đã sao chép tọa độ.")
}

pub fn copy_failed(code: &str) -> String {
    fixed(
        code,
        "The coordinates could not be copied.",
        "Không sao chép được tọa độ.",
    )
}

pub fn open_failed(code: &str) -> String {
    fixed(code, "The map could not be opened.", "Không mở được bản đồ.")
}

pub fn read_failed(code: &str) -> String {
    fixed(code, "Reading the locations failed.", "Đọc vị trí bị lỗi.")
}
