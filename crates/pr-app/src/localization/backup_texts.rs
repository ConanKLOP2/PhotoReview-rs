//! Rust-only (no C# counterpart): the texts of the backup of the app's data, in English and Vietnamese.

use pr_core::output::app_backup::{
    BackupError, Counts, ExportReport, LeftOut, MergeReport, Part, PartFailure, PartReport, Plan,
};

use super::{fixed, pick_with as pick};

/// The most names a list of skipped items shows.
const LISTED: usize = 8;

pub fn menu_back_up(code: &str) -> String {
    fixed(code, "Back up app data…", "Sao lưu dữ liệu app…")
}

pub fn menu_add(code: &str) -> String {
    fixed(code, "Add data from a backup…", "Thêm dữ liệu từ bản sao lưu…")
}

pub fn menu_cancel_back_up(code: &str) -> String {
    fixed(code, "Cancel backup", "Dừng sao lưu")
}

pub fn menu_cancel_add(code: &str) -> String {
    fixed(code, "Stop adding data", "Dừng thêm dữ liệu")
}

pub fn back_up_title(code: &str) -> String {
    fixed(code, "Back up app data", "Sao lưu dữ liệu app")
}

pub fn add_title(code: &str) -> String {
    fixed(code, "Add data from a backup", "Thêm dữ liệu từ bản sao lưu")
}

pub fn accept(code: &str) -> String {
    fixed(code, "Add", "Thêm")
}

pub fn backing_up(code: &str) -> String {
    fixed(code, "Backing up app data…", "Đang sao lưu dữ liệu app…")
}

pub fn checking(code: &str) -> String {
    fixed(code, "Checking the backup…", "Đang kiểm tra bản sao lưu…")
}

pub fn adding(code: &str) -> String {
    fixed(
        code,
        "Adding data from the backup…",
        "Đang thêm dữ liệu từ bản sao lưu…",
    )
}

pub fn canceled_back_up(code: &str) -> String {
    fixed(code, "Backup cancelled.", "Đã dừng sao lưu.")
}

pub fn canceled_add(code: &str) -> String {
    fixed(code, "Nothing was added.", "Chưa thêm gì.")
}

pub fn stopped_add(code: &str) -> String {
    fixed(code, "Adding data was stopped.", "Đã dừng thêm dữ liệu.")
}

pub fn save_first(code: &str) -> String {
    fixed(
        code,
        "Changes in Develop are being saved. Try again when they are.",
        "Đang lưu thay đổi trong Develop. Hãy thử lại khi lưu xong.",
    )
}

fn count_lines(code: &str, counts: &Counts) -> String {
    let rows = [
        ("Edits", "Ảnh đã chỉnh", counts.edits),
        ("Versions", "Phiên bản", counts.versions),
        ("Collections", "Bộ sưu tập", counts.collections),
        ("Saved filters", "Bộ lọc đã lưu", counts.searches),
        ("Stacks", "Chồng ảnh", counts.stacks),
        ("Edit presets", "Preset chỉnh ảnh", counts.edit_presets),
        ("Export presets", "Preset xuất ảnh", counts.export_presets),
        ("Local adjustment files", "Tệp chỉnh cục bộ", counts.locals),
        ("Edit pictures", "Ảnh phụ của chỉnh sửa", counts.blobs),
    ];
    rows.iter()
        .map(|&(english, vietnamese, count)| format!("{}: {count}", fixed(code, english, vietnamese)))
        .collect::<Vec<_>>()
        .join("\n")
}

fn left_out_name(code: &str, item: LeftOut) -> String {
    let (english, vietnamese) = match item {
        LeftOut::Journal => ("the journal of file actions", "nhật ký thao tác tệp"),
        LeftOut::Sessions => ("sessions", "phiên làm việc"),
        LeftOut::Caches => ("caches", "bộ nhớ đệm"),
        LeftOut::Logs => ("logs", "tệp log"),
        LeftOut::Credentials => ("keys and passwords", "khóa và mật khẩu"),
        LeftOut::Consent => (
            "what you allowed the AI tools and the assistant",
            "quyền đã cấp cho công cụ AI và trợ lý",
        ),
        LeftOut::FaceData => ("face data", "dữ liệu khuôn mặt"),
        LeftOut::Settings => (
            "settings, the window layout, label names and the metadata template",
            "cài đặt, bố cục cửa sổ, tên nhãn màu và mẫu siêu dữ liệu",
        ),
        LeftOut::WatermarkPictures => ("watermark pictures", "ảnh đóng dấu"),
        LeftOut::AiResults => ("AI results and spending", "kết quả và chi phí AI"),
        LeftOut::LibraryFolders => ("the folders of the library", "các thư mục của thư viện"),
        LeftOut::ChangeHistory => ("the record of the assistant's changes", "lịch sử thay đổi của trợ lý"),
        LeftOut::XmpBackups => ("copies of XMP files", "bản sao các tệp XMP"),
    };
    fixed(code, english, vietnamese)
}

