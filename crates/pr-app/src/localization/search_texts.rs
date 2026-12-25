//! Rust-only, no C# counterpart: the texts of saved filters and their rule editor, in English and Vietnamese.

use pr_core::library::meta::{CaptureDay, FlagValue};
use pr_core::library::query::{CapturedRule, IsoRule, MatchMode, PhotoKind, RatingRule, Rule};

use crate::viewmodels::main::RuleField;

/// One sentence or label.
#[derive(Debug, Clone, Copy)]
pub enum SearchText<'a> {
    PanelTitle,
    SaveCurrent,
    NewFilter,
    NewDraft,
    Editing { name: &'a str },
    AddRule,
    Save,
    Cancel,
    Rename,
    Edit,
    Delete,
    SaveTitle,
    RenameTitle,
    NameLabel,
    DeleteTitle,
    DeleteQuestion { name: &'a str },
    ReplaceTitle,
    ReplaceQuestion { name: &'a str },
    NoMatch,
    Unreadable,
    Newer,
    OtherFolders,
    MissingCollection,
    NoRules,
    BadName,
    BadValue,
    NameTaken,
    Gone,
    HeldByNewer,
    Full,
    NotSaved { detail: &'a str },
}

fn pick(language_code: &str, english: &str, vietnamese: &str) -> String {
    let primary = language_code.trim().split(['-', '_']).next().unwrap_or("");
    if primary.eq_ignore_ascii_case("vi") {
        vietnamese.to_owned()
    } else {
        english.to_owned()
    }
}

pub fn text(code: &str, sentence: SearchText<'_>) -> String {
    use SearchText as T;
    match sentence {
        T::PanelTitle => pick(code, "Saved filters", "Bộ lọc đã lưu"),
        T::SaveCurrent => pick(code, "Save current filter…", "Lưu bộ lọc hiện tại…"),
        T::NewFilter => pick(code, "New filter…", "Bộ lọc mới…"),
        T::NewDraft => pick(code, "New filter", "Bộ lọc mới"),
        T::Editing { name } => pick(code, &format!("Editing: {name}"), &format!("Đang sửa: {name}")),
        T::AddRule => pick(code, "Add condition", "Thêm điều kiện"),
        T::Save => pick(code, "Save", "Lưu"),
        T::Cancel => pick(code, "Cancel", "Huỷ"),
        T::Rename => pick(code, "Rename", "Đổi tên"),
        T::Edit => pick(code, "Edit conditions", "Sửa điều kiện"),
        T::Delete => pick(code, "Delete", "Xoá"),
        T::SaveTitle => pick(code, "Save filter", "Lưu bộ lọc"),
        T::RenameTitle => pick(code, "Rename filter", "Đổi tên bộ lọc"),
        T::NameLabel => pick(code, "Filter name", "Tên bộ lọc"),
        T::DeleteTitle => pick(code, "Delete saved filter", "Xoá bộ lọc đã lưu"),
        T::DeleteQuestion { name } => pick(
            code,
            &format!("Delete the saved filter \"{name}\"? No photo is deleted."),
            &format!("Xoá bộ lọc đã lưu \"{name}\"? Không ảnh nào bị xoá."),
        ),
        T::ReplaceTitle => pick(code, "Replace saved filter", "Thay bộ lọc đã lưu"),
        T::ReplaceQuestion { name } => pick(
            code,
            &format!("A saved filter \"{name}\" exists. Replace it?"),
            &format!("Đã có bộ lọc \"{name}\". Thay nó?"),
        ),
        T::NoMatch => pick(
            code,
            "No photo matches this filter; the view is unchanged.",
            "Không ảnh nào khớp bộ lọc này; danh sách ảnh được giữ nguyên.",
        ),
        T::Unreadable => pick(
            code,
            "The saved filters cannot be read",
            "Không đọc được các bộ lọc đã lưu",
        ),
        T::Newer => pick(
            code,
            "Made by a newer version of the app, so it is not run",
            "Do phiên bản mới hơn tạo nên không chạy",
        ),
        T::OtherFolders => pick(
            code,
            "Uses a part this version cannot run here",
            "Có phần mà phiên bản này chưa chạy được ở đây",
        ),
        T::MissingCollection => pick(
            code,
            "A collection it uses no longer exists; that condition matches nothing",
            "Một bộ sưu tập được dùng không còn nữa; điều kiện đó không khớp ảnh nào",
        ),
        T::NoRules => pick(code, "Add a condition first.", "Hãy thêm một điều kiện."),
        T::BadName => pick(
            code,
            "A name has 1 to 100 characters.",
            "Tên phải dài từ 1 đến 100 ký tự.",
        ),
        T::BadValue => pick(
            code,
            "That value cannot be used. Nothing was saved.",
            "Giá trị không dùng được. Chưa lưu gì.",
        ),
        T::NameTaken => pick(code, "Another filter has that name.", "Đã có bộ lọc khác mang tên đó."),
        T::Gone => pick(code, "That saved filter no longer exists.", "Bộ lọc đó không còn nữa."),
        T::HeldByNewer => pick(
            code,
            "That name belongs to a filter of a newer version.",
            "Tên đó thuộc về bộ lọc của phiên bản mới hơn.",
        ),
        T::Full => pick(
            code,
            "There are too many saved filters. Delete one first.",
            "Đã đủ số bộ lọc. Hãy xoá bớt.",
        ),
        T::NotSaved { detail } => pick(
            code,
            &format!("Saved filters were not changed: {detail}"),
            &format!("Chưa ghi được bộ lọc: {detail}"),
        ),
    }
}

pub fn match_mode(code: &str, mode: MatchMode) -> String {
    match mode {
        MatchMode::All => pick(code, "Match: all conditions", "Khớp: mọi điều kiện"),
        MatchMode::Any => pick(code, "Match: any condition", "Khớp: một trong các điều kiện"),
    }
}

pub fn field(code: &str, field: RuleField) -> String {
    match field {
        RuleField::Rating => pick(code, "Stars", "Số sao"),
        RuleField::Flag => pick(code, "Flag", "Cờ"),
        RuleField::Label => pick(code, "Colour label", "Nhãn màu"),
        RuleField::Keyword => pick(code, "Keyword", "Từ khoá"),
        RuleField::Camera => pick(code, "Camera", "Máy ảnh"),
        RuleField::Lens => pick(code, "Lens", "Ống kính"),
        RuleField::Iso => pick(code, "ISO", "ISO"),
        RuleField::Captured => pick(code, "Capture date", "Ngày chụp"),
        RuleField::MissingExif => pick(code, "No EXIF", "Không có EXIF"),
        RuleField::Name => pick(code, "File name", "Tên tệp"),
        RuleField::Folder => pick(code, "Folder", "Thư mục"),
        RuleField::Kind => pick(code, "File kind", "Loại tệp"),
        RuleField::Collection => pick(code, "Collection", "Bộ sưu tập"),
    }
}

/// The operator of a rule.
pub fn operator(code: &str, rule: &Rule) -> String {
    let at_least = || pick(code, "at least", "từ");
    let at_most = || pick(code, "at most", "tối đa");
    let one_of = || pick(code, "is one of", "là một trong");
    let between = || pick(code, "between", "trong khoảng");
    match rule {
        Rule::Rating(RatingRule::AtLeast(_)) | Rule::Iso(IsoRule::AtLeast(_)) => at_least(),
        Rule::Rating(RatingRule::AtMost(_)) | Rule::Iso(IsoRule::AtMost(_)) => at_most(),
        Rule::Rating(RatingRule::Equals(_)) => pick(code, "exactly", "đúng"),
        Rule::Rating(RatingRule::In(_))
        | Rule::Iso(IsoRule::In(_))
        | Rule::Captured(CapturedRule::Days(_))
        | Rule::Flag(_)
        | Rule::Label(_)
        | Rule::Keyword(_)
        | Rule::Camera(_)
        | Rule::Lens(_) => one_of(),
        Rule::Iso(IsoRule::Between(..)) | Rule::Captured(CapturedRule::Between(..)) => between(),
        Rule::Captured(CapturedRule::LastDays(_)) => pick(code, "last days", "số ngày gần đây"),
        Rule::NameContains(_) => pick(code, "contains", "chứa"),
        Rule::FolderUnder(_) => pick(code, "inside", "nằm trong"),
        Rule::Kind(_) | Rule::Edited(_) | Rule::Collection(_) => pick(code, "is", "là"),
        Rule::MissingExif => pick(code, "yes", "đúng"),
    }
}

fn day(day: CaptureDay) -> String {
    let (year, month, day) = day.date();
    format!("{year:04}-{month:02}-{day:02}")
}

fn join(parts: impl Iterator<Item = String>) -> String {
    parts.collect::<Vec<_>>().join(", ")
}

/// The value of a rule as it is typed; empty for the rules that are picked, and for "without one".
pub fn typed_value(rule: &Rule) -> String {
    match rule {
        Rule::Rating(RatingRule::AtLeast(stars) | RatingRule::AtMost(stars) | RatingRule::Equals(stars)) => {
            stars.value().to_string()
        }
        Rule::Rating(RatingRule::In(stars)) => join(stars.iter().map(|stars| stars.value().to_string())),
        Rule::Label(values) | Rule::Keyword(values) => join(values.iter().flatten().cloned()),
        Rule::Camera(values) | Rule::Lens(values) => join(values.iter().cloned()),
        Rule::Iso(IsoRule::AtLeast(iso) | IsoRule::AtMost(iso)) => iso.to_string(),
        Rule::Iso(IsoRule::Between(low, high)) => format!("{low}, {high}"),
        Rule::Iso(IsoRule::In(isos)) => join(isos.iter().map(ToString::to_string)),
        Rule::Captured(CapturedRule::Between(first, last)) => format!("{}, {}", day(*first), day(*last)),
        Rule::Captured(CapturedRule::Days(days)) => join(days.iter().map(|at| day(*at))),
        Rule::Captured(CapturedRule::LastDays(days)) => days.get().to_string(),
        Rule::NameContains(text) | Rule::FolderUnder(text) | Rule::Collection(text) => text.clone(),
        Rule::Flag(_) | Rule::Kind(_) | Rule::Edited(_) | Rule::MissingExif => String::new(),
    }
}

/// The value of a rule as the editor shows it.
pub fn value(code: &str, rule: &Rule) -> String {
    match rule {
        Rule::Flag(flags) => join(flags.iter().map(|flag| match flag {
            FlagValue::Pick => pick(code, "Picked", "Chọn"),
            FlagValue::Reject => pick(code, "Rejected", "Loại"),
            FlagValue::Unflagged => pick(code, "Unflagged", "Bỏ cờ"),
            FlagValue::Unknown => pick(code, "Never flagged", "Chưa gắn cờ"),
        })),
        Rule::Kind(PhotoKind::Jpeg) => "JPEG".to_owned(),
        Rule::Kind(PhotoKind::Raw) => "RAW".to_owned(),
        Rule::Kind(PhotoKind::Other) => pick(code, "Other", "Khác"),
        Rule::Edited(true) => pick(code, "edited", "đã sửa"),
        Rule::Edited(false) => pick(code, "not edited", "chưa sửa"),
        Rule::MissingExif => String::new(),
        Rule::Label(values) | Rule::Keyword(values) => join(
            values
                .iter()
                .map(|value| value.clone().unwrap_or_else(|| pick(code, "(none)", "(không có)"))),
        ),
        _ => typed_value(rule),
    }
}

/// What the box that asks for the value of `rule` says.
pub fn value_prompt(code: &str, rule: &Rule) -> String {
    match rule {
        Rule::Rating(_) => pick(
            code,
            "Stars 0 to 5, commas between several",
            "Số sao 0 đến 5, nhiều số cách nhau bằng dấu phẩy",
        ),
        Rule::Label(_) | Rule::Keyword(_) => pick(
            code,
            "Names with commas between them; leave empty for photos without one",
            "Các tên cách nhau bằng dấu phẩy; để trống để tìm ảnh không có",
        ),
        Rule::Iso(IsoRule::Between(..)) => pick(code, "Lowest, highest", "Thấp nhất, cao nhất"),
        Rule::Captured(CapturedRule::Between(..)) => pick(
            code,
            "First day, last day (yyyy-mm-dd)",
            "Ngày đầu, ngày cuối (yyyy-mm-dd)",
        ),
        Rule::Captured(CapturedRule::Days(_)) => pick(
            code,
            "Days (yyyy-mm-dd), commas between them",
            "Các ngày (yyyy-mm-dd), cách nhau bằng dấu phẩy",
        ),
        Rule::Captured(CapturedRule::LastDays(_)) => pick(code, "Number of days, 1 to 3650", "Số ngày, từ 1 đến 3650"),
        _ => pick(
            code,
            "Value; commas between several",
            "Giá trị; nhiều giá trị cách nhau bằng dấu phẩy",
        ),
    }
}
