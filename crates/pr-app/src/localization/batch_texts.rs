//! Rust-only, no C# counterpart (ADR-D-2026-12-24, multi-select): the texts of an action over the selected photos,
//! in English and Vietnamese.

use pr_core::file_actions::batch::BatchStop;
use pr_core::model::FileOperationType;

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

/// "1 photo", "3 photos" (English only).
fn counted(count: usize, noun: &str) -> String {
    let plural = if count == 1 { "" } else { "s" };
    format!("{count} {noun}{plural}")
}

fn sidecar_line(code: &str, photos: usize, copy: bool) -> String {
    pick(
        code,
        || {
            if photos == 1 {
                "\nIts sidecar files go with it.".to_owned()
            } else {
                "\nTheir sidecar files go with them.".to_owned()
            }
        },
        || {
            let done = if copy { "sao chép" } else { "chuyển" };
            format!("\nCác tệp đi kèm (sidecar) cũng được {done} theo.")
        },
    )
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
        || {
            format!(
                "Move {} ({}) to the Recycle Bin?",
                counted(photos, "photo"),
                counted(files, "file")
            )
        },
        || format!("Chuyển {photos} ảnh ({files} tệp) vào Thùng rác?"),
    );
    if sidecars {
        text.push_str(&sidecar_line(code, photos, false));
    }
    text.push_str(&left_out(code, missing, no_bin));
    text.push_str(&pick(
        code,
        || {
            let what = if photos == 1 { "it" } else { "them" };
            format!("\n\nCtrl+Z brings {what} back while the app stays open.")
        },
        || "\n\nCtrl+Z lấy lại được các ảnh khi ứng dụng còn mở.".to_owned(),
    ));
    text
}

/// Added to the question of a batch in a list from several folders.
pub fn folders_line(code: &str, folders: usize) -> String {
    pick(
        code,
        || format!("\nFolders involved: {folders}."),
        || format!("\nSố thư mục liên quan: {folders}."),
    )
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
        || format!("Bring back {} from the Recycle Bin?", counted(photos, "deleted photo")),
        || format!("Lấy lại {photos} ảnh đã xoá từ Thùng rác?"),
    )
}

pub fn undo_summary(code: &str, restored: usize, of: usize) -> String {
    pick(
        code,
        || format!("Restored {restored} of {}.", counted(of, "photo")),
        || format!("Đã khôi phục {restored}/{of} ảnh."),
    )
}

/// Ctrl+Z after an action on several photos that left nothing to take back.
pub fn nothing_to_undo(code: &str) -> String {
    pick(
        code,
        || "There is nothing to undo for the last action on several photos.".to_owned(),
        || "Thao tác vừa rồi trên nhiều ảnh không có gì để hoàn tác.".to_owned(),
    )
}

