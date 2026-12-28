//! Rust-only, no C# counterpart: the texts of "Blend exposures" and, in [`panorama`] and [`hdr`], of "Make panorama"
//! and "Merge to HDR", in English and Vietnamese.

use std::path::Path;

use super::{fixed, pick_with as pick};
use crate::coordinators::merge::{MAX_MERGE_PHOTOS, MIN_MERGE_PHOTOS, MergeFailure, MergeOptions, MergeStage};

/// The texts of "Merge to HDR" that differ from those of a blend.
pub mod hdr;

/// The texts of "Make panorama" that differ from those of a blend.
pub mod panorama;

/// A smaller exposure range (in stops) is said to change little.
pub const LITTLE_RANGE_EV: f64 = 0.7;

/// The name of the command, also the title of its question.
pub fn title(code: &str) -> String {
    fixed(code, "Blend exposures", "Gộp phơi sáng")
}

pub fn run(code: &str) -> String {
    fixed(code, "Blend selected photos…", "Gộp các ảnh đã chọn…")
}

pub fn cancel(code: &str) -> String {
    fixed(code, "Cancel blend", "Huỷ gộp")
}

pub fn align(code: &str) -> String {
    fixed(code, "Align photos", "Căn chỉnh ảnh")
}

pub fn reduce_moving(code: &str) -> String {
    fixed(code, "Reduce moving things", "Giảm vật thể chuyển động")
}

pub fn size_menu(code: &str) -> String {
    fixed(code, "Output size", "Cỡ ảnh ra")
}

pub fn megapixels(code: &str, megapixels: u64) -> String {
    pick(
        code,
        || format!("At most {megapixels} megapixels"),
        || format!("Tối đa {megapixels} megapixel"),
    )
}

pub fn quality_menu(code: &str) -> String {
    fixed(code, "JPEG quality", "Chất lượng JPEG")
}

fn on_off(code: &str, on: bool) -> String {
    if on {
        fixed(code, "on", "bật")
    } else {
        fixed(code, "off", "tắt")
    }
}

/// What the one question of a blend says.
#[derive(Debug, Clone, Copy)]
pub struct Question<'a> {
    /// The names of the files that are read.
    pub files: &'a [String],
    /// `None`: the photos lie in different folders.
    pub folder: Option<&'a Path>,
    pub options: MergeOptions,
    /// Stops between the darkest and the brightest photo; `None` when unknown.
    pub range: Option<f64>,
}

pub fn confirm(code: &str, question: &Question<'_>) -> String {
    let count = question.files.len();
    let files = question.files.join(", ");
    let megapixels_most = question.options.size.max_pixels() / 1_000_000;
    let mut text = pick(
        code,
        || format!("Blend {count} photos into one JPEG?\nFiles: {files}"),
        || format!("Gộp {count} ảnh thành một JPEG?\nTệp: {files}"),
    );
    text.push('\n');
    text.push_str(&match question.folder {
        Some(folder) => {
            let folder = folder.display();
            pick(code, || format!("Saved to: {folder}"), || format!("Lưu vào: {folder}"))
        }
        None => fixed(
            code,
            "Saved to the Merged folder beside the middle exposure.",
            "Lưu vào thư mục Merged cạnh ảnh có độ phơi sáng ở giữa.",
        ),
    });
    text.push('\n');
    text.push_str(&pick(
        code,
        || format!("Size: at most {megapixels_most} megapixels, smaller if memory is short."),
        || format!("Cỡ: tối đa {megapixels_most} megapixel, nhỏ hơn nếu thiếu bộ nhớ."),
    ));
    let aligned = on_off(code, question.options.align);
    let reduced = on_off(code, question.options.reduce_moving);
    text.push('\n');
    text.push_str(&pick(
        code,
        || format!("Align photos: {aligned}. Reduce moving things: {reduced}."),
        || format!("Căn chỉnh ảnh: {aligned}. Giảm vật thể chuyển động: {reduced}."),
    ));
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
                "The exposures are close: the result will change little.",
                "Các ảnh phơi sáng gần nhau: kết quả sẽ thay đổi ít.",
            ));
        }
    }
    text.push_str("\n\n");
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
        || format!("Select {MIN_MERGE_PHOTOS} to {MAX_MERGE_PHOTOS} photos to blend."),
        || format!("Chọn từ {MIN_MERGE_PHOTOS} đến {MAX_MERGE_PHOTOS} ảnh để gộp."),
    )
}

pub fn busy(code: &str) -> String {
    fixed(code, "A blend is already running.", "Đang gộp ảnh rồi.")
}

/// An export key while a blend runs.
pub fn export_waits(code: &str) -> String {
    fixed(
        code,
        "A blend is running. Export when it is done.",
        "Đang gộp ảnh. Hãy xuất sau khi gộp xong.",
    )
}

/// A blend asked for while an export runs.
pub fn blend_waits(code: &str) -> String {
    fixed(
        code,
        "An export is running. Blend when it is done.",
        "Đang xuất ảnh. Hãy gộp sau khi xuất xong.",
    )
}

