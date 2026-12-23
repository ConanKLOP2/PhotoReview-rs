//! Rust-only texts of the sidecar carrying (`docs/LIGHTROOM-PLAN.md` R4a): the language catalogs are synced from C# and have
//! no keys for them. English and Vietnamese by the current UI language code, English for every other language. The plan's
//! shared table (PR R5a) replaces this one.

/// Which sentence. Unless a variant says otherwise, the `&str` is a path, or file names joined with ", ".
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CompanionText<'a> {
    /// The action stopped: the destination holds another file under a sidecar's name.
    Differs(&'a str),
    /// The action stopped: a sidecar was listed but cannot be inspected.
    Unreadable(&'a str),
    /// Note after an action: sidecars that stay because another photo owns them too, or they are ambiguous.
    LeftBehind(&'a str),
    /// Note after an action: the destination already holds the identical file, so the source one stays.
    AlreadyThere(&'a str),
    /// Note after an undo: the photo is back, these sidecars are not.
    NotReturned(&'a str),
    /// Note after a failed action: these files are at the destination and could not be taken back.
    AtDestination(&'a str),
    /// Note after a failed Move: the photo left, these sidecars did not.
    StillInSource(&'a str),
    /// Note after a Delete: these sidecars stay, the Recycle Bin could not take them.
    NotRecycled(&'a str),
    /// Note after a Delete: these sidecars are gone but may not be in the Recycle Bin.
    RecycleUnconfirmed(&'a str),
    /// Recovery retry refused: the photo of these sidecars is not proven to be in the Recycle Bin.
    PhotoNotRecycled(&'a str),
    /// Recovery window: the heading over one photo and its sidecars. The `&str` is the number of files.
    PhotoFilesHeading(&'a str),
    /// Recovery window: the question before a retry of one photo and its sidecars.
    PhotoFilesRetry { operation: &'a str, count: &'a str },
    /// Recovery window: the question before restoring one photo and its sidecars. The `&str` is the number of files.
    PhotoFilesRestore(&'a str),
}

/// The sentence for a language code (`"vi"`, `"vi-VN"`, any case = Vietnamese; everything else English).
pub fn text_for(language_code: &str, text: CompanionText<'_>) -> String {
    let primary = language_code.trim().split(['-', '_']).next().unwrap_or("");
    if primary.eq_ignore_ascii_case("vi") {
        vietnamese(text)
    } else {
        english(text)
    }
}

/// The English sentence.
pub fn english(text: CompanionText<'_>) -> String {
    match text {
        CompanionText::Differs(path) => {
            format!("A different sidecar already exists at the destination: {path}. Nothing was moved or copied.")
        }
        CompanionText::Unreadable(path) => {
            format!("The sidecar cannot be read: {path}. Nothing was moved or copied.")
        }
        CompanionText::LeftBehind(names) => {
            format!("Sidecar left in place (shared with another photo or ambiguous): {names}.")
        }
        CompanionText::AlreadyThere(names) => {
            format!("The destination already has an identical sidecar, so this one stays: {names}.")
        }
        CompanionText::NotReturned(names) => {
            format!("The photo is back, but these sidecars could not be returned: {names}.")
        }
        CompanionText::AtDestination(names) => format!("Now in the destination folder: {names}."),
        CompanionText::StillInSource(names) => format!("Still in the source folder: {names}."),
        CompanionText::NotRecycled(names) => {
            format!("Sidecar left in place (it could not be moved to the Recycle Bin): {names}.")
        }
        CompanionText::RecycleUnconfirmed(names) => {
            format!("Sidecar is gone but may not be in the Recycle Bin: {names}.")
        }
        CompanionText::PhotoNotRecycled(names) => {
            format!(
                "The photo is neither in its folder nor found in the Recycle Bin, so these sidecars were left in place: \
                 {names}."
            )
        }
        CompanionText::PhotoFilesHeading(count) => format!("Photo and sidecar files ({count}):"),
        CompanionText::PhotoFilesRetry { operation, count } => format!(
            "Retry {operation} for the photo and its sidecar files ({count} files)? Completed files will be skipped."
        ),
        CompanionText::PhotoFilesRestore(count) => format!(
            "Restore the photo and its sidecar files from the Recycle Bin (up to {count})? Files that are already back \
             will be skipped."
        ),
    }
}

/// The Vietnamese sentence.
pub fn vietnamese(text: CompanionText<'_>) -> String {
    match text {
        CompanionText::Differs(path) => {
            format!("Nơi đến đã có một tệp đi kèm khác nội dung: {path}. Chưa di chuyển hay sao chép gì.")
        }
        CompanionText::Unreadable(path) => {
            format!("Không đọc được tệp đi kèm: {path}. Chưa di chuyển hay sao chép gì.")
        }
        CompanionText::LeftBehind(names) => {
            format!("Giữ nguyên tệp đi kèm (dùng chung với ảnh khác hoặc không xác định được): {names}.")
        }
        CompanionText::AlreadyThere(names) => {
            format!("Nơi đến đã có tệp đi kèm giống hệt nên tệp này ở lại: {names}.")
        }
        CompanionText::NotReturned(names) => {
            format!("Ảnh đã được trả về, nhưng không trả được các tệp đi kèm: {names}.")
        }
        CompanionText::AtDestination(names) => format!("Hiện đang ở thư mục đích: {names}."),
        CompanionText::StillInSource(names) => format!("Vẫn ở thư mục nguồn: {names}."),
        CompanionText::NotRecycled(names) => {
            format!("Giữ nguyên tệp đi kèm (không chuyển được vào Thùng rác): {names}.")
        }
        CompanionText::RecycleUnconfirmed(names) => {
            format!("Tệp đi kèm không còn nhưng có thể không nằm trong Thùng rác: {names}.")
        }
        CompanionText::PhotoNotRecycled(names) => {
            format!("Ảnh không còn trong thư mục và không thấy trong Thùng rác nên giữ nguyên tệp đi kèm: {names}.")
        }
        CompanionText::PhotoFilesHeading(count) => format!("Ảnh và các tệp đi kèm ({count}):"),
        CompanionText::PhotoFilesRetry { operation, count } => {
            format!("Thử lại {operation} cho ảnh và các tệp đi kèm ({count} tệp)? Tệp đã xong sẽ được bỏ qua.")
        }
        CompanionText::PhotoFilesRestore(count) => {
            format!("Khôi phục ảnh và các tệp đi kèm từ Thùng rác (tối đa {count})? Tệp đã trở lại sẽ được bỏ qua.")
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_for_vietnamese_codes_in_any_case_else_english() {
        let text = CompanionText::NotReturned("a.xmp");
        assert_eq!(text_for("vi", text), vietnamese(text));
        assert_eq!(text_for(" VI-vn ", text), vietnamese(text));
        assert_eq!(text_for("en", text), english(text));
        assert_eq!(text_for("fr", text), english(text));
        assert_eq!(text_for("", text), english(text));
    }

    #[test]
    fn every_sentence_names_its_subject_in_both_languages() {
        for text in [
            CompanionText::Differs("x.xmp"),
            CompanionText::Unreadable("x.xmp"),
            CompanionText::LeftBehind("x.xmp"),
            CompanionText::AlreadyThere("x.xmp"),
            CompanionText::NotReturned("x.xmp"),
            CompanionText::AtDestination("x.xmp"),
            CompanionText::StillInSource("x.xmp"),
            CompanionText::NotRecycled("x.xmp"),
            CompanionText::RecycleUnconfirmed("x.xmp"),
            CompanionText::PhotoNotRecycled("x.xmp"),
            CompanionText::PhotoFilesHeading("x.xmp"),
            CompanionText::PhotoFilesRetry {
                operation: "Move",
                count: "x.xmp",
            },
            CompanionText::PhotoFilesRestore("x.xmp"),
        ] {
            assert!(english(text).contains("x.xmp"), "{text:?}");
            assert!(vietnamese(text).contains("x.xmp"), "{text:?}");
            assert_ne!(english(text), vietnamese(text), "{text:?}");
        }
    }
}
