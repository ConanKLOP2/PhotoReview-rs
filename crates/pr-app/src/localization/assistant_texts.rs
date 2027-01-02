//! Rust-only, no C# counterpart: the texts of the "Assistant access (MCP)" panel and of its questions, in English and
//! Vietnamese.

use super::pick;
use crate::menus::collections::{display_name, is_quick};
use crate::viewmodels::main::{LogDetail, LogField, LogFieldLine, LogPlace, LogSummary, LogTally, LogValue};
use pr_core::metadata::{Flag, Label, TextField};
use pr_core::settings::mcp_settings::FolderRefusal;

/// One text without a value in it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AssistantText {
    /// The panel title, also the title of its questions.
    Section,
    IntroOff,
    IntroOn,
    TurnOn,
    TurnOff,
    Pictures,
    Writes,
    /// Titles and captions may be read, and with changes written.
    Texts,
    /// Changes are allowed while the ratings of the app are off.
    RatingsOff,
    AddFolder,
    Remove,
    NoFolder,
    CopyClaudeCode,
    CopyClaudeDesktop,
    Copied,
    NotCopied,
    AlsoPictures,
    AlsoWrites,
    AlsoTexts,
    PicturesQuestion,
    WritesQuestion,
    TextsQuestion,
    Outdated,
    Damaged,
    MissingExe,
    ChangesHeading,
    Undo,
    Undone,
    ResultUnknown,
    EntryUnreadable,
    ClearList,
    ClearQuestion,
    UndoTitle,
    UndoFirst,
    UndoUnknown,
    ListChanged,
    ListUnreadable,
    NotCleared,
}

