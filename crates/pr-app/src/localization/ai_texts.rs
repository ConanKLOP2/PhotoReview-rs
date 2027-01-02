//! Rust-only, no C# counterpart: the texts of the local AI tools, in English and Vietnamese.

use std::time::Duration;

use super::{fixed as pick, is_vietnamese};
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
    /// Removes what is painted over.
    RemoveRun,
    /// Takes the noise reduction out of the edit.
    NoiseTakeOff,
    ModelDelete,
    RemoveTitle,
    PickTitle,
    ExportWaits,
    RemoveTool,
    RemoveHint,
    RemoveWait,
    ClearPaint,
    ShowPaint,
    RemoveSoft,
    RemoveUseSpot,
    RemoveTooLarge,
    RemoveTooMany,
    RemoveTooManyAreas,
    NothingPainted,
    NotFullSize,
    RemoveNotStored,
    RemoveStale,
    NoiseReduce,
    NoiseStrongOnly,
    NoiseSensorToo,
    NoiseOnlyRaw,
    NoiseDone,
    NoiseSensorOn,
    NoiseLowerSlider,
    /// The picture of a noise reduction is developed again.
    Rebuilding,
    PhotoChanged,
    MaskAdded,
    DownloadTitle,
    ModelInstalled,
    ModelMissing,
}

impl AiText {
    pub const ALL: [Self; 51] = [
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
        Self::RemoveRun,
        Self::NoiseTakeOff,
        Self::ModelDelete,
        Self::RemoveTitle,
        Self::PickTitle,
        Self::ExportWaits,
        Self::RemoveTool,
        Self::RemoveHint,
        Self::RemoveWait,
        Self::ClearPaint,
        Self::ShowPaint,
        Self::RemoveSoft,
        Self::RemoveUseSpot,
        Self::RemoveTooLarge,
        Self::RemoveTooMany,
        Self::RemoveTooManyAreas,
        Self::NothingPainted,
        Self::NotFullSize,
        Self::RemoveNotStored,
        Self::RemoveStale,
        Self::NoiseReduce,
        Self::NoiseStrongOnly,
        Self::NoiseSensorToo,
        Self::NoiseOnlyRaw,
        Self::NoiseDone,
        Self::NoiseSensorOn,
        Self::NoiseLowerSlider,
        Self::Rebuilding,
        Self::PhotoChanged,
        Self::MaskAdded,
        Self::DownloadTitle,
        Self::ModelInstalled,
        Self::ModelMissing,
    ];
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
        AiText::RemoveRun => ("Remove it", "Xóa khỏi ảnh"),
        AiText::NoiseTakeOff => ("Take noise reduction off", "Bỏ khử nhiễu"),
        AiText::ModelDelete => ("Delete model", "Xóa mô hình"),
        AiText::RemoveTitle => ("Remove the model?", "Xóa mô hình?"),
        AiText::PickTitle => ("Choose the model file", "Chọn tệp mô hình"),
        AiText::ExportWaits => (
            "Wait until the AI job has finished, or cancel it",
            "Hãy đợi việc AI xong, hoặc huỷ nó",
        ),
        AiText::RemoveTool => ("Remove object", "Xóa vật thể"),
        AiText::RemoveHint => (
            "Paint over the object and its shadow",
            "Tô lên vật thể và cả bóng của nó",
        ),
        AiText::RemoveWait => (
            "About 3 to 6 s for each area, up to 26 s more the first time the model is loaded",
            "Khoảng 3 đến 6 giây mỗi vùng, lần đầu nạp mô hình thêm tối đa 26 giây",
        ),
        AiText::ClearPaint => ("Clear painting", "Xóa nét tô"),
        AiText::ShowPaint => ("Show painting (O)", "Hiện nét tô (O)"),
        AiText::RemoveSoft => (
            "The area is large and will look soft",
            "Vùng tô lớn nên kết quả sẽ bị mờ",
        ),
        AiText::RemoveUseSpot => (
            "For dust and tiny specks use the spot tool",
            "Với bụi và đốm nhỏ, hãy dùng công cụ Xóa mụn",
        ),
        AiText::RemoveTooLarge => (
            "The painted area covers more than 40 % of the photo: paint less",
            "Vùng tô chiếm hơn 40 % ảnh: hãy tô ít hơn",
        ),
        AiText::RemoveTooMany => (
            "No more objects can be removed from this photo",
            "Không xóa thêm được vật thể trên ảnh này",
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
        AiText::RemoveNotStored => ("The removal could not be stored", "Không lưu được kết quả xóa"),
        AiText::RemoveStale => (
            "What lies under this removal has changed: use Make again",
            "Phần nằm dưới chỗ xóa này đã đổi: hãy bấm Tạo lại",
        ),
        AiText::NoiseReduce => ("Reduce noise with AI", "Khử nhiễu bằng AI"),
        AiText::NoiseStrongOnly => (
            "Meant for photos with strong noise (high ISO): on light noise it softens fine detail",
            "Dành cho ảnh nhiễu nặng (ISO cao): với ảnh ít nhiễu sẽ làm mềm chi tiết nhỏ",
        ),
        AiText::NoiseSensorToo => (
            "Also turns on development from sensor data",
            "Đồng thời bật phát triển từ dữ liệu cảm biến",
        ),
        AiText::NoiseOnlyRaw => (
            "AI noise reduction works on RAW photos only",
            "Khử nhiễu AI chỉ dùng được cho ảnh RAW",
        ),
        AiText::NoiseDone => ("Noise reduced.", "Đã khử nhiễu."),
        AiText::NoiseSensorOn => (
            "Development from sensor data was turned on.",
            "Đã bật phát triển từ dữ liệu cảm biến.",
        ),
        AiText::NoiseLowerSlider => (
            "Consider lowering the noise sliders under Sharpness and noise.",
            "Nên giảm các thanh giảm nhiễu trong mục Độ nét và nhiễu.",
        ),
        AiText::Rebuilding => ("Rebuilding the picture…", "Đang dựng lại ảnh…"),
        AiText::PhotoChanged => (
            "The photo file changed while the model worked: the result was not used",
            "Tệp ảnh đã đổi trong lúc mô hình chạy nên không dùng kết quả",
        ),
        AiText::MaskAdded => (
            "The mask is ready in the Masks list",
            "Vùng chỉnh đã có trong danh sách Vùng chỉnh",
        ),
        AiText::DownloadTitle => ("Download the model?", "Tải mô hình?"),
        AiText::ModelInstalled => ("Installed", "Đã cài"),
        AiText::ModelMissing => ("Not installed", "Chưa cài"),
    };
    pick(language_code, english, vietnamese)
}

