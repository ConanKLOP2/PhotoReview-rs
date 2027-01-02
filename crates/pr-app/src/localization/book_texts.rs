//! Rust-only (no C# counterpart): the texts of photo books, in English and Vietnamese. What a book shares with
//! printing (page count, PDF folder and name, the question about problem photos) comes from `print_texts`.

use super::batch_rating_texts::photos_en;
use super::{fixed, pick_with as pick, print_texts};

pub fn menu_create(code: &str) -> String {
    fixed(code, "Photo book...", "Sách ảnh...")
}

pub fn menu_cancel(code: &str) -> String {
    fixed(code, "Cancel photo book", "Hủy tạo sách ảnh")
}

pub fn title(code: &str) -> String {
    fixed(code, "Photo book", "Sách ảnh")
}

pub fn accept(code: &str) -> String {
    fixed(code, "Create PDF", "Tạo PDF")
}

pub fn paper(code: &str) -> String {
    fixed(code, "Page size", "Khổ trang")
}

/// In the order of the page sizes of the form.
pub fn papers(code: &str) -> Vec<String> {
    vec![
        "A4".to_owned(),
        "A5".to_owned(),
        fixed(code, "Square 20 x 20 cm", "Vuông 20 x 20 cm"),
        fixed(code, "Square 30 x 30 cm", "Vuông 30 x 30 cm"),
    ]
}

pub fn style(code: &str) -> String {
    fixed(code, "Layout", "Bố cục")
}

/// Mixed, one, two and four photos on a page.
pub fn styles(code: &str) -> Vec<String> {
    vec![
        fixed(code, "Mixed", "Xen kẽ"),
        fixed(code, "One photo a page", "Một ảnh một trang"),
        fixed(code, "Two photos a page", "Hai ảnh một trang"),
        fixed(code, "Four photos a page", "Bốn ảnh một trang"),
    ]
}

pub fn title_field(code: &str) -> String {
    fixed(code, "Title", "Tiêu đề")
}

pub fn cover(code: &str) -> String {
    fixed(code, "Cover photo", "Ảnh bìa")
}

pub fn covers(code: &str) -> Vec<String> {
    vec![
        fixed(code, "First photo", "Ảnh đầu tiên"),
        fixed(code, "Photo on screen", "Ảnh đang xem"),
    ]
}

pub fn captions(code: &str) -> String {
    fixed(code, "Captions under the photos", "Chú thích dưới ảnh")
}

pub fn page_numbers(code: &str) -> String {
    fixed(code, "Page numbers", "Đánh số trang")
}

pub fn dpi(code: &str) -> String {
    fixed(code, "Resolution", "Độ phân giải")
}

/// The page count and size; `rough`: the count depends on the shapes of the photos.
pub fn estimate(code: &str, pages: usize, megabytes: usize, rough: bool) -> String {
    let count = print_texts::pages(code, pages);
    pick(
        code,
        || {
            let about = if rough { "About " } else { "" };
            format!("{about}{count}, about {megabytes} MB (estimate)")
        },
        || {
            let about = if rough { "Khoảng " } else { "" };
            format!("{about}{count}, khoảng {megabytes} MB (ước tính)")
        },
    )
}

pub fn help(code: &str) -> String {
    fixed(
        code,
        "Text in the PDF is part of the picture. Colours are sRGB. There is no bleed and there are no crop marks for print shops beyond the page size.",
        "Chữ trong PDF là một phần của ảnh. Màu sRGB. Ngoài khổ trang, không có phần tràn lề hay dấu cắt cho nhà in.",
    )
}

pub fn default_name(code: &str) -> String {
    title(code)
}

pub fn confirm_all(code: &str, photos: usize) -> String {
    pick(
        code,
        || {
            format!(
                "No photos are selected. Make a photo book of all {} of this list?",
                photos_en(photos)
            )
        },
        || format!("Chưa chọn ảnh nào. Làm sách ảnh từ cả {photos} ảnh của danh sách?"),
    )
}

pub fn confirm_first(code: &str, photos: usize, most: usize) -> String {
    pick(
        code,
        || {
            format!(
                "A photo book takes at most {most} photos. Make it of the first {most} of these {}?",
                photos_en(photos)
            )
        },
        || format!("Một sách ảnh nhận tối đa {most} ảnh. Làm sách từ {most} ảnh đầu trong {photos} ảnh này?"),
    )
}

pub fn progress(code: &str, page: usize, total: usize) -> String {
    pick(
        code,
        || format!("Making page {page} of {total}"),
        || format!("Đang tạo trang {page}/{total}"),
    )
}

pub fn list_changed(code: &str) -> String {
    fixed(
        code,
        "The photo list changed. No book was made.",
        "Danh sách ảnh đã thay đổi. Chưa tạo sách nào.",
    )
}

pub fn nothing_made(code: &str) -> String {
    fixed(
        code,
        "No photo could be put in the book.",
        "Không có ảnh nào đưa vào sách được.",
    )
}

pub fn cancelled(code: &str) -> String {
    fixed(code, "Photo book cancelled.", "Đã hủy tạo sách ảnh.")
}

/// The file would pass its limit of just under 2 GiB.
pub fn too_large(code: &str, dpi: u32) -> String {
    if dpi > 200 {
        fixed(
            code,
            "The PDF would be larger than 2 GB. Choose 200 dpi.",
            "Tệp PDF sẽ lớn hơn 2 GB. Hãy chọn 200 dpi.",
        )
    } else {
        fixed(
            code,
            "The PDF would be larger than 2 GB. Choose fewer photos.",
            "Tệp PDF sẽ lớn hơn 2 GB. Hãy chọn ít ảnh hơn.",
        )
    }
}

pub fn failed(code: &str, detail: &str) -> String {
    let detail = print_texts::reason(code, detail);
    pick(
        code,
        || format!("The photo book failed: {detail}"),
        || format!("Không tạo được sách ảnh: {detail}"),
    )
}
