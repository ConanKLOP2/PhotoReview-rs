//! Rust-only, no C# counterpart: the texts of the photo analysis by a hosted model, in English and Vietnamese. No text
//! here holds a path or a key.

use super::{fixed, is_vietnamese, pick_with as pick};
use pr_core::analysis::consent::{AnalysisQuestion, JobRefusal};
use pr_core::analysis::models::{AnalysisKind, AnalysisModel, PRICES_AS_OF, estimate};
use pr_core::analysis::secret::{SecretKind, SecretProblem};
use pr_core::analysis::transport::ApiProblem;
use pr_core::library::analysis_spending::MonthSpending;
use pr_core::library::json_store::StoreError;

use crate::coordinators::analysis::{ItemFailure, ResultsProblem, RunEnd, RunStage, StopReason};

/// The command that stores the key; it asks for the key itself.
pub const KEY_COMMAND: &str = "cmdkey /generic:PhotoReviewRs/AnthropicApiKey /user:api /pass";

const NANO_PER_CENT: u64 = 10_000_000;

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

/// The estimate of the same descriptions with each model that costs less.
fn cheaper(code: &str, question: &AnalysisQuestion<'_>) -> String {
    let job = question.job;
    if job.kind != AnalysisKind::Describe {
        return String::new();
    }
    AnalysisModel::ALL
        .into_iter()
        .filter(|model| model.input_price() < job.model.input_price())
        .map(|model| {
            let amount = estimate(job.kind, model, question.long_edge, job.items.len());
            let amount = estimated(code, amount);
            let name = model.name();
            pick(
                code,
                || format!(" With {name}: {amount}."),
                || format!(" Với {name}: {amount}."),
            )
        })
        .collect()
}

