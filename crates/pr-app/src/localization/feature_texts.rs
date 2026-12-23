//! The shared Rust-only en/vi text table of the Lightroom-style features (`docs/LIGHTROOM-PLAN.md`): the language
//! catalogs (`assets/languages/*.json`) are synced from C# and have no keys for them. English and Vietnamese by the
//! current UI language code, English for every other language (like `theme::texts`). A sidecar is called the same as in
//! `pr_core::file_actions::companion_texts` ("sidecar" / "tệp đi kèm").

/// Which value a key changed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ValueText {
    Rating,
    Flag,
    Label,
}

/// Which sentence. A `&str` named `detail` is the message of the system or of the XMP parser, in its own language.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FeatureText<'a> {
    /// A change was not saved; `reason` is one of the sentences below.
    NotSaved {
        value: ValueText,
        file: &'a str,
        reason: &'a str,
    },
    /// Reason: a JPEG without a same-name RAW.
    LoneJpeg,
    /// Reason: DNG, TIFF, PNG, HEIC and every other format.
    ReadOnlyFormat,
    /// Reason: `<base>.xmp` belongs to the image `<base>`.
    SidecarOfAnotherImage,
    /// Reason: the sidecar is marked read-only.
    ReadOnlySidecar,
    /// Reason: the photo is gone.
    PhotoMissing,
    /// Reason: two sidecars differ only in letter case.
    AmbiguousSidecar,
    /// Reason: another program kept changing the sidecar.
    SidecarBusy,
    /// Reason: the sidecar is refused by the parser and left as it is.
    BadSidecar { detail: &'a str },
    /// Reason: no backup, so nothing was changed.
    NoBackup { detail: &'a str },
    /// Reason: any other failure.
    Failed { detail: &'a str },
    /// Reason: a failed swap left the content in another file, named by `kept`.
    Stranded { kept: &'a str, detail: &'a str },
    /// A file action or held keys were dropped, because the photo they were meant for is no longer certain.
    ActionNotRun,
    /// Title of the dialog that names the changes that failed while the window was closing.
    NotSavedTitle,
    /// Compare is zoomed past the preview of `files` and no full-resolution image can be shown.
    PreviewOnly { files: &'a str },
}

/// The English sentence.
pub fn english(text: FeatureText<'_>) -> String {
    match text {
        FeatureText::NotSaved { value, file, reason } => {
            let value = match value {
                ValueText::Rating => "Rating",
                ValueText::Flag => "Flag",
                ValueText::Label => "Colour label",
            };
            format!("{value} of {file} was not saved: {reason}")
        }
        FeatureText::LoneJpeg => {
            "a JPEG without a RAW file of the same name cannot be rated yet. The photo was not changed.".to_owned()
        }
        FeatureText::ReadOnlyFormat => "this file format is read-only.".to_owned(),
        FeatureText::SidecarOfAnotherImage => "the sidecar with this name belongs to another image.".to_owned(),
        FeatureText::ReadOnlySidecar => "the sidecar is read-only.".to_owned(),
        FeatureText::PhotoMissing => "the photo no longer exists.".to_owned(),
        FeatureText::AmbiguousSidecar => "several sidecars differ only in letter case.".to_owned(),
        FeatureText::SidecarBusy => "another program is changing the sidecar.".to_owned(),
        FeatureText::BadSidecar { detail } => format!("the sidecar was left as it is ({detail})."),
        FeatureText::NoBackup { detail } => format!("no backup of the sidecar could be made ({detail})."),
        FeatureText::Failed { detail } => format!("{detail}."),
        FeatureText::Stranded { kept, detail } => {
            format!("the sidecar could not be replaced ({detail}). Its content is kept in {kept}.")
        }
        FeatureText::ActionNotRun => {
            "Not done: the photo these keys were meant for could not be told for sure, so they were skipped.".to_owned()
        }
        FeatureText::NotSavedTitle => "Not saved".to_owned(),
        FeatureText::PreviewOnly { files } => format!("Preview only: {files}"),
    }
}

/// The Vietnamese sentence.
pub fn vietnamese(text: FeatureText<'_>) -> String {
    match text {
        FeatureText::NotSaved { value, file, reason } => {
            let value = match value {
                ValueText::Rating => "số sao",
                ValueText::Flag => "cờ",
                ValueText::Label => "nhãn màu",
            };
            format!("Chưa lưu được {value} của {file}: {reason}")
        }
        FeatureText::LoneJpeg => {
            "ảnh JPEG không có tệp RAW cùng tên thì chưa xếp hạng được. Ảnh không bị thay đổi.".to_owned()
        }
        FeatureText::ReadOnlyFormat => "định dạng tệp này chỉ đọc được.".to_owned(),
        FeatureText::SidecarOfAnotherImage => "tệp đi kèm mang tên này thuộc về một ảnh khác.".to_owned(),
        FeatureText::ReadOnlySidecar => "tệp đi kèm đang ở chế độ chỉ đọc.".to_owned(),
        FeatureText::PhotoMissing => "ảnh không còn tồn tại.".to_owned(),
        FeatureText::AmbiguousSidecar => "có nhiều tệp đi kèm chỉ khác nhau chữ hoa, chữ thường.".to_owned(),
        FeatureText::SidecarBusy => "một chương trình khác đang thay đổi tệp đi kèm.".to_owned(),
        FeatureText::BadSidecar { detail } => format!("tệp đi kèm được giữ nguyên ({detail})."),
        FeatureText::NoBackup { detail } => format!("không sao lưu được tệp đi kèm ({detail})."),
        FeatureText::Failed { detail } => format!("{detail}."),
        FeatureText::Stranded { kept, detail } => {
            format!("không thay được tệp đi kèm ({detail}). Nội dung của nó đang nằm trong {kept}.")
        }
        FeatureText::ActionNotRun => {
            "Chưa thực hiện: không chắc các phím này dành cho ảnh nào nên đã bỏ qua.".to_owned()
        }
        FeatureText::NotSavedTitle => "Chưa lưu được".to_owned(),
        FeatureText::PreviewOnly { files } => format!("Chỉ có bản xem trước: {files}"),
    }
}

/// The sentence for a language code (`"vi"`, `"vi-VN"`, any case = Vietnamese; everything else English).
pub fn text_for(language_code: &str, text: FeatureText<'_>) -> String {
    let primary = language_code.trim().split(['-', '_']).next().unwrap_or("");
    if primary.eq_ignore_ascii_case("vi") {
        vietnamese(text)
    } else {
        english(text)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every sentence, with arguments that can be searched for.
    fn all() -> Vec<FeatureText<'static>> {
        let not_saved = |value| FeatureText::NotSaved {
            value,
            file: "F.cr3",
            reason: "R.",
        };
        vec![
            not_saved(ValueText::Rating),
            not_saved(ValueText::Flag),
            not_saved(ValueText::Label),
            FeatureText::LoneJpeg,
            FeatureText::ReadOnlyFormat,
            FeatureText::SidecarOfAnotherImage,
            FeatureText::ReadOnlySidecar,
            FeatureText::PhotoMissing,
            FeatureText::AmbiguousSidecar,
            FeatureText::SidecarBusy,
            FeatureText::BadSidecar { detail: "D" },
            FeatureText::NoBackup { detail: "D" },
            FeatureText::Failed { detail: "D" },
            FeatureText::Stranded { kept: "K", detail: "D" },
            FeatureText::ActionNotRun,
            FeatureText::NotSavedTitle,
            FeatureText::PreviewOnly { files: "F.cr3" },
        ]
    }

    #[test]
    fn every_sentence_has_its_own_english_and_vietnamese_text_with_its_arguments() {
        let mut seen = std::collections::HashSet::new();
        for text in all() {
            let (en, vi) = (english(text), vietnamese(text));
            // `Failed` is only the message of the system, in its own language.
            if !matches!(text, FeatureText::Failed { .. }) {
                assert_ne!(en, vi, "{text:?}");
                assert!(seen.insert(en.clone()) && seen.insert(vi.clone()), "{text:?}");
            }
            for sentence in [en, vi] {
                match text {
                    FeatureText::NotSaved { file, reason, .. } => {
                        assert!(sentence.contains(file) && sentence.ends_with(reason), "{sentence}");
                    }
                    FeatureText::BadSidecar { detail }
                    | FeatureText::NoBackup { detail }
                    | FeatureText::Failed { detail } => assert!(sentence.contains(detail), "{sentence}"),
                    FeatureText::Stranded { kept, detail } => {
                        assert!(sentence.contains(kept) && sentence.contains(detail), "{sentence}");
                    }
                    FeatureText::PreviewOnly { files } => assert!(sentence.ends_with(files), "{sentence}"),
                    _ => {}
                }
            }
        }
    }

    #[test]
    fn vietnamese_is_picked_by_the_primary_language_code() {
        for code in ["vi", "VI-vn", " vi_VN "] {
            assert_eq!(
                text_for(code, FeatureText::PhotoMissing),
                vietnamese(FeatureText::PhotoMissing)
            );
        }
        for code in ["en", "de", "", "vie"] {
            assert_eq!(
                text_for(code, FeatureText::PhotoMissing),
                english(FeatureText::PhotoMissing)
            );
        }
    }
}
