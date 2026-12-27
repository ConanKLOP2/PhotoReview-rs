//! Rust-only, no C# counterpart: the texts of the photo analysis by a hosted model, in English and Vietnamese. No text
//! here holds a path or a key.

use pr_core::analysis::consent::{AnalysisQuestion, JobRefusal};
use pr_core::analysis::secret::{SecretKind, SecretProblem};
use pr_core::analysis::transport::ApiProblem;

use crate::coordinators::analysis::{ItemFailure, RunEnd, RunStage, StopReason};

/// The command that stores the key; it asks for the key itself.
pub const KEY_COMMAND: &str = "cmdkey /generic:PhotoReviewRs/AnthropicApiKey /user:api /pass";

const NANO_PER_CENT: u64 = 10_000_000;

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

fn fixed(code: &str, english: &str, vietnamese: &str) -> String {
    pick(code, || english.to_owned(), || vietnamese.to_owned())
}

/// Dollars of an amount in nano-dollars, rounded up to cents.
pub fn money(code: &str, nano: u64) -> String {
    if nano > 0 && nano < NANO_PER_CENT {
        return fixed(code, "less than $0.01", "dưới 0,01 USD");
    }
    let cents = nano.div_ceil(NANO_PER_CENT);
    let (dollars, cents) = (cents / 100, cents % 100);
    pick(
        code,
        || format!("${dollars}.{cents:02}"),
        || format!("{dollars},{cents:02} USD"),
    )
}

pub fn question_title(code: &str) -> String {
    fixed(code, "Send photos for analysis", "Gửi ảnh để phân tích")
}

fn source(code: &str, kind: SecretKind) -> String {
    match kind {
        SecretKind::CredentialManager => fixed(
            code,
            "the API key in Windows Credential Manager",
            "khoá API trong Windows Credential Manager",
        ),
        SecretKind::Environment => fixed(
            code,
            "the API key in ANTHROPIC_API_KEY",
            "khoá API trong ANTHROPIC_API_KEY",
        ),
    }
}

pub fn question(code: &str, question: &AnalysisQuestion<'_>) -> String {
    let n = question.job.items.len();
    let host = question.host;
    let edge = question.long_edge;
    let model = question.job.model.name();
    let paid = source(code, question.job.secret);
    let estimate = estimated(code, question.estimate);
    let limit = money(code, question.job.limit);
    pick(
        code,
        || {
            format!(
                "Send {n} photos to Anthropic ({host}) for analysis?\n\nSent: a reduced copy of each photo (up to \
                 {edge} px, with your edits). No file names, dates or location. Everything visible in the pictures is \
                 sent, faces and documents included.\nModel: {model}.\nPaid with: {paid}.\nEstimated cost: \
                 {estimate}. The run stops before it can cost more than {limit}. A request that was sent is billed \
                 even if you stop.\nAnthropic may keep what is sent for up to 30 days, and up to 2 years if its safety \
                 systems flag it. Your organisation's agreement may differ."
            )
        },
        || {
            format!(
                "Gửi {n} ảnh tới Anthropic ({host}) để phân tích?\n\nĐược gửi: bản thu nhỏ của từng ảnh (tối đa \
                 {edge} px, đã áp dụng chỉnh sửa). Không gửi tên tệp, ngày giờ hay vị trí. Mọi thứ nhìn thấy trong ảnh \
                 đều được gửi, kể cả khuôn mặt và giấy tờ.\nModel: {model}.\nTrả bằng: {paid}.\nChi phí ước tính: \
                 {estimate}. Lượt chạy dừng trước khi có thể tốn hơn {limit}. Yêu cầu đã gửi vẫn bị tính tiền \
                 dù bạn bấm dừng.\nAnthropic có thể giữ dữ liệu đã gửi tới 30 ngày, và tới 2 năm nếu hệ thống an toàn \
                 gắn cờ. Thoả thuận của tổ chức bạn có thể khác."
            )
        },
    )
}

/// An estimate; "about less than" reads badly, so an amount below a cent stands alone.
fn estimated(code: &str, nano: u64) -> String {
    let amount = money(code, nano);
    if nano > 0 && nano < NANO_PER_CENT {
        return amount;
    }
    pick(code, || format!("about {amount}"), || format!("khoảng {amount}"))
}

pub fn price_line(code: &str, estimate: u64) -> String {
    let estimate = estimated(code, estimate);
    pick(
        code,
        || format!("Estimated cost: {estimate}"),
        || format!("Chi phí ước tính: {estimate}"),
    )
}