/// The question before a run. `again`: how many of the photos have a result already and are paid for once more.
/// `month`: the lines of [`month_lines`], empty while the record was not read.
pub fn question(code: &str, question: &AnalysisQuestion<'_>, again: usize, month: &[String]) -> String {
    let n = question.job.items.len();
    let photos = if n == 1 { "photo" } else { "photos" };
    let again = if again == 0 {
        String::new()
    } else {
        let have = if again == 1 { "has" } else { "have" };
        pick(
            code,
            || format!("\n\n{again} of them already {have} a result and will be paid for again."),
            || format!("\n\n{again} ảnh trong số đó đã có kết quả và sẽ bị tính tiền lại."),
        )
    };
    let host = question.host;
    let edge = question.long_edge;
    let model = question.job.model.name();
    let paid = source(code, question.job.secret);
    let estimate = estimated(code, question.estimate);
    let limit = money(code, question.job.limit);
    let cheaper = cheaper(code, question);
    let month = if month.is_empty() {
        String::new()
    } else {
        format!("\n\n{}", month.join("\n"))
    };
    pick(
        code,
        || {
            format!(
                "Send {n} {photos} to Anthropic ({host}) for analysis?{again}\n\nSent: a reduced copy of each photo (up to \
                 {edge} px, with your edits). No file names, dates or location. Everything visible in the pictures is \
                 sent, faces and documents included.\nMô hình: {model}.\nPaid with: {paid}.\nEstimated cost: \
                 {estimate}.{cheaper} The run stops before it can cost more than {limit}. A request that was sent is billed \
                 even if you stop.\nAnthropic may keep what is sent for up to 30 days, and up to 2 years if its safety \
                 systems flag it. Your organisation's agreement may differ.{month}"
            )
        },
        || {
            format!(
                "Gửi {n} ảnh tới Anthropic ({host}) để phân tích?{again}\n\nĐược gửi: bản thu nhỏ của từng ảnh (tối đa \
                 {edge} px, đã áp dụng chỉnh sửa). Không gửi tên tệp, ngày giờ hay vị trí. Mọi thứ nhìn thấy trong ảnh \
                 đều được gửi, kể cả khuôn mặt và giấy tờ.\nMô hình: {model}.\nTrả bằng: {paid}.\nChi phí ước tính: \
                 {estimate}.{cheaper} Lượt chạy dừng trước khi có thể tốn hơn {limit}. Yêu cầu đã gửi vẫn bị tính tiền \
                 dù bạn bấm dừng.\nAnthropic có thể giữ dữ liệu đã gửi tới 30 ngày, và tới 2 năm nếu hệ thống an toàn \
                 gắn cờ. Thoả thuận của tổ chức bạn có thể khác.{month}"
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

/// Which workspace the key is used in.
pub fn key_workspace(code: &str) -> String {
    fixed(
        code,
        "The key should belong to one workspace; then leave ANTHROPIC_WORKSPACE_ID unset, or set it to exactly that \
         workspace. For a key of the whole organization, set it to a workspace id.",
        "Khoá nên thuộc về một workspace; khi đó đừng đặt ANTHROPIC_WORKSPACE_ID, hoặc đặt đúng workspace của khoá. \
         Nếu khoá dùng cho cả tổ chức, hãy đặt biến này là mã workspace.",
    )
}

pub fn key_help(code: &str) -> String {
    let help = fixed(
        code,
        "You need an API key of the Claude Console (platform.claude.com). Use is billed to that account, not to a \
         claude.ai plan; you can also set a spending limit there. Copy the command, run it in a terminal and paste the \
         key when asked. PhotoReview only reads the key.",
        "Bạn cần khoá API của Claude Console (platform.claude.com). Chi phí tính vào tài khoản đó, không phải gói \
         claude.ai; bạn cũng có thể đặt hạn mức chi tiêu ở đó. Hãy chép lệnh, chạy trong cửa sổ dòng lệnh và dán khoá \
         khi được hỏi. PhotoReview chỉ đọc khoá.",
    );
    format!("{help} {}", key_workspace(code))
}

pub fn command_not_copied(code: &str) -> String {
    fixed(code, "The command could not be copied.", "Không chép được lệnh.")
}

pub fn command_copied(code: &str) -> String {
    fixed(code, "Copied.", "Đã chép.")
}

/// The label a photo was sent under, in the words of the interface.
pub fn sent_label(code: &str, number: usize) -> String {
    pick(code, || format!("[Photo {number}]"), || format!("[Ảnh {number}]"))
}

pub fn results_unreadable(code: &str, error: &StoreError) -> String {
    let (english, vietnamese) = match error {
        StoreError::Busy => ("another window kept it locked", "cửa sổ khác đang khoá tệp"),
        StoreError::Damaged => ("it is damaged and is left as it is", "tệp bị hỏng và được giữ nguyên"),
        StoreError::Newer => (
            "it is from a newer version and is left as it is",
            "tệp của phiên bản mới hơn và được giữ nguyên",
        ),
        StoreError::TooLarge => ("it is too large", "tệp quá lớn"),
        StoreError::Io(_) => ("the file cannot be read", "không đọc được tệp"),
    };
    pick(
        code,
        || format!("The stored results could not be read (analysis-results.json): {english}."),
        || format!("Không đọc được kết quả đã lưu (analysis-results.json): {vietnamese}."),
    )
}

pub fn not_deleted(code: &str) -> String {
    fixed(
        code,
        "The stored results were not deleted. What can still be read is shown again.",
        "Chưa xóa được kết quả đã lưu. Những gì còn đọc được sẽ hiện lại.",
    )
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

/// The answer of "Check again" for a key that is still not usable.
pub fn checked_again(code: &str, problem: SecretProblem) -> String {
    let problem = secret_problem(code, problem);
    pick(
        code,
        || format!("Checked again. {problem}"),
        || format!("Đã kiểm tra lại. {problem}"),
    )
}

pub fn no_new_keywords(code: &str) -> String {
    fixed(code, "There is nothing new to add.", "Không có gì mới để thêm.")
}

pub fn no_stars(code: &str) -> String {
    fixed(
        code,
        "There are no suggested stars to set.",
        "Không có sao gợi ý nào để đặt.",
    )
}

pub fn no_new_texts(code: &str) -> String {
    fixed(
        code,
        "There are no new titles or captions to set.",
        "Không có tiêu đề hay chú thích mới để đặt.",
    )
}

/// The question before the suggested title or caption takes the place of `old`.
pub fn replace_text(code: &str, old: &str) -> String {
    pick(
        code,
        || format!("Replace the title or caption of this photo?\nNow: {old}"),
        || format!("Thay tiêu đề hoặc chú thích của ảnh này?\nHiện có: {old}"),
    )
}

pub fn text_kept(code: &str) -> String {
    fixed(
        code,
        "The photo already has a title or caption; it was kept.",
        "Ảnh đã có tiêu đề hoặc chú thích nên được giữ nguyên.",
    )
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
        || {
            if photos == 1 {
                "1 photo without a known size and time was left out.".to_owned()
            } else {
                format!("{photos} photos without a known size and time were left out.")
            }
        },
        || format!("Đã bỏ qua {photos} ảnh không rõ kích thước và thời gian."),
    )
}

pub fn not_saved(code: &str, descriptions: usize) -> String {
    pick(
        code,
        || {
            if descriptions == 1 {
                "1 description could not be saved and is kept only until the window is closed.".to_owned()
            } else {
                format!("{descriptions} descriptions could not be saved and are kept only until the window is closed.")
            }
        },
        || format!("Không lưu được {descriptions} mô tả; chúng chỉ còn đến khi đóng cửa sổ."),
    )
}

/// The stage of request `at` of `of`.
pub fn stage(code: &str, stage: RunStage, at: usize, of: usize) -> String {
    match stage {
        RunStage::Preparing => pick(
            code,
            || format!("Preparing {at} of {of}"),
            || format!("Đang chuẩn bị {at}/{of}"),
        ),
        RunStage::Sending => pick(
            code,
            || format!("Waiting for the answer {at} of {of}"),
            || format!("Đang chờ trả lời {at}/{of}"),
        ),
        RunStage::Waiting { seconds } => pick(
            code,
            || format!("The service is busy, trying again in {seconds} s"),
            || format!("Dịch vụ đang bận, thử lại sau {seconds} giây"),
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
        ItemFailure::Refused => fixed(code, "The model declined this photo.", "Mô hình từ chối ảnh này."),
        ItemFailure::CutOff | ItemFailure::BadAnswer => {
            fixed(code, "The answer could not be used.", "Không dùng được câu trả lời.")
        }
        ItemFailure::TooLarge => fixed(code, "The photo is too large to send.", "Ảnh quá lớn để gửi."),
        ItemFailure::Busy => busy(code),
        ItemFailure::MaybeBilled => fixed(
            code,
            "No answer arrived. The request may have been billed.",
            "Không nhận được câu trả lời. Yêu cầu có thể đã bị tính tiền.",
        ),
        ItemFailure::StoppedMaybeBilled => fixed(
            code,
            "Stopped. The request may have been billed.",
            "Đã dừng. Yêu cầu có thể đã bị tính tiền.",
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
            "Khoá này không được dùng mô hình đó.",
        ),
        ApiProblem::ModelMissing => fixed(
            code,
            "The model is not available for this account. If ANTHROPIC_WORKSPACE_ID is set, check it, or remove it for \
             a key of one workspace.",
            "Tài khoản này không dùng được model đó. Nếu đã đặt ANTHROPIC_WORKSPACE_ID, hãy kiểm tra, hoặc bỏ biến \
             này nếu khoá chỉ thuộc một workspace.",
        ),
        ApiProblem::BadRequest => fixed(
            code,
            "The request was refused. Possible reasons: no credit, a spending limit, or an account without data \
             retention, which Claude Opus 5.6 needs. Try another model. If ANTHROPIC_WORKSPACE_ID is set, check it, or \
             remove it for a key of one workspace.",
            "Yêu cầu bị từ chối. Có thể do hết tín dụng, chạm hạn mức chi tiêu, hoặc tài khoản không lưu dữ liệu trong \
             khi Claude Opus 5.6 cần điều đó. Hãy thử mô hình khác. Nếu đã đặt ANTHROPIC_WORKSPACE_ID, hãy kiểm tra, hoặc \
             bỏ biến này nếu khoá chỉ thuộc một workspace.",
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

fn results_problem(code: &str, problem: ResultsProblem) -> String {
    match problem {
        ResultsProblem::Busy => fixed(
            code,
            "Another window keeps analysis-results.json busy, so nothing was sent. Try again.",
            "Cửa sổ khác đang giữ tệp analysis-results.json nên chưa gửi gì. Hãy thử lại.",
        ),
        ResultsProblem::Damaged => fixed(
            code,
            "The file analysis-results.json is damaged, so nothing was sent. Rename or remove it first.",
            "Tệp analysis-results.json bị hỏng nên chưa gửi gì. Hãy đổi tên hoặc xóa tệp đó trước.",
        ),
        ResultsProblem::Newer => fixed(
            code,
            "The file analysis-results.json is from a newer version, so nothing was sent.",
            "Tệp analysis-results.json thuộc phiên bản mới hơn nên chưa gửi gì.",
        ),
        ResultsProblem::Unreadable => fixed(
            code,
            "The file analysis-results.json cannot be read or written, so nothing was sent.",
            "Không đọc hoặc ghi được tệp analysis-results.json nên chưa gửi gì.",
        ),
    }
}

/// An amount of the month limit; `None` is no limit.
pub fn month_limit(code: &str, limit: Option<u64>) -> String {
    match limit {
        Some(limit) => money(code, limit),
        None => fixed(code, "none", "không giới hạn"),
    }
}

/// What the record of this month holds, against `limit`.
pub fn month_lines(code: &str, month: MonthSpending, limit: Option<u64>) -> Vec<String> {
    let spent = money(code, month.spent);
    let mut lines = vec![match limit.map(|limit| money(code, limit)) {
        Some(limit) => pick(
            code,
            || format!("This month (UTC): {spent} of {limit}"),
            || format!("Tháng này (UTC): {spent} trên {limit}"),
        ),
        None => pick(
            code,
            || format!("This month (UTC): {spent}, no limit"),
            || format!("Tháng này (UTC): {spent}, không giới hạn"),
        ),
    }];
    if month.unconfirmed > 0 {
        let unconfirmed = money(code, month.unconfirmed);
        lines.push(pick(
            code,
            || format!("Up to {unconfirmed} more is not confirmed."),
            || format!("Thêm tối đa {unconfirmed} chưa xác nhận."),
        ));
    }
    lines
}

/// What the amounts of the month are worth.
pub fn month_note(code: &str) -> String {
    pick(
        code,
        || {
            format!(
                "Estimated from prices read {PRICES_AS_OF}, counted on this PC only. The Console has the real bill."
            )
        },
        || format!("Ước tính theo giá đọc {PRICES_AS_OF}, chỉ tính trên máy này. Hoá đơn thật xem ở Console."),
    )
}

pub fn month_unreadable(code: &str, problem: ResultsProblem) -> String {
    let (english, vietnamese) = spending_reason(problem);
    pick(
        code,
        || format!("The spending record (analysis-spending.json) {english}."),
        || format!("Tệp ghi chi tiêu (analysis-spending.json) {vietnamese}."),
    )
}

fn spending_reason(problem: ResultsProblem) -> (&'static str, &'static str) {
    match problem {
        ResultsProblem::Busy => ("is kept busy by another window", "đang bị cửa sổ khác giữ"),
        ResultsProblem::Damaged => (
            "is damaged; rename or remove it first",
            "bị hỏng; hãy đổi tên hoặc xóa tệp trước",
        ),
        ResultsProblem::Newer => ("is from a newer version", "thuộc phiên bản mới hơn"),
        ResultsProblem::Unreadable => ("cannot be read or written", "không đọc hoặc ghi được"),
    }
}

/// What a refusal of the record led to: before the first request, or during the run.
fn after_refusal(code: &str, sent: bool) -> String {
    if sent {
        fixed(code, "The run stopped.", "Đã dừng lượt chạy.")
    } else {
        fixed(code, "Nothing was sent.", "Chưa gửi gì.")
    }
}

/// `None` when the user stopped the run: its end line says enough.
pub fn stop(code: &str, reason: StopReason, limit: u64) -> Option<String> {
    Some(match reason {
        StopReason::Canceled => return None,
        StopReason::Off => fixed(
            code,
            "The analysis was switched off or its model was changed, so the run stopped.",
            "Tính năng phân tích đã bị tắt hoặc mô hình đã đổi nên lượt chạy đã dừng.",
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
        StopReason::MonthLimit { month, limit, sent } => {
            let limit = money(code, limit);
            let spent = money(code, month.spent);
            let unconfirmed = money(code, month.unconfirmed);
            let after = after_refusal(code, sent);
            pick(
                code,
                || {
                    format!(
                        "The month limit of {limit} has no room for the next request: {spent} spent, up to \
                         {unconfirmed} not confirmed. {after}"
                    )
                },
                || {
                    format!(
                        "Trần tháng {limit} không còn đủ cho yêu cầu tiếp theo: đã chi {spent}, tối đa {unconfirmed} \
                         chưa xác nhận. {after}"
                    )
                },
            )
        }
        StopReason::Spending { problem, sent } => {
            let record = month_unreadable(code, problem);
            let after = after_refusal(code, sent);
            format!("{record} {after}")
        }
        StopReason::TooManyFailures => fixed(
            code,
            "Stopped after three failures in a row.",
            "Đã dừng sau ba lần lỗi liên tiếp.",
        ),
        StopReason::Panicked => fixed(code, "The analysis failed.", "Phân tích thất bại."),
        StopReason::Results(problem) => results_problem(code, problem),
        StopReason::NotStored => fixed(
            code,
            "A description could not be saved to analysis-results.json, so nothing more was sent.",
            "Không lưu được mô tả vào tệp analysis-results.json nên đã dừng gửi.",
        ),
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

/// The texts of the panel that hold no value.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PanelText {
    Title,
    Reading,
    Off,
    TurnOn,
    TurnOff,
    CopyCommand,
    CheckAgain,
    DescribeThis,
    CompareTip,
    ModelTip,
    Stop,
    Suggestions,
    Technical,
    Impression,
    AddKeywords,
    RatingsOff,
    DeleteResult,
    AllKeywords,
    AllKeywordsTip,
    AllStars,
    AllStarsTip,
    SetText,
    AllText,
    AllTextTip,
    Ranking,
    SentNumbers,
    DeleteAll,
    DeleteAllTitle,
    DeleteAllQuestion,
}

impl PanelText {
    pub const ALL: [Self; 29] = [
        Self::Title,
        Self::Reading,
        Self::Off,
        Self::TurnOn,
        Self::TurnOff,
        Self::CopyCommand,
        Self::CheckAgain,
        Self::DescribeThis,
        Self::CompareTip,
        Self::ModelTip,
        Self::Stop,
        Self::Suggestions,
        Self::Technical,
        Self::Impression,
        Self::AddKeywords,
        Self::RatingsOff,
        Self::DeleteResult,
        Self::AllKeywords,
        Self::AllKeywordsTip,
        Self::AllStars,
        Self::AllStarsTip,
        Self::SetText,
        Self::AllText,
        Self::AllTextTip,
        Self::Ranking,
        Self::SentNumbers,
        Self::DeleteAll,
        Self::DeleteAllTitle,
        Self::DeleteAllQuestion,
    ];
}

pub fn panel(code: &str, text: PanelText) -> String {
    let (english, vietnamese) = match text {
        PanelText::Title => ("AI analysis (Claude API)", "Phân tích AI (Claude API)"),
        PanelText::Reading => ("Reading...", "Đang đọc..."),
        PanelText::Off => (
            "Off. When it is on, photos are sent only after you agree, each time.",
            "Đang tắt. Khi bật, ảnh chỉ được gửi sau khi bạn đồng ý, mỗi lần một câu hỏi.",
        ),
        PanelText::TurnOn => ("Turn on", "Bật"),
        PanelText::TurnOff => ("Turn off", "Tắt"),
        PanelText::CopyCommand => ("Copy command", "Chép lệnh"),
        PanelText::CheckAgain => ("Check again", "Kiểm tra lại"),
        PanelText::DescribeThis => ("Describe this photo", "Mô tả ảnh này"),
        PanelText::CompareTip => (
            "Composition and expression. Sharpness is not checked: the pictures are reduced.",
            "Bố cục và biểu cảm. Không kiểm tra độ nét vì ảnh đã thu nhỏ.",
        ),
        PanelText::ModelTip => (
            "Price per million tokens. A click takes the next model.",
            "Giá cho mỗi triệu token. Bấm để đổi sang mô hình kế tiếp.",
        ),
        PanelText::Stop => ("Stop", "Dừng"),
        PanelText::Suggestions => (
            "Suggestions only. Nothing is written until you click.",
            "Chỉ là gợi ý. Chưa ghi gì cho tới khi bạn bấm.",
        ),
        PanelText::Technical => ("Technical:", "Kỹ thuật:"),
        PanelText::Impression => ("Impression:", "Cảm nhận:"),
        PanelText::AddKeywords => ("Add keywords", "Thêm từ khoá"),
        // The names of the Rating panel and of its button.
        PanelText::RatingsOff => (
            "Turn on ratings first (panel Rating).",
            "Hãy bật xếp hạng trước (mục Xếp hạng).",
        ),
        PanelText::DeleteResult => ("Delete this result", "Xóa kết quả này"),
        PanelText::AllKeywords => ("Add keywords to all analysed…", "Thêm từ khoá cho mọi ảnh…"),
        PanelText::AllKeywordsTip => (
            "Add the keywords to all analysed photos…",
            "Thêm từ khoá cho mọi ảnh đã phân tích…",
        ),
        PanelText::AllStars => ("Set suggested stars on all…", "Đặt sao gợi ý cho mọi ảnh…"),
        PanelText::AllStarsTip => (
            "Set the suggested stars on all analysed photos…",
            "Đặt sao gợi ý cho tất cả ảnh đã phân tích…",
        ),
        PanelText::SetText => ("Set title and caption", "Đặt tiêu đề và chú thích"),
        PanelText::AllText => ("All titles and captions", "Tiêu đề và chú thích cho tất cả"),
        PanelText::AllTextTip => (
            "Fill the empty titles and captions of all analysed photos…",
            "Điền tiêu đề và chú thích còn trống cho mọi ảnh đã phân tích…",
        ),
        PanelText::Ranking => ("Ranking (sharpness not checked)", "Xếp hạng (không kiểm tra độ nét)"),
        PanelText::SentNumbers => (
            "Numbers in the text are the ones in brackets.",
            "Số ảnh trong lời nhận xét là số trong ngoặc vuông.",
        ),
        PanelText::DeleteAll => ("Delete all stored results", "Xóa mọi kết quả đã lưu"),
        PanelText::DeleteAllTitle => ("Delete stored results", "Xóa kết quả đã lưu"),
        PanelText::DeleteAllQuestion => (
            "Delete the stored analysis results? Ratings and keywords already written stay.",
            "Xóa các kết quả phân tích đã lưu? Sao và từ khoá đã ghi vẫn giữ nguyên.",
        ),
    };
    fixed(code, english, vietnamese)
}

/// Dollars for a million tokens of a price in nano-dollars for one, as short as it can be.
fn per_million(code: &str, nano: u64) -> String {
    let cents = nano / 10;
    let (dollars, rest) = (cents / 100, cents % 100);
    let point = if is_vietnamese(code) { ',' } else { '.' };
    match rest {
        0 => dollars.to_string(),
        rest if rest % 10 == 0 => format!("{dollars}{point}{}", rest / 10),
        rest => format!("{dollars}{point}{rest:02}"),
    }
}

/// `name` with the prices of `model` for a million tokens.
pub fn model_button(code: &str, name: &str, model: AnalysisModel) -> String {
    let input = per_million(code, model.input_price());
    let output = per_million(code, model.output_price());
    pick(
        code,
        || format!("{name} (${input} in, ${output} out)"),
        || format!("{name} (vào {input}, ra {output} USD)"),
    )
}

pub fn limit_button(code: &str, limit: &str) -> String {
    pick(
        code,
        || format!("Limit per run: {limit}"),
        || format!("Giới hạn mỗi lượt: {limit}"),
    )
}

pub fn month_limit_button(code: &str, limit: &str) -> String {
    pick(
        code,
        || format!("Limit per month: {limit}"),
        || format!("Trần mỗi tháng: {limit}"),
    )
}

pub fn describe_button(code: &str, photos: usize) -> String {
    if photos == 1 {
        return panel(code, PanelText::DescribeThis);
    }
    pick(
        code,
        || format!("Describe {photos} photos"),
        || format!("Mô tả {photos} ảnh"),
    )
}

pub fn compare_button(code: &str, photos: usize) -> String {
    let unit = if photos == 1 { "photo" } else { "photos" };
    pick(
        code,
        || format!("Compare {photos} {unit}"),
        || format!("So sánh {photos} ảnh"),
    )
}

pub fn spent(code: &str, amount: &str) -> String {
    pick(
        code,
        || format!("Spent so far: {amount}"),
        || format!("Đã tốn: {amount}"),
    )
}

pub fn stars_button(code: &str, stars: u8) -> String {
    let unit = if stars == 1 { "star" } else { "stars" };
    pick(code, || format!("Set {stars} {unit}"), || format!("Đặt {stars} sao"))
}
