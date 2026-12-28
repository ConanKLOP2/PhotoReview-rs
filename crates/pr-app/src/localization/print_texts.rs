//! Rust-only (no C# counterpart): the texts of printing, in English and Vietnamese.

use super::{fixed, pick_with as pick};

pub fn menu_print(code: &str) -> String {
    fixed(code, "Print...", "In...")
}

pub fn menu_cancel(code: &str) -> String {
    fixed(code, "Cancel printing", "Hủy in")
}

pub fn title(code: &str) -> String {
    fixed(code, "Print", "In ảnh")
}

pub fn accept(code: &str) -> String {
    fixed(code, "Print", "In")
}

pub fn output(code: &str) -> String {
    fixed(code, "Print to", "In ra")
}

pub fn outputs(code: &str) -> Vec<String> {
    vec![fixed(code, "Printer", "Máy in"), fixed(code, "PDF file", "Tệp PDF")]
}

pub fn choose_another(code: &str) -> String {
    fixed(code, "Choose printer...", "Chọn máy in...")
}

pub fn printer_later(code: &str) -> String {
    fixed(
        code,
        "The Windows print dialog opens next to choose the printer and paper; then check the pages here and press Print again.",
        "Tiếp theo, hộp thoại in của Windows mở để chọn máy in và khổ giấy; sau đó xem lại số trang ở đây và bấm In lần nữa.",
    )
}

pub fn printer_chosen(code: &str, name: &str, width: f64, height: f64) -> String {
    pick(
        code,
        || format!("{name}, paper {width:.0} x {height:.0} mm"),
        || format!("{name}, giấy {width:.0} x {height:.0} mm"),
    )
}

pub fn pdf_chosen(code: &str) -> String {
    fixed(code, "A new PDF file.", "Một tệp PDF mới.")
}

pub fn paper(code: &str) -> String {
    fixed(code, "Paper", "Khổ giấy")
}

pub fn orientation(code: &str) -> String {
    fixed(code, "Orientation", "Hướng giấy")
}

pub fn orientations(code: &str) -> Vec<String> {
    vec![fixed(code, "Portrait", "Dọc"), fixed(code, "Landscape", "Ngang")]
}

pub fn layout(code: &str) -> String {
    fixed(code, "Layout", "Bố cục")
}

pub fn layouts(code: &str) -> Vec<String> {
    vec![
        fixed(code, "One photo a page", "Một ảnh một trang"),
        fixed(code, "Contact sheet", "Bảng ảnh thu nhỏ"),
        fixed(code, "Picture package", "Nhiều ảnh cùng cỡ"),
    ]
}

pub fn columns(code: &str) -> String {
    fixed(code, "Columns", "Số cột")
}

pub fn rows(code: &str) -> String {
    fixed(code, "Rows", "Số hàng")
}

pub fn preset(code: &str) -> String {
    fixed(code, "Package", "Kiểu ghép")
}

/// In the order of `PackagePreset::ALL`.
pub fn presets(code: &str) -> Vec<String> {
    vec![
        "2 x 13x18".to_owned(),
        "4 x 9x13".to_owned(),
        "8 x 6x9".to_owned(),
        fixed(code, "ID photo 35x45 mm", "Ảnh thẻ 35x45 mm"),
        fixed(code, "ID photo 40x60 mm", "Ảnh thẻ 40x60 mm"),
    ]
}

pub fn margin(code: &str) -> String {
    fixed(code, "Margins", "Lề")
}

pub fn fit(code: &str) -> String {
    fixed(code, "Photo size", "Cỡ ảnh")
}

pub fn fits(code: &str) -> Vec<String> {
    vec![
        fixed(code, "Fit the whole photo", "Vừa khung, giữ cả ảnh"),
        fixed(code, "Fill the page (crops)", "Lấp đầy trang (cắt ảnh)"),
    ]
}

pub fn turn(code: &str) -> String {
    fixed(code, "Turn photos to the page", "Xoay ảnh theo trang")
}

pub fn caption_name(code: &str) -> String {
    fixed(code, "Caption: file name", "Chú thích: tên tệp")
}

pub fn caption_date(code: &str) -> String {
    fixed(code, "Caption: date taken", "Chú thích: ngày chụp")
}

pub fn caption_title(code: &str) -> String {
    fixed(code, "Caption: title", "Chú thích: tiêu đề")
}

pub fn caption_text(code: &str) -> String {
    fixed(code, "Caption: description", "Chú thích: mô tả")
}

pub fn folder(code: &str) -> String {
    fixed(code, "PDF folder", "Thư mục lưu PDF")
}

pub fn file_name(code: &str) -> String {
    fixed(code, "PDF name", "Tên tệp PDF")
}

pub fn dpi(code: &str) -> String {
    fixed(code, "PDF resolution", "Độ phân giải PDF")
}

