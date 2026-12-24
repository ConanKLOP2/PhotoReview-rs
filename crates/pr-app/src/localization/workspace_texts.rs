//! Rust-only, no C# counterpart (ADR-D-2026-12-24): the texts of the workspace layout, in English and Vietnamese, in a
//! table of their own beside [`feature_texts`](super::feature_texts).

/// One text of the workspace.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WorkspaceText {
    /// Ctrl+Z in Develop with an empty edit history.
    NothingToUndo,
    /// The status line while Before/After shows the unedited photo.
    BeforeShown,
}

fn english(text: WorkspaceText) -> String {
    match text {
        WorkspaceText::NothingToUndo => "Nothing left to undo".to_owned(),
        WorkspaceText::BeforeShown => "Before: the unedited photo".to_owned(),
    }
}

fn vietnamese(text: WorkspaceText) -> String {
    match text {
        WorkspaceText::NothingToUndo => "Không còn gì để hoàn tác".to_owned(),
        WorkspaceText::BeforeShown => "Trước khi sửa: ảnh gốc".to_owned(),
    }
}

/// The text for a language code (`"vi"`, `"vi-VN"`, any case = Vietnamese; everything else English).
pub fn text_for(language_code: &str, text: WorkspaceText) -> String {
    let primary = language_code.trim().split(['-', '_']).next().unwrap_or("");
    if primary.eq_ignore_ascii_case("vi") {
        vietnamese(text)
    } else {
        english(text)
    }
}
