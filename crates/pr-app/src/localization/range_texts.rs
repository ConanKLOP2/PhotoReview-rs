//! Rust-only, no C# counterpart: the texts of the masks by brightness, in English and Vietnamese.

/// A text of the range controls of the Masks panel and of its status line.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RangeText {
    AddLuminance,
    LimitBy,
    LimitNone,
    LimitLuminance,
    From,
    To,
    SoftLow,
    SoftHigh,
    Invert,
    /// The colours of the photo are being read for the red picture.
    Reading,
    /// They cannot be read.
    Unreadable,
}

impl RangeText {
    pub const ALL: [Self; 11] = [
        Self::AddLuminance,
        Self::LimitBy,
        Self::LimitNone,
        Self::LimitLuminance,
        Self::From,
        Self::To,
        Self::SoftLow,
        Self::SoftHigh,
        Self::Invert,
        Self::Reading,
        Self::Unreadable,
    ];
}

fn is_vietnamese(language_code: &str) -> bool {
    let primary = language_code.trim().split(['-', '_']).next().unwrap_or("");
    primary.eq_ignore_ascii_case("vi")
}

/// The text for a language code, as [`super::workspace_texts::text_for`].
pub fn text_for(language_code: &str, text: RangeText) -> String {
    let (english, vietnamese) = match text {
        RangeText::AddLuminance => ("Luminance range", "Vùng theo độ sáng"),
        RangeText::LimitBy => ("Limit by:", "Giới hạn theo:"),
        RangeText::LimitNone => ("None", "Không"),
        RangeText::LimitLuminance => ("Luminance", "Độ sáng"),
        RangeText::From => ("From", "Từ"),
        RangeText::To => ("To", "Đến"),
        RangeText::SoftLow => ("Soft low", "Mềm phía tối"),
        RangeText::SoftHigh => ("Soft high", "Mềm phía sáng"),
        RangeText::Invert => ("Invert range", "Đảo vùng"),
        RangeText::Reading => ("Reading the photo…", "Đang đọc ảnh…"),
        RangeText::Unreadable => (
            "The photo cannot be read, so the range is not shown in red",
            "Không đọc được ảnh nên không hiện vùng màu đỏ",
        ),
    };
    if is_vietnamese(language_code) {
        vietnamese.to_owned()
    } else {
        english.to_owned()
    }
}

/// The name of a mask of the whole photo by brightness in the list; `number` counts from 1.
pub fn mask_name(language_code: &str, number: usize) -> String {
    let kind = text_for(language_code, RangeText::LimitLuminance);
    format!("{kind} {number}")
}
