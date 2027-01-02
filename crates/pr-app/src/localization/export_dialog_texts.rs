//! Rust-only, no C# counterpart (`docs/LIGHTROOM-PLAN.md`, E6): the texts of the export options dialog, in English and
//! Vietnamese.

use super::batch_rating_texts::photos_en;
use super::fixed as pick;
use pr_core::edit::export_settings::{MAX_PRESETS, MAX_WATERMARK_TEXT, Sharpening, WatermarkAnchor};

use crate::viewmodels::export_dialog::{ExportDialogError, MarkKind};

/// The caption of the dialog and of its questions.
pub fn title(code: &str) -> String {
    pick(code, "Export", "Xuất")
}

pub fn scope_one(code: &str, name: &str) -> String {
    pick(code, &format!("1 photo: {name}"), &format!("1 ảnh: {name}"))
}

pub fn scope_many(code: &str, photos: usize) -> String {
    pick(code, &photos_en(photos), &format!("{photos} ảnh"))
}

pub fn scope_versions(code: &str, name: &str) -> String {
    pick(
        code,
        &format!("All versions of {name}"),
        &format!("Mọi phiên bản của {name}"),
    )
}

pub fn preset(code: &str) -> String {
    pick(code, "Preset", "Preset")
}

pub fn preset_name(code: &str) -> String {
    pick(code, "Name", "Tên")
}

pub fn save_preset(code: &str) -> String {
    pick(code, "Save preset", "Lưu preset")
}

pub fn delete_preset(code: &str) -> String {
    pick(code, "Delete", "Xóa")
}

pub fn format(code: &str) -> String {
    pick(code, "Format", "Định dạng")
}

pub fn quality(code: &str) -> String {
    pick(code, "JPEG quality", "Chất lượng JPEG")
}

pub fn longest_side(code: &str) -> String {
    pick(code, "Longest side", "Cạnh dài nhất")
}

pub fn side_original(code: &str) -> String {
    pick(code, "Original", "Kích thước gốc")
}

pub fn side_other(code: &str) -> String {
    pick(code, "Other", "Số khác")
}

/// The list that enlarges with a local model.
pub fn enlarge(code: &str) -> String {
    pick(code, "Enlarge", "Phóng to")
}

pub fn enlarge_off(code: &str) -> String {
    pick(code, "Off", "Tắt")
}

/// A row of that list; it says that the work is slow.
pub fn enlarge_row(code: &str, factor: u32) -> String {
    pick(
        code,
        &format!("{factor}x, takes minutes"),
        &format!("{factor}x, mất vài phút"),
    )
}

/// The label of the box of a typed side.
pub fn pixels(code: &str) -> String {
    pick(code, "Pixels", "Số pixel")
}

pub fn watermark(code: &str) -> String {
    pick(code, "Watermark", "Watermark")
}

pub fn mark_kind(code: &str, kind: MarkKind) -> String {
    match kind {
        MarkKind::None => pick(code, "None", "Không"),
        MarkKind::Text => pick(code, "Text", "Chữ"),
        MarkKind::Picture => pick(code, "Picture", "Ảnh"),
    }
}

pub fn text(code: &str) -> String {
    pick(code, "Text", "Chữ")
}

pub fn colour(code: &str) -> String {
    pick(code, "Colour", "Màu")
}

pub fn white(code: &str) -> String {
    pick(code, "White", "Trắng")
}

pub fn black(code: &str) -> String {
    pick(code, "Black", "Đen")
}

pub fn shadow(code: &str) -> String {
    pick(code, "Shadow", "Đổ bóng")
}

pub fn picture_file(code: &str) -> String {
    pick(code, "Picture file", "File ảnh")
}

pub fn browse(code: &str) -> String {
    pick(code, "Browse…", "Chọn…")
}

/// The name of the file types of the picture.
pub fn picture_filter(code: &str) -> String {
    pick(code, "Pictures", "Ảnh")
}

pub fn position(code: &str) -> String {
    pick(code, "Position", "Vị trí")
}

pub fn anchor(code: &str, anchor: WatermarkAnchor) -> String {
    let (english, vietnamese) = match anchor {
        WatermarkAnchor::TopLeft => ("Top left", "Trên trái"),
        WatermarkAnchor::TopCenter => ("Top", "Trên giữa"),
        WatermarkAnchor::TopRight => ("Top right", "Trên phải"),
        WatermarkAnchor::MiddleLeft => ("Left", "Giữa trái"),
        WatermarkAnchor::Center => ("Centre", "Chính giữa"),
        WatermarkAnchor::MiddleRight => ("Right", "Giữa phải"),
        WatermarkAnchor::BottomLeft => ("Bottom left", "Dưới trái"),
        WatermarkAnchor::BottomCenter => ("Bottom", "Dưới giữa"),
        WatermarkAnchor::BottomRight => ("Bottom right", "Dưới phải"),
    };
    pick(code, english, vietnamese)
}

pub fn size(code: &str) -> String {
    pick(code, "Size %", "Cỡ %")
}

pub fn opacity(code: &str) -> String {
    pick(code, "Opacity %", "Độ đậm %")
}

