//! Rust-only, no C# counterpart: the texts of "Merge to HDR", in English and Vietnamese. What an HDR merge says the same
//! way as a blend is taken from the parent module.

use super::{LITTLE_RANGE_EV, Question, fixed, on_off, pick};
use crate::coordinators::merge::{MAX_MERGE_PHOTOS, MIN_MERGE_PHOTOS, MergeFailure, MergeStage};

/// The name of the command, also the title of its question.
pub fn title(code: &str) -> String {
    fixed(code, "Merge to HDR", "Gộp HDR")
}

pub fn run(code: &str) -> String {
    fixed(code, "Merge selected RAW photos…", "Gộp các ảnh RAW đã chọn…")
}

pub fn cancel(code: &str) -> String {
    fixed(code, "Cancel HDR merge", "Huỷ gộp HDR")
}

/// The one question of an HDR merge.
pub fn confirm(code: &str, question: &Question<'_>) -> String {
    let count = question.files.len();
    let files = question.files.join(", ");
    let mut text = pick(
        code,
        || format!("Merge {count} RAW photos into one HDR DNG?\nFiles: {files}"),
        || format!("Gộp {count} ảnh RAW thành một tệp DNG HDR?\nTệp: {files}"),
    );
    text.push('\n');
    text.push_str(&match question.folder {
        Some(folder) => {
            let folder = folder.display();
            pick(code, || format!("Saved to: {folder}"), || format!("Lưu vào: {folder}"))
        }
        None => fixed(
            code,
            "Saved to the Merged folder beside the first photo.",
            "Lưu vào thư mục Merged cạnh ảnh đầu tiên.",
        ),
    });
    if let Some(range) = question.range {
        text.push('\n');
        text.push_str(&pick(
            code,
            || format!("Exposure range: {range:.1} EV."),
            || format!("Khoảng phơi sáng: {range:.1} EV."),
        ));
        if range < LITTLE_RANGE_EV {
            text.push(' ');
            text.push_str(&fixed(
                code,
                "The exposures are close: the result will gain little range.",
                "Các ảnh phơi sáng gần nhau: kết quả sẽ thêm ít dải sáng.",
            ));
        }
    }
    text.push('\n');
    text.push_str(&fixed(
        code,
        "Size: that of the photos, smaller by a whole factor if memory is short.",
        "Cỡ: bằng ảnh gốc, nhỏ đi một số nguyên lần nếu thiếu bộ nhớ.",
    ));
    let aligned = on_off(code, question.options.align);
    let reduced = on_off(code, question.options.reduce_moving);
    text.push('\n');
    text.push_str(&pick(
        code,
        || format!("Align photos: {aligned}. Reduce moving things: {reduced}."),
        || format!("Căn chỉnh ảnh: {aligned}. Giảm vật thể chuyển động: {reduced}."),
    ));
    text.push_str("\n\n");
    text.push_str(&fixed(
        code,
        "Things that moved between the shots may show; \"Reduce moving things\" in the menu leaves them out. The result is a DNG to develop and export, also as JPEG HDR.",
        "Vật chuyển động giữa các ảnh có thể để lại bóng; mục \"Giảm vật thể chuyển động\" trong trình đơn sẽ bỏ chúng. Kết quả là tệp DNG để chỉnh và xuất, kể cả JPEG HDR.",
    ));
    text.push('\n');
    text.push_str(&fixed(
        code,
        "Edits of the photos are not applied, only their quarter turns. No existing file is overwritten; Ctrl+Z does not remove the new file.",
        "Không áp dụng chỉnh sửa của ảnh, chỉ giữ góc xoay. Không ghi đè tệp đã có; Ctrl+Z không xóa tệp mới.",
    ));
    text
}

pub fn limits(code: &str) -> String {
    pick(
        code,
        || format!("Select {MIN_MERGE_PHOTOS} to {MAX_MERGE_PHOTOS} RAW photos to merge."),
        || format!("Chọn từ {MIN_MERGE_PHOTOS} đến {MAX_MERGE_PHOTOS} ảnh RAW để gộp."),
    )
}

pub fn busy(code: &str) -> String {
    fixed(code, "An HDR merge is already running.", "Đang gộp HDR rồi.")
}

/// An export key while an HDR merge runs.
pub fn export_waits(code: &str) -> String {
    fixed(
        code,
        "An HDR merge is running. Export when it is done.",
        "Đang gộp HDR. Hãy xuất sau khi gộp xong.",
    )
}

/// An HDR merge asked for while an export runs.
pub fn waits_for_export(code: &str) -> String {
    fixed(
        code,
        "An export is running. Merge when it is done.",
        "Đang xuất ảnh. Hãy gộp sau khi xuất xong.",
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
            || format!("merging {done}/{total}"),
            || format!("đang gộp {done}/{total}"),
        ),
        Some(MergeStage::Writing) => fixed(code, "writing", "đang ghi"),
    };
    pick(
        code,
        || format!("Merge to HDR: {step}… (Esc cancels)"),
        || format!("Gộp HDR: {step}… (Esc để huỷ)"),
    )
}

pub fn closing(code: &str) -> String {
    fixed(
        code,
        "Cancelling the HDR merge before closing…",
        "Đang huỷ gộp HDR trước khi đóng…",
    )
}

pub fn canceled(code: &str) -> String {
    fixed(code, "HDR merge cancelled.", "Đã huỷ gộp HDR.")
}

pub fn selection_changed(code: &str) -> String {
    fixed(
        code,
        "The selection changed; nothing was merged.",
        "Danh sách ảnh đã chọn thay đổi; chưa gộp ảnh nào.",
    )
}

pub fn done(code: &str, name: &str, width: i32, height: i32, size: &str) -> String {
    pick(
        code,
        || format!("HDR: {name} ({width} × {height}, {size})."),
        || format!("Đã gộp HDR: {name} ({width} × {height}, {size})."),
    )
}

pub fn done_reduced(code: &str) -> String {
    fixed(
        code,
        "Made smaller than the photos (free memory).",
        "Ảnh ra nhỏ hơn ảnh gốc (do bộ nhớ trống).",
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
        || format!("Could not merge to HDR: {reason}"),
        || format!("Không gộp HDR được: {reason}"),
    )
}

/// The reason a file of the question cannot be used.
pub fn missing(code: &str, name: &str) -> String {
    pick(
        code,
        || format!("Could not merge to HDR: {name} was not found."),
        || format!("Không gộp HDR được: không tìm thấy {name}."),
    )
}
