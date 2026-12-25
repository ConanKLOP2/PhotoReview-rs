//! Rust-only, no C# counterpart (ADR-D-2026-12-24, multi-select): the texts of a rating, flag, label or keywords on the
//! selected photos, and of its Undo, in English and Vietnamese.

use pr_core::metadata::{Flag, KeywordEdit, Label, XmpChange};

/// The words a question names before it cuts the list.
const SHOWN_WORDS: usize = 5;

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

pub fn title(code: &str, change: &XmpChange) -> String {
    if matches!(change, XmpChange::Keywords(_)) {
        pick(code, || "Change keywords".to_owned(), || "Đổi từ khoá".to_owned())
    } else {
        pick(code, || "Rate photos".to_owned(), || "Đánh giá ảnh".to_owned())
    }
}

pub fn undo_title(code: &str, change: &XmpChange) -> String {
    if matches!(change, XmpChange::Keywords(_)) {
        pick(code, || "Undo keywords".to_owned(), || "Hoàn tác từ khoá".to_owned())
    } else {
        pick(code, || "Undo rating".to_owned(), || "Hoàn tác đánh giá".to_owned())
    }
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
                format!("Add {named} to {photos} photos?")
            } else {
                format!("Remove {named} from {photos} photos?")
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
    let keywords = match change {
        XmpChange::Keywords(edit) => Some(edit),
        _ => None,
    };
    let mut text = match keywords {
        Some(edit) => keyword_question(code, edit, photos),
        None => {
            let value = value(code, change);
            pick(
                code,
                || format!("Set {value} on {photos} photos?"),
                || format!("Đặt {value} cho {photos} ảnh?"),
            )
        }
    };
    text.push_str(&rewrite_line(code, rewrites));
    if lone_jpeg {
        text.push_str(&if keywords.is_some() {
            pick(
                code,
                || "\nKeywords cannot be written into JPEG files without a RAW.".to_owned(),
                || "\nTệp JPEG không có RAW đi kèm thì không ghi từ khoá được.".to_owned(),
            )
        } else {
            pick(
                code,
                || "\nJPEG files without a RAW cannot be rated.".to_owned(),
                || "\nTệp JPEG không có RAW đi kèm thì không đánh giá được.".to_owned(),
            )
        });
    }
    text.push_str(&pick(
        code,
        || "\n\nCtrl+Z takes it back while the app stays open.".to_owned(),
        || "\n\nCtrl+Z hoàn tác được khi ứng dụng còn mở.".to_owned(),
    ));
    text
}

pub fn confirm_undo(code: &str, photos: usize, rewrites: usize) -> String {
    let mut text = pick(
        code,
        || format!("Take back the last change on {photos} photos?"),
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
        || format!("Saving {photos} photos… (Esc stops)"),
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

pub fn undo_summary(code: &str, done: usize, failed: usize, not_undone: usize) -> String {
    pick(
        code,
        || format!("Taken back {done}, failed {failed}, not undone {not_undone}."),
        || format!("Đã hoàn tác {done}, lỗi {failed}, chưa hoàn tác {not_undone}."),
    )
}
