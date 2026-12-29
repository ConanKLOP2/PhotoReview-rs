//! Rust-only, no C# counterpart: the texts of the colour grading, film grain, perspective and camera calibration sliders, in English and Vietnamese.

use crate::viewmodels::edit::{GradeAxis, GradeRange, LookField, Primary, PrimaryAxis};

/// One sentence or label.
#[derive(Debug, Clone, Copy)]
pub enum LookText {
    /// The title of the panel, and the history step of several values of it.
    PanelGrading,
    /// The tabs.
    Range(GradeRange),
    /// The heading in the Effects panel, and the history step of several values of it.
    Grain,
    /// The title of the panel, and the history step of several values of it.
    PanelPerspective,
    /// The title of the panel, and the history step of several values of it.
    PanelCalibration,
    /// The heading of the two sliders of a primary.
    Primary(Primary),
    /// The row of a slider, under its tab or heading.
    Row { field: LookField, value: i32 },
    /// The same value on its own, as the history names it.
    Named { field: LookField, value: i32 },
    /// The status line while the keys change the value.
    EditStatus { field: LookField, value: i32 },
}

/// The text for a language code (`"vi"`, `"vi-VN"`, any case = Vietnamese; everything else English).
pub fn text_for(language_code: &str, text: LookText) -> String {
    if super::is_vietnamese(language_code) {
        vietnamese(text)
    } else {
        english(text)
    }
}

/// `value` as shown: with its sign where the slider goes both ways around 0.
fn number(field: LookField, value: i32) -> String {
    let sign = if field.range().0 < 0 && value > 0 { "+" } else { "" };
    match field {
        // Stored in hundredths of a degree.
        LookField::PerspVertical | LookField::PerspHorizontal => {
            let minus = if value < 0 { "-" } else { "" };
            let magnitude = value.unsigned_abs();
            format!("{sign}{minus}{}.{:02}°", magnitude / 100, magnitude % 100)
        }
        // 0 is the picture at its own size.
        LookField::PerspScale => format!("{}%", value.saturating_add(100)),
        _ => format!("{sign}{value}"),
    }
}

fn english(text: LookText) -> String {
    match text {
        LookText::PanelGrading => "Colour grading".to_owned(),
        LookText::Range(range) => english_range(range).to_owned(),
        LookText::Grain => "Grain".to_owned(),
        LookText::PanelPerspective => "Perspective".to_owned(),
        LookText::PanelCalibration => "Calibration".to_owned(),
        LookText::Primary(primary) => english_primary(primary).to_owned(),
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
                LookField::PerspVertical => "Vertical",
                LookField::PerspHorizontal => "Horizontal",
                LookField::PerspAspect => "Aspect",
                LookField::PerspScale => "Scale",
                LookField::PerspOffsetX => "Offset X",
                LookField::PerspOffsetY => "Offset Y",
                LookField::ShadowTint => "Shadow tint",
                LookField::Primary(_, PrimaryAxis::Hue) => "Hue",
                LookField::Primary(_, PrimaryAxis::Saturation) => "Saturation",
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
                LookField::PerspVertical => "Perspective vertical".to_owned(),
                LookField::PerspHorizontal => "Perspective horizontal".to_owned(),
                LookField::PerspAspect => "Perspective aspect".to_owned(),
                LookField::PerspScale => "Perspective scale".to_owned(),
                LookField::PerspOffsetX => "Perspective offset X".to_owned(),
                LookField::PerspOffsetY => "Perspective offset Y".to_owned(),
                LookField::ShadowTint => "Shadow tint".to_owned(),
                LookField::Primary(primary, axis) => {
                    let axis = match axis {
                        PrimaryAxis::Hue => "Hue",
                        PrimaryAxis::Saturation => "Saturation",
                    };
                    format!("{} - {axis}", english_primary(primary))
                }
            };
            format!("{name} {}", number(field, value))
        }
        LookText::EditStatus { field, value } => format!("Edit: {}", english(LookText::Named { field, value })),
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

fn english_primary(primary: Primary) -> &'static str {
    match primary {
        Primary::Red => "Red primary",
        Primary::Green => "Green primary",
        Primary::Blue => "Blue primary",
    }
}

fn vietnamese_primary(primary: Primary) -> &'static str {
    match primary {
        Primary::Red => "Màu gốc đỏ",
        Primary::Green => "Màu gốc lục",
        Primary::Blue => "Màu gốc lam",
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
        LookText::PanelPerspective => "Phối cảnh".to_owned(),
        LookText::PanelCalibration => "Hiệu chỉnh màu máy ảnh".to_owned(),
        LookText::Primary(primary) => vietnamese_primary(primary).to_owned(),
        LookText::Row { field, value } => {
            let name = match field {
                LookField::Grade(_, GradeAxis::Hue) => "Tông màu",
                LookField::Grade(_, GradeAxis::Saturation) => "Bão hoà",
                LookField::Grade(_, GradeAxis::Luminance) => "Độ sáng",
                LookField::GradeBlending => "Hoà trộn",
                LookField::GradeBalance => "Cân bằng",
                LookField::GrainAmount => "Lượng",
                LookField::GrainSize => "Cỡ",
                LookField::GrainRoughness => "Độ thô",
                LookField::PerspVertical => "Dọc",
                LookField::PerspHorizontal => "Ngang",
                LookField::PerspAspect => "Tỷ lệ khung",
                LookField::PerspScale => "Phóng",
                LookField::PerspOffsetX => "Dời ngang",
                LookField::PerspOffsetY => "Dời dọc",
                LookField::ShadowTint => "Ám màu vùng tối",
                LookField::Primary(_, PrimaryAxis::Hue) => "Sắc độ",
                LookField::Primary(_, PrimaryAxis::Saturation) => "Bão hoà",
            };
            format!("{name} {}", number(field, value))
        }
        LookText::Named { field, value } => {
            let name = match field {
                LookField::Grade(range, axis) => {
                    let axis = match axis {
                        GradeAxis::Hue => "Tông màu",
                        GradeAxis::Saturation => "Bão hoà",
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
                LookField::PerspVertical => "Phối cảnh dọc".to_owned(),
                LookField::PerspHorizontal => "Phối cảnh ngang".to_owned(),
                LookField::PerspAspect => "Tỷ lệ khung phối cảnh".to_owned(),
                LookField::PerspScale => "Phóng phối cảnh".to_owned(),
                LookField::PerspOffsetX => "Dời ngang phối cảnh".to_owned(),
                LookField::PerspOffsetY => "Dời dọc phối cảnh".to_owned(),
                LookField::ShadowTint => "Ám màu vùng tối".to_owned(),
                LookField::Primary(primary, axis) => {
                    let axis = match axis {
                        PrimaryAxis::Hue => "Sắc độ",
                        PrimaryAxis::Saturation => "Bão hoà",
                    };
                    format!("{} - {axis}", vietnamese_primary(primary))
                }
            };
            format!("{name} {}", number(field, value))
        }
        LookText::EditStatus { field, value } => {
            format!("Chỉnh ảnh: {}", vietnamese(LookText::Named { field, value }))
        }
    }
}
