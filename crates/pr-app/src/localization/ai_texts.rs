//! Rust-only, no C# counterpart: the texts of the local AI tools, in English and Vietnamese.

use pr_core::ai::models::ModelError;
use pr_core::edit::local::PictureOrigin;

use crate::coordinators::ai::{AiError, AiFailure, AiRefusal, AiStage, AiUnavailable};

/// A text without a value in it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AiText {
    SelectSubject,
    SelectSky,
    SubjectWait,
    SkyWait,
    OfferTitle,
    NoAddress,
    Download,
    InstallFromFile,
    Cancel,
    MakeAgain,
    /// A picture mask is corrected with other masks.
    CorrectHint,
    /// The picture mask was made from another frame.
    Stale,
    NothingSubject,
    NothingSky,
    Unreadable,
    Developing,
    NotStored,
    ModelsPanel,
    Remove,
    RemoveTitle,
    PickTitle,
    ExportWaits,
    RemoveTool,
    RemoveHint,
    RemoveWait,
    ClearPaint,
    RemoveSoft,
    RemoveUseSpot,
    RemoveTooLarge,
    RemoveTooMany,
    RemoveTooManyAreas,
    NothingPainted,
    NotFullSize,
    RemoveNotStored,
    RemoveStale,
}

impl AiText {
    pub const ALL: [Self; 35] = [
        Self::SelectSubject,
        Self::SelectSky,
        Self::SubjectWait,
        Self::SkyWait,
        Self::OfferTitle,
        Self::NoAddress,
        Self::Download,
        Self::InstallFromFile,
        Self::Cancel,
        Self::MakeAgain,
        Self::CorrectHint,
        Self::Stale,
        Self::NothingSubject,
        Self::NothingSky,
        Self::Unreadable,
        Self::Developing,
        Self::NotStored,
        Self::ModelsPanel,
        Self::Remove,
        Self::RemoveTitle,
        Self::PickTitle,
        Self::ExportWaits,
        Self::RemoveTool,
        Self::RemoveHint,
        Self::RemoveWait,
        Self::ClearPaint,
        Self::RemoveSoft,
        Self::RemoveUseSpot,
        Self::RemoveTooLarge,
        Self::RemoveTooMany,
        Self::RemoveTooManyAreas,
        Self::NothingPainted,
        Self::NotFullSize,
        Self::RemoveNotStored,
        Self::RemoveStale,
    ];
}

fn is_vietnamese(language_code: &str) -> bool {
    let primary = language_code.trim().split(['-', '_']).next().unwrap_or("");
    primary.eq_ignore_ascii_case("vi")
}

fn pick(language_code: &str, english: &str, vietnamese: &str) -> String {
    if is_vietnamese(language_code) {
        vietnamese.to_owned()
    } else {
        english.to_owned()
    }
}

