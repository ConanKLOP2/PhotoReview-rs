//! Rust-only (no C# counterpart): the texts of import, in English and Vietnamese.

use std::collections::BTreeMap;

use pr_core::output::import_plan::{DestinationProblem, ImportFailure};
use pr_core::text::dotnet_path::get_file_name;

use super::{fixed, pick_with as pick};
use crate::coordinators::import::{ImportTally, PlanFailure};

/// The most lines a list of the report shows.
const LISTED: usize = 8;

pub fn menu(code: &str) -> String {
    fixed(code, "Import…", "Nhập ảnh…")
}

pub fn stop(code: &str) -> String {
    fixed(code, "Cancel import", "Dừng nhập ảnh")
}

pub fn title(code: &str) -> String {
    fixed(code, "Import photos", "Nhập ảnh")
}

pub fn accept(code: &str) -> String {
    fixed(code, "Import", "Nhập")
}

pub fn source(code: &str, folder: &str) -> String {
    pick(code, || format!("From: {folder}"), || format!("Từ: {folder}"))
}

pub fn destination(code: &str) -> String {
    fixed(code, "Copy to", "Chép vào")
}

pub fn date_folders(code: &str) -> String {
    fixed(code, "Folders by capture date", "Thư mục theo ngày chụp")
}

pub fn no_date_folder(code: &str) -> String {
    fixed(code, "None", "Không")
}

pub fn subfolders(code: &str) -> String {
    fixed(code, "Include sub-folders", "Gồm thư mục con")
}

pub fn verify(code: &str) -> String {
    fixed(code, "Verify copies", "Kiểm tra bản chép")
}

pub fn choose_destination(code: &str) -> String {
    fixed(code, "Choose the folder to copy to.", "Hãy chọn thư mục để chép vào.")
}

pub fn size(code: &str, bytes: u64) -> String {
    let (unit, one) = if bytes >= 1 << 30 {
        ("GB", 1_u64 << 30)
    } else {
        ("MB", 1_u64 << 20)
    };
    // Tenths, rounded up so that a small file is not "0".
    let tenths = bytes.saturating_mul(10).div_ceil(one);
    let (whole, tenth) = (tenths / 10, tenths % 10);
    pick(
        code,
        || format!("{whole}.{tenth} {unit}"),
        || format!("{whole},{tenth} {unit}"),
    )
}

pub fn found(code: &str, count: usize, bytes: u64) -> String {
    let size = size(code, bytes);
    pick(
        code,
        || {
            let noun = if count == 1 { "file" } else { "files" };
            format!("{count} photo and video {noun}, {size}")
        },
        || format!("{count} tệp ảnh và video, {size}"),
    )
}

pub fn scanning(code: &str) -> String {
    fixed(code, "Looking for photos…", "Đang tìm ảnh…")
}

pub fn planning(code: &str) -> String {
    fixed(code, "Comparing with the destination…", "Đang so với thư mục đích…")
}

pub fn progress(code: &str, done: usize, total: usize) -> String {
    pick(
        code,
        || format!("Importing: {done} of {total}"),
        || format!("Đang nhập: {done}/{total}"),
    )
}

pub fn nothing_found(code: &str) -> String {
    fixed(code, "No photos or videos found.", "Không thấy ảnh hay video nào.")
}

pub fn canceled(code: &str) -> String {
    fixed(code, "Import canceled.", "Đã dừng nhập ảnh.")
}

pub fn scan_failed(code: &str, reason: &str) -> String {
    pick(
        code,
        || format!("The source cannot be read: {reason}"),
        || format!("Không đọc được nguồn: {reason}"),
    )
}

