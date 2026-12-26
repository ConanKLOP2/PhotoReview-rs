//! Rust-only, no C# counterpart: the texts of the tone curve drawn with the mouse, in English and Vietnamese.

/// One sentence or label.
#[derive(Debug, Clone, Copy)]
pub enum CurveText {
    /// The tabs.
    All,
    Red,
    Green,
    Blue,
    /// The selected point, both on 0..=255.
    Values {
        input: u32,
        output: u32,
    },
    /// What the graph takes while no point is selected.
    Hint,
    DeletePoint,
    /// Why the recycle key leaves a selected end point where it is.
    EndPointStays,
    ResetChannel,
    ResetCurve,
    /// A row of the Classic panel for a value of the older curve while drawn points take its place.
    PointsRow {
        percent: u32,
    },
    /// The same as the status line.
    PointsStatus {
        percent: u32,
    },
}

/// The text for a language code (`"vi"`, `"vi-VN"`, any case = Vietnamese; everything else English).
pub fn text_for(language_code: &str, text: CurveText) -> String {
    let primary = language_code.trim().split(['-', '_']).next().unwrap_or("");
    if primary.eq_ignore_ascii_case("vi") {
        vietnamese(text)
    } else {
        english(text)
    }
}

fn english(text: CurveText) -> String {
    match text {
        CurveText::All => "All".to_owned(),
        CurveText::Red => "Red".to_owned(),
        CurveText::Green => "Green".to_owned(),
        CurveText::Blue => "Blue".to_owned(),
        CurveText::Values { input, output } => format!("Input {input}  Output {output}"),
        CurveText::Hint => "Click adds a point, right-click deletes".to_owned(),
        CurveText::DeletePoint => "Delete point".to_owned(),
        CurveText::EndPointStays => "The end points of the curve cannot be deleted".to_owned(),
        CurveText::ResetChannel => "Reset channel".to_owned(),
        CurveText::ResetCurve => "Reset curve".to_owned(),
        CurveText::PointsRow { percent } => format!("Curve {percent}%: points"),
        CurveText::PointsStatus { percent } => format!("Edit: Curve {percent}%: points"),
    }
}

fn vietnamese(text: CurveText) -> String {
    match text {
        CurveText::All => "Chung".to_owned(),
        CurveText::Red => "Đỏ".to_owned(),
        CurveText::Green => "Lục".to_owned(),
        CurveText::Blue => "Lam".to_owned(),
        CurveText::Values { input, output } => format!("Vào {input}  Ra {output}"),
        CurveText::Hint => "Bấm để thêm, bấm chuột phải để xoá".to_owned(),
        CurveText::DeletePoint => "Xoá điểm".to_owned(),
        CurveText::EndPointStays => "Không xoá được hai điểm đầu mút của đường cong".to_owned(),
        CurveText::ResetChannel => "Đặt lại kênh".to_owned(),
        CurveText::ResetCurve => "Đặt lại đường cong".to_owned(),
        CurveText::PointsRow { percent } => format!("Đường cong {percent}%: điểm"),
        CurveText::PointsStatus { percent } => format!("Chỉnh ảnh: Đường cong {percent}%: điểm"),
    }
}
