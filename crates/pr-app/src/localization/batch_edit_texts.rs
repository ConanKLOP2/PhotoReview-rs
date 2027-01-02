//! Rust-only, no C# counterpart (ADR-D-2026-12-24, multi-select): the texts of a paste or a preset on the selected
//! photos, and of its Undo, in English and Vietnamese.

use super::batch_rating_texts::photos_en;
use super::pick_with as pick;

pub fn paste_title(code: &str) -> String {
    pick(code, || "Paste edits".to_owned(), || "Dán chỉnh sửa".to_owned())
}

pub fn preset_title(code: &str) -> String {
    pick(code, || "Apply preset".to_owned(), || "Áp dụng mẫu".to_owned())
}

pub fn paste_lens_title(code: &str) -> String {
    pick(
        code,
        || "Paste lens correction".to_owned(),
        || "Dán hiệu chỉnh ống kính".to_owned(),
    )
}

pub fn undo_title(code: &str) -> String {
    pick(code, || "Undo edits".to_owned(), || "Hoàn tác chỉnh sửa".to_owned())
}

/// What neither a paste nor a preset changes, and that it can be taken back. `perspective`: the values carry a
/// perspective correction, which every photo gets.
fn kept_and_undo(code: &str, perspective: bool) -> String {
    if perspective {
        return pick(
            code,
            || {
                "\nThe perspective correction is replaced too. Crop, rotation and straightening stay as they are.\n\nCtrl+Z takes it back while the app stays open."
                    .to_owned()
            },
            || {
                "\nPhối cảnh cũng được thay. Phần cắt, xoay và chỉnh nghiêng được giữ nguyên.\n\nCtrl+Z hoàn tác được khi ứng dụng còn mở."
                    .to_owned()
            },
        );
    }
    pick(
        code,
        || {
            "\nCrop, rotation, straightening and perspective stay as they are.\n\nCtrl+Z takes it back while the app stays open."
                .to_owned()
        },
        || {
            "\nPhần cắt, xoay, chỉnh nghiêng và phối cảnh được giữ nguyên.\n\nCtrl+Z hoàn tác được khi ứng dụng còn mở."
                .to_owned()
        },
    )
}

pub fn confirm_paste(code: &str, photos: usize, perspective: bool) -> String {
    let question = pick(
        code,
        || format!("Paste the copied tone, colour and curve onto {}?", photos_en(photos)),
        || format!("Dán sắc độ, màu và đường cong đã sao chép cho {photos} ảnh?"),
    );
    question + &kept_and_undo(code, perspective)
}

pub fn confirm_preset(code: &str, photos: usize, perspective: bool) -> String {
    let question = pick(
        code,
        || {
            format!(
                "Apply the tone, colour and curve of the preset to {}?",
                photos_en(photos)
            )
        },
        || format!("Áp dụng sắc độ, màu và đường cong của mẫu cho {photos} ảnh?"),
    );
    question + &kept_and_undo(code, perspective)
}

pub fn confirm_paste_lens(code: &str, photos: usize) -> String {
    pick(
        code,
        || {
            format!(
                "Paste the copied lens correction onto {}?\nTone, colour, crop and rotation stay as they are.\n\nCtrl+Z takes it back while the app stays open.",
                photos_en(photos)
            )
        },
        || {
            format!(
                "Dán hiệu chỉnh ống kính đã sao chép cho {photos} ảnh?\nSắc độ, màu, phần cắt và xoay được giữ nguyên.\n\nCtrl+Z hoàn tác được khi ứng dụng còn mở."
            )
        },
    )
}

pub fn auto_title(code: &str) -> String {
    pick(code, || "Auto".to_owned(), || "Tự động".to_owned())
}

pub fn confirm_auto(code: &str, photos: usize) -> String {
    let question = pick(
        code,
        || format!("Set the light and colour of {} automatically?", photos_en(photos)),
        || format!("Tự động chỉnh sáng và màu cho {photos} ảnh?"),
    );
    let kept = pick(
        code,
        || {
            "\nWhite balance, curves, masks, spots and crop stay as they are.\n\nCtrl+Z takes it back while the app stays open."
                .to_owned()
        },
        || {
            "\nCân bằng trắng, đường cong, vùng chỉnh, điểm sửa và phần cắt được giữ nguyên.\n\nCtrl+Z hoàn tác được khi ứng dụng còn mở."
                .to_owned()
        },
    );
    question + &kept
}