pub fn key_help(code: &str) -> String {
    fixed(
        code,
        "You need an API key of the Claude Console (platform.claude.com). Use is billed to that account, not to a \
         claude.ai plan; you can also set a spending limit there. Copy the command, run it in a terminal and paste the \
         key when asked. PhotoReview only reads the key.",
        "Bạn cần khoá API của Claude Console (platform.claude.com). Chi phí tính vào tài khoản đó, không phải gói \
         claude.ai; bạn cũng có thể đặt hạn mức chi tiêu ở đó. Hãy chép lệnh, chạy trong cửa sổ dòng lệnh và dán khoá \
         khi được hỏi. PhotoReview chỉ đọc khoá.",
    )
}

pub fn command_not_copied(code: &str) -> String {
    fixed(code, "The command could not be copied.", "Không chép được lệnh.")
}

pub fn no_key(code: &str) -> String {
    fixed(code, "No API key was found.", "Không tìm thấy khoá API.")
}

pub fn secret_problem(code: &str, problem: SecretProblem) -> String {
    match problem {
        SecretProblem::Empty => fixed(code, "The saved API key is empty.", "Khoá API đã lưu đang trống."),
        SecretProblem::NotUsable => fixed(
            code,
            "The saved API key cannot be used.",
            "Không dùng được khoá API đã lưu.",
        ),
        SecretProblem::Unreadable => fixed(code, "The API key cannot be read.", "Không đọc được khoá API."),
    }
}

pub fn settings_damaged(code: &str) -> String {
    fixed(
        code,
        "The settings file of the analysis is damaged or from a newer version, so analysis stays off.",
        "Tệp cài đặt phân tích bị hỏng hoặc của phiên bản mới hơn nên tính năng phân tích vẫn tắt.",
    )
}

pub fn settings_not_saved(code: &str) -> String {
    fixed(
        code,
        "The analysis settings were not saved.",
        "Chưa lưu được cài đặt phân tích.",
    )
}

pub fn too_many(code: &str, photos: usize, limit: u64) -> String {
    let limit = money(code, limit);
    pick(
        code,
        || format!("At most {photos} photos fit the limit of {limit}."),
        || format!("Giới hạn {limit} chỉ đủ cho tối đa {photos} ảnh."),
    )
}

pub fn compare_needs(code: &str) -> String {
    fixed(
        code,
        "Select 2 to 8 photos to compare.",
        "Hãy chọn từ 2 đến 8 ảnh để so sánh.",
    )
}

pub fn changed_list(code: &str) -> String {
    fixed(
        code,
        "The photos changed. Nothing was sent.",
        "Danh sách ảnh đã thay đổi. Chưa gửi gì.",
    )
}

/// `limit` is the run limit in nano-dollars.
pub fn refusal(code: &str, refusal: JobRefusal, limit: u64) -> String {
    match refusal {
        JobRefusal::NoPhotos => fixed(code, "There is no photo to analyse.", "Không có ảnh nào để phân tích."),
        JobRefusal::TooManyPhotos { most } => pick(
            code,
            || format!("Select at most {most} photos."),
            || format!("Chỉ chọn tối đa {most} ảnh."),
        ),
        JobRefusal::TooFewPhotos => compare_needs(code),
        JobRefusal::Repeated => fixed(code, "A photo is selected twice.", "Có ảnh bị chọn hai lần."),
        JobRefusal::OverLimit { photos_that_fit } => too_many(code, photos_that_fit, limit),
    }
}

pub fn left_out(code: &str, photos: usize) -> String {
    pick(
        code,
        || format!("{photos} photos without a known size and time were left out."),
        || format!("Đã bỏ qua {photos} ảnh không rõ kích thước và thời gian."),
    )
}

pub fn not_saved(code: &str, descriptions: usize) -> String {
    pick(
        code,
        || format!("{descriptions} descriptions could not be saved and are kept only until the window is closed."),
        || format!("Không lưu được {descriptions} mô tả; chúng chỉ còn đến khi đóng cửa sổ."),
    )
}

pub fn stage(code: &str, stage: RunStage) -> String {
    match stage {
        RunStage::Preparing => fixed(code, "Preparing the photo...", "Đang chuẩn bị ảnh..."),
        RunStage::Sending => fixed(code, "Waiting for the answer...", "Đang chờ câu trả lời..."),
        RunStage::Waiting { seconds } => pick(
            code,
            || format!("The service is busy. Trying again in {seconds} s."),
            || format!("Dịch vụ đang bận. Thử lại sau {seconds} giây."),
        ),
    }
}

