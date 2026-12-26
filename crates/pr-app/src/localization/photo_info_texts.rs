//! Rust-only, no C# counterpart: the texts of the Info panel (title, caption, creator, copyright, usage terms, city and
//! country of a photo), in English and Vietnamese.

use pr_core::metadata::{TextError, TextField};

fn pick(language_code: &str, english: &str, vietnamese: &str) -> String {
    let primary = language_code.trim().split(['-', '_']).next().unwrap_or("");
    if primary.eq_ignore_ascii_case("vi") {
        vietnamese.to_owned()
    } else {
        english.to_owned()
    }
}

/// The title of the panel.
pub fn panel_title(code: &str) -> String {
    pick(code, "Info", "Thông tin")
}

/// The name of a field.
pub fn field_label(code: &str, field: TextField) -> String {
    let (english, vietnamese) = match field {
        TextField::Title => ("Title", "Tiêu đề"),
        TextField::Caption => ("Caption", "Chú thích"),
        TextField::Creator => ("Creator", "Tác giả"),
        TextField::Copyright => ("Copyright", "Bản quyền"),
        TextField::UsageTerms => ("Usage terms", "Điều khoản sử dụng"),
        TextField::City => ("City", "Thành phố"),
        TextField::Country => ("Country", "Quốc gia"),
    };
    pick(code, english, vietnamese)
}

/// The label of the box a field is typed into. `line_breaks`: the value on screen has some.
pub fn prompt_label(code: &str, field: TextField, line_breaks: bool) -> String {
    let name = field_label(code, field);
    if field == TextField::Creator {
        pick(
            code,
            &format!("{name} (separate names with ;)"),
            &format!("{name} (ngăn cách các tên bằng ;)"),
        )
    } else if line_breaks {
        pick(
            code,
            &format!("{name}: line breaks are lost if you change it"),
            &format!("{name}: đổi nội dung sẽ mất các chỗ xuống dòng"),
        )
    } else {
        name
    }
}

pub fn cannot_be_read_here(code: &str) -> String {
    pick(code, "cannot be read here", "không đọc được ở đây")
}

pub fn not_read(code: &str) -> String {
    pick(code, "The information could not be read", "Không đọc được thông tin")
}

/// After a value that only the XMP inside the JPEG holds.
pub fn in_the_file(code: &str) -> String {
    pick(code, "in the file", "trong tệp")
}

pub fn turn_on_jpeg_writing(code: &str) -> String {
    pick(
        code,
        "Turn on writing into JPEG files to change these",
        "Bật ghi vào tệp JPEG để sửa",
    )
}

pub fn selection_note(code: &str, photos: usize) -> String {
    let english = if photos == 1 {
        "1 photo: a value typed is set on it".to_owned()
    } else {
        format!("{photos} photos: a value typed is set on all of them")
    };
    pick(
        code,
        &english,
        &format!("{photos} ảnh: giá trị gõ vào sẽ đặt cho tất cả"),
    )
}

/// Why a typed entry is refused.
pub fn refused(code: &str, error: &TextError) -> String {
    match error {
        TextError::TooLong => pick(
            code,
            "The text is too long. Nothing was saved.",
            "Nội dung quá dài. Chưa ghi gì.",
        ),
        TextError::BadCharacter => pick(
            code,
            "The text has a character that cannot be saved.",
            "Nội dung có ký tự không lưu được.",
        ),
        TextError::TooMany => pick(
            code,
            "Too many names. Nothing was saved.",
            "Quá nhiều tên. Chưa ghi gì.",
        ),
    }
}

/// The heading over the rows of the template.
pub fn template_heading(code: &str) -> String {
    pick(code, "Template", "Mẫu")
}

/// The title of the box a text of the template is typed into.
pub fn template_box_title(code: &str, field: TextField) -> String {
    format!("{}: {}", template_heading(code), field_label(code, field))
}

/// The button that sets the template on the photo, or on the `selected` ones (0 without a selection).
pub fn apply_template(code: &str, selected: usize) -> String {
    if selected == 0 {
        return pick(code, "Apply to this photo", "Áp cho ảnh này");
    }
    let english = if selected == 1 {
        "Apply to 1 photo".to_owned()
    } else {
        format!("Apply to {selected} photos")
    };
    pick(code, &english, &format!("Áp cho {selected} ảnh"))
}

/// The entry of the right-click menu.
pub fn apply_template_menu(code: &str) -> String {
    pick(code, "Apply metadata template", "Áp mẫu thông tin")
}

pub fn template_not_saved(code: &str, detail: &str) -> String {
    pick(
        code,
        &format!("The template was not saved: {detail}"),
        &format!("Không lưu được mẫu: {detail}"),
    )
}