pub fn plan_failed(code: &str, failure: &PlanFailure) -> String {
    match failure {
        PlanFailure::Canceled => canceled(code),
        PlanFailure::Destination(DestinationProblem::NotAbsolute) => fixed(
            code,
            "The destination must be a full folder path.",
            "Thư mục đích phải là đường dẫn đầy đủ.",
        ),
        PlanFailure::Destination(DestinationProblem::InsideSource) => fixed(
            code,
            "The destination is the source or inside it. Choose another folder.",
            "Thư mục đích trùng hoặc nằm trong thư mục nguồn. Hãy chọn thư mục khác.",
        ),
        PlanFailure::NotEnoughSpace { needed, free } => {
            let (needed, free) = (size(code, *needed), size(code, *free));
            pick(
                code,
                || format!("Not enough free space: {needed} needed, {free} free. Nothing was copied."),
                || format!("Không đủ chỗ trống: cần {needed}, còn {free}. Chưa chép gì."),
            )
        }
        PlanFailure::Broken(reason) => pick(
            code,
            || format!("The import failed: {reason}"),
            || format!("Nhập ảnh bị lỗi: {reason}"),
        ),
    }
}

fn reason(code: &str, failure: &ImportFailure) -> String {
    match failure {
        ImportFailure::Read(error) => pick(
            code,
            || format!("cannot be read: {error}"),
            || format!("không đọc được: {error}"),
        ),
        ImportFailure::SidecarDiffers => fixed(
            code,
            "a different sidecar is already there and was kept",
            "ở đích đã có tệp đi kèm khác, giữ nguyên tệp đó",
        ),
        ImportFailure::NoFreeName => fixed(code, "no free name", "không còn tên trống"),
        ImportFailure::Copy(error) => error.clone(),
        ImportFailure::Differs(path) => pick(
            code,
            || format!("the copy is NOT equal to the source; check {path}"),
            || format!("bản chép KHÔNG giống nguồn; hãy kiểm tra {path}"),
        ),
        ImportFailure::Unverified { copy, error } => pick(
            code,
            || format!("copied, but the copy could not be checked ({error}); check {copy}"),
            || format!("đã chép nhưng chưa kiểm tra được bản chép ({error}); hãy xem {copy}"),
        ),
        ImportFailure::DuplicateOfFailed => fixed(
            code,
            "same content as a file that was not copied",
            "cùng nội dung với một tệp chưa chép được",
        ),
        ImportFailure::PhotoFailed => fixed(
            code,
            "not copied because its photo was not copied",
            "không chép vì ảnh đi cùng chưa chép được",
        ),
        ImportFailure::SourceGone => fixed(code, "the source is no longer there", "nguồn không còn nữa"),
    }
}

/// `head`, then up to `limit` of `rows`.
fn list(code: &str, lines: &mut Vec<String>, head: String, limit: usize, rows: impl ExactSizeIterator<Item = String>) {
    let total = rows.len();
    if total == 0 {
        return;
    }
    lines.push(head);
    lines.extend(rows.take(limit).map(|row| format!("  {row}")));
    if let Some(more) = total.checked_sub(limit).filter(|&more| more > 0) {
        lines.push(pick(
            code,
            || format!("  and {more} more"),
            || format!("  và {more} mục nữa"),
        ));
    }
}

fn by_type(code: &str, lines: &mut Vec<String>, limit: usize, not_copied: &[(String, usize)]) {
    list(
        code,
        lines,
        fixed(code, "Not copied, by type:", "Không chép, theo loại:"),
        limit,
        not_copied.iter().map(|(extension, count)| {
            let extension = if extension.is_empty() {
                fixed(code, "no extension", "không phần mở rộng")
            } else {
                extension.clone()
            };
            format!("{extension}: {count}")
        }),
    );
}

fn not_searched(code: &str, lines: &mut Vec<String>, limit: usize, folders: &[String]) {
    list(
        code,
        lines,
        fixed(
            code,
            "Folders not searched (hidden, system or link):",
            "Thư mục không tìm (ẩn, hệ thống hoặc liên kết):",
        ),
        limit,
        folders.iter().cloned(),
    );
}

/// `head` (why nothing is imported) with what was not looked into or not taken.
pub fn nothing_to_import(code: &str, head: &str, skipped: &[String], not_copied: &[(String, usize)]) -> String {
    let mut lines = vec![head.to_owned()];
    not_searched(code, &mut lines, LISTED, skipped);
    by_type(code, &mut lines, LISTED, not_copied);
    lines.join("\n")
}

/// Whether the report of `tally` cuts one of its lists short.
pub fn is_cut(tally: &ImportTally) -> bool {
    [
        tally.renamed.len(),
        tally.failed.len(),
        tally.not_copied.len(),
        tally.skipped_folders.len(),
        tally.unreadable.len(),
    ]
    .into_iter()
    .any(|length| length > LISTED)
}

