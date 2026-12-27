//! Rust-only, no C# counterpart: the texts of the "Assistant access (MCP)" panel and of its questions, in English and
//! Vietnamese.

use super::pick;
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
            "Let the connected app change ratings, flags, labels, keywords and collections in these folders?\n\nPhotos are never changed, moved or deleted. Changes go to .xmp files beside RAW photos. Ctrl+Z does not undo them.",
            "Cho ứng dụng được kết nối đổi sao, cờ, nhãn, từ khoá và bộ sưu tập trong các thư mục này?\n\nẢnh không bao giờ bị sửa, chuyển hay xoá. Thay đổi được ghi vào tệp .xmp cạnh ảnh RAW. Ctrl+Z không hoàn tác được.",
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

pub fn not_saved(code: &str, detail: &str) -> String {
    pick(
        code,
        format!("The setting was not saved: {detail}"),
        format!("Chưa lưu được cài đặt: {detail}"),
    )
}