/// The photo `at` (from 1) of `photos` is being measured.
pub fn measuring(code: &str, at: usize, photos: usize) -> String {
    pick(
        code,
        || format!("Auto: photo {at} of {photos}… (Esc stops)"),
        || format!("Tự động: ảnh {at}/{photos}… (Esc để dừng)"),
    )
}

pub fn confirm_undo(code: &str, photos: usize) -> String {
    pick(
        code,
        || {
            format!(
                "Take back the edits on {}? A photo edited since keeps its edit.",
                photos_en(photos)
            )
        },
        || format!("Hoàn tác chỉnh sửa trên {photos} ảnh? Ảnh đã được sửa sau đó thì giữ nguyên."),
    )
}

pub fn nothing_copied(code: &str) -> String {
    pick(
        code,
        || "No edits are copied yet. Copy them in Develop first.".to_owned(),
        || "Chưa sao chép chỉnh sửa nào. Hãy sao chép trong Develop trước.".to_owned(),
    )
}

pub fn list_changed(code: &str) -> String {
    pick(
        code,
        || "The photo list changed. No edit was changed.".to_owned(),
        || "Danh sách ảnh đã thay đổi. Chưa đổi chỉnh sửa nào.".to_owned(),
    )
}

pub fn writing(code: &str, photos: usize) -> String {
    pick(
        code,
        || format!("Saving the edits of {}… (Esc stops)", photos_en(photos)),
        || format!("Đang ghi chỉnh sửa của {photos} ảnh… (Esc để dừng)"),
    )
}

pub fn stopped(code: &str) -> String {
    pick(
        code,
        || "Stopped. No edit was changed.".to_owned(),
        || "Đã dừng. Chưa đổi chỉnh sửa nào.".to_owned(),
    )
}

pub fn not_saved(code: &str, detail: &str) -> String {
    pick(
        code,
        || format!("The edits were not saved ({detail})."),
        || format!("Chưa ghi được chỉnh sửa ({detail})."),
    )
}

pub fn not_changed(code: &str, names: &str) -> String {
    pick(
        code,
        || format!("The edits of these photos were not changed:\n{names}"),
        || format!("Chưa đổi được chỉnh sửa của các ảnh sau:\n{names}"),
    )
}

pub fn summary(code: &str, changed: usize, unchanged: usize, failed: usize) -> String {
    pick(
        code,
        || {
            format!(
                "Edits changed on {}, already the same {unchanged}, failed {failed}.",
                photos_en(changed)
            )
        },
        || format!("Đã đổi chỉnh sửa của {changed} ảnh, đã giống sẵn {unchanged}, lỗi {failed}."),
    )
}

/// After a paste that switched the lens database on.
pub fn lens_database_note(code: &str) -> String {
    pick(
        code,
        || {
            "Photos without a profile in the lens database stay uncorrected and cannot be exported until \"Correct with the lens database\" is off in the Lens corrections panel of the workspace layout."
                .to_owned()
        },
        || {
            "Ảnh không có hồ sơ trong cơ sở dữ liệu ống kính sẽ không được hiệu chỉnh và không xuất được cho đến khi tắt \"Chỉnh theo cơ sở dữ liệu ống kính\" ở mục Hiệu chỉnh ống kính (bố cục không gian làm việc)."
                .to_owned()
        },
    )
}

/// The second failed write of one Undo: it is no longer offered.
pub fn undo_given_up(code: &str) -> String {
    pick(
        code,
        || "Ctrl+Z will not try this Undo again.".to_owned(),
        || "Ctrl+Z sẽ không thử hoàn tác việc này nữa.".to_owned(),
    )
}

/// `kept`: photos whose edit was changed since and stays.
pub fn undo_summary(code: &str, restored: usize, kept: usize, failed: usize) -> String {
    pick(
        code,
        || {
            format!(
                "Edits taken back on {}, edited since and kept {kept}, failed {failed}.",
                photos_en(restored)
            )
        },
        || format!("Đã hoàn tác chỉnh sửa của {restored} ảnh, sửa sau đó nên giữ nguyên {kept}, lỗi {failed}."),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn english_counts_one_photo_in_the_singular() {
        assert!(confirm_auto("en", 1).contains("of 1 photo automatically"));
        assert!(confirm_auto("en", 2).contains("of 2 photos automatically"));
        assert!(confirm_paste_lens("en", 1).contains("onto 1 photo?"));
        assert!(summary("en", 1, 0, 0).contains("on 1 photo,"));
        assert!(undo_summary("en", 2, 0, 0).contains("on 2 photos,"));
    }
}
