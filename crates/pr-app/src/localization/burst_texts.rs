//! Rust-only, no C# counterpart: the texts of the search for photos taken in a row, in English and Vietnamese.

use super::{fixed, pick_with as pick};

pub fn panel(code: &str) -> String {
    fixed(code, "Bursts", "Ảnh chụp liên tiếp")
}

pub fn find(code: &str) -> String {
    fixed(code, "Find bursts", "Tìm ảnh chụp liên tiếp")
}

pub fn stop(code: &str) -> String {
    fixed(code, "Stop", "Dừng")
}

pub fn progress(code: &str, done: usize, total: usize) -> String {
    pick(code, || format!("{done} of {total}"), || format!("{done}/{total}"))
}

pub fn row(code: &str, photos: usize, time: &str) -> String {
    pick(
        code,
        || format!("{photos} photos, {time}"),
        || format!("{photos} ảnh, {time}"),
    )
}

pub fn more(code: &str, runs: usize) -> String {
    pick(code, || format!("and {runs} more"), || format!("và {runs} loạt nữa"))
}

pub fn none_found(code: &str) -> String {
    fixed(
        code,
        "No photos taken in a row were found.",
        "Không thấy ảnh chụp liên tiếp.",
    )
}

pub fn without_time(code: &str, photos: usize) -> String {
    pick(
        code,
        || {
            let (noun, verb) = if photos == 1 {
                ("photo", "was")
            } else {
                ("photos", "were")
            };
            format!("{photos} {noun} without a capture time {verb} skipped.")
        },
        || format!("Bỏ qua {photos} ảnh không có giờ chụp."),
    )
}

pub fn unreadable(code: &str, photos: usize) -> String {
    pick(
        code,
        || {
            let noun = if photos == 1 { "photo" } else { "photos" };
            format!("{photos} {noun} could not be read.")
        },
        || format!("Không đọc được {photos} ảnh."),
    )
}

pub fn note(code: &str) -> String {
    fixed(
        code,
        "Grouped by camera and capture time only. Copies and exports of one shot can show up as a burst.",
        "Chỉ nhóm theo máy ảnh và giờ chụp. Bản sao hoặc bản xuất của cùng một ảnh có thể bị xem là một loạt.",
    )
}

pub fn gap(code: &str, seconds: u32) -> String {
    pick(code, || format!("{seconds} s"), || format!("{seconds} giây"))
}

pub fn gap_tip(code: &str) -> String {
    fixed(
        code,
        "The longest pause between two shots of one burst.",
        "Khoảng nghỉ dài nhất giữa hai ảnh của một loạt.",
    )
}

pub fn stack_all(code: &str) -> String {
    fixed(code, "Stack the bursts", "Gộp các chuỗi thành stack")
}

pub fn stacked(code: &str, stacks: usize) -> String {
    pick(
        code,
        || {
            let noun = if stacks == 1 { "stack" } else { "stacks" };
            format!("Made {stacks} {noun}.")
        },
        || format!("Đã tạo {stacks} stack."),
    )
}

pub fn nothing_to_stack(code: &str) -> String {
    fixed(
        code,
        "There is no burst left to stack.",
        "Không còn chuỗi nào để gộp thành stack.",
    )
}

pub fn hidden_by_filter(code: &str) -> String {
    fixed(
        code,
        "A filter hides the photos of this burst.",
        "Bộ lọc đang ẩn các ảnh của loạt này.",
    )
}

pub fn failed(code: &str) -> String {
    fixed(
        code,
        "The photos taken in a row could not be searched.",
        "Không tìm được ảnh chụp liên tiếp.",
    )
}