/// The text for a language code, as [`super::workspace_texts::text_for`].
pub fn text_for(language_code: &str, text: AiText) -> String {
    let (english, vietnamese) = match text {
        AiText::SelectSubject => ("Select subject", "Chọn chủ thể"),
        AiText::SelectSky => ("Select sky", "Chọn bầu trời"),
        AiText::SubjectWait => (
            "About 10 s on a six-core processor",
            "Khoảng 10 giây trên bộ xử lý sáu nhân",
        ),
        AiText::SkyWait => (
            "About 5 s on a six-core processor",
            "Khoảng 5 giây trên bộ xử lý sáu nhân",
        ),
        AiText::OfferTitle => ("This needs a model", "Cần có mô hình"),
        AiText::NoAddress => (
            "There is no download yet: choose the file by hand",
            "Chưa có bản tải về: hãy tự chọn tệp",
        ),
        AiText::Download => ("Download", "Tải xuống"),
        AiText::InstallFromFile => ("Install from file", "Cài từ tệp"),
        AiText::Cancel => ("Cancel", "Huỷ"),
        AiText::MakeAgain => ("Make again", "Tạo lại"),
        AiText::CorrectHint => (
            "No brush works on this mask: add a range or another mask to correct it",
            "Không tô cọ được lên vùng này: thêm dải giá trị hoặc vùng khác để sửa",
        ),
        AiText::Stale => (
            "Made from another frame of the photo: use Make again",
            "Được tạo từ khung hình khác của ảnh: hãy bấm Tạo lại",
        ),
        AiText::NothingSubject => ("No subject found", "Không tìm thấy chủ thể"),
        AiText::NothingSky => ("No sky found", "Không tìm thấy bầu trời"),
        AiText::Unreadable => ("The photo cannot be read", "Không đọc được ảnh"),
        AiText::Developing => ("Wait until the photo is developed", "Hãy đợi ảnh được dựng xong"),
        AiText::NotStored => ("The mask could not be stored", "Không lưu được vùng chỉnh"),
        AiText::ModelsPanel => ("AI models", "Mô hình AI"),
        AiText::Remove => ("Remove", "Xoá"),
        AiText::RemoveTitle => ("Remove the model?", "Xoá mô hình?"),
        AiText::PickTitle => ("Choose the model file", "Chọn tệp mô hình"),
        AiText::ExportWaits => (
            "Wait until the AI job has finished, or cancel it",
            "Hãy đợi việc AI xong, hoặc huỷ nó",
        ),
        AiText::RemoveTool => ("Remove object", "Xoá vật thể"),
        AiText::RemoveHint => (
            "Paint over the object and its shadow: what stays outside is drawn into the hole",
            "Tô lên vật thể và cả bóng của nó: phần nằm ngoài sẽ bị vẽ lan vào chỗ xoá",
        ),
        AiText::RemoveWait => (
            "About 3 to 6 s for each area, up to 26 s more the first time the model is loaded",
            "Khoảng 3 đến 6 giây mỗi vùng, lần đầu nạp mô hình thêm tối đa 26 giây",
        ),
        AiText::ClearPaint => ("Clear painting", "Xoá nét tô"),
        AiText::RemoveSoft => (
            "The area is large and will look soft",
            "Vùng tô lớn nên kết quả sẽ bị mờ",
        ),
        AiText::RemoveUseSpot => (
            "For dust and tiny specks use the spot tool",
            "Với bụi và đốm nhỏ, hãy dùng công cụ xoá vết",
        ),
        AiText::RemoveTooLarge => (
            "The painted area covers more than 40 % of the photo: paint less",
            "Vùng tô chiếm hơn 40 % ảnh: hãy tô ít hơn",
        ),
        AiText::RemoveTooMany => (
            "No more objects can be removed from this photo",
            "Không xoá thêm được vật thể trên ảnh này",
        ),
        AiText::RemoveTooManyAreas => (
            "The painting has too many separate areas",
            "Nét tô có quá nhiều vùng tách rời",
        ),
        AiText::NothingPainted => ("Paint over the object first", "Hãy tô lên vật thể trước"),
        AiText::NotFullSize => (
            "No full-size picture yet. Try again shortly; for a RAW, turn off Save CPU and RAM",
            "Chưa có ảnh cỡ đầy đủ. Thử lại sau giây lát; với RAW, hãy tắt Tiết kiệm CPU và RAM",
        ),
        AiText::RemoveNotStored => ("The removal could not be stored", "Không lưu được kết quả xoá"),
        AiText::RemoveStale => (
            "What lies under this removal has changed: use Make again",
            "Phần nằm dưới chỗ xoá này đã đổi: hãy bấm Tạo lại",
        ),
    };
    pick(language_code, english, vietnamese)
}

/// Sizes in millions of bytes, one decimal.
fn megabytes(bytes: u64) -> String {
    let tenths = bytes.saturating_add(50_000) / 100_000;
    format!("{}.{} MB", tenths / 10, tenths % 10)
}

/// The lines of the consent: name, host when there is an address, size, licence and attribution.
pub fn offer_lines(
    language_code: &str,
    name: &str,
    host: Option<&str>,
    bytes: u64,
    licence: &str,
    attribution: &str,
) -> Vec<String> {
    let line =
        |english: &str, vietnamese: &str, value: &str| format!("{}: {value}", pick(language_code, english, vietnamese));
    let mut lines = vec![line("Model", "Mô hình", name)];
    match host {
        Some(host) => lines.push(line("From", "Từ", host)),
        None => lines.push(text_for(language_code, AiText::NoAddress)),
    }
    lines.push(line("Size", "Dung lượng", &megabytes(bytes)));
    lines.push(line("Licence", "Giấy phép", licence));
    lines.push(line("Credit", "Ghi công", attribution));
    lines
}

/// A row of the models panel.
pub fn model_row(name: &str, bytes: u64) -> String {
    format!("{name}: {}", megabytes(bytes))
}

/// What the question before a removal says.
pub fn remove_question(language_code: &str, name: &str) -> String {
    if is_vietnamese(language_code) {
        format!("Xoá mô hình {name}? Các bản chỉnh đã có vẫn dùng được.")
    } else {
        format!("Remove the model {name}? Existing edits keep working.")
    }
}

/// The name of a picture mask in the list; `number` counts from 1.
pub fn mask_name(language_code: &str, origin: PictureOrigin, number: usize) -> String {
    let kind = match origin {
        PictureOrigin::Subject => pick(language_code, "Subject", "Chủ thể"),
        PictureOrigin::Sky => pick(language_code, "Sky", "Bầu trời"),
    };
    format!("{kind} {number}")
}

/// The name of a removed object in the list; `number` counts from 1.
pub fn removal_name(language_code: &str, number: usize) -> String {
    let name = pick(language_code, "Removed object", "Vật đã xoá");
    format!("{name} {number}")
}