pub fn text(code: &str, text: AssistantText) -> String {
    let (english, vietnamese) = match text {
        AssistantText::Section => ("Assistant access (MCP)", "Trợ lý truy cập (MCP)"),
        AssistantText::IntroOff => (
            "Off. AI apps on this PC cannot see anything through PhotoReview.",
            "Đang tắt. Ứng dụng AI trên máy này không xem được gì qua PhotoReview.",
        ),
        AssistantText::IntroOn => (
            "On. A connected AI app sees the folders below.",
            "Đang bật. Ứng dụng AI được kết nối xem được các thư mục dưới đây.",
        ),
        AssistantText::TurnOn => ("Turn on…", "Bật…"),
        AssistantText::TurnOff => ("Turn off", "Tắt"),
        AssistantText::Pictures => ("Give pictures and descriptions", "Cho xem ảnh và mô tả đã lưu"),
        AssistantText::Writes => ("Allow rating and keyword changes", "Cho đổi sao và từ khoá"),
        AssistantText::Texts => ("Titles and captions too", "Cả tiêu đề và chú thích"),
        AssistantText::RatingsOff => (
            "Ratings are off, so ratings, flags, labels and keywords cannot be changed yet.",
            "Xếp hạng đang tắt nên chưa đổi được sao, cờ, nhãn màu và từ khoá.",
        ),
        AssistantText::AddFolder => ("Add folder…", "Thêm thư mục…"),
        AssistantText::Remove => ("Remove", "Bỏ"),
        AssistantText::NoFolder => (
            "No folder chosen: nothing is visible.",
            "Chưa chọn thư mục: không có gì được xem.",
        ),
        AssistantText::CopyClaudeCode => ("Copy command for Claude Code", "Chép lệnh cho Claude Code"),
        AssistantText::CopyClaudeDesktop => ("Copy settings for Claude Desktop", "Chép cấu hình cho Claude Desktop"),
        AssistantText::Copied => ("Copied.", "Đã chép."),
        AssistantText::NotCopied => ("Could not copy.", "Không chép được."),
        AssistantText::AlsoPictures => (
            "Also allowed: reduced pictures and stored AI descriptions.",
            "Đang cho phép thêm: ảnh thu nhỏ và mô tả AI đã lưu.",
        ),
        AssistantText::AlsoWrites => ("Also allowed: changes.", "Đang cho phép thêm: thay đổi."),
        AssistantText::AlsoTexts => (
            "Also allowed: titles and captions.",
            "Đang cho phép thêm: tiêu đề và chú thích.",
        ),
        AssistantText::PicturesQuestion => (
            "Also give reduced pictures (up to 1024 px, with your saved edits) and the stored AI descriptions of the photos in these folders?\n\nEverything visible in the pictures, faces and documents included, and what the descriptions say about them may be sent to the provider of the connected app. Pictures use the most tokens.",
            "Cho xem cả ảnh thu nhỏ (tối đa 1024 px, đã áp dụng chỉnh sửa đã lưu) và mô tả AI đã lưu của ảnh trong các thư mục này?\n\nMọi thứ nhìn thấy trong ảnh, kể cả khuôn mặt và giấy tờ, cũng như nội dung mô tả về chúng, có thể được gửi tới nhà cung cấp của ứng dụng được kết nối. Ảnh tốn nhiều token nhất.",
        ),
        AssistantText::WritesQuestion => (
            "Let the connected app change ratings, flags, labels, keywords and collections in these folders?\n\nPhotos are never changed, moved or deleted. Changes go to .xmp files beside RAW photos. You can undo them in PhotoReview (workspace layout, panel Assistant access); Ctrl+Z does not.",
            "Cho ứng dụng được kết nối đổi sao, cờ, nhãn, từ khoá và bộ sưu tập trong các thư mục này?\n\nẢnh không bao giờ bị sửa, chuyển hay xóa. Thay đổi được ghi vào tệp .xmp cạnh ảnh RAW. Bạn hoàn tác được trong PhotoReview (bố cục workspace, bảng Trợ lý truy cập); Ctrl+Z thì không.",
        ),
        AssistantText::TextsQuestion => (
            "Let the connected app read the titles and captions of photos in these folders? They can hold names and places and may be sent to its provider. With changes allowed it can also write them.",
            "Cho ứng dụng được kết nối đọc tiêu đề và chú thích của ảnh trong các thư mục này? Chúng có thể chứa tên người, địa điểm và có thể được gửi tới nhà cung cấp của ứng dụng. Nếu đã cho phép thay đổi, ứng dụng cũng ghi được chúng.",
        ),
        AssistantText::Outdated => (
            "Settings changed elsewhere. Nothing was saved; try again.",
            "Cài đặt đã đổi ở nơi khác. Chưa lưu; hãy thử lại.",
        ),
        AssistantText::Damaged => (
            "mcp-settings.json cannot be read, so access is off. PhotoReview does not overwrite it.",
            "Không đọc được mcp-settings.json nên quyền truy cập đang tắt. PhotoReview không ghi đè tệp này.",
        ),
        AssistantText::ChangesHeading => ("Changes by the assistant", "Thay đổi của trợ lý"),
        AssistantText::Undo => ("Undo…", "Hoàn tác…"),
        AssistantText::Undone => ("Undone", "Đã hoàn tác"),
        AssistantText::ResultUnknown => (
            "Result unknown: check these photos.",
            "Không rõ kết quả: hãy kiểm tra các ảnh này.",
        ),
        AssistantText::EntryUnreadable => ("One entry cannot be read.", "Một mục không đọc được."),
        AssistantText::ClearList => ("Clear list…", "Xóa danh sách…"),
        AssistantText::ClearQuestion => (
            "Remove the ended entries from this list? Photos and collections stay as they are, and the removed changes can no longer be undone. Entries that protect the Undo of an unfinished one stay.",
            "Xóa các mục đã kết thúc khỏi danh sách? Ảnh và bộ sưu tập giữ nguyên, và các thay đổi bị xóa không hoàn tác được nữa. Mục cần giữ để hoàn tác đúng một mục chưa kết thúc vẫn còn.",
        ),
        AssistantText::UndoTitle => ("Undo the assistant's change", "Hoàn tác thay đổi của trợ lý"),
        AssistantText::UndoFirst => ("Undo the newer change first.", "Hãy hoàn tác thay đổi mới hơn trước."),
        AssistantText::UndoUnknown => (
            "A newer call of the assistant may have changed these photos without recording it, so this change cannot be taken back.",
            "Một lần gọi mới hơn của trợ lý có thể đã sửa các ảnh này mà không ghi lại, nên không hoàn tác được thay đổi này.",
        ),
        AssistantText::ListChanged => (
            "The list changed. Nothing was taken back; try again.",
            "Danh sách đã đổi. Chưa hoàn tác gì; hãy thử lại.",
        ),
        AssistantText::ListUnreadable => (
            "The list of changes cannot be read now.",
            "Hiện không đọc được danh sách thay đổi.",
        ),
        AssistantText::NotCleared => ("The list could not be cleared.", "Không xóa được danh sách."),
        AssistantText::MissingExe => (
            "PhotoReviewMcp.exe is missing beside the app.",
            "Thiếu PhotoReviewMcp.exe cạnh ứng dụng.",
        ),
    };
    pick(code, english, vietnamese).to_owned()
}

