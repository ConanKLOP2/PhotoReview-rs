//! Rust-only, no C# counterpart: the texts of the pinned tool strip of Develop, in English and Vietnamese.

/// The label of a button of the strip, or what it says on hover.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToolText {
    Crop,
    Spot,
    Remove,
    Masks,
    Neutral,
    Noise,
    CropTip,
    SpotTip,
    RemoveTip,
    MasksTip,
    NeutralTip,
    NoiseTip,
}

/// The text for a language code (`"vi"`, `"vi-VN"`, any case = Vietnamese; everything else English).
pub fn text_for(language_code: &str, text: ToolText) -> String {
    let primary = language_code.trim().split(['-', '_']).next().unwrap_or("");
    if primary.eq_ignore_ascii_case("vi") {
        vietnamese(text).to_owned()
    } else {
        english(text).to_owned()
    }
}

fn english(text: ToolText) -> &'static str {
    match text {
        ToolText::Crop => "Crop",
        ToolText::Spot => "Spot",
        ToolText::Remove => "Remove",
        ToolText::Masks => "Masks",
        ToolText::Neutral => "Neutral",
        ToolText::Noise => "Noise",
        ToolText::CropTip => "Crop the photo (R)",
        ToolText::SpotTip => "Remove blemishes with spots (Q)",
        ToolText::RemoveTip => "Paint over an object to remove it",
        ToolText::MasksTip => "Edit parts of the photo with masks",
        ToolText::NeutralTip => "Click a grey point to set the white balance",
        ToolText::NoiseTip => "Reduce the noise of a RAW with AI",
    }
}

fn vietnamese(text: ToolText) -> &'static str {
    match text {
        ToolText::Crop => "Cắt",
        ToolText::Spot => "Xoá mụn",
        ToolText::Remove => "Xoá vật",
        ToolText::Masks => "Vùng chỉnh",
        ToolText::Neutral => "Điểm xám",
        ToolText::Noise => "Khử nhiễu",
        ToolText::CropTip => "Cắt ảnh (R)",
        ToolText::SpotTip => "Xoá mụn và vết nhỏ bằng điểm sửa (Q)",
        ToolText::RemoveTip => "Tô lên vật thể để xoá",
        ToolText::MasksTip => "Chỉnh riêng từng vùng của ảnh",
        ToolText::NeutralTip => "Bấm vào điểm xám để cân bằng trắng",
        ToolText::NoiseTip => "Khử nhiễu ảnh RAW bằng AI",
    }
}