pub fn report_saved(code: &str, path: &str) -> String {
    pick(
        code,
        || format!("The full report is saved in: {path}"),
        || format!("Báo cáo đầy đủ đã lưu ở: {path}"),
    )
}

pub fn report_not_saved(code: &str, error: &str) -> String {
    pick(
        code,
        || format!("The full report could not be saved: {error}"),
        || format!("Không lưu được báo cáo đầy đủ: {error}"),
    )
}

/// What `tally` holds beyond the copies, for the log: counts and reasons, never a name or a path (those are in the
/// dialog and the report file).
pub fn log_lines(tally: &ImportTally) -> Vec<String> {
    let mut lines = Vec::new();
    let mut failed: BTreeMap<String, usize> = BTreeMap::new();
    for (_, failure) in &tally.failed {
        *failed.entry(log_reason(failure)).or_default() += 1;
    }
    lines.extend(
        failed
            .iter()
            .map(|(why, count)| format!("Import failed for {count} file(s): {why}")),
    );
    let mut unreadable: BTreeMap<&str, usize> = BTreeMap::new();
    for (_, error) in &tally.unreadable {
        *unreadable.entry(path_free(error)).or_default() += 1;
    }
    lines.extend(
        unreadable
            .iter()
            .map(|(why, count)| format!("Import could not read {count} item(s): {why}")),
    );
    if !tally.renamed.is_empty() {
        lines.push(format!(
            "Import copied {} file(s) under another name",
            tally.renamed.len()
        ));
    }
    if !tally.skipped_folders.is_empty() {
        lines.push(format!(
            "Import did not search {} folder(s)",
            tally.skipped_folders.len()
        ));
    }
    lines.extend(
        tally
            .not_copied
            .iter()
            .map(|(extension, count)| format!("Import did not copy {count} of type '{extension}'")),
    );
    if tally.not_processed > 0 {
        lines.push(format!(
            "Import left after the cancel, not processed: {}",
            tally.not_processed
        ));
    }
    lines
}

/// An error text that names no file: one with a path separator is left to the report.
fn path_free(error: &str) -> &str {
    if error.contains(['\\', '/']) {
        "see the report"
    } else {
        error
    }
}

fn log_reason(failure: &ImportFailure) -> String {
    match failure {
        ImportFailure::Read(error) => format!("cannot be read: {}", path_free(error)),
        ImportFailure::Copy(error) => path_free(error).to_owned(),
        ImportFailure::Differs(_) => "the copy is NOT equal to the source".to_owned(),
        ImportFailure::Unverified { error, .. } => {
            format!("copied, but the copy could not be checked ({})", path_free(error))
        }
        other => reason("en", other),
    }
}

/// The one-line end of an import.
pub fn summary(code: &str, tally: &ImportTally) -> String {
    let (copied, there, failed) = (tally.copied, tally.already_there, tally.failed.len());
    pick(
        code,
        || format!("Import: {copied} copied, {there} already there, {failed} failed."),
        || format!("Nhập ảnh: đã chép {copied}, đã có sẵn {there}, lỗi {failed}."),
    )
}

/// The report of an import. `card_untouched`: the destination is on another drive than the source.
pub fn report(code: &str, tally: &ImportTally, card_untouched: bool) -> String {
    report_text(code, tally, card_untouched, false)
}

/// [`report`] with every entry of every list, under its full source path.
pub fn full_report(code: &str, tally: &ImportTally, card_untouched: bool) -> String {
    report_text(code, tally, card_untouched, true)
}