/// The question before access is switched on; `folders` is one folder per line, or [`AssistantText::NoFolder`].
pub fn turn_on_question(code: &str, folders: &str) -> String {
    pick(
        code,
        format!(
            "Let AI apps on this PC (for example Claude) see these folders?\n\n{folders}\n\nA connected app receives file names, paths, ratings, keywords, collections and camera data. It may send them to its provider (for Claude: Anthropic) and keep copies on this PC. It uses your own plan or API tokens in that app."
        ),
        format!(
            "Cho ứng dụng AI trên máy này (ví dụ Claude) xem các thư mục này?\n\n{folders}\n\nỨng dụng được kết nối nhận tên tệp, đường dẫn, sao, từ khoá, bộ sưu tập và thông tin máy ảnh. Nó có thể gửi chúng tới nhà cung cấp của nó (với Claude: Anthropic) và giữ bản sao trên máy này. Việc này dùng gói hoặc token API của bạn trong ứng dụng đó."
        ),
    )
}

pub fn folder_question(code: &str, folder: &str) -> String {
    pick(
        code,
        format!("Make this folder and its subfolders visible to connected AI apps?\n\n{folder}"),
        format!("Cho ứng dụng AI được kết nối xem thư mục này và các thư mục con?\n\n{folder}"),
    )
}

pub fn refusal(code: &str, refusal: FolderRefusal) -> String {
    let (english, vietnamese) = match refusal {
        FolderRefusal::WholeDrive => (
            "Choose a folder, not a whole drive.",
            "Hãy chọn một thư mục, không phải cả ổ đĩa.",
        ),
        FolderRefusal::NotAbsoluteDrivePath => (
            "Network paths are not supported. Use a drive letter.",
            "Không hỗ trợ đường dẫn mạng. Hãy dùng ký tự ổ đĩa.",
        ),
        FolderRefusal::AlreadyThere => ("The folder is already in the list.", "Thư mục đã có trong danh sách."),
        FolderRefusal::TooMany => ("At most 32 folders.", "Tối đa 32 thư mục."),
    };
    pick(code, english, vietnamese).to_owned()
}

/// The entry of the Tools menu.
pub fn off_entry(code: &str) -> String {
    pick(
        code,
        "Turn off assistant access (MCP)".to_owned(),
        "Tắt quyền truy cập của trợ lý (MCP)".to_owned(),
    )
}

pub fn now_off(code: &str) -> String {
    pick(
        code,
        "Assistant access is off.".to_owned(),
        "Đã tắt quyền truy cập của trợ lý.".to_owned(),
    )
}

pub fn not_saved(code: &str, detail: &str) -> String {
    pick(
        code,
        format!("The setting was not saved: {detail}"),
        format!("Chưa lưu được cài đặt: {detail}"),
    )
}

fn photos(code: &str, count: usize) -> String {
    let english = if count == 1 { "photo" } else { "photos" };
    pick(code, format!("{count} {english}"), format!("{count} ảnh"))
}

/// Where a change was made: a folder, or the name of a collection.
pub fn place(code: &str, place: &LogPlace) -> String {
    match place {
        LogPlace::Folder(folder) => folder.clone(),
        LogPlace::SeveralFolders => pick(code, "several folders", "nhiều thư mục").to_owned(),
        LogPlace::Collection(name) if is_quick(name) => display_name(name, code),
        LogPlace::Collection(name) => pick(code, format!("Collection {name}"), format!("Bộ sưu tập {name}")),
    }
}

