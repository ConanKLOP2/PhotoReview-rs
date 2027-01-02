//! Rust-only, no C# counterpart: the texts of the commands that finish a culling session (rejected photos, the shown
//! photos, "keep this one" in Survey, level the selected photos), in English and Vietnamese.

use super::{fixed, pick_with as pick};

/// `count`: `None` while the flags of the folder are not all read.
pub fn recycle_rejected(code: &str, count: Option<usize>) -> String {
    let text = fixed(
        code,
        "Move rejected photos to Recycle Bin",
        "Đưa ảnh bị loại vào Thùng rác",
    );
    with_count(text, count)
}

pub fn move_rejected(code: &str, count: Option<usize>) -> String {
    let text = fixed(
        code,
        "Move rejected photos to folder…",
        "Chuyển ảnh bị loại đến thư mục…",
    );
    with_count(text, count)
}

fn with_count(text: String, count: Option<usize>) -> String {
    match count {
        Some(count) => format!("{text} ({count})"),
        None => text,
    }
}

pub fn select_shown(code: &str, count: usize) -> String {
    pick(
        code,
        || format!("Select the {count} shown photos in the workspace grid"),
        || format!("Chọn {count} ảnh đang hiện trong lưới (bố cục không gian làm việc)"),
    )
}

pub fn keep_one(code: &str) -> String {
    fixed(
        code,
        "Keep this one, reject the others",
        "Giữ ảnh này, loại các ảnh còn lại",
    )
}

pub fn level_selected(code: &str) -> String {
    fixed(code, "Level the selected photos", "Cân ngang các ảnh đã chọn")
}

pub fn reading_flags(code: &str) -> String {
    fixed(
        code,
        "Reading the flags of these photos. Choose the command again in a moment.",
        "Đang đọc cờ của các ảnh này. Hãy chọn lại lệnh sau giây lát.",
    )
}

/// `hidden`: rejected photos that a filter or a stack hides.
pub fn no_rejected(code: &str, hidden: usize) -> String {
    if hidden == 0 {
        return fixed(
            code,
            "No photo is flagged as rejected.",
            "Không có ảnh nào bị gắn cờ loại.",
        );
    }
    pick(
        code,
        || format!("No shown photo is rejected. Hidden rejected photos: {hidden}."),
        || format!("Không ảnh đang hiện nào bị loại. Số ảnh bị loại đang ẩn: {hidden}."),
    )
}

/// A line of the question of a batch over the rejected photos.
pub fn hidden_stay(code: &str, hidden: usize) -> String {
    pick(
        code,
        || format!("\nRejected photos hidden by a filter or a stack stay where they are: {hidden}."),
        || format!("\nẢnh bị loại đang bị bộ lọc hoặc chồng ảnh che vẫn giữ nguyên: {hidden}."),
    )
}

/// The question of "keep this one". `rewrites` and `lone_jpeg` as in `batch_rating_texts::confirm`.
pub fn confirm_keep_one(code: &str, others: usize, rewrites: usize, lone_jpeg: bool) -> String {
    let mut text = pick(
        code,
        || format!("Flag this photo as picked and the other {others} as rejected? No file is moved."),
        || format!("Gắn cờ chọn cho ảnh này và cờ loại cho {others} ảnh còn lại? Không tệp nào bị di chuyển."),
    );
    if rewrites > 0 {
        text.push_str(&pick(
            code,
            || format!("\nThis rewrites {rewrites} original JPEG files."),
            || format!("\nThao tác này ghi lại {rewrites} tệp JPEG gốc."),
        ));
    }
    if lone_jpeg {
        text.push_str(&fixed(
            code,
            "\nJPEG files without a RAW cannot be rated.",
            "\nTệp JPEG không có RAW đi kèm thì không đánh giá được.",
        ));
    }
    text.push_str(&fixed(
        code,
        "\n\nCtrl+Z takes it back while the app stays open.",
        "\n\nCtrl+Z hoàn tác được khi ứng dụng còn mở.",
    ));
    text
}

pub fn nothing_to_reject(code: &str) -> String {
    fixed(
        code,
        "The other photos share the rating of this one: nothing to reject.",
        "Các ảnh còn lại dùng chung đánh giá với ảnh này: không có gì để loại.",
    )
}

pub fn confirm_level(code: &str, photos: usize) -> String {
    pick(
        code,
        || {
            format!(
                "Level {photos} photos automatically? Photos already cropped, straightened or corrected are left \
                 alone, as are those without a clear horizon. The detection has not been judged on real photos: check \
                 the result.\n\nCtrl+Z takes it back while the app stays open."
            )
        },
        || {
            format!(
                "Tự động cân ngang {photos} ảnh? Ảnh đã cắt, xoay thẳng hoặc chỉnh phối cảnh được giữ nguyên, ảnh \
                 không có đường ngang rõ cũng vậy. Việc nhận diện chưa được đánh giá trên ảnh thật: hãy kiểm tra kết \
                 quả.\n\nCtrl+Z hoàn tác được khi ứng dụng còn mở."
            )
        },
    )
}

/// `changed`: since the flags were read; the command did nothing.
pub fn flags_changed(code: &str, changed: usize) -> String {
    pick(
        code,
        || format!("Nothing was done: the flag of {changed} photos changed on disk. Choose the command again."),
        || format!("Chưa làm gì: cờ của {changed} ảnh đã thay đổi trên đĩa. Hãy chọn lại lệnh."),
    )
}

/// The status line of Level while it measures.
pub fn measuring_level(code: &str, at: usize, photos: usize) -> String {
    pick(
        code,
        || format!("Level: photo {at} of {photos}… (Esc stops)"),
        || format!("Cân ngang: ảnh {at}/{photos}… (Esc để dừng)"),
    )
}

/// `left`: not judged, because of an earlier crop, angle or perspective, or no clear horizon.
pub fn level_summary(code: &str, changed: usize, level: usize, left: usize, failed: usize) -> String {
    pick(
        code,
        || format!("Levelled {changed}, already level {level}, left alone {left}, failed {failed}."),
        || format!("Đã cân ngang {changed} ảnh, đã ngang sẵn {level}, để nguyên {left}, lỗi {failed}."),
    )
}

/// The status line after Skip.
pub fn skipped(code: &str, count: usize) -> String {
    pick(code, || format!("Skipped ({count})"), || format!("Đã bỏ qua ({count})"))
}
