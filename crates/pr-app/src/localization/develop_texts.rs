//! Rust-only, no C# counterpart: the texts of the later additions to Develop (typing a value, resetting a section,
//! managing presets, pasting crop and straighten, the lines of Auto), in English and Vietnamese.

use super::pick_with as pick;

/// The line while Auto looks at the photo.
pub fn auto_measuring(code: &str) -> String {
    pick(
        code,
        || "Auto: measuring the photo…".to_owned(),
        || "Tự động: đang đo ảnh…".to_owned(),
    )
}

/// The answer of Auto came for values that are not the current ones any more.
pub fn auto_discarded(code: &str) -> String {
    pick(
        code,
        || "Auto was not applied: the values changed while it measured.".to_owned(),
        || "Chưa áp dụng Tự động: thông số đã đổi trong lúc đo.".to_owned(),
    )
}

/// The line under the title of the box that takes a typed value.
pub fn value_range(code: &str, min: &str, max: &str) -> String {
    pick(
        code,
        || format!("New value ({min} to {max}):"),
        || format!("Giá trị mới ({min} đến {max}):"),
    )
}

pub fn value_not_a_number(code: &str) -> String {
    pick(
        code,
        || "That is not a number: the value was not changed.".to_owned(),
        || "Đó không phải là số: giữ nguyên giá trị.".to_owned(),
    )
}

pub fn reset_section(code: &str) -> String {
    pick(code, || "Reset section".to_owned(), || "Đặt lại mục này".to_owned())
}

pub fn apply_previous(code: &str) -> String {
    pick(
        code,
        || "Apply previous edit".to_owned(),
        || "Áp dụng như ảnh vừa sửa".to_owned(),
    )
}

pub fn paste_geometry(code: &str) -> String {
    pick(
        code,
        || "Paste crop and straighten".to_owned(),
        || "Dán phần cắt và góc chỉnh thẳng".to_owned(),
    )
}

pub fn confirm_paste_geometry(code: &str, photos: usize) -> String {
    pick(
        code,
        || {
            format!(
                "Paste the copied crop and straighten angle onto {photos} photos?\nThe crop ratio and place are those seen on the copied photo, also on a photo of the other orientation. A copied photo without a crop takes the crops away. Tone, colour and rotation stay as they are.\n\nCtrl+Z takes it back while the app stays open."
            )
        },
        || {
            format!(
                "Dán phần cắt và góc chỉnh thẳng đã sao chép cho {photos} ảnh?\nTỷ lệ và vị trí khung cắt giống như thấy trên ảnh đã sao chép, kể cả khi ảnh đích khác chiều dọc/ngang. Ảnh sao chép không cắt thì phần cắt của ảnh đích bị bỏ. Sắc độ, màu và xoay được giữ nguyên.\n\nCtrl+Z hoàn tác được khi ứng dụng còn mở."
            )
        },
    )
}

pub fn manage_presets(code: &str) -> String {
    pick(code, || "Manage presets".to_owned(), || "Quản lý mẫu".to_owned())
}

pub fn update_preset(code: &str) -> String {
    pick(
        code,
        || "Update with current values".to_owned(),
        || "Cập nhật bằng giá trị hiện tại".to_owned(),
    )
}

pub fn rename_preset(code: &str) -> String {
    pick(code, || "Rename…".to_owned(), || "Đổi tên…".to_owned())
}

pub fn delete_preset(code: &str) -> String {
    pick(code, || "Delete…".to_owned(), || "Xoá…".to_owned())
}

pub fn update_question(code: &str, name: &str) -> String {
    pick(
        code,
        || format!("Replace the values of the preset \"{name}\" with those of this photo?"),
        || format!("Thay giá trị của mẫu \"{name}\" bằng giá trị của ảnh này?"),
    )
}

pub fn delete_question(code: &str, name: &str) -> String {
    pick(
        code,
        || format!("Delete the preset \"{name}\"? This cannot be undone."),
        || format!("Xoá mẫu \"{name}\"? Không hoàn tác được."),
    )
}

pub fn preset_deleted(code: &str, name: &str) -> String {
    pick(
        code,
        || format!("Preset \"{name}\" deleted."),
        || format!("Đã xoá mẫu \"{name}\"."),
    )
}

pub fn preset_renamed(code: &str, name: &str) -> String {
    pick(
        code,
        || format!("Preset renamed to \"{name}\"."),
        || format!("Đã đổi tên mẫu thành \"{name}\"."),
    )
}

/// A delete or a rename that was refused; `detail` says why.
pub fn preset_not_changed(code: &str, name: &str, detail: &str) -> String {
    pick(
        code,
        || format!("The preset \"{name}\" was not changed ({detail})."),
        || format!("Chưa thay đổi được mẫu \"{name}\" ({detail})."),
    )
}

pub fn preset_changed_meanwhile(code: &str) -> String {
    pick(
        code,
        || "it changed or is gone; the list was read again".to_owned(),
        || "mẫu đã đổi hoặc không còn; danh sách đã được đọc lại".to_owned(),
    )
}