pub fn preparing(code: &str) -> String {
    fixed(
        code,
        "Checking the selected photos… (Esc stops)",
        "Đang kiểm tra các ảnh đã chọn… (Esc để dừng)",
    )
}

/// The status line of the running blend; `None` before its first step.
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
            || format!("blending {done}/{total}"),
            || format!("đang gộp {done}/{total}"),
        ),
        Some(MergeStage::Writing) => fixed(code, "writing", "đang ghi"),
    };
    pick(
        code,
        || format!("Blend exposures: {step}… (Esc cancels)"),
        || format!("Gộp phơi sáng: {step}… (Esc để huỷ)"),
    )
}

pub fn closing(code: &str) -> String {
    fixed(
        code,
        "Cancelling the blend before closing…",
        "Đang huỷ gộp ảnh trước khi đóng…",
    )
}

pub fn canceled(code: &str) -> String {
    fixed(code, "Blend cancelled.", "Đã huỷ gộp ảnh.")
}

pub fn selection_changed(code: &str) -> String {
    fixed(
        code,
        "The selection changed; nothing was blended.",
        "Danh sách ảnh đã chọn thay đổi; chưa gộp ảnh nào.",
    )
}

pub fn done(code: &str, name: &str, width: i32, height: i32, size: &str) -> String {
    pick(
        code,
        || format!("Blended: {name} ({width} × {height}, {size})."),
        || format!("Đã gộp: {name} ({width} × {height}, {size})."),
    )
}

pub fn done_reduced(code: &str) -> String {
    fixed(
        code,
        "Made smaller than the photos (size limit or free memory).",
        "Ảnh ra nhỏ hơn ảnh gốc (do giới hạn cỡ hoặc bộ nhớ trống).",
    )
}

pub fn done_preview_only(code: &str) -> String {
    fixed(code, "Made from RAW previews.", "Tạo từ ảnh xem trước của RAW.")
}

pub fn failed(code: &str, failure: &MergeFailure) -> String {
    let reason = reason(code, failure);
    pick(
        code,
        || format!("Could not blend: {reason}"),
        || format!("Không gộp được: {reason}"),
    )
}

/// The reason a file of the question cannot be used.
pub fn missing(code: &str, name: &str) -> String {
    pick(
        code,
        || format!("Could not blend: {name} was not found."),
        || format!("Không gộp được: không tìm thấy {name}."),
    )
}

fn reason(code: &str, failure: &MergeFailure) -> String {
    match failure {
        MergeFailure::Canceled => canceled(code),
        MergeFailure::TooFewPhotos => limits(code),
        MergeFailure::EditUnreadable => fixed(
            code,
            "the saved edit of a photo could not be read.",
            "không đọc được chỉnh sửa đã lưu của một ảnh.",
        ),
        MergeFailure::PhotoMissing => fixed(code, "a photo was not found.", "không tìm thấy một ảnh."),
        MergeFailure::Changed => fixed(code, "a photo changed on disk.", "một ảnh đã thay đổi trên đĩa."),
        MergeFailure::ReducedOnly => fixed(
            code,
            "a photo can only be decoded at a reduced size.",
            "một ảnh chỉ giải mã được ở cỡ thu nhỏ.",
        ),
        MergeFailure::SizesDiffer => fixed(
            code,
            "the photos do not have the same size.",
            "các ảnh không cùng kích thước.",
        ),
        MergeFailure::NoOverlap { name } => pick(
            code,
            || format!("{name} does not lie over the other photos."),
            || format!("{name} không khớp với các ảnh còn lại."),
        ),
        MergeFailure::NotEnoughMemory => fixed(code, "not enough free memory.", "không đủ bộ nhớ trống."),
        MergeFailure::TooLarge => fixed(
            code,
            "too many photos, or a photo is too large.",
            "quá nhiều ảnh, hoặc có ảnh quá lớn.",
        ),
        MergeFailure::NeedsRawBracket => fixed(
            code,
            "HDR merge takes RAW photos only (no JPEG, no video).",
            "gộp HDR chỉ nhận ảnh RAW (không nhận JPEG, video).",
        ),
        MergeFailure::ExposureUnknown => fixed(
            code,
            "the exposure of a photo is not known.",
            "không rõ độ phơi sáng của một ảnh.",
        ),
        MergeFailure::NoSensorDecoder => fixed(
            code,
            "the RAW sensor data cannot be decoded.",
            "không giải mã được dữ liệu cảm biến RAW.",
        ),
        MergeFailure::NoFreeName => fixed(
            code,
            "no free file name in the Merged folder.",
            "không còn tên tệp trống trong thư mục Merged.",
        ),
        MergeFailure::Decode(detail) => pick(
            code,
            || format!("a photo could not be read: {detail}"),
            || format!("không đọc được một ảnh: {detail}"),
        ),
        MergeFailure::Write(detail) => pick(
            code,
            || format!("the file could not be written: {detail}"),
            || format!("không ghi được tệp: {detail}"),
        ),
    }
}