/// Sizes in millions of bytes, one decimal.
fn megabytes(bytes: u64) -> String {
    let tenths = bytes.saturating_add(50_000) / 100_000;
    format!("{}.{} MB", tenths / 10, tenths % 10)
}

/// Whole seconds, at least one.
fn seconds(time: Duration) -> u128 {
    time.as_millis().div_ceil(1000).max(1)
}

/// How long a noise reduction takes: `measured` on this machine, or the measured figures of two others.
pub fn noise_time(language_code: &str, measured: Option<Duration>) -> String {
    let Some(time) = measured else {
        return pick(
            language_code,
            "For 24 MP about 3 s on a good graphics card, about 70 s on a six-core processor",
            "Ảnh 24 MP mất khoảng 3 giây với card đồ hoạ tốt, khoảng 70 giây với bộ xử lý sáu nhân",
        );
    };
    let time = seconds(time);
    if is_vietnamese(language_code) {
        format!("Khoảng {time} giây trên máy này")
    } else {
        format!("About {time} s on this PC")
    }
}

/// What is left of a running noise reduction.
pub fn noise_left(language_code: &str, left: Duration) -> String {
    let left = seconds(left);
    if is_vietnamese(language_code) {
        format!("Còn khoảng {left} giây")
    } else {
        format!("About {left} s left")
    }
}

/// The disk space a noise reduction needs.
pub fn noise_disk(language_code: &str, bytes: u64) -> String {
    let size = megabytes(bytes);
    if is_vietnamese(language_code) {
        format!("Cần tối đa {size} dung lượng đĩa trống")
    } else {
        format!("Needs up to {size} of free disk space")
    }
}

pub fn noise_disk_full(language_code: &str, needed: u64, free: u64) -> String {
    let (needed, free) = (megabytes(needed), megabytes(free));
    if is_vietnamese(language_code) {
        format!("Không đủ dung lượng đĩa: cần {needed}, còn trống {free}")
    } else {
        format!("Not enough disk space: {needed} needed, {free} free")
    }
}

/// The text over the strength slider.
pub fn noise_strength(language_code: &str, strength: u8) -> String {
    let name = pick(language_code, "AI noise reduction", "Khử nhiễu AI");
    format!("{name}: {strength} %")
}