pub fn pages(code: &str, pages: usize) -> String {
    pick(
        code,
        || {
            let noun = if pages == 1 { "page" } else { "pages" };
            format!("{pages} {noun}")
        },
        || format!("{pages} trang"),
    )
}

pub fn pages_on_paper(code: &str, count: usize, width: f64, height: f64) -> String {
    format!("{}, {width:.0} x {height:.0} mm", pages(code, count))
}

pub fn margins_too_large(code: &str) -> String {
    fixed(
        code,
        "The margins leave no room on the page.",
        "Lề quá lớn, trang không còn chỗ trống.",
    )
}

pub fn package_does_not_fit(code: &str) -> String {
    fixed(
        code,
        "These prints do not fit on the paper.",
        "Kiểu ghép này không vừa khổ giấy.",
    )
}

pub fn layout_failed(code: &str) -> String {
    fixed(code, "The page cannot be laid out.", "Không xếp được trang.")
}

pub fn folder_missing(code: &str) -> String {
    fixed(
        code,
        "Choose a folder for the PDF file.",
        "Hãy chọn thư mục để lưu tệp PDF.",
    )
}

pub fn name_invalid(code: &str) -> String {
    fixed(code, "Type a valid file name.", "Hãy nhập tên tệp hợp lệ.")
}

pub fn confirm_all(code: &str, photos: usize) -> String {
    pick(
        code,
        || format!("No photos are selected. Put all {photos} photos of this list on contact sheets?"),
        || format!("Chưa chọn ảnh nào. Đưa cả {photos} ảnh của danh sách vào bảng ảnh thu nhỏ?"),
    )
}

pub fn progress(code: &str, page: usize, total: usize) -> String {
    pick(
        code,
        || format!("Printing page {page} of {total}"),
        || format!("Đang in trang {page}/{total}"),
    )
}

pub fn question_title(code: &str) -> String {
    fixed(
        code,
        "Some photos cannot be printed well",
        "Một số ảnh không in được tốt",
    )
}

pub fn problem_missing(code: &str) -> String {
    fixed(code, "the file is gone", "không còn tệp")
}

pub fn problem_unreadable(code: &str) -> String {
    fixed(code, "cannot be read", "không đọc được")
}

pub fn problem_edit(code: &str) -> String {
    fixed(code, "its edit cannot be applied", "không áp được phần đã chỉnh sửa")
}

pub fn problem_preview(code: &str) -> String {
    fixed(
        code,
        "only the preview of the RAW is available",
        "chỉ có ảnh xem trước của tệp RAW",
    )
}

pub fn problem_low(code: &str) -> String {
    fixed(code, "below 150 dpi at this size", "dưới 150 dpi ở cỡ in này")
}

pub fn more(code: &str, photos: usize) -> String {
    pick(code, || format!("and {photos} more"), || format!("và {photos} ảnh nữa"))
}

pub fn question_later(code: &str) -> String {
    fixed(
        code,
        "Your answer also applies to later pages. Cancel stops the job.",
        "Câu trả lời áp dụng cho cả các trang sau. Hủy sẽ dừng việc in.",
    )
}

pub fn question_choice(code: &str) -> String {
    fixed(code, "What to do", "Cách xử lý")
}

pub fn without_them(code: &str) -> String {
    fixed(code, "Print without them", "In mà không có các ảnh này")
}

pub fn with_low_quality(code: &str) -> String {
    fixed(code, "Print them with a low quality", "In cả các ảnh chất lượng thấp")
}

pub fn continue_label(code: &str) -> String {
    fixed(code, "Continue", "Tiếp tục")
}

fn left_out(code: &str, photos: usize) -> String {
    match photos {
        0 => String::new(),
        _ => pick(
            code,
            || format!(" Photos left out: {photos}."),
            || format!(" Số ảnh bị bỏ qua: {photos}."),
        ),
    }
}

pub fn printed(code: &str, count: usize, omitted: usize) -> String {
    let count = pages(code, count);
    let tail = left_out(code, omitted);
    pick(
        code,
        || format!("Sent {count} to the printer.{tail}"),
        || format!("Đã gửi {count} tới máy in.{tail}"),
    )
}

pub fn saved(code: &str, name: &str, omitted: usize) -> String {
    let tail = left_out(code, omitted);
    pick(
        code,
        || format!("PDF saved: {name}.{tail}"),
        || format!("Đã lưu PDF: {name}.{tail}"),
    )
}

pub fn nothing_printed(code: &str) -> String {
    fixed(code, "No photo could be printed.", "Không có ảnh nào in được.")
}

pub fn cancelled(code: &str) -> String {
    fixed(code, "Printing cancelled.", "Đã hủy in.")
}

pub fn failed(code: &str, detail: &str) -> String {
    pick(
        code,
        || format!("Printing failed: {detail}"),
        || format!("In không thành công: {detail}"),
    )
}
