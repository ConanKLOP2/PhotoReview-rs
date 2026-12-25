//! Rust-only, no C# counterpart: the texts of "Make panorama", in English and Vietnamese. What a panorama says the same
//! way as a blend is taken from the parent module.

use super::{Question, fixed, on_off, pick};
use crate::coordinators::merge::{MAX_PANORAMA_PHOTOS, MIN_MERGE_PHOTOS, MergeFailure, MergeStage};

/// The name of the command, also the title of its question.
pub fn title(code: &str) -> String {
    fixed(code, "Make panorama", "Ghép toàn cảnh")
}

pub fn run(code: &str) -> String {
    fixed(code, "Join selected photos…", "Ghép các ảnh đã chọn…")
}

pub fn cancel(code: &str) -> String {
    fixed(code, "Cancel panorama", "Huỷ ghép toàn cảnh")
}

pub fn trim(code: &str) -> String {
    fixed(code, "Trim empty edges", "Cắt bỏ viền trống")
}

/// The one question of a panorama. The exposure range and the options of a blend are not used.
pub fn confirm(code: &str, question: &Question<'_>) -> String {
    let count = question.files.len();
    let files = question.files.join(", ");
    let megapixels = question.options.size.max_pixels() / 1_000_000;
    let mut text = pick(
        code,
        || format!("Join {count} photos into one panorama?\nFiles: {files}"),
        || format!("Ghép {count} ảnh thành một ảnh toàn cảnh?\nTệp: {files}"),
    );
    text.push('\n');
    text.push_str(&match question.folder {
        Some(folder) => {
            let folder = folder.display();
            pick(code, || format!("Saved to: {folder}"), || format!("Lưu vào: {folder}"))
        }
        None => fixed(
            code,
            "Saved to the Merged folder beside the middle photo.",
            "Lưu vào thư mục Merged cạnh ảnh ở giữa.",
        ),
    });
    text.push('\n');
    text.push_str(&pick(
        code,
        || {
            format!(
                "Size: known only after the photos are aligned; at most {megapixels} megapixels, smaller if memory is short."
            )
        },
        || format!("Cỡ: chỉ biết sau khi căn chỉnh; tối đa {megapixels} megapixel, nhỏ hơn nếu thiếu bộ nhớ."),
    ));
    let trimmed = on_off(code, question.options.trim);
    text.push('\n');
    text.push_str(&pick(
        code,
        || format!("Trim empty edges: {trimmed}."),
        || format!("Cắt bỏ viền trống: {trimmed}."),
    ));
    text.push_str("\n\n");
    text.push_str(&fixed(
        code,
        "For one row of photos of the same size, taken while turning the camera. Things near the camera, or things that moved, can show double edges.",
        "Dành cho một hàng ảnh cùng kích thước, chụp bằng cách xoay máy. Vật ở gần máy hoặc vật chuyển động có thể bị bóng đôi.",
    ));
    text.push('\n');
    text.push_str(&fixed(
        code,
        "Edits of the photos are not applied, only their quarter turns. No existing file is overwritten; Ctrl+Z does not remove the new file.",
        "Không áp dụng chỉnh sửa của ảnh, chỉ giữ góc xoay. Không ghi đè tệp đã có; Ctrl+Z không xoá tệp mới.",
    ));
    text
}

pub fn limits(code: &str) -> String {
    pick(
        code,
        || format!("Select {MIN_MERGE_PHOTOS} to {MAX_PANORAMA_PHOTOS} photos to join."),
        || format!("Chọn từ {MIN_MERGE_PHOTOS} đến {MAX_PANORAMA_PHOTOS} ảnh để ghép."),
    )
}

pub fn busy(code: &str) -> String {
    fixed(code, "A panorama is already being made.", "Đang ghép toàn cảnh rồi.")
}

/// An export key while a panorama is made.
pub fn export_waits(code: &str) -> String {
    fixed(
        code,
        "A panorama is being made. Export when it is done.",
        "Đang ghép toàn cảnh. Hãy xuất sau khi ghép xong.",
    )
}

/// A panorama asked for while an export runs.
pub fn waits_for_export(code: &str) -> String {
    fixed(
        code,
        "An export is running. Make the panorama when it is done.",
        "Đang xuất ảnh. Hãy ghép sau khi xuất xong.",
    )
}

/// The status line of the running job; `None` before its first step.
pub fn progress(code: &str, stage: Option<MergeStage>) -> String {
    let step = match stage {
        None => fixed(code, "starting", "đang bắt đầu"),
        Some(MergeStage::Reading { done, total }) => pick(
            code,
            || format!("reading photos {done}/{total}"),
            || format!("đang đọc ảnh {done}/{total}"),
        ),
        Some(MergeStage::Aligning) => fixed(code, "aligning", "đang căn chỉnh"),
        Some(MergeStage::Blending { done, total }) => pick(
            code,
            || format!("joining {done}/{total}"),
            || format!("đang ghép {done}/{total}"),
        ),
        Some(MergeStage::Writing) => fixed(code, "writing", "đang ghi"),
    };
    pick(
        code,
        || format!("Make panorama: {step}… (Esc cancels)"),
        || format!("Ghép toàn cảnh: {step}… (Esc để huỷ)"),
    )
}

pub fn closing(code: &str) -> String {
    fixed(
        code,
        "Cancelling the panorama before closing…",
        "Đang huỷ ghép toàn cảnh trước khi đóng…",
    )
}

pub fn canceled(code: &str) -> String {
    fixed(code, "Panorama cancelled.", "Đã huỷ ghép toàn cảnh.")
}

pub fn selection_changed(code: &str) -> String {
    fixed(
        code,
        "The selection changed; nothing was joined.",
        "Danh sách ảnh đã chọn thay đổi; chưa ghép ảnh nào.",
    )
}

pub fn done(code: &str, name: &str, width: i32, height: i32, size: &str) -> String {
    pick(
        code,
        || format!("Panorama: {name} ({width} × {height}, {size})."),
        || format!("Đã ghép: {name} ({width} × {height}, {size})."),
    )
}

pub fn done_reduced(code: &str) -> String {
    fixed(
        code,
        "Made smaller than full size (size limit or free memory).",
        "Ảnh ra nhỏ hơn cỡ đầy đủ (do giới hạn cỡ hoặc bộ nhớ trống).",
    )
}

pub fn failed(code: &str, failure: &MergeFailure) -> String {
    let reason = match failure {
        MergeFailure::TooFewPhotos => limits(code),
        MergeFailure::Canceled => canceled(code),
        other => super::reason(code, other),
    };
    pick(
        code,
        || format!("Could not make the panorama: {reason}"),
        || format!("Không ghép được: {reason}"),
    )
}

/// The reason a file of the question cannot be used.
pub fn missing(code: &str, name: &str) -> String {
    pick(
        code,
        || format!("Could not make the panorama: {name} was not found."),
        || format!("Không ghép được: không tìm thấy {name}."),
    )
}
