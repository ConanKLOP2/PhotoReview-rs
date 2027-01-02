//! Rust-only, no C# counterpart: the texts of the Keywords panel and of adding keywords, in English and Vietnamese.

use super::fixed as pick;
use pr_core::metadata::{KeywordError, MAX_KEYWORD_CHARS, MAX_KEYWORDS_PER_ENTRY};

/// The title of the panel.
pub fn panel_title(code: &str) -> String {
    pick(code, "Keywords", "Từ khoá")
}

pub fn add_button(code: &str) -> String {
    pick(code, "Add keywords… (Ctrl+K)", "Thêm từ khoá… (Ctrl+K)")
}

/// The entry of the right-click menu; the key is shown beside it.
pub fn menu_entry(code: &str) -> String {
    pick(code, "Add keywords…", "Thêm từ khoá…")
}

pub fn dialog_title(code: &str) -> String {
    pick(code, "Add keywords", "Thêm từ khoá")
}

pub fn dialog_label(code: &str) -> String {
    pick(
        code,
        "Separate keywords with commas",
        "Ngăn cách các từ khoá bằng dấu phẩy",
    )
}

pub fn none(code: &str) -> String {
    pick(code, "No keywords", "Chưa có từ khoá")
}

pub fn suggestions(code: &str) -> String {
    pick(code, "Suggestions", "Gợi ý")
}

pub fn more(code: &str, words: usize) -> String {
    pick(code, &format!("+{words} more"), &format!("còn {words} từ nữa"))
}

pub fn unread(code: &str, photos: usize) -> String {
    pick(
        code,
        &format!("{photos} photos not read yet"),
        &format!("{photos} ảnh chưa đọc"),
    )
}

pub fn unreadable(code: &str) -> String {
    pick(
        code,
        "The keywords in this file cannot be read, so they are not changed",
        "Không đọc được từ khoá trong tệp này nên không sửa",
    )
}

/// Why a typed entry is refused.
pub fn refused(code: &str, error: &KeywordError) -> String {
    match error {
        KeywordError::Empty => pick(code, "Type at least one keyword.", "Hãy nhập ít nhất một từ khoá."),
        KeywordError::TooLong => pick(
            code,
            &format!("A keyword can have at most {MAX_KEYWORD_CHARS} characters."),
            &format!("Mỗi từ khoá dài tối đa {MAX_KEYWORD_CHARS} ký tự."),
        ),
        KeywordError::Hierarchy => pick(
            code,
            "A keyword cannot contain '|'.",
            "Từ khoá không được chứa ký tự '|'.",
        ),
        KeywordError::TooMany => pick(
            code,
            &format!("At most {MAX_KEYWORDS_PER_ENTRY} keywords at a time."),
            &format!("Mỗi lần nhập tối đa {MAX_KEYWORDS_PER_ENTRY} từ khoá."),
        ),
        KeywordError::BadCharacter => pick(
            code,
            "A keyword has a character that cannot be saved.",
            "Từ khoá có ký tự không lưu được.",
        ),
    }
}

pub fn photo_changed(code: &str) -> String {
    pick(
        code,
        "The photo changed. Nothing was saved.",
        "Ảnh đã thay đổi. Chưa ghi gì.",
    )
}

/// The submenu that lists the words of the photo and those of the folder.
pub fn submenu(code: &str) -> String {
    pick(code, "Keywords", "Từ khoá")
}

pub fn remove_word(code: &str, word: &str) -> String {
    if super::is_vietnamese(code) {
        format!("Bỏ: {word}")
    } else {
        format!("Remove: {word}")
    }
}

pub fn add_word(code: &str, word: &str) -> String {
    if super::is_vietnamese(code) {
        format!("Thêm: {word}")
    } else {
        format!("Add: {word}")
    }
}

pub fn not_read(code: &str) -> String {
    pick(
        code,
        "The keywords of this photo are not read yet",
        "Chưa đọc được từ khoá của ảnh này",
    )
}

pub fn none_on_photo(code: &str) -> String {
    pick(code, "This photo has no keyword", "Ảnh này chưa có từ khoá")
}