fn part_name(code: &str, part: Part) -> String {
    let (english, vietnamese) = match part {
        Part::Edits => ("Edits", "Chỉnh sửa"),
        Part::Collections => ("Collections", "Bộ sưu tập"),
        Part::Searches => ("Saved filters", "Bộ lọc đã lưu"),
        Part::Stacks => ("Stacks", "Chồng ảnh"),
        Part::EditPresets => ("Edit presets", "Preset chỉnh ảnh"),
        Part::ExportPresets => ("Export presets", "Preset xuất ảnh"),
    };
    fixed(code, english, vietnamese)
}

fn part_list(code: &str, parts: &[Part]) -> String {
    parts
        .iter()
        .map(|&part| part_name(code, part))
        .collect::<Vec<_>>()
        .join(", ")
}

pub fn export_report(code: &str, report: &ExportReport) -> String {
    let folder = report.folder.display();
    let mut lines = vec![
        pick(
            code,
            || format!("Saved to: {folder}"),
            || format!("Đã lưu vào: {folder}"),
        ),
        count_lines(code, &report.counts),
    ];
    if report.missing_files > 0 {
        let count = report.missing_files;
        lines.push(pick(
            code,
            || format!("Files of edits that are missing or damaged, and not copied: {count}"),
            || format!("Tệp của chỉnh sửa bị thiếu hoặc hỏng, không được chép: {count}"),
        ));
    }
    if !report.unreadable.is_empty() {
        let names = part_list(code, &report.unreadable);
        lines.push(pick(
            code,
            || format!("Not in the backup, damaged or from a newer version: {names}"),
            || format!("Không có trong bản sao lưu vì hỏng hoặc của phiên bản mới hơn: {names}"),
        ));
    }
    let left = report
        .left_out
        .iter()
        .map(|&item| format!("- {}", left_out_name(code, item)))
        .collect::<Vec<_>>()
        .join("\n");
    lines.push(pick(
        code,
        || format!("\nNot included:\n{left}"),
        || format!("\nKhông gồm:\n{left}"),
    ));
    lines.push(fixed(
        code,
        "\nThe app wrote only into the new folder and sends nothing. Keeping it in a cloud folder is your own choice.",
        "\nApp chỉ ghi vào thư mục mới và không gửi gì đi. Việc đặt thư mục đó trong thư mục đám mây là do bạn chọn.",
    ));
    lines.join("\n")
}

pub fn form_summary(code: &str, plan: &Plan) -> String {
    let (created, version) = (&plan.created, &plan.app_version);
    let head = pick(
        code,
        || format!("Backup of {created}, app version {version}"),
        || format!("Bản sao lưu lúc {created}, phiên bản app {version}"),
    );
    format!("{head}\n{}", count_lines(code, &plan.counts))
}

/// What adding would do: what is new and what stays.
pub fn plan_outcome(code: &str, merge: &MergeReport) -> String {
    let added = merge.parts.iter().fold(0_usize, |sum, part| {
        sum.saturating_add(part.added).saturating_add(part.versions)
    });
    let conflicts = merge
        .parts
        .iter()
        .fold(0_usize, |sum, part| sum.saturating_add(part.conflicts.len()));
    let mut lines = vec![pick(
        code,
        || format!("{added} items will be added."),
        || format!("Sẽ thêm {added} mục."),
    )];
    if conflicts > 0 {
        lines.push(pick(
            code,
            || format!("{conflicts} items exist here and stay as they are."),
            || format!("{conflicts} mục đã có ở đây và được giữ nguyên."),
        ));
    }
    for part in merge.parts.iter().filter(|part| part.failed.is_some()) {
        lines.push(part_line(code, part));
    }
    lines.join("\n")
}

pub fn change_hint(code: &str) -> String {
    fixed(
        code,
        "If the photos are in another folder here, give the folder as it was in the backup and the folder here. \
         Otherwise leave both empty.",
        "Nếu ảnh ở thư mục khác trên máy này, hãy ghi thư mục như trong bản sao lưu và chọn thư mục ở đây. \
         Nếu không thì để trống cả hai.",
    )
}

pub fn change_from(code: &str) -> String {
    fixed(code, "Folder in the backup", "Thư mục trong bản sao lưu")
}