pub fn margin(code: &str) -> String {
    pick(code, "Margin %", "Lề %")
}

pub fn file_name(code: &str) -> String {
    pick(code, "File name", "Tên file")
}

/// Beside the box of the file name pattern: the tokens, and what an empty box does.
pub fn name_hint(code: &str) -> String {
    pick(
        code,
        "{name} {n} {date} · empty: photo name",
        "{name} {n} {date} · trống: tên ảnh",
    )
}

pub fn target_folder(code: &str) -> String {
    pick(code, "Folder", "Thư mục")
}

/// Under the box of the target folder.
pub fn folder_hint(code: &str) -> String {
    pick(
        code,
        "Empty: the Export folder beside each photo",
        "Trống: thư mục Export cạnh mỗi ảnh",
    )
}

/// The title of the dialog that chooses the target folder.
pub fn choose_folder(code: &str) -> String {
    pick(code, "Export to folder", "Xuất vào thư mục")
}

pub fn sharpening_label(code: &str) -> String {
    pick(code, "Output sharpening", "Làm nét đầu ra")
}

pub fn sharpening(code: &str, choice: Sharpening) -> String {
    match choice {
        Sharpening::None => pick(code, "None", "Không"),
        Sharpening::Screen => pick(code, "Screen", "Màn hình"),
        Sharpening::MattePaper => pick(code, "Matte paper", "Giấy mờ"),
        Sharpening::GlossyPaper => pick(code, "Glossy paper", "Giấy bóng"),
    }
}

/// The box that keeps rating, label and keywords in the file.
pub fn keywords_rating(code: &str) -> String {
    pick(code, "Keep rating, label, keywords", "Giữ sao, nhãn, từ khóa")
}

/// The box that keeps the position of the photo in the file.
pub fn keep_location(code: &str) -> String {
    pick(code, "Keep location (GPS)", "Giữ vị trí (GPS)")
}

/// The button that exports.
pub fn run(code: &str) -> String {
    pick(code, "Export", "Xuất")
}

/// The button that keeps the options without an export.
pub fn save_settings(code: &str) -> String {
    pick(code, "Save settings", "Lưu thiết lập")
}

pub fn cancel(code: &str) -> String {
    pick(code, "Cancel", "Hủy")
}

pub fn replace_question(code: &str, name: &str) -> String {
    pick(
        code,
        &format!("Replace the preset \"{name}\"?"),
        &format!("Thay preset \"{name}\"?"),
    )
}

pub fn delete_question(code: &str, name: &str) -> String {
    pick(
        code,
        &format!("Delete the preset \"{name}\"?"),
        &format!("Xóa preset \"{name}\"?"),
    )
}

pub fn presets_full(code: &str) -> String {
    pick(
        code,
        &format!("No more than {MAX_PRESETS} presets can be saved"),
        &format!("Chỉ lưu được tối đa {MAX_PRESETS} preset"),
    )
}

pub fn file_dialog_failed(code: &str) -> String {
    pick(
        code,
        "The file dialog could not be opened",
        "Không mở được hộp chọn file",
    )
}

/// The line that says what is wrong.
pub fn error(code: &str, error: ExportDialogError) -> String {
    match error {
        ExportDialogError::Quality => pick(code, "JPEG quality: 1 to 100", "Chất lượng JPEG: 1 đến 100"),
        ExportDialogError::Side => pick(code, "Longest side: 16 to 65535", "Cạnh dài nhất: 16 đến 65535"),
        ExportDialogError::TextEmpty => pick(code, "Type the watermark text", "Hãy nhập chữ watermark"),
        ExportDialogError::TextTooLong => pick(
            code,
            &format!("Watermark text: at most {MAX_WATERMARK_TEXT} characters"),
            &format!("Chữ watermark: tối đa {MAX_WATERMARK_TEXT} ký tự"),
        ),
        ExportDialogError::TextUnusable => pick(
            code,
            "Watermark text: one line without tabs",
            "Chữ watermark: một dòng, không có tab",
        ),
        ExportDialogError::Picture => pick(code, "Choose the watermark picture", "Hãy chọn ảnh watermark"),
        ExportDialogError::Size(kind) => {
            let range = kind.size_range();
            let (low, high) = (range.start(), range.end());
            pick(
                code,
                &format!("Size: {low} to {high}"),
                &format!("Cỡ: {low} đến {high}"),
            )
        }
        ExportDialogError::Opacity => pick(code, "Opacity: 1 to 100", "Độ đậm: 1 đến 100"),
        ExportDialogError::Margin => pick(code, "Margin: 0 to 20", "Lề: 0 đến 20"),
        ExportDialogError::NamePattern => pick(
            code,
            "File name: tokens {name} {n} {date}; no \\ / : * ? \" < > |",
            "Tên file: chỉ {name} {n} {date}; không dùng \\ / : * ? \" < > |",
        ),
        ExportDialogError::Folder => pick(
            code,
            "Folder: a full path, or empty",
            "Thư mục: đường dẫn đầy đủ, hoặc để trống",
        ),
    }
}
