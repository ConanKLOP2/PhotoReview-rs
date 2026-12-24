//! Rust-only, no C# counterpart (ADR-D-2026-12-24): the texts of the workspace layout, in English and Vietnamese, in a
//! table of their own beside [`feature_texts`](super::feature_texts).

/// One text of the workspace.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WorkspaceText {
    /// Ctrl+Z in Develop with an empty edit history.
    NothingToUndo,
    ModuleLibrary,
    ModuleDevelop,
    ViewLoupe,
    ViewCompare,
    ViewSurvey,
    ViewGrid,
    /// The layout switch while Classic is on.
    SwitchToWorkspace,
    /// The layout switch while the workspace is on.
    SwitchToClassic,
}

fn english(text: WorkspaceText) -> String {
    match text {
        WorkspaceText::NothingToUndo => "Nothing left to undo".to_owned(),
        WorkspaceText::ModuleLibrary => "Library".to_owned(),
        WorkspaceText::ModuleDevelop => "Develop".to_owned(),
        WorkspaceText::ViewLoupe => "Loupe".to_owned(),
        WorkspaceText::ViewCompare => "Compare".to_owned(),
        WorkspaceText::ViewSurvey => "Survey".to_owned(),
        WorkspaceText::ViewGrid => "Grid".to_owned(),
        WorkspaceText::SwitchToWorkspace => "Switch to workspace layout".to_owned(),
        WorkspaceText::SwitchToClassic => "Switch to classic layout".to_owned(),
    }
}

fn vietnamese(text: WorkspaceText) -> String {
    match text {
        WorkspaceText::NothingToUndo => "Không còn gì để hoàn tác".to_owned(),
        WorkspaceText::ModuleLibrary => "Thư viện".to_owned(),
        WorkspaceText::ModuleDevelop => "Chỉnh sửa".to_owned(),
        WorkspaceText::ViewLoupe => "Xem một ảnh".to_owned(),
        WorkspaceText::ViewCompare => "So sánh".to_owned(),
        WorkspaceText::ViewSurvey => "Khảo sát".to_owned(),
        WorkspaceText::ViewGrid => "Lưới".to_owned(),
        WorkspaceText::SwitchToWorkspace => "Chuyển sang bố cục không gian làm việc".to_owned(),
        WorkspaceText::SwitchToClassic => "Chuyển sang bố cục cổ điển".to_owned(),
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