pub fn item_failure(code: &str, failure: ItemFailure) -> String {
    match failure {
        ItemFailure::Changed => fixed(
            code,
            "The photo changed, so it was not sent.",
            "Ảnh đã thay đổi nên chưa được gửi.",
        ),
        ItemFailure::EditNotDrawable => fixed(
            code,
            "Its edits cannot be drawn, so it was not sent.",
            "Không dựng được chỉnh sửa của ảnh nên chưa gửi.",
        ),
        ItemFailure::Unreadable | ItemFailure::Missing => {
            fixed(code, "The photo cannot be read.", "Không đọc được ảnh.")
        }
        ItemFailure::Refused => fixed(code, "The model declined this photo.", "Model từ chối ảnh này."),
        ItemFailure::CutOff | ItemFailure::BadAnswer => {
            fixed(code, "The answer could not be used.", "Không dùng được câu trả lời.")
        }
        ItemFailure::TooLarge => fixed(code, "The photo is too large to send.", "Ảnh quá lớn để gửi."),
        ItemFailure::Busy => busy(code),
        ItemFailure::MaybeBilled => fixed(
            code,
            "The connection was lost. The request may have been billed.",
            "Mất kết nối. Yêu cầu có thể đã bị tính tiền.",
        ),
        ItemFailure::NotTried => fixed(code, "The photo was not sent.", "Ảnh chưa được gửi."),
    }
}

fn busy(code: &str) -> String {
    fixed(
        code,
        "The service is busy. Try again later.",
        "Dịch vụ đang bận. Hãy thử lại sau.",
    )
}

fn api_problem(code: &str, problem: ApiProblem) -> String {
    match problem {
        ApiProblem::SignIn => fixed(code, "The API key was not accepted.", "Khoá API không được chấp nhận."),
        ApiProblem::Billing => fixed(
            code,
            "There is a billing problem with the Console account.",
            "Tài khoản Console có vấn đề về thanh toán.",
        ),
        ApiProblem::SpendLimit => fixed(
            code,
            "The spending limit of the account is reached.",
            "Tài khoản đã đạt hạn mức chi tiêu.",
        ),
        ApiProblem::Permission => fixed(
            code,
            "This key may not use the model.",
            "Khoá này không được dùng model đó.",
        ),
        ApiProblem::ModelMissing => fixed(
            code,
            "The model is not available for this account.",
            "Tài khoản này không dùng được model đó.",
        ),
        ApiProblem::BadRequest => fixed(
            code,
            "The request was refused. Possible reasons: no credit, a spending limit, or an account without data \
             retention, which Claude Opus 5.6 needs. Try another model.",
            "Yêu cầu bị từ chối. Có thể do hết tín dụng, chạm hạn mức chi tiêu, hoặc tài khoản không lưu dữ liệu trong \
             khi Claude Opus 5.6 cần điều đó. Hãy thử model khác.",
        ),
        ApiProblem::TooLarge => item_failure(code, ItemFailure::TooLarge),
        ApiProblem::Busy | ApiProblem::ServerTimeout => busy(code),
        ApiProblem::Other(status) => pick(
            code,
            || format!("The request was refused (status {status})."),
            || format!("Yêu cầu bị từ chối (mã {status})."),
        ),
    }
}

/// `None` when the user stopped the run: its end line says enough.
pub fn stop(code: &str, reason: StopReason, limit: u64) -> Option<String> {
    Some(match reason {
        StopReason::Canceled => return None,
        StopReason::Off => fixed(
            code,
            "The analysis was switched off or its model was changed, so the run stopped.",
            "Tính năng phân tích đã bị tắt hoặc model đã đổi nên lượt chạy đã dừng.",
        ),
        StopReason::Secret(problem) => secret_problem(code, problem),
        StopReason::Api(problem) => api_problem(code, problem),
        StopReason::Offline => fixed(code, "No connection to the service.", "Không kết nối được tới dịch vụ."),
        StopReason::Limit => {
            let limit = money(code, limit);
            pick(
                code,
                || format!("Stopped at the limit of {limit}."),
                || format!("Đã dừng ở giới hạn {limit}."),
            )
        }
        StopReason::TooManyFailures => fixed(
            code,
            "Stopped after three failures in a row.",
            "Đã dừng sau ba lần lỗi liên tiếp.",
        ),
        StopReason::Panicked => fixed(code, "The analysis failed.", "Phân tích thất bại."),
    })
}

pub fn end(code: &str, end: &RunEnd) -> String {
    let RunEnd {
        done,
        failed,
        not_tried,
        spent,
        spent_is_exact,
        ..
    } = *end;
    // "at most less than" reads badly: an unknown amount below a cent is told as a cent.
    let spent = if !spent_is_exact && spent > 0 {
        spent.max(NANO_PER_CENT)
    } else {
        spent
    };
    let cost = money(code, spent);
    pick(
        code,
        || {
            let most = if spent_is_exact { "" } else { "at most " };
            format!("{done} analysed, {failed} failed, {not_tried} not sent. Cost: {most}{cost}.")
        },
        || {
            let most = if spent_is_exact { "" } else { "tối đa " };
            format!("Đã phân tích {done}, lỗi {failed}, chưa gửi {not_tried}. Chi phí: {most}{cost}.")
        },
    )
}
