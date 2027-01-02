//! Rust-only, no C# counterpart (ADR-D-2026-12-24, multi-select): the texts of a rating, flag, label, keywords or photo
//! information on the selected photos, and of its Undo, in English and Vietnamese.

use super::pick_with as pick;
use pr_core::metadata::{Flag, KeywordEdit, Label, TextEdit, TextField, XmpChange};

/// The words a question names before it cuts the list.
const SHOWN_WORDS: usize = 5;

pub fn title(code: &str, change: &XmpChange) -> String {
    let (english, vietnamese) = match change {
        XmpChange::Keywords(_) => ("Change keywords", "Đổi từ khoá"),
        XmpChange::Text(_) => ("Change photo information", "Đổi thông tin ảnh"),
        XmpChange::Rating(_) | XmpChange::Flag(_) | XmpChange::Label(_) => ("Rate photos", "Đánh giá ảnh"),
    };
    pick(code, || english.to_owned(), || vietnamese.to_owned())
}

pub fn undo_title(code: &str, change: &XmpChange) -> String {
    let (english, vietnamese) = match change {
        XmpChange::Keywords(_) => ("Undo keywords", "Hoàn tác từ khoá"),
        XmpChange::Text(_) => ("Undo photo information", "Hoàn tác thông tin ảnh"),
        XmpChange::Rating(_) | XmpChange::Flag(_) | XmpChange::Label(_) => ("Undo rating", "Hoàn tác đánh giá"),
    };
    pick(code, || english.to_owned(), || vietnamese.to_owned())
}

fn field_name(code: &str, field: TextField) -> String {
    let (english, vietnamese) = match field {
        TextField::Title => ("title", "tiêu đề"),
        TextField::Caption => ("caption", "chú thích"),
        TextField::Creator => ("creator", "tác giả"),
        TextField::Copyright => ("copyright", "bản quyền"),
        TextField::UsageTerms => ("usage terms", "điều khoản sử dụng"),
        TextField::City => ("city", "thành phố"),
        TextField::Country => ("country", "quốc gia"),
    };
    pick(code, || english.to_owned(), || vietnamese.to_owned())
}

/// The question about texts: fields that get a value, fields that lose theirs, or both.
fn text_question(code: &str, edit: &TextEdit, photos: usize) -> String {
    let names = |removed: bool| {
        edit.set
            .iter()
            .filter(|(_, values)| values.is_empty() == removed)
            .map(|(field, _)| field_name(code, *field))
            .collect::<Vec<_>>()
            .join(", ")
    };
    let (set, removed) = (names(false), names(true));
    if set.is_empty() {
        return pick(
            code,
            || format!("Remove {removed} from {}?", photos_en(photos)),
            || format!("Bỏ {removed} khỏi {photos} ảnh?"),
        );
    }
    let mut text = pick(
        code,
        || format!("Set {set} on {}? Existing values are replaced.", photos_en(photos)),
        || format!("Đặt {set} cho {photos} ảnh? Giá trị đang có sẽ bị thay."),
    );
    if !removed.is_empty() {
        text.push_str(&pick(
            code,
            || format!("\nRemoved: {removed}."),
            || format!("\nBị bỏ: {removed}."),
        ));
    }
    text
}

/// The question about keywords: words to add, or else words to remove.
fn keyword_question(code: &str, edit: &KeywordEdit, photos: usize) -> String {
    let adds = !edit.add.is_empty();
    let words = if adds { &edit.add } else { &edit.remove };
    let mut named = words
        .iter()
        .take(SHOWN_WORDS)
        .map(|word| format!("\"{word}\""))
        .collect::<Vec<_>>()
        .join(", ");
    if words.len() > SHOWN_WORDS {
        named.push_str(", …");
    }
    pick(
        code,
        || {
            if adds {
                format!("Add {named} to {}?", photos_en(photos))
            } else {
                format!("Remove {named} from {}?", photos_en(photos))
            }
        },
        || {
            if adds {
                format!("Thêm {named} vào {photos} ảnh?")
            } else {
                format!("Bỏ {named} khỏi {photos} ảnh?")
            }
        },
    )
}