/// What a running job does.
pub fn stage_text(language_code: &str, stage: AiStage) -> String {
    match stage {
        AiStage::Starting => pick(language_code, "Starting…", "Đang khởi động…"),
        AiStage::Working { done, total } if total > 1 => {
            let working = pick(language_code, "Working", "Đang xử lý");
            format!("{working} {done}/{total}")
        }
        AiStage::Working { .. } => pick(language_code, "Working…", "Đang xử lý…"),
        AiStage::Refining => pick(language_code, "Refining…", "Đang tinh chỉnh…"),
        AiStage::Storing => pick(language_code, "Saving…", "Đang lưu…"),
    }
}

/// The progress of a download or a copy.
pub fn fetch_text(language_code: &str, done: u64, total: u64) -> String {
    let verb = pick(language_code, "Getting the model", "Đang lấy mô hình");
    format!("{verb}: {} / {}", megabytes(done), megabytes(total))
}

pub fn refusal_text(language_code: &str, refusal: AiRefusal) -> String {
    let (english, vietnamese) = match refusal {
        AiRefusal::Busy => ("Another AI job runs", "Đang chạy một việc AI khác"),
        AiRefusal::AppBusy => (
            "Wait until the export or the blend has finished",
            "Hãy đợi xuất ảnh hoặc ghép ảnh xong",
        ),
        AiRefusal::Closed => ("The window is closing", "Cửa sổ đang đóng"),
    };
    pick(language_code, english, vietnamese)
}

/// `None` for a canceled job, which says nothing.
pub fn failure_text(language_code: &str, failure: &AiFailure) -> Option<String> {
    let (english, vietnamese) = match failure {
        AiFailure::Unavailable(AiUnavailable::OldWindows) => (
            "AI tools need Windows 10 version 1903 or newer",
            "Công cụ AI cần Windows 10 bản 1903 trở lên",
        ),
        AiFailure::Unavailable(AiUnavailable::FilesMissing) => (
            "Files of the AI tools are missing: install the app again",
            "Thiếu tệp của công cụ AI: hãy cài lại ứng dụng",
        ),
        AiFailure::Unavailable(AiUnavailable::NotInstalled) => ("The model is not installed", "Chưa cài mô hình"),
        AiFailure::NotEnoughMemory { needed, free } => {
            let (needed, free) = (megabytes(*needed), megabytes(*free));
            return Some(if is_vietnamese(language_code) {
                format!("Không đủ bộ nhớ: cần {needed}, còn trống {free}")
            } else {
                format!("Not enough memory: {needed} needed, {free} free")
            });
        }
        AiFailure::Model(AiError::Canceled) => return None,
        AiFailure::Model(AiError::DeviceLost) => ("The graphics device was lost", "Mất thiết bị đồ hoạ"),
        AiFailure::Model(AiError::Crashed) => ("The AI program stopped", "Chương trình AI bị dừng"),
        AiFailure::Model(AiError::TimedOut) => ("The model took too long", "Mô hình chạy quá lâu"),
        AiFailure::Model(AiError::NotFinite) => {
            ("The model gave no usable answer", "Mô hình không cho kết quả dùng được")
        }
        AiFailure::Model(AiError::OutOfMemory) => ("The model ran out of memory", "Mô hình hết bộ nhớ"),
        AiFailure::Model(AiError::ModelDamaged) => (
            "The model file was damaged and has been removed",
            "Tệp mô hình bị hỏng nên đã xoá",
        ),
        AiFailure::Model(AiError::Failed(detail)) => {
            let failed = pick(language_code, "The model failed", "Mô hình báo lỗi");
            return Some(format!("{failed}: {detail}"));
        }
    };
    Some(pick(language_code, english, vietnamese))
}

/// `None` for a canceled download or copy.
pub fn model_error_text(language_code: &str, error: &ModelError) -> Option<String> {
    let (english, vietnamese) = match error {
        ModelError::Canceled => return None,
        ModelError::UnknownModel => ("Unknown model", "Không rõ mô hình"),
        ModelError::NoAddress => (
            "There is no download yet: choose the file by hand",
            "Chưa có bản tải về: hãy tự chọn tệp",
        ),
        ModelError::NoConsent => ("The download was not agreed to", "Chưa đồng ý tải xuống"),
        ModelError::RefusedAddress | ModelError::TooManyRedirects => {
            ("The download address was refused", "Địa chỉ tải bị từ chối")
        }
        ModelError::Status(_) | ModelError::Http(_) | ModelError::Incomplete { .. } => {
            ("The download failed: try again", "Tải xuống thất bại: hãy thử lại")
        }
        ModelError::DiskFull { .. } => ("Not enough disk space", "Không đủ dung lượng đĩa"),
        ModelError::TooLarge | ModelError::Damaged => {
            ("This is not the file of the model", "Đây không phải tệp của mô hình")
        }
        ModelError::NotInstalled => ("The model is not installed", "Chưa cài mô hình"),
        ModelError::NotPlain(_) | ModelError::Io(_) => (
            "The model file cannot be written or read",
            "Không ghi hoặc đọc được tệp mô hình",
        ),
    };
    Some(pick(language_code, english, vietnamese))
}
