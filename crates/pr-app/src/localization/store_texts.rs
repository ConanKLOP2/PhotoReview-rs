//! Rust-only, no C# counterpart: why a JSON store of the app could not be read or written, in English and Vietnamese,
//! with what to do about it. The logs keep the English `Display` of [`StoreError`].

use pr_core::library::json_store::StoreError;

use super::pick_with as pick;
use crate::coordinators::develop::photo_changed;

/// `detail`: the `Display` text of a [`StoreError`] (the jobs report text). `file`: the name of the store's file. A
/// text of the system is returned as it is.
pub fn detail(code: &str, detail: &str, file: &str) -> String {
    if detail == StoreError::Busy.to_string() {
        pick(
            code,
            || "another window kept the file locked; close it and try again".to_owned(),
            || "cửa sổ khác đang khoá tệp; hãy đóng cửa sổ đó rồi thử lại".to_owned(),
        )
    } else if detail == StoreError::Damaged.to_string() {
        pick(
            code,
            || format!("{file} is damaged and is left as it is; rename or delete it"),
            || format!("tệp {file} bị hỏng và được giữ nguyên; hãy đổi tên hoặc xóa tệp đó"),
        )
    } else if detail == StoreError::Newer.to_string() {
        pick(
            code,
            || format!("{file} is from a newer version and is left as it is; update the app"),
            || format!("tệp {file} do phiên bản mới hơn ghi và được giữ nguyên; hãy cập nhật ứng dụng"),
        )
    } else if detail == StoreError::TooLarge.to_string() {
        pick(
            code,
            || format!("{file} would become too large and is not written; remove entries you no longer need"),
            || format!("tệp {file} sẽ quá lớn nên không được ghi; hãy xóa bớt mục không còn cần"),
        )
    } else if detail == photo_changed().to_string() {
        pick(
            code,
            || "the photo changed since it was opened; open it again".to_owned(),
            || "ảnh đã thay đổi từ lúc mở; hãy mở lại ảnh".to_owned(),
        )
    } else {
        detail.to_owned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_fixed_store_error_is_translated() {
        let errors = [
            StoreError::Busy,
            StoreError::Damaged,
            StoreError::Newer,
            StoreError::TooLarge,
            photo_changed(),
        ];
        for error in errors {
            let english = error.to_string();
            assert_ne!(detail("vi", &english, "edits.json"), english);
        }
        assert_eq!(detail("vi", "system text", "edits.json"), "system text");
    }
}
