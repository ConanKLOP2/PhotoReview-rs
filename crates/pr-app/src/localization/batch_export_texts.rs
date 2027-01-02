//! Rust-only, no C# counterpart (ADR-D-2026-12-24, multi-select): the texts of the export of the selected photos, in
//! English and Vietnamese. Also the reasons only an export of stored versions has.

use super::batch_rating_texts::photos_en;
use super::pick_with as pick;
use pr_core::edit::export_format::ExportFormat;

use super::export_texts::file_kind;

pub fn title(code: &str) -> String {
    pick(code, || "Export photos".to_owned(), || "Xuất ảnh".to_owned())
}

pub fn preparing(code: &str) -> String {
    pick(
        code,
        || "Checking the selected photos… (Esc stops)".to_owned(),
        || "Đang kiểm tra các ảnh đã chọn… (Esc để dừng)".to_owned(),
    )
}

fn left_out(code: &str, missing: usize) -> String {
    if missing == 0 {
        return String::new();
    }
    pick(
        code,
        || format!("\nLeft out, not found: {missing}."),
        || format!("\nBỏ qua vì không tìm thấy: {missing}."),
    )
}

/// The one question of a batch export.
pub fn confirm(code: &str, photos: usize, missing: usize, format: ExportFormat, folder: Option<&str>) -> String {
    let kind = file_kind(format);
    let into = match folder {
        Some(folder) => pick(
            code,
            || format!("to the folder {folder}"),
            || format!("vào thư mục {folder}"),
        ),
        None => pick(
            code,
            || "to the Export folder beside them".to_owned(),
            || "vào thư mục Export cạnh ảnh".to_owned(),
        ),
    };
    let mut text = pick(
        code,
        || {
            format!(
                "Export {} as {kind} {into}? No existing file is overwritten.",
                photos_en(photos)
            )
        },
        || format!("Xuất {photos} ảnh thành {kind} {into}? Không ghi đè tệp đã có."),
    );
    text.push_str(&left_out(code, missing));
    text.push_str(&pick(
        code,
        || "\n\nCtrl+Z does not remove exported files.".to_owned(),
        || "\n\nCtrl+Z không xóa các tệp đã xuất.".to_owned(),
    ));
    text
}

pub fn nothing_to_export(code: &str, missing: usize) -> String {
    let head = pick(
        code,
        || "None of the selected photos can be exported.".to_owned(),
        || "Không xuất được ảnh nào trong số đã chọn.".to_owned(),
    );
    head + &left_out(code, missing)
}

pub fn list_changed(code: &str) -> String {
    pick(
        code,
        || "The photo list changed. Nothing was exported.".to_owned(),
        || "Danh sách ảnh đã thay đổi. Chưa xuất ảnh nào.".to_owned(),
    )
}

/// The status line of the running batch: `line` says what happens to photo `at`.
pub fn progress(code: &str, at: usize, of: usize, line: &str) -> String {
    pick(
        code,
        || format!("{at}/{of} · {line} (Esc stops)"),
        || format!("{at}/{of} · {line} (Esc để dừng)"),
    )
}

pub fn summary(code: &str, done: usize, failed: usize, not_run: usize) -> String {
    pick(
        code,
        || format!("Exported {done}, failed {failed}, not run {not_run}."),
        || format!("Đã xuất {done}, lỗi {failed}, chưa chạy {not_run}."),
    )
}

/// Added to the summary when some files hold only the preview of a RAW.
pub fn preview_count(code: &str, previews: usize) -> String {
    pick(
        code,
        || format!("From a RAW's preview only: {previews}."),
        || format!("Chỉ từ ảnh xem trước của RAW: {previews}."),
    )
}

/// The heading over the names of those files.
pub fn preview_heading(code: &str) -> String {
    pick(
        code,
        || "Only the RAW's embedded preview was exported, not the full picture:".to_owned(),
        || "Chỉ xuất được ảnh xem trước nhúng trong RAW, không phải ảnh đầy đủ:".to_owned(),
    )
}

/// Why a photo of a batch was not exported: the file is not the one the question saw.
pub fn changed(code: &str) -> String {
    pick(
        code,
        || "the file changed since the question.".to_owned(),
        || "tệp đã thay đổi sau khi hỏi.".to_owned(),
    )
}

/// Why a version was not exported: it was made for the picture that was at the path before.
pub fn other_picture(code: &str) -> String {
    pick(
        code,
        || "this version belongs to another picture.".to_owned(),
        || "phiên bản này thuộc về một ảnh khác.".to_owned(),
    )
}

/// Why a photo with a removal made from another picture was not exported.
pub fn removal_stale(code: &str) -> String {
    pick(
        code,
        || "a removed object was made from another picture. Use Make again, or turn that removal off.".to_owned(),
        || "một vật thể đã xóa được tạo từ ảnh khác. Hãy chọn Tạo lại, hoặc tắt lần xóa đó.".to_owned(),
    )
}

pub fn version_gone(code: &str) -> String {
    pick(
        code,
        || "this version is not there any more.".to_owned(),
        || "phiên bản này không còn nữa.".to_owned(),
    )
}
