//! Rust-only, no C# counterpart (ADR-D-2026-12-24, multi-select): the texts of an action over the selected photos,
//! in English and Vietnamese.

use pr_core::file_actions::batch::BatchStop;

/// Names listed in one dialog; the rest are counted.
pub const MAX_LISTED_NAMES: usize = 20;

fn is_vietnamese(language_code: &str) -> bool {
    let primary = language_code.trim().split(['-', '_']).next().unwrap_or("");
    primary.eq_ignore_ascii_case("vi")
}

fn pick(language_code: &str, english: impl FnOnce() -> String, vietnamese: impl FnOnce() -> String) -> String {
    if is_vietnamese(language_code) {
        vietnamese()
    } else {
        english()
    }
}

pub fn delete_title(code: &str) -> String {
    pick(code, || "Delete photos".to_owned(), || "Xoá ảnh".to_owned())
}

pub fn undo_title(code: &str) -> String {
    pick(code, || "Undo delete".to_owned(), || "Hoàn tác xoá".to_owned())
}

pub fn preparing(code: &str) -> String {
    pick(
        code,
        || "Checking the selected photos…".to_owned(),
        || "Đang kiểm tra các ảnh đã chọn…".to_owned(),
    )
}

/// What a batch Delete leaves out, one line per reason; empty when nothing is.
fn left_out(code: &str, missing: usize, no_bin: usize) -> String {
    let mut text = String::new();
    if missing > 0 {
        text.push_str(&pick(
            code,
            || format!("\nLeft out, not found: {missing}."),
            || format!("\nBỏ qua vì không tìm thấy: {missing}."),
        ));
    }
    if no_bin > 0 {
        text.push_str(&pick(
            code,
            || format!("\nLeft out, on a drive without a Recycle Bin: {no_bin}."),
            || format!("\nBỏ qua vì nằm trên ổ đĩa không có Thùng rác: {no_bin}."),
        ));
    }
    text
}

/// The one question of a batch Delete. `sidecars`: sidecar files go with their photos.
pub fn confirm_delete(
    code: &str,
    photos: usize,
    files: usize,
    missing: usize,
    no_bin: usize,
    sidecars: bool,
) -> String {
    let mut text = pick(
        code,
        || format!("Move {photos} photos ({files} files) to the Recycle Bin?"),
        || format!("Chuyển {photos} ảnh ({files} tệp) vào Thùng rác?"),
    );
    if sidecars {
        text.push_str(&pick(
            code,
            || "\nTheir sidecar files go with them.".to_owned(),
            || "\nCác tệp đi kèm (sidecar) cũng được chuyển theo.".to_owned(),
        ));
    }
    text.push_str(&left_out(code, missing, no_bin));
    text.push_str(&pick(
        code,
        || "\n\nCtrl+Z brings them back while the app stays open.".to_owned(),
        || "\n\nCtrl+Z lấy lại được các ảnh khi ứng dụng còn mở.".to_owned(),
    ));
    text
}

pub fn nothing_to_delete(code: &str, missing: usize, no_bin: usize) -> String {
    let head = pick(
        code,
        || "None of the selected photos can be deleted.".to_owned(),
        || "Không xoá được ảnh nào trong số đã chọn.".to_owned(),
    );
    head + &left_out(code, missing, no_bin)
}

pub fn bin_too_small(code: &str, file: &str) -> String {
    pick(
        code,
        || {
            format!(
                "The Recycle Bin of the drive of \"{file}\" cannot hold all the selected files. Nothing was deleted."
            )
        },
        || format!("Thùng rác của ổ đĩa chứa \"{file}\" không đủ chỗ cho mọi tệp đã chọn. Chưa xoá gì."),
    )
}

pub fn list_changed(code: &str) -> String {
    pick(
        code,
        || "The photo list changed. Nothing was deleted.".to_owned(),
        || "Danh sách ảnh đã thay đổi. Chưa xoá gì.".to_owned(),
    )
}

pub fn deleting(code: &str, at: usize, of: usize) -> String {
    pick(
        code,
        || format!("Deleting {at}/{of}… (Esc stops)"),
        || format!("Đang xoá {at}/{of}… (Esc để dừng)"),
    )
}

pub fn restoring(code: &str, at: usize, of: usize) -> String {
    pick(
        code,
        || format!("Restoring {at}/{of}… (Esc stops)"),
        || format!("Đang khôi phục {at}/{of}… (Esc để dừng)"),
    )
}

pub fn delete_summary(code: &str, done: usize, failed: usize, not_run: usize) -> String {
    pick(
        code,
        || format!("Deleted {done}, failed {failed}, not run {not_run}."),
        || format!("Đã xoá {done}, lỗi {failed}, chưa chạy {not_run}."),
    )
}

pub fn confirm_undo(code: &str, photos: usize) -> String {
    pick(
        code,
        || format!("Bring back {photos} deleted photos from the Recycle Bin?"),
        || format!("Lấy lại {photos} ảnh đã xoá từ Thùng rác?"),
    )
}

pub fn undo_summary(code: &str, restored: usize, of: usize) -> String {
    pick(
        code,
        || format!("Restored {restored} of {of} photos."),
        || format!("Đã khôi phục {restored}/{of} ảnh."),
    )
}

/// A file that was not what the question had seen.
pub fn changed_since(code: &str, file: &str) -> String {
    pick(
        code,
        || format!("{file}: changed since the question, not deleted"),
        || format!("{file}: đã thay đổi sau khi hỏi, không xoá"),
    )
}

pub fn stop_reason(code: &str, stop: BatchStop) -> String {
    let (english, vietnamese) = match stop {
        BatchStop::JournalRefused => (
            "Stopped: the journal could not be written.",
            "Đã dừng: không ghi được nhật ký thao tác.",
        ),
        BatchStop::JournalLineLost => (
            "Stopped: a line of the journal was lost.",
            "Đã dừng: mất một dòng nhật ký thao tác.",
        ),
        BatchStop::SourceGone => (
            "Stopped: a file is gone although its delete failed.",
            "Đã dừng: một tệp đã mất dù thao tác xoá báo lỗi.",
        ),
        BatchStop::RollbackIncomplete => (
            "Stopped: files were left out of place.",
            "Đã dừng: có tệp không về được chỗ cũ.",
        ),
        BatchStop::Busy => (
            "Stopped: another file operation is running.",
            "Đã dừng: đang có thao tác tệp khác.",
        ),
        BatchStop::Panicked => ("Stopped: an unexpected error.", "Đã dừng: lỗi không mong đợi."),
        BatchStop::FolderChanged => ("Stopped: another folder was opened.", "Đã dừng: đã mở thư mục khác."),
        BatchStop::Cancelled => ("Stopped.", "Đã dừng."),
    };
    pick(code, || english.to_owned(), || vietnamese.to_owned())
}

/// One name per line, at most [`MAX_LISTED_NAMES`], then how many more.
pub fn listed(code: &str, lines: &[String]) -> String {
    let mut text = lines
        .iter()
        .take(MAX_LISTED_NAMES)
        .map(String::as_str)
        .collect::<Vec<_>>()
        .join("\n");
    let more = lines.len().saturating_sub(MAX_LISTED_NAMES);
    if more > 0 {
        text.push_str(&pick(
            code,
            || format!("\n…and {more} more"),
            || format!("\n…và {more} ảnh khác"),
        ));
    }
    text
}