fn report_text(code: &str, tally: &ImportTally, card_untouched: bool, full: bool) -> String {
    let limit = if full { usize::MAX } else { LISTED };
    let shown = |source: &str| {
        if full {
            source.to_owned()
        } else {
            get_file_name(source).to_owned()
        }
    };
    let ImportTally {
        copied,
        already_there,
        renamed,
        failed,
        not_copied,
        left_in_subfolders,
        used_file_time,
        skipped_folders,
        unreadable,
        not_processed,
        journal_missed,
    } = tally;
    let mut lines = vec![
        pick(code, || format!("Copied: {copied}"), || format!("Đã chép: {copied}")),
        pick(
            code,
            || format!("Already there: {already_there}"),
            || format!("Đã có sẵn: {already_there}"),
        ),
    ];
    let count = renamed.len();
    list(
        code,
        &mut lines,
        pick(
            code,
            || format!("Copied under another name: {count}"),
            || format!("Chép với tên khác: {count}"),
        ),
        limit,
        renamed
            .iter()
            .map(|(source, name)| format!("{} → {name}", shown(source))),
    );
    let count = failed.len();
    list(
        code,
        &mut lines,
        pick(code, || format!("Failed: {count}"), || format!("Lỗi: {count}")),
        limit,
        failed
            .iter()
            .map(|(source, failure)| format!("{}: {}", shown(source), reason(code, failure))),
    );
    if *not_processed > 0 {
        lines.push(pick(
            code,
            || format!("Not processed after the cancel: {not_processed}"),
            || format!("Chưa xử lý vì đã dừng: {not_processed}"),
        ));
    }
    if *left_in_subfolders > 0 {
        lines.push(pick(
            code,
            || format!("In sub-folders, not imported: {left_in_subfolders}"),
            || format!("Trong thư mục con, không nhập: {left_in_subfolders}"),
        ));
    }
    by_type(code, &mut lines, limit, not_copied);
    not_searched(code, &mut lines, limit, skipped_folders);
    list(
        code,
        &mut lines,
        fixed(code, "Could not be read:", "Không đọc được:"),
        limit,
        unreadable.iter().map(|(path, error)| format!("{path}: {error}")),
    );
    if *used_file_time > 0 {
        lines.push(pick(
            code,
            || format!("Dated by file time (no capture date): {used_file_time}"),
            || format!("Lấy ngày theo giờ của tệp (không có ngày chụp): {used_file_time}"),
        ));
    }
    if *journal_missed > 0 {
        lines.push(pick(
            code,
            || format!("Copies missing from the journal: {journal_missed}"),
            || format!("Bản chép chưa ghi được vào nhật ký: {journal_missed}"),
        ));
    }
    lines.push(if card_untouched {
        fixed(code, "The card was not changed.", "Thẻ nhớ không bị thay đổi.")
    } else {
        fixed(
            code,
            "The source files were not changed.",
            "Các tệp nguồn không bị thay đổi.",
        )
    });
    lines.join("\n")
}

pub fn open_question(code: &str) -> String {
    fixed(code, "Open the folder?", "Mở thư mục đích?")
}

pub fn follow_menu(code: &str) -> String {
    fixed(code, "Follow new photos", "Tự hiện ảnh mới")
}

pub fn follow_jump(code: &str) -> String {
    fixed(code, "Jump to the newest photo", "Nhảy tới ảnh mới nhất")
}

pub fn follow_mark(code: &str) -> String {
    fixed(code, "following new photos", "đang theo dõi ảnh mới")
}

pub fn follow_on(code: &str) -> String {
    fixed(
        code,
        "Following new photos. Let the camera program save into this folder.",
        "Đang theo dõi ảnh mới. Hãy để phần mềm của máy ảnh lưu vào thư mục này.",
    )
}

pub fn follow_off(code: &str) -> String {
    fixed(code, "No longer following new photos.", "Đã tắt theo dõi ảnh mới.")
}

pub fn follow_not_started(code: &str, detail: &str) -> String {
    pick(
        code,
        || format!("The folder cannot be followed: {detail}"),
        || format!("Không theo dõi được thư mục: {detail}"),
    )
}

pub fn follow_unreadable(code: &str) -> String {
    fixed(
        code,
        "The followed folder cannot be read. It is still watched.",
        "Không đọc được thư mục đang theo dõi. Ứng dụng vẫn tiếp tục theo dõi.",
    )
}

pub fn follow_arrived(code: &str, photos: usize) -> String {
    pick(
        code,
        || {
            let noun = if photos == 1 { "photo" } else { "photos" };
            format!("{photos} new {noun}")
        },
        || format!("{photos} ảnh mới"),
    )
}
