//! Rust-only text table for the appearance labels. The language catalogs (`assets/languages/*.json`) are synced from C# and have no
//! keys for these labels yet, so the text comes from this small table: English and Vietnamese, chosen by the current UI language
//! (`pr_l10n::localizer::Localizer::current().code()`), English for every other language. When C# adds catalog keys (see the
//! upstream request of the theme work) this table goes away.

use super::ThemeChoice;

/// Which label.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AppearanceText {
    /// The combo label ("Appearance").
    Label,
    /// One entry of the combo.
    Choice(ThemeChoice),
}

/// Every label, for tests and for listing the combo.
pub const ALL_TEXTS: [AppearanceText; 5] = [
    AppearanceText::Label,
    AppearanceText::Choice(ThemeChoice::IosAuto),
    AppearanceText::Choice(ThemeChoice::IosLight),
    AppearanceText::Choice(ThemeChoice::IosDark),
    AppearanceText::Choice(ThemeChoice::ClassicDark),
];

/// The English text.
pub const fn english(text: AppearanceText) -> &'static str {
    match text {
        AppearanceText::Label => "Appearance",
        AppearanceText::Choice(ThemeChoice::IosAuto) => "iOS (follow Windows)",
        AppearanceText::Choice(ThemeChoice::IosLight) => "iOS light",
        AppearanceText::Choice(ThemeChoice::IosDark) => "iOS dark",
        AppearanceText::Choice(ThemeChoice::ClassicDark) => "Classic dark",
    }
}

/// The Vietnamese text.
pub const fn vietnamese(text: AppearanceText) -> &'static str {
    match text {
        AppearanceText::Label => "Giao diện",
        AppearanceText::Choice(ThemeChoice::IosAuto) => "iOS (theo Windows)",
        AppearanceText::Choice(ThemeChoice::IosLight) => "iOS sáng",
        AppearanceText::Choice(ThemeChoice::IosDark) => "iOS tối",
        AppearanceText::Choice(ThemeChoice::ClassicDark) => "Cổ điển tối",
    }
}

/// The text for a language code (`"vi"`, `"vi-VN"`, any case = Vietnamese; everything else English).
pub fn text_for(language_code: &str, text: AppearanceText) -> &'static str {
    let code = language_code.trim();
    let primary = code.split(['-', '_']).next().unwrap_or("");
    if primary.eq_ignore_ascii_case("vi") {
        vietnamese(text)
    } else {
        english(text)
    }
}

/// The text in the current UI language.
pub fn text(text: AppearanceText) -> &'static str {
    let localizer = pr_l10n::localizer::Localizer::current();
    text_for(localizer.code(), text)
}

/// The combo entries in [`ThemeChoice::ALL`] order, in the current UI language.
pub fn choice_labels() -> Vec<String> {
    ThemeChoice::ALL
        .into_iter()
        .map(|c| text(AppearanceText::Choice(c)).to_owned())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn english_is_the_fallback_and_vietnamese_is_picked_by_code() {
        assert_eq!(text_for("en", AppearanceText::Label), "Appearance");
        assert_eq!(text_for("de", AppearanceText::Label), "Appearance");
        assert_eq!(text_for("", AppearanceText::Label), "Appearance");
        assert_eq!(text_for("vi", AppearanceText::Label), "Giao diện");
        assert_eq!(text_for("VI-vn", AppearanceText::Label), "Giao diện");
        assert_eq!(
            text_for("vi_VN", AppearanceText::Choice(ThemeChoice::IosDark)),
            "iOS tối"
        );
        assert_eq!(
            text_for("vietnam", AppearanceText::Label),
            "Appearance",
            "only the primary subtag vi"
        );
    }

    #[test]
    fn every_label_exists_in_both_languages_and_is_distinct() {
        for t in ALL_TEXTS {
            assert!(!english(t).is_empty() && !vietnamese(t).is_empty());
        }
        let mut en: Vec<_> = ALL_TEXTS.iter().map(|t| english(*t)).collect();
        en.sort_unstable();
        en.dedup();
        assert_eq!(en.len(), ALL_TEXTS.len());
        assert_eq!(
            english(AppearanceText::Choice(ThemeChoice::IosAuto)),
            "iOS (follow Windows)"
        );
    }

    #[test]
    fn choice_labels_follow_the_combo_order() {
        let labels = choice_labels();
        assert_eq!(labels.len(), ThemeChoice::ALL.len());
        // The ambient language may be changed by another test: compare with the same lookup, not with English.
        assert_eq!(labels[0], text(AppearanceText::Choice(ThemeChoice::IosAuto)));
        assert_eq!(labels[3], text(AppearanceText::Choice(ThemeChoice::ClassicDark)));
    }
}
