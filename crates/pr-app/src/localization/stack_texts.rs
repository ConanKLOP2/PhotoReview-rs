//! Rust-only (no C# counterpart): the texts of stacks, in English and Vietnamese.

use super::{fixed, pick_with as pick};

pub fn not_followed(code: &str, detail: &str) -> String {
    pick(
        code,
        || format!("The stacks did not follow the file: {detail}."),
        || format!("Stack ảnh không đi theo tệp: {detail}."),
    )
}

pub fn name(code: &str) -> String {
    fixed(code, "Stacks", "Stack ảnh")
}

pub fn group(code: &str) -> String {
    fixed(code, "Group into a stack", "Gộp thành stack")
}

pub fn ungroup(code: &str) -> String {
    fixed(code, "Unstack", "Bỏ stack")
}

pub fn open(code: &str) -> String {
    fixed(code, "Open the stack", "Mở stack")
}

pub fn collapse(code: &str) -> String {
    fixed(code, "Collapse the stack", "Thu gọn stack")
}

pub fn set_top(code: &str) -> String {
    fixed(code, "Set as top of the stack", "Đặt làm ảnh đại diện")
}

pub fn select_stack(code: &str) -> String {
    fixed(code, "Select the whole stack", "Chọn cả stack")
}

pub fn remove(code: &str) -> String {
    fixed(code, "Remove from the stack", "Đưa ảnh ra khỏi stack")
}

pub fn collapse_all(code: &str) -> String {
    fixed(code, "Collapse all stacks", "Thu gọn mọi stack")
}

pub fn open_all(code: &str) -> String {
    fixed(code, "Open all stacks", "Mở mọi stack")
}

pub fn need_two(code: &str) -> String {
    fixed(
        code,
        "Select at least two photos to make a stack.",
        "Hãy chọn ít nhất hai ảnh để gộp thành stack.",
    )
}

pub fn one_folder(code: &str) -> String {
    fixed(
        code,
        "A stack holds photos of one folder only.",
        "Stack chỉ chứa ảnh của cùng một thư mục.",
    )
}

pub fn not_saved(code: &str, detail: &str) -> String {
    pick(
        code,
        || format!("The stacks could not be saved: {detail}."),
        || format!("Không lưu được stack ảnh: {detail}."),
    )
}

pub fn not_changed(code: &str, count: usize) -> String {
    pick(
        code,
        || match count {
            1 => "1 more photo of the stack was not changed.".to_owned(),
            _ => format!("{count} more photos of the stack were not changed."),
        },
        || format!("Còn {count} ảnh trong stack không bị đổi."),
    )
}
