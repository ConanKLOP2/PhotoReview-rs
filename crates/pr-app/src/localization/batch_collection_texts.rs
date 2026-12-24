//! Rust-only, no C# counterpart (ADR-D-2026-12-24, multi-select): the texts of adding the selected photos to a
//! collection, and of its Undo, in English and Vietnamese. `name` is the collection as the menus show it.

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

/// "1 photo", "3 photos" (English only).
fn photos_of(count: usize) -> String {
    let plural = if count == 1 { "" } else { "s" };
    format!("{count} photo{plural}")
}

pub fn title(code: &str) -> String {
    pick(
        code,
        || "Add to collection".to_owned(),
        || "Thêm vào bộ sưu tập".to_owned(),
    )
}

pub fn undo_title(code: &str) -> String {
    pick(
        code,
        || "Undo add to collection".to_owned(),
        || "Hoàn tác thêm vào bộ sưu tập".to_owned(),
    )
}

/// The one question of a batch. `files` is named when capture pairs make it more than `photos`.
pub fn confirm(code: &str, name: &str, photos: usize, files: usize) -> String {
    let mut text = pick(
        code,
        || format!("Add {} to {name}?", photos_of(photos)),
        || format!("Thêm {photos} ảnh vào {name}?"),
    );
    if files > photos {
        text.push_str(&pick(
            code,
            || format!("\nFiles: {files}."),
            || format!("\nSố tệp: {files}."),
        ));
    }
    text.push_str(&pick(
        code,
        || "\nCtrl+Z takes them out again.".to_owned(),
        || "\nCtrl+Z bỏ chúng ra lại.".to_owned(),
    ));
    text
}

pub fn list_changed(code: &str) -> String {
    pick(
        code,
        || "The list or the selection changed, nothing was added.".to_owned(),
        || "Danh sách hoặc các ảnh đã chọn đã thay đổi, chưa thêm gì.".to_owned(),
    )
}

/// `added` of the `asked` photos were not members yet.
pub fn added(code: &str, name: &str, added: usize, asked: usize) -> String {
    let there = asked.saturating_sub(added);
    if added == 0 {
        return pick(
            code,
            || format!("Nothing added: already in {name}."),
            || format!("Không thêm gì: đã có trong {name}."),
        );
    }
    let mut text = pick(
        code,
        || format!("Added {} to {name}.", photos_of(added)),
        || format!("Đã thêm {added} ảnh vào {name}."),
    );
    if there > 0 {
        text.push_str(&pick(
            code,
            || format!(" Already there: {there}."),
            || format!(" Đã có sẵn: {there}."),
        ));
    }
    text
}

pub fn confirm_undo(code: &str, name: &str, photos: usize) -> String {
    pick(
        code,
        || format!("Take {} out of {name} again?", photos_of(photos)),
        || format!("Bỏ lại {photos} ảnh khỏi {name}?"),
    )
}

pub fn removed(code: &str, name: &str, photos: usize) -> String {
    pick(
        code,
        || format!("Took {} out of {name}.", photos_of(photos)),
        || format!("Đã bỏ {photos} ảnh khỏi {name}."),
    )
}
