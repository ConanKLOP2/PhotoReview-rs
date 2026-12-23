//! Rust-only texts of the sidecar carrying (`docs/LIGHTROOM-PLAN.md` R4a): the language catalogs are synced from C# and have
//! no keys for them. English and Vietnamese by the current UI language code, English for every other language. They stay
//! here because `pr-core` itself writes these sentences; the texts only the app shows are in `pr-app`
//! `localization::feature_texts` (PR R5a), with the same Vietnamese words for the same things.

use super::types::CompanionReport;
use crate::text::dotnet_path::get_file_name;

/// Which sentence. Unless a variant says otherwise, the `&str` is a path, or file names joined with ", ".
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CompanionText<'a> {
    /// The action stopped: the destination holds another file under a sidecar's name.
    Differs(&'a str),
    /// The action stopped: a sidecar was listed but cannot be inspected.
    Unreadable(&'a str),
    /// The rename stopped: another file holds a sidecar's new name.
    RenameDiffers(&'a str),
    /// The rename stopped: a sidecar was listed but cannot be inspected.
    RenameUnreadable(&'a str),
    /// Note after an action: sidecars that stay because another photo owns them too, or they are ambiguous.
    LeftBehind(&'a str),
    /// Note after a rename: these sidecars keep the old name, the new one is not free for them.
    NameTaken(&'a str),
    /// Note after an action: the destination already holds the identical file, so the source one stays.
    AlreadyThere(&'a str),
    /// Note after a Move or Copy: the photo now shares or takes over these files that were at the destination.
    TakenOver(&'a str),
    /// Note after a Move or Copy: a RAW at the destination shares these sidecars of the photo.
    SharedThere(&'a str),
    /// Note after an undo: the photo is back, these sidecars are not.
    NotReturned(&'a str),
    /// Note after a failed action: these files are at the destination and could not be taken back.
    AtDestination(&'a str),
    /// Note after a failed Move: the photo left, these sidecars did not.
    StillInSource(&'a str),
    /// Note after a failed rename: these files already have their new names.
    AlreadyRenamed(&'a str),
    /// Note after a failed rename: these files still have their old names.
    NotRenamed(&'a str),
    /// Note after a Delete: these sidecars stay, the Recycle Bin could not take them.
    NotRecycled(&'a str),
    /// Note after a Delete: these sidecars are gone but may not be in the Recycle Bin.
    RecycleUnconfirmed(&'a str),
    /// Recovery retry refused: the photo of these sidecars is not proven to be in the Recycle Bin.
    PhotoNotRecycled(&'a str),
    /// Recovery window: why a Delete with only sidecars left offers no Retry.
    SidecarsHeld(&'a str),
    /// Recovery window: what to do about [`CompanionText::SidecarsHeld`].
    SidecarsHeldAction(&'a str),
    /// Recovery window: the heading over one photo and its sidecars. The `&str` is the number of files.
    PhotoFilesHeading(&'a str),
    /// Recovery window: the question before a retry of one photo and its sidecars.
    PhotoFilesRetry { operation: &'a str, count: &'a str },
    /// Recovery window: the question before restoring one photo and its sidecars. The `&str` is the number of files.
    PhotoFilesRestore(&'a str),
}

/// What to tell the user about the sidecars that did not travel with an action; `None` when all did or there were none.
pub fn report_notice(language_code: &str, report: &CompanionReport) -> Option<String> {
    let names = |paths: &[String]| {
        paths
            .iter()
            .map(|path| get_file_name(path))
            .collect::<Vec<_>>()
            .join(", ")
    };
    let left = names(&report.left_behind);
    let taken = names(&report.name_taken);
    let there = names(&report.already_there);
    let adopted = names(&report.adopted);
    let shared = names(&report.shared_there);
    let kept = names(&report.not_recycled);
    let gone = names(&report.recycle_unconfirmed);
    let parts: Vec<String> = [
        (&left, CompanionText::LeftBehind(&left)),
        (&taken, CompanionText::NameTaken(&taken)),
        (&there, CompanionText::AlreadyThere(&there)),
        (&adopted, CompanionText::TakenOver(&adopted)),
        (&shared, CompanionText::SharedThere(&shared)),
        (&kept, CompanionText::NotRecycled(&kept)),
        (&gone, CompanionText::RecycleUnconfirmed(&gone)),
    ]
    .into_iter()
    .filter(|(names, _)| !names.is_empty())
    .map(|(_, sentence)| text_for(language_code, sentence))
    .collect();
    (!parts.is_empty()).then(|| parts.join(" "))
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
        CompanionText::RenameDiffers(path) => {
            format!("A different sidecar already has the new name: {path}. Nothing was renamed.")
        }
        CompanionText::RenameUnreadable(path) => {
            format!("The sidecar cannot be read: {path}. Nothing was renamed.")
        }
        CompanionText::LeftBehind(names) => {
            format!("Sidecar left in place (shared with another photo or ambiguous): {names}.")
        }
        CompanionText::NameTaken(names) => {
            format!(
                "Sidecar kept under the old name (under the new name it would belong to another photo or be shared with \
                 one): {names}."
            )
        }
        CompanionText::AlreadyThere(names) => {
            format!("The destination already has an identical sidecar, so this one stays: {names}.")
        }
        CompanionText::TakenOver(names) => {
            format!("Sidecar already at the destination is now shared or taken over by the photo: {names}.")
        }
        CompanionText::SharedThere(names) => {
            format!("Sidecar now shared with a RAW file at the destination: {names}.")
        }
        CompanionText::NotReturned(names) => {
            format!("The photo is back, but these sidecars could not be returned: {names}.")
        }
        CompanionText::AtDestination(names) => format!("Now in the destination folder: {names}."),
        CompanionText::StillInSource(names) => format!("Still in the source folder: {names}."),
        CompanionText::AlreadyRenamed(names) => format!("Already under the new name: {names}."),
        CompanionText::NotRenamed(names) => format!("Still under the old name: {names}."),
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
        CompanionText::SidecarsHeld(names) => {
            format!(
                "Only sidecar files are left to delete. Their photo is no longer in its folder and is not confirmed to be \
                 in the Recycle Bin, so they stay where they are: {names}."
            )
        }
        CompanionText::SidecarsHeldAction(names) => {
            format!("Look for the photo (also in the Recycle Bin), then dismiss; delete {names} yourself if not needed")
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
        CompanionText::RenameDiffers(path) => {
            format!("Đã có một tệp đi kèm khác nội dung mang tên mới: {path}. Chưa đổi tên gì.")
        }
        CompanionText::RenameUnreadable(path) => {
            format!("Không đọc được tệp đi kèm: {path}. Chưa đổi tên gì.")
        }
        CompanionText::LeftBehind(names) => {
            format!("Giữ nguyên tệp đi kèm (dùng chung với ảnh khác hoặc không xác định được): {names}.")
        }
        CompanionText::NameTaken(names) => {
            format!("Tệp đi kèm giữ tên cũ (nếu mang tên mới, nó sẽ thuộc về hoặc dùng chung với ảnh khác): {names}.")
        }
        CompanionText::AlreadyThere(names) => {
            format!("Nơi đến đã có tệp đi kèm giống hệt nên tệp này ở lại: {names}.")
        }
        CompanionText::TakenOver(names) => {
            format!("Tệp đi kèm đã có ở nơi đến nay được ảnh này dùng chung hoặc nhận luôn: {names}.")
        }
        CompanionText::SharedThere(names) => {
            format!("Tệp đi kèm nay dùng chung với một tệp RAW ở nơi đến: {names}.")
        }
        CompanionText::NotReturned(names) => {
            format!("Ảnh đã được trả về, nhưng không trả được các tệp đi kèm: {names}.")
        }
        CompanionText::AtDestination(names) => format!("Hiện đang ở thư mục đích: {names}."),
        CompanionText::StillInSource(names) => format!("Vẫn ở thư mục nguồn: {names}."),
        CompanionText::AlreadyRenamed(names) => format!("Đã mang tên mới: {names}."),
        CompanionText::NotRenamed(names) => format!("Vẫn mang tên cũ: {names}."),
        CompanionText::NotRecycled(names) => {
            format!("Giữ nguyên tệp đi kèm (không chuyển được vào Thùng rác): {names}.")
        }
        CompanionText::RecycleUnconfirmed(names) => {
            format!("Tệp đi kèm không còn nhưng có thể không nằm trong Thùng rác: {names}.")
        }
        CompanionText::PhotoNotRecycled(names) => {
            format!("Ảnh không còn trong thư mục và không thấy trong Thùng rác nên giữ nguyên tệp đi kèm: {names}.")
        }
        CompanionText::SidecarsHeld(names) => {
            format!(
                "Chỉ còn các tệp đi kèm chưa xoá. Ảnh của chúng không còn trong thư mục và không xác nhận được là đang \
                 ở Thùng rác nên chúng được giữ nguyên: {names}."
            )
        }
        CompanionText::SidecarsHeldAction(names) => {
            format!(
                "Tìm lại ảnh (kể cả trong Thùng rác) rồi xoá mục này khỏi danh sách; nếu không cần thì tự xoá {names}"
            )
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
    fn report_notice_names_every_kind_of_note_and_says_nothing_about_an_empty_report() {
        let mut report = CompanionReport::default();
        assert_eq!(report_notice("en", &report), None);

        report.left_behind = vec![r"C:\f\a.xmp".to_owned(), r"C:\f\b.acr".to_owned()];
        assert_eq!(
            report_notice("en", &report),
            Some(english(CompanionText::LeftBehind("a.xmp, b.acr")))
        );

        report.name_taken = vec![r"C:\f\n.xmp".to_owned()];
        report.already_there = vec![r"C:\f\c.xmp".to_owned()];
        report.adopted = vec![r"D:\g\f.xmp".to_owned()];
        report.shared_there = vec![r"C:\f\g.xmp".to_owned()];
        report.not_recycled = vec![r"C:\f\d.xmp".to_owned()];
        report.recycle_unconfirmed = vec![r"C:\f\e.xmp".to_owned()];
        let expected = [
            CompanionText::LeftBehind("a.xmp, b.acr"),
            CompanionText::NameTaken("n.xmp"),
            CompanionText::AlreadyThere("c.xmp"),
            CompanionText::TakenOver("f.xmp"),
            CompanionText::SharedThere("g.xmp"),
            CompanionText::NotRecycled("d.xmp"),
            CompanionText::RecycleUnconfirmed("e.xmp"),
        ]
        .map(vietnamese)
        .join(" ");
        assert_eq!(report_notice("vi", &report), Some(expected));
    }

    #[test]
    fn every_sentence_names_its_subject_in_both_languages() {
        for text in [
            CompanionText::Differs("x.xmp"),
            CompanionText::Unreadable("x.xmp"),
            CompanionText::RenameDiffers("x.xmp"),
            CompanionText::RenameUnreadable("x.xmp"),
            CompanionText::AlreadyRenamed("x.xmp"),
            CompanionText::NotRenamed("x.xmp"),
            CompanionText::SidecarsHeld("x.xmp"),
            CompanionText::SidecarsHeldAction("x.xmp"),
            CompanionText::LeftBehind("x.xmp"),
            CompanionText::NameTaken("x.xmp"),
            CompanionText::AlreadyThere("x.xmp"),
            CompanionText::TakenOver("x.xmp"),
            CompanionText::SharedThere("x.xmp"),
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