/// What a change sets, as the middle of a sentence.
fn value(code: &str, change: &XmpChange) -> String {
    let colour = |english: &str, vietnamese: &str| {
        pick(code, || format!("the {english} label"), || format!("nhãn {vietnamese}"))
    };
    let fixed = |english: &str, vietnamese: &str| pick(code, || english.to_owned(), || vietnamese.to_owned());
    match change {
        XmpChange::Rating(rating) => match rating.stars() {
            0 => fixed("no rating", "không sao"),
            stars => pick(code, || format!("a rating of {stars}"), || format!("{stars} sao")),
        },
        XmpChange::Flag(Flag::Picked) => fixed("the pick flag", "cờ chọn"),
        XmpChange::Flag(Flag::Rejected) => fixed("the reject flag", "cờ loại"),
        XmpChange::Flag(Flag::Unflagged) => fixed("no flag", "trạng thái không cờ"),
        XmpChange::Label(None) => fixed("no label", "trạng thái không nhãn"),
        XmpChange::Label(Some(Label::Red)) => colour("red", "đỏ"),
        XmpChange::Label(Some(Label::Yellow)) => colour("yellow", "vàng"),
        XmpChange::Label(Some(Label::Green)) => colour("green", "xanh lá"),
        XmpChange::Label(Some(Label::Blue)) => colour("blue", "xanh dương"),
        XmpChange::Label(Some(Label::Custom(text))) => {
            pick(code, || format!("the label \"{text}\""), || format!("nhãn \"{text}\""))
        }
        XmpChange::Keywords(_) => fixed("keywords", "từ khoá"),
        XmpChange::Text(_) => fixed("photo information", "thông tin ảnh"),
    }
}

/// The line that names the original files a batch writes into; empty when it writes into none.
fn rewrite_line(code: &str, rewrites: usize) -> String {
    if rewrites == 0 {
        return String::new();
    }
    pick(
        code,
        || format!("\nThis rewrites {rewrites} original JPEG files."),
        || format!("\nThao tác này ghi lại {rewrites} tệp JPEG gốc."),
    )
}

/// The one question of a batch. `rewrites`: JPEG files written into. `lone_jpeg`: with writing into JPEG files off,
/// some of the photos are JPEG files that may have no RAW.
pub fn confirm(code: &str, change: &XmpChange, photos: usize, rewrites: usize, lone_jpeg: bool) -> String {
    let mut text = match change {
        XmpChange::Keywords(edit) => keyword_question(code, edit, photos),
        XmpChange::Text(edit) => text_question(code, edit, photos),
        XmpChange::Rating(_) | XmpChange::Flag(_) | XmpChange::Label(_) => {
            let value = value(code, change);
            pick(
                code,
                || format!("Set {value} on {}?", photos_en(photos)),
                || format!("Đặt {value} cho {photos} ảnh?"),
            )
        }
    };
    text.push_str(&file_lines(code, change, rewrites, lone_jpeg));
    text.push_str(&pick(
        code,
        || "\n\nCtrl+Z takes it back while the app stays open.".to_owned(),
        || "\n\nCtrl+Z hoàn tác được khi ứng dụng còn mở.".to_owned(),
    ));
    text
}

/// The lines of a question about files: the JPEG files written into, and the ones that cannot take `change`.
fn file_lines(code: &str, change: &XmpChange, rewrites: usize, lone_jpeg: bool) -> String {
    let mut text = rewrite_line(code, rewrites);
    if lone_jpeg {
        let (english, vietnamese) = match change {
            XmpChange::Keywords(_) => (
                "\nKeywords cannot be written into JPEG files without a RAW.",
                "\nTệp JPEG không có RAW đi kèm thì không ghi từ khoá được.",
            ),
            XmpChange::Text(_) => (
                "\nJPEG files without a RAW cannot take it while writing into JPEG files is off.",
                "\nKhi đang tắt ghi vào tệp JPEG, tệp JPEG không có RAW đi kèm không nhận được thay đổi này.",
            ),
            XmpChange::Rating(_) | XmpChange::Flag(_) | XmpChange::Label(_) => (
                "\nJPEG files without a RAW cannot be rated.",
                "\nTệp JPEG không có RAW đi kèm thì không đánh giá được.",
            ),
        };
        text.push_str(&pick(code, || english.to_owned(), || vietnamese.to_owned()));
    }
    text
}

/// The words a question about suggested keywords names.
const WORDS_NAMED: usize = 20;

/// The question before each photo gets its own suggested keywords. `first` is one of the changes, `words` each word
/// with the number of photos that get it, the most frequent first; the rest as [`confirm`].
pub fn confirm_suggested_keywords(
    code: &str,
    first: &XmpChange,
    words: &[(String, usize)],
    photos: usize,
    rewrites: usize,
    lone_jpeg: bool,
) -> String {
    let mut text = pick(
        code,
        || format!("Add the suggested keywords to {}?", photos_en(photos)),
        || format!("Thêm từ khoá gợi ý vào {photos} ảnh?"),
    );
    if !words.is_empty() {
        let named: Vec<String> = words
            .iter()
            .take(WORDS_NAMED)
            .map(|(word, count)| format!("{word} ({count})"))
            .collect();
        let named = named.join(", ");
        let more = words.len().saturating_sub(WORDS_NAMED);
        text.push_str(&pick(
            code,
            || match more {
                0 => format!("\nWords (photos): {named}."),
                more => format!("\nWords (photos): {named}, and {more} more."),
            },
            || match more {
                0 => format!("\nTừ khoá (số ảnh): {named}."),
                more => format!("\nTừ khoá (số ảnh): {named}, và {more} từ nữa."),
            },
        ));
    }
    text.push_str(&file_lines(code, first, rewrites, lone_jpeg));
    text
}