pub fn change_to(code: &str) -> String {
    fixed(code, "Folder here", "Thư mục trên máy này")
}

pub fn change_needs_both(code: &str) -> String {
    fixed(
        code,
        "Fill in both folders, or neither.",
        "Hãy điền cả hai thư mục, hoặc để trống cả hai.",
    )
}

pub fn confirm_change(code: &str, from: &str, to: &str, merge: &MergeReport) -> String {
    let outcome = plan_outcome(code, merge);
    pick(
        code,
        || format!("{from} is read as {to}.\n{outcome}\n\nAdd the data?"),
        || format!("{from} được hiểu là {to}.\n{outcome}\n\nThêm dữ liệu?"),
    )
}

fn failure(code: &str, failure: &PartFailure) -> String {
    match failure {
        PartFailure::Busy => fixed(code, "in use by another window", "cửa sổ khác đang dùng"),
        PartFailure::Damaged => fixed(code, "the file here is damaged", "tệp ở đây bị hỏng"),
        PartFailure::Newer => fixed(
            code,
            "the file here is from a newer version",
            "tệp ở đây là của phiên bản mới hơn",
        ),
        PartFailure::TooLarge => fixed(code, "it would get too large", "tệp sẽ quá lớn"),
        PartFailure::Io(detail) => detail.clone(),
    }
}

fn part_line(code: &str, part: &PartReport) -> String {
    let name = part_name(code, part.part);
    if let Some(why) = &part.failed {
        let why = failure(code, why);
        return pick(
            code,
            || format!("{name}: nothing changed ({why})"),
            || format!("{name}: không thay đổi ({why})"),
        );
    }
    let (added, versions, kept) = (part.added, part.versions, part.conflicts.len());
    let mut line = pick(
        code,
        || format!("{name}: {added} added, {kept} kept as here"),
        || format!("{name}: thêm {added}, giữ nguyên {kept}"),
    );
    if versions > 0 {
        line.push_str(&pick(
            code,
            || format!(", {versions} versions added"),
            || format!(", thêm {versions} phiên bản"),
        ));
    }
    if !part.skipped.is_empty() {
        let count = part.skipped.len();
        let mut names = part.skipped.iter().take(LISTED).cloned().collect::<Vec<_>>().join(", ");
        if count > LISTED {
            names.push_str(", …");
        }
        line.push_str(&pick(
            code,
            || format!(", {count} not added: {names}"),
            || format!(", {count} không thêm được: {names}"),
        ));
    }
    line
}

/// `not_done`: the stores a cancel left out.
pub fn merge_report(code: &str, merge: &MergeReport, not_done: &[Part]) -> String {
    let mut lines: Vec<String> = merge.parts.iter().map(|part| part_line(code, part)).collect();
    if merge.missing_files > 0 {
        let count = merge.missing_files;
        lines.push(pick(
            code,
            || format!("Files that added edits name and that are nowhere: {count}"),
            || format!("Tệp mà chỉnh sửa mới thêm cần nhưng không có ở đâu: {count}"),
        ));
    }
    if !not_done.is_empty() {
        let names = part_list(code, not_done);
        lines.push(pick(
            code,
            || format!("Stopped. Not done: {names}"),
            || format!("Đã dừng. Chưa làm: {names}"),
        ));
    }
    lines.join("\n")
}

pub fn summary_back_up(code: &str) -> String {
    fixed(code, "App data backed up.", "Đã sao lưu dữ liệu app.")
}

pub fn summary_add(code: &str) -> String {
    fixed(code, "Data from the backup added.", "Đã thêm dữ liệu từ bản sao lưu.")
}

pub fn error(code: &str, error: &BackupError) -> String {
    match error {
        BackupError::NotABackup => fixed(
            code,
            "The folder is not a finished backup.",
            "Thư mục này không phải là bản sao lưu hoàn chỉnh.",
        ),
        BackupError::Newer => fixed(
            code,
            "The backup is from a newer version of the app.",
            "Bản sao lưu được tạo bởi phiên bản app mới hơn.",
        ),
        BackupError::Damaged(name) => pick(
            code,
            || format!("The backup is damaged: {name}"),
            || format!("Bản sao lưu bị hỏng: {name}"),
        ),
        BackupError::Store(part, detail) => {
            let name = part_name(code, *part);
            pick(
                code,
                || format!("{name} could not be read: {detail}"),
                || format!("Không đọc được {name}: {detail}"),
            )
        }
        BackupError::Io(detail) => pick(
            code,
            || format!("The backup failed: {detail}"),
            || format!("Sao lưu gặp lỗi: {detail}"),
        ),
        BackupError::Canceled => canceled_back_up(code),
    }
}
