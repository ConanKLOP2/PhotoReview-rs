//! Rust-only (no C# counterpart): the texts of the slideshow, in English and Vietnamese.

use super::{fixed, pick_with as pick};

pub fn name(code: &str) -> String {
    fixed(code, "Slideshow", "Trình chiếu")
}

pub fn start(code: &str) -> String {
    fixed(code, "Start", "Bắt đầu")
}

pub fn stop(code: &str) -> String {
    fixed(code, "Stop", "Dừng")
}

pub fn pause(code: &str) -> String {
    fixed(code, "Pause", "Tạm dừng")
}

pub fn resume(code: &str) -> String {
    fixed(code, "Resume", "Tiếp tục")
}

pub fn interval(code: &str) -> String {
    fixed(code, "Time per photo", "Thời gian mỗi ảnh")
}

pub fn seconds(code: &str, seconds: u32) -> String {
    pick(code, || format!("{seconds} s"), || format!("{seconds} giây"))
}

pub fn repeat(code: &str) -> String {
    fixed(code, "Repeat", "Lặp lại")
}

pub fn shuffle(code: &str) -> String {
    fixed(code, "Random order", "Thứ tự ngẫu nhiên")
}

pub fn none_shown(code: &str) -> String {
    fixed(
        code,
        "The slideshow stopped: no photo could be shown.",
        "Đã dừng trình chiếu: không hiển thị được ảnh nào.",
    )
}
