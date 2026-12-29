//! Rust-only, no C# counterpart: the texts of the guided and the automatic upright, in English and Vietnamese.

use pr_imaging::develop::auto_upright::AutoUprightMode;
use pr_imaging::develop::upright::GuideError;

/// One sentence or label.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UprightText {
    /// The button that opens and closes the tool.
    Button,
    Done,
    Clear,
    /// The line while no line is drawn.
    Hint,
    /// How many lines are drawn.
    Count(usize),
    /// Why the lines give no values.
    Error(GuideError),
    /// The three buttons of the automatic upright.
    AutoButton(AutoUprightMode),
    AutoWeak,
    AutoStraight,
    AutoUnreadable,
}

/// The text for a language code (`"vi"`, `"vi-VN"`, any case = Vietnamese; everything else English).
pub fn text_for(language_code: &str, text: UprightText) -> String {
    if super::is_vietnamese(language_code) {
        vietnamese(text)
    } else {
        english(text)
    }
}

fn english(text: UprightText) -> String {
    match text {
        UprightText::Button => "Guided upright",
        UprightText::Done => "Done",
        UprightText::Clear => "Clear lines",
        UprightText::Hint => "Draw 2 to 4 lines that should be vertical or horizontal",
        UprightText::Count(count) => return format!("Lines: {count}"),
        UprightText::Error(error) => match error {
            GuideError::TooFew => "Draw at least 2 lines",
            GuideError::TooMany => "Draw at most 4 lines",
            GuideError::TooShort => "A line is too short",
            GuideError::Duplicate => "Two lines are the same",
            GuideError::NotFinite => "These lines cannot be used",
            GuideError::OutOfRange => "The lines ask for more than the sliders give",
            GuideError::Inconsistent => "No correction makes every line straight",
        },
        UprightText::AutoButton(mode) => match mode {
            AutoUprightMode::Level => "Auto level",
            AutoUprightMode::Vertical => "Auto vertical",
            AutoUprightMode::Full => "Auto full",
        },
        UprightText::AutoWeak => "No clear enough lines in this photo: nothing was changed",
        UprightText::AutoStraight => "The lines in this photo are straight already",
        UprightText::AutoUnreadable => "Auto upright could not read this photo",
    }
    .to_owned()
}

fn vietnamese(text: UprightText) -> String {
    match text {
        UprightText::Button => "Kẻ đường dẫn",
        UprightText::Done => "Xong",
        UprightText::Clear => "Xóa đường",
        UprightText::Hint => "Kẻ 2 đến 4 đường lẽ ra phải thẳng đứng hoặc nằm ngang",
        UprightText::Count(count) => return format!("Số đường: {count}"),
        UprightText::Error(error) => match error {
            GuideError::TooFew => "Hãy kẻ ít nhất 2 đường",
            GuideError::TooMany => "Chỉ kẻ tối đa 4 đường",
            GuideError::TooShort => "Có đường quá ngắn",
            GuideError::Duplicate => "Có hai đường trùng nhau",
            GuideError::NotFinite => "Không dùng được các đường này",
            GuideError::OutOfRange => "Các đường cần chỉnh quá giới hạn của thanh trượt",
            GuideError::Inconsistent => "Không cách chỉnh nào làm mọi đường thẳng được",
        },
        UprightText::AutoButton(mode) => match mode {
            AutoUprightMode::Level => "Tự cân ngang",
            AutoUprightMode::Vertical => "Tự dựng đứng",
            AutoUprightMode::Full => "Tự chỉnh cả hai",
        },
        UprightText::AutoWeak => "Ảnh không có đường đủ rõ: giữ nguyên",
        UprightText::AutoStraight => "Các đường trong ảnh đã thẳng sẵn",
        UprightText::AutoUnreadable => "Tự chỉnh phối cảnh không đọc được ảnh này",
    }
    .to_owned()
}
