//! Rust-only, no C# counterpart: the texts of the colour grading and film grain sliders, in English and Vietnamese.

use crate::viewmodels::edit::{GradeAxis, GradeRange, LookField};

/// One sentence or label.
#[derive(Debug, Clone, Copy)]
pub enum LookText {
    /// The title of the panel, and the history step of several values of it.
    PanelGrading,
    /// The tabs.
    Range(GradeRange),
    /// The heading in the Effects panel, and the history step of several values of it.
    Grain,
    /// The row of a slider, under its tab or heading.
    Row { field: LookField, value: i32 },
    /// The same value on its own, as the history names it.
    Named { field: LookField, value: i32 },
}

/// The text for a language code (`"vi"`, `"vi-VN"`, any case = Vietnamese; everything else English).
pub fn text_for(language_code: &str, text: LookText) -> String {
    let primary = language_code.trim().split(['-', '_']).next().unwrap_or("");
    if primary.eq_ignore_ascii_case("vi") {
        vietnamese(text)
    } else {
        english(text)
    }
}

/// `value` as shown: with its sign where the slider goes both ways around 0.
fn number(field: LookField, value: i32) -> String {
    if field.range().0 < 0 && value > 0 {
        format!("+{value}")
    } else {
        value.to_string()
    }
}

fn english(text: LookText) -> String {
    match text {
        LookText::PanelGrading => "Colour grading".to_owned(),
        LookText::Range(range) => english_range(range).to_owned(),
        LookText::Grain => "Grain".to_owned(),
        LookText::Row { field, value } => {
            let name = match field {
                LookField::Grade(_, GradeAxis::Hue) => "Hue",
                LookField::Grade(_, GradeAxis::Saturation) => "Saturation",
                LookField::Grade(_, GradeAxis::Luminance) => "Luminance",
                LookField::GradeBlending => "Blending",
                LookField::GradeBalance => "Balance",
                LookField::GrainAmount => "Amount",
                LookField::GrainSize => "Size",
                LookField::GrainRoughness => "Roughness",
            };
            format!("{name} {}", number(field, value))
        }
        LookText::Named { field, value } => {
            let name = match field {
                LookField::Grade(range, axis) => {
                    let axis = match axis {
                        GradeAxis::Hue => "hue",
                        GradeAxis::Saturation => "saturation",
                        GradeAxis::Luminance => "luminance",
                    };
                    format!("{} {axis}", english_range(range))
                }
                LookField::GradeBlending => "Blending".to_owned(),
                LookField::GradeBalance => "Balance".to_owned(),
                LookField::GrainAmount => "Grain amount".to_owned(),
                LookField::GrainSize => "Grain size".to_owned(),
                LookField::GrainRoughness => "Grain roughness".to_owned(),
            };
            format!("{name} {}", number(field, value))
        }
    }
}

fn english_range(range: GradeRange) -> &'static str {
    match range {
        GradeRange::Shadows => "Shadows",
        GradeRange::Midtones => "Midtones",
        GradeRange::Highlights => "Highlights",
        GradeRange::Global => "Global",
    }
}

fn vietnamese(text: LookText) -> String {
    match text {
        LookText::PanelGrading => "Phân cấp màu".to_owned(),
        LookText::Range(range) => match range {
            GradeRange::Shadows => "Vùng tối",
            GradeRange::Midtones => "Trung gian",
            GradeRange::Highlights => "Vùng sáng",
            GradeRange::Global => "Toàn ảnh",
        }
        .to_owned(),
        LookText::Grain => "Hạt phim".to_owned(),
        LookText::Row { field, value } => {
            let name = match field {
                LookField::Grade(_, GradeAxis::Hue) => "Màu sắc",
                LookField::Grade(_, GradeAxis::Saturation) => "Độ bão hoà",
                LookField::Grade(_, GradeAxis::Luminance) => "Độ sáng",
                LookField::GradeBlending => "Hoà trộn",
                LookField::GradeBalance => "Cân bằng",
                LookField::GrainAmount => "Lượng",
                LookField::GrainSize => "Cỡ",
                LookField::GrainRoughness => "Độ thô",
            };
            format!("{name} {}", number(field, value))
        }
        LookText::Named { field, value } => {
            let name = match field {
                LookField::Grade(range, axis) => {
                    let axis = match axis {
                        GradeAxis::Hue => "Màu sắc",
                        GradeAxis::Saturation => "Độ bão hoà",
                        GradeAxis::Luminance => "Độ sáng",
                    };
                    let range = match range {
                        GradeRange::Shadows => "vùng tối",
                        GradeRange::Midtones => "trung gian",
                        GradeRange::Highlights => "vùng sáng",
                        GradeRange::Global => "toàn ảnh",
                    };
                    format!("{axis} {range}")
                }
                LookField::GradeBlending => "Hoà trộn".to_owned(),
                LookField::GradeBalance => "Cân bằng".to_owned(),
                LookField::GrainAmount => "Lượng hạt phim".to_owned(),
                LookField::GrainSize => "Cỡ hạt phim".to_owned(),
                LookField::GrainRoughness => "Độ thô hạt phim".to_owned(),
            };
            format!("{name} {}", number(field, value))
        }
    }
}