fn field_name(code: &str, field: LogField) -> &'static str {
    let (english, vietnamese) = match field {
        LogField::Rating => ("rating", "sao"),
        LogField::Flag => ("flag", "cờ"),
        LogField::Label => ("label", "nhãn"),
        LogField::Keywords => ("keywords", "từ khoá"),
        LogField::Text(TextField::Title) => ("title", "tiêu đề"),
        LogField::Text(TextField::Caption) => ("caption", "chú thích"),
        LogField::Text(TextField::Creator) => ("creator", "tác giả"),
        LogField::Text(TextField::Copyright) => ("copyright", "bản quyền"),
        LogField::Text(TextField::UsageTerms) => ("usage terms", "điều khoản dùng"),
        LogField::Text(TextField::City) => ("city", "thành phố"),
        LogField::Text(TextField::Country) => ("country", "quốc gia"),
    };
    pick(code, english, vietnamese)
}

fn value(code: &str, value: &LogValue) -> String {
    let none = || pick(code, "none", "không").to_owned();
    match value {
        LogValue::Unknown => "?".to_owned(),
        LogValue::Rating(stars) => stars.to_string(),
        LogValue::Flag(Flag::Picked) => pick(code, "pick", "chọn").to_owned(),
        LogValue::Flag(Flag::Rejected) => pick(code, "reject", "loại").to_owned(),
        LogValue::Flag(Flag::Unflagged) | LogValue::Label(None) => none(),
        LogValue::Label(Some(label)) => match label {
            Label::Red => pick(code, "red", "đỏ").to_owned(),
            Label::Yellow => pick(code, "yellow", "vàng").to_owned(),
            Label::Green => pick(code, "green", "xanh lá").to_owned(),
            Label::Blue => pick(code, "blue", "xanh dương").to_owned(),
            Label::Custom(text) => text.clone(),
        },
        LogValue::Words { add, remove, more } => {
            let mut words: Vec<String> = add
                .iter()
                .map(|word| format!("+{word}"))
                .chain(remove.iter().map(|word| format!("\u{2212}{word}")))
                .collect();
            if *more > 0 {
                words.push(pick(code, format!("+{more} more"), format!("và {more} từ nữa")));
            }
            words.join(", ")
        }
        LogValue::Text(text) if text.is_empty() => pick(code, "(empty)", "(trống)").to_owned(),
        LogValue::Text(text) => text.clone(),
    }
}

/// `rating: 0 → 5`.
fn field_line(code: &str, line: &LogFieldLine) -> String {
    let name = field_name(code, line.field);
    let Some(values) = &line.values else {
        let several = pick(code, "several values", "nhiều giá trị");
        return format!("{name}: {several}");
    };
    let new = value(code, &values.new);
    match &values.old {
        Some(old) => format!("{name}: {} \u{2192} {new}", value(code, old)),
        None => format!("{name}: {new}"),
    }
}

/// How many photos or members and what changed.
pub fn change_detail(code: &str, detail: &LogDetail) -> String {
    match detail {
        LogDetail::Photos { count, fields } => {
            let lines: Vec<String> = fields.iter().map(|line| field_line(code, line)).collect();
            let count = photos(code, *count);
            if lines.is_empty() {
                count
            } else {
                format!("{count} \u{b7} {}", lines.join("; "))
            }
        }
        LogDetail::Members { added, removed } => format!("+{added} / \u{2212}{removed}"),
    }
}

/// The question before an Undo.
pub fn undo_question(code: &str, summary: &LogSummary) -> String {
    let place = place(code, &summary.place);
    let detail = change_detail(code, &summary.detail);
    pick(
        code,
        format!("Take back this change?\n\n{place}\n{detail}\n\nValues changed since then are left as they are."),
        format!("Hoàn tác thay đổi này?\n\n{place}\n{detail}\n\nGiá trị đã sửa sau đó được giữ nguyên."),
    )
}

/// The status line after an Undo.
pub fn undo_result(code: &str, tally: &LogTally) -> String {
    let LogTally {
        done,
        kept,
        failed,
        missing,
        gone,
    } = *tally;
    if gone {
        return pick(
            code,
            "Skipped: the collection is gone or was renamed.",
            "Bỏ qua: bộ sưu tập không còn hoặc đã đổi tên.",
        )
        .to_owned();
    }
    let mut text = pick(
        code,
        format!("Taken back {done}, left as they are {kept}, failed {failed}."),
        format!("Đã hoàn tác {done}, giữ nguyên {kept}, lỗi {failed}."),
    );
    if missing > 0 {
        text.push(' ');
        text.push_str(&pick(
            code,
            format!("Not found {missing}."),
            format!("Không tìm thấy {missing}."),
        ));
    }
    text
}