/// The row of the models panel about the stored denoised pictures.
pub fn denoised_row(language_code: &str, bytes: u64) -> String {
    let name = pick(language_code, "Denoised pictures", "Ảnh đã khử nhiễu");
    format!("{name}: {}", megabytes(bytes))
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
        format!("Xóa mô hình {name}? Các bản chỉnh đã có vẫn dùng được.")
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
    let name = pick(language_code, "Removed object", "Vật đã xóa");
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
            "Wait until the export, the blend or the change of the selected photos has finished",
            "Hãy đợi xuất ảnh, ghép ảnh hoặc chỉnh các ảnh đã chọn xong",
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
            "This build of the app has no AI tools",
            "Bản này của ứng dụng không có công cụ AI",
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
            "Tệp mô hình bị hỏng nên đã xóa",
        ),
        // The technical detail is for the log only, see `log_detail`.
        AiFailure::Model(AiError::Failed(_)) => (
            "The model failed. Try again; if it fails again, remove and install the model (details are in the log)",
            "Mô hình báo lỗi. Hãy thử lại; nếu vẫn lỗi, xóa rồi cài lại mô hình (chi tiết trong nhật ký)",
        ),
        AiFailure::Model(AiError::Storage(_)) => (
            "The result could not be saved. Check the free disk space and that the app folder can be written",
            "Không lưu được kết quả. Hãy kiểm tra dung lượng đĩa và quyền ghi vào thư mục của ứng dụng",
        ),
    };
    Some(pick(language_code, english, vietnamese))
}

/// What the log keeps of a failure whose screen text has no detail; paths in it are left out. A path may hold spaces,
/// so from the word with the first separator it runs to the closing double quote, else to the end of the line.
/// `None`: nothing to keep.
pub fn log_detail(failure: &AiFailure) -> Option<String> {
    let AiFailure::Model(AiError::Failed(detail) | AiError::Storage(detail)) = failure else {
        return None;
    };
    let lines: Vec<String> = detail.lines().map(without_paths).collect();
    Some(lines.join(" "))
}

fn without_paths(line: &str) -> String {
    let mut out = String::with_capacity(line.len());
    let mut rest = line;
    while let Some(separator) = rest.find(['\\', '/']) {
        let start = rest[..separator]
            .char_indices()
            .rfind(|(_, c)| c.is_whitespace() || *c == '"')
            .map_or(0, |(at, c)| at + c.len_utf8());
        let (before, path) = rest.split_at(start);
        out.push_str(before);
        out.push_str("<path>");
        let end = if before.ends_with('"') { path.find('"') } else { None };
        rest = end.map_or("", |end| &path[end..]);
    }
    out.push_str(rest);
    out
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
        ModelError::RefusedAddress | ModelError::TooManyRedirects => (
            "The download address was refused: download the file yourself, then choose it",
            "Địa chỉ tải bị từ chối: hãy tự tải tệp rồi chọn tệp đó",
        ),
        ModelError::Status(_) | ModelError::Http(_) | ModelError::Incomplete { .. } => {
            ("The download failed: try again", "Tải xuống thất bại: hãy thử lại")
        }
        ModelError::DiskFull { needed, available } => {
            let full = noise_disk_full(language_code, *needed, *available);
            let next = pick(
                language_code,
                "free some space and try again",
                "hãy giải phóng dung lượng rồi thử lại",
            );
            return Some(format!("{full}; {next}"));
        }
        ModelError::TooLarge | ModelError::Damaged => {
            ("This is not the file of the model", "Đây không phải tệp của mô hình")
        }
        ModelError::NotInstalled => ("The model is not installed", "Chưa cài mô hình"),
        ModelError::NotPlain(_) | ModelError::Io(_) => (
            "The model file cannot be written or read: check the model folder and antivirus, then try again",
            "Không ghi hoặc đọc được tệp mô hình: kiểm tra thư mục mô hình và phần mềm diệt virus rồi thử lại",
        ),
    };
    Some(pick(language_code, english, vietnamese))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_failed_model_keeps_its_detail_for_the_log_only() {
        let failure = AiFailure::Model(AiError::Failed(r"no input C:\x\m.onnx 1x3".to_owned()));
        assert!(!failure_text("vi", &failure).expect("said").contains("onnx"));
        assert_eq!(log_detail(&failure).as_deref(), Some("no input <path>"));
        let failure = AiFailure::Model(AiError::Storage(
            "at \"C:\\Users\\Nguyen Van An\\x.onnx\" 1x3\nopen C:\\Van An\\y".to_owned(),
        ));
        assert_eq!(log_detail(&failure).as_deref(), Some("at \"<path>\" 1x3 open <path>"));
    }
}