/// What the status line says instead of the sidecar notes, which name files and go in the dialog.
pub fn sidecar_notes(code: &str) -> String {
    pick(
        code,
        || "There are notes about sidecar files.".to_owned(),
        || "Có ghi chú về các tệp đi kèm (sidecar).".to_owned(),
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
            "Stopped: a file is gone although its action failed.",
            "Đã dừng: một tệp đã mất dù thao tác báo lỗi.",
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

// ---- Move and Copy ----

/// What the one question of a batch Move or Copy says.
#[derive(Debug, Clone, Copy)]
pub struct TransferQuestion<'a> {
    pub operation: FileOperationType,
    pub photos: usize,
    pub files: usize,
    /// As picked, or as the action has it (which may be relative to the photo folder).
    pub folder: &'a str,
    pub missing: usize,
    /// File names of the photos left out because the folder already has a file of that name.
    pub name_taken: &'a [String],
    /// File names of the photos left out because an earlier selected photo takes the name.
    pub same_name: &'a [String],
    /// Sidecar files go with their photos.
    pub sidecars: bool,
}

fn copies(operation: FileOperationType) -> bool {
    operation == FileOperationType::Copy
}

pub fn transfer_title(code: &str, operation: FileOperationType) -> String {
    if copies(operation) {
        pick(code, || "Copy photos".to_owned(), || "Sao chép ảnh".to_owned())
    } else {
        pick(code, || "Move photos".to_owned(), || "Di chuyển ảnh".to_owned())
    }
}

/// What a batch Move or Copy leaves out, by reason, with the names of the clashes.
fn transfer_left_out(code: &str, question: &TransferQuestion<'_>) -> String {
    let mut text = left_out(code, question.missing, 0);
    let taken = question.name_taken.len();
    if taken > 0 {
        text.push_str(&pick(
            code,
            || format!("\nLeft out, the folder already has a file of that name: {taken}."),
            || format!("\nBỏ qua vì thư mục đã có tệp trùng tên: {taken}."),
        ));
        text.push('\n');
        text.push_str(&listed(code, question.name_taken));
    }
    let same = question.same_name.len();
    if same > 0 {
        text.push_str(&pick(
            code,
            || format!("\nLeft out, same name as another selected photo: {same}."),
            || format!("\nBỏ qua vì trùng tên với ảnh khác đã chọn: {same}."),
        ));
        text.push('\n');
        text.push_str(&listed(code, question.same_name));
    }
    text
}

pub fn confirm_transfer(code: &str, question: &TransferQuestion<'_>) -> String {
    let TransferQuestion {
        operation,
        photos,
        files,
        folder,
        sidecars,
        ..
    } = *question;
    let mut text = pick(
        code,
        || {
            let verb = if copies(operation) { "Copy" } else { "Move" };
            format!(
                "{verb} {} ({}) to this folder?\n{folder}",
                counted(photos, "photo"),
                counted(files, "file")
            )
        },
        || {
            let verb = if copies(operation) { "Sao chép" } else { "Di chuyển" };
            format!("{verb} {photos} ảnh ({files} tệp) vào thư mục này?\n{folder}")
        },
    );
    if sidecars {
        text.push_str(&sidecar_line(code, photos, copies(operation)));
    }
    text.push_str(&transfer_left_out(code, question));
    text.push_str("\n\n");
    text.push_str(&if copies(operation) {
        pick(
            code,
            || "Ctrl+Z does not undo a copy.".to_owned(),
            || "Ctrl+Z không hoàn tác được việc sao chép.".to_owned(),
        )
    } else {
        pick(
            code,
            || {
                let what = if photos == 1 { "it" } else { "them" };
                format!("Ctrl+Z moves {what} back while the app stays open.")
            },
            || "Ctrl+Z chuyển ảnh về chỗ cũ được khi ứng dụng còn mở.".to_owned(),
        )
    });
    text
}

pub fn nothing_to_transfer(code: &str, question: &TransferQuestion<'_>) -> String {
    let head = if copies(question.operation) {
        pick(
            code,
            || "None of the selected photos can be copied.".to_owned(),
            || "Không sao chép được ảnh nào trong số đã chọn.".to_owned(),
        )
    } else {
        pick(
            code,
            || "None of the selected photos can be moved.".to_owned(),
            || "Không di chuyển được ảnh nào trong số đã chọn.".to_owned(),
        )
    };
    head + &transfer_left_out(code, question)
}

pub fn transfer_list_changed(code: &str, operation: FileOperationType) -> String {
    if copies(operation) {
        pick(
            code,
            || "The photo list changed. Nothing was copied.".to_owned(),
            || "Danh sách ảnh đã thay đổi. Chưa sao chép gì.".to_owned(),
        )
    } else {
        pick(
            code,
            || "The photo list changed. Nothing was moved.".to_owned(),
            || "Danh sách ảnh đã thay đổi. Chưa di chuyển gì.".to_owned(),
        )
    }
}

pub fn transferring(code: &str, operation: FileOperationType, at: usize, of: usize) -> String {
    if copies(operation) {
        pick(
            code,
            || format!("Copying {at}/{of}… (Esc stops)"),
            || format!("Đang sao chép {at}/{of}… (Esc để dừng)"),
        )
    } else {
        pick(
            code,
            || format!("Moving {at}/{of}… (Esc stops)"),
            || format!("Đang di chuyển {at}/{of}… (Esc để dừng)"),
        )
    }
}

pub fn transfer_summary(
    code: &str,
    operation: FileOperationType,
    done: usize,
    failed: usize,
    not_run: usize,
) -> String {
    if copies(operation) {
        pick(
            code,
            || format!("Copied {done}, failed {failed}, not run {not_run}."),
            || format!("Đã sao chép {done}, lỗi {failed}, chưa chạy {not_run}."),
        )
    } else {
        pick(
            code,
            || format!("Moved {done}, failed {failed}, not run {not_run}."),
            || format!("Đã di chuyển {done}, lỗi {failed}, chưa chạy {not_run}."),
        )
    }
}

/// As [`changed_since`], for a Move or Copy.
pub fn changed_before_transfer(code: &str, operation: FileOperationType, file: &str) -> String {
    if copies(operation) {
        pick(
            code,
            || format!("{file}: changed since the question, not copied"),
            || format!("{file}: đã thay đổi sau khi hỏi, không sao chép"),
        )
    } else {
        pick(
            code,
            || format!("{file}: changed since the question, not moved"),
            || format!("{file}: đã thay đổi sau khi hỏi, không di chuyển"),
        )
    }
}

pub fn undo_move_title(code: &str) -> String {
    pick(code, || "Undo move".to_owned(), || "Hoàn tác di chuyển".to_owned())
}

pub fn confirm_undo_move(code: &str, photos: usize) -> String {
    pick(
        code,
        || {
            let origin = if photos == 1 { "it" } else { "they" };
            format!("Move {} back to where {origin} came from?", counted(photos, "photo"))
        },
        || format!("Chuyển {photos} ảnh về chỗ cũ?"),
    )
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