pub(crate) fn photos_en(photos: usize) -> String {
    match photos {
        1 => "1 photo".to_owned(),
        more => format!("{more} photos"),
    }
}

/// [`confirm_suggested_keywords`] for ratings.
pub fn confirm_suggested_ratings(
    code: &str,
    first: &XmpChange,
    photos: usize,
    rewrites: usize,
    lone_jpeg: bool,
) -> String {
    let mut text = pick(
        code,
        || {
            format!(
                "Set the suggested ratings on {}? Existing ratings are replaced.",
                photos_en(photos)
            )
        },
        || format!("Đặt số sao gợi ý cho {photos} ảnh? Số sao đang có sẽ bị thay."),
    );
    text.push_str(&file_lines(code, first, rewrites, lone_jpeg));
    text
}

/// [`confirm_suggested_keywords`] for titles and captions, which only fill empty fields.
pub fn confirm_suggested_texts(
    code: &str,
    first: &XmpChange,
    photos: usize,
    rewrites: usize,
    lone_jpeg: bool,
) -> String {
    let mut text = pick(
        code,
        || {
            format!(
                "Add the suggested title and caption to {}? Only empty fields are filled; existing text stays.",
                photos_en(photos)
            )
        },
        || format!("Thêm tiêu đề và chú thích gợi ý cho {photos} ảnh? Chỉ điền chỗ còn trống, chữ đang có được giữ."),
    );
    text.push_str(&file_lines(code, first, rewrites, lone_jpeg));
    text
}

pub fn write_jpeg_title(code: &str) -> String {
    pick(code, || "Write to photo".to_owned(), || "Ghi vào ảnh".to_owned())
}

/// The question before a value for one named photo is also written into its JPEG.
pub fn confirm_write_jpeg(code: &str) -> String {
    pick(
        code,
        || {
            "The value is also written into the photo file (XMP inside the JPEG), because that is switched on. \
             The picture itself does not change. Continue?"
                .to_owned()
        },
        || {
            "Giá trị cũng được ghi vào chính tệp ảnh (XMP trong JPEG) vì bạn đã bật tuỳ chọn đó. \
             Hình ảnh không đổi. Tiếp tục?"
                .to_owned()
        },
    )
}

pub fn switched_off(code: &str) -> String {
    pick(
        code,
        || "Ratings and keywords are switched off. Nothing was saved.".to_owned(),
        || "Tính năng đánh giá và từ khoá đang tắt. Chưa ghi gì.".to_owned(),
    )
}

pub fn confirm_undo(code: &str, photos: usize, rewrites: usize) -> String {
    let mut text = pick(
        code,
        || format!("Take back the last change on {}?", photos_en(photos)),
        || format!("Hoàn tác thay đổi vừa rồi trên {photos} ảnh?"),
    );
    text.push_str(&rewrite_line(code, rewrites));
    text
}

pub fn list_changed(code: &str) -> String {
    pick(
        code,
        || "The photo list changed. Nothing was saved.".to_owned(),
        || "Danh sách ảnh đã thay đổi. Chưa ghi gì.".to_owned(),
    )
}

pub fn writing(code: &str, photos: usize) -> String {
    pick(
        code,
        || format!("Saving {}… (Esc stops)", photos_en(photos)),
        || format!("Đang ghi {photos} ảnh… (Esc để dừng)"),
    )
}

pub fn summary(code: &str, done: usize, failed: usize, not_written: usize) -> String {
    pick(
        code,
        || format!("Saved {done}, failed {failed}, not written {not_written}."),
        || format!("Đã ghi {done}, lỗi {failed}, chưa ghi {not_written}."),
    )
}

/// Added to [`summary`] for the photos whose text was not replaced.
pub fn kept(code: &str, photos: usize) -> String {
    pick(
        code,
        || format!("Kept {photos} that already have text."),
        || format!("Giữ nguyên {photos} ảnh đã có chữ."),
    )
}

pub fn undo_summary(code: &str, done: usize, failed: usize, not_undone: usize) -> String {
    pick(
        code,
        || format!("Taken back {done}, failed {failed}, not undone {not_undone}."),
        || format!("Đã hoàn tác {done}, lỗi {failed}, chưa hoàn tác {not_undone}."),
    )
}
