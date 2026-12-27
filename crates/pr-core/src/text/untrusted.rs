//! Rust-only, no C# counterpart: cleaning of text that comes from photos, file names, metadata, collection names or a
//! model before it leaves the process or is shown. Such text is data.

const ELLIPSIS: char = '\u{2026}';

/// Characters that show nothing and can reorder or hide what follows.
fn is_invisible(c: char) -> bool {
    matches!(
        c,
        '\u{00AD}'
            | '\u{034F}'
            | '\u{061C}'
            | '\u{115F}'
            | '\u{1160}'
            | '\u{180E}'
            | '\u{200B}'..='\u{200F}'
            | '\u{202A}'..='\u{202E}'
            | '\u{2060}'..='\u{2064}'
            | '\u{2066}'..='\u{206F}'
            | '\u{3164}'
            | '\u{FEFF}'
            | '\u{FFA0}'
            | '\u{FFF9}'..='\u{FFFB}'
            // Tag characters: invisible copies of ASCII.
            | '\u{E0000}'..='\u{E007F}'
    )
}

/// Variation selectors choose how the character before them looks. A run of them shows nothing and can carry data.
fn is_variation_selector(c: char) -> bool {
    matches!(c, '\u{FE00}'..='\u{FE0F}' | '\u{E0100}'..='\u{E01EF}')
}

/// Whether a variation selector after `c` can change how something looks.
fn takes_selector(c: char) -> bool {
    !(c.is_whitespace() || is_invisible(c) || is_variation_selector(c))
}

/// Whether `text` holds what a reader does not see: control characters, bidirectional embeddings, overrides and
/// isolates, tag characters other than the three flags, or a variation selector with nothing to vary. Such a path can
/// only be given out exactly by giving that out too. Joiners and direction marks are not counted: names in emoji or
/// right-to-left scripts hold them.
pub fn has_hidden_text(text: &str) -> bool {
    let text = TAG_FLAGS
        .iter()
        .fold(text.to_owned(), |text, flag| text.replace(flag, "\u{1F3F4}"));
    let mut base = false;
    text.chars().any(|c| {
        let hidden = if is_variation_selector(c) {
            !base
        } else {
            c.is_control() || matches!(c, '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}' | '\u{E0000}'..='\u{E007F}')
        };
        base = takes_selector(c);
        hidden
    })
}

/// The three flags written with tag characters that Unicode recommends: England, Scotland and Wales.
const TAG_FLAGS: [&str; 3] = [
    "\u{1F3F4}\u{E0067}\u{E0062}\u{E0065}\u{E006E}\u{E0067}\u{E007F}",
    "\u{1F3F4}\u{E0067}\u{E0062}\u{E0073}\u{E0063}\u{E0074}\u{E007F}",
    "\u{1F3F4}\u{E0067}\u{E0062}\u{E0077}\u{E006C}\u{E0073}\u{E007F}",
];

/// Control characters and the Unicode line and paragraph separators, which break a line too.
fn is_break(c: char) -> bool {
    c.is_control() || matches!(c, '\u{2028}' | '\u{2029}')
}

/// `text` on one line: each run of control characters is one space, invisible characters are gone (of the variation
/// selectors, one after a visible character stays), the ends are trimmed. At most `max_chars` characters; a cut text
/// ends with an ellipsis inside that limit.
pub fn clean_text(text: &str, max_chars: usize) -> String {
    clean(text, max_chars, false)
}

/// [`clean_text`] that keeps line feeds: a run of control characters that holds one is a single line feed.
pub fn clean_lines(text: &str, max_chars: usize) -> String {
    clean(text, max_chars, true)
}

fn clean(text: &str, max_chars: usize, keep_line_feeds: bool) -> String {
    let mut out = String::new();
    // The line feed or space the current run of control characters stands for.
    let mut pending = None;
    for c in text.chars().filter(|c| !is_invisible(*c)) {
        if is_break(c) {
            if keep_line_feeds && c == '\n' {
                pending = Some('\n');
            } else {
                pending.get_or_insert(' ');
            }
            continue;
        }
        if is_variation_selector(c) {
            if pending.is_none() && out.chars().next_back().is_some_and(takes_selector) {
                out.push(c);
            }
            continue;
        }
        out.extend(pending.take());
        out.push(c);
    }
    let trimmed = out.trim();
    if trimmed.chars().nth(max_chars).is_none() {
        return trimmed.to_owned();
    }
    let Some(kept) = max_chars.checked_sub(1) else {
        return String::new();
    };
    let mut cut: String = trimmed.chars().take(kept).collect();
    cut.push(ELLIPSIS);
    cut
}

#[cfg(test)]
mod tests {
    use super::{clean_lines, clean_text, has_hidden_text};

    #[test]
    fn clean_text_removes_a_bidi_override_from_a_name() {
        assert_eq!(clean_text("photo\u{202E}gpj.exe", 100), "photogpj.exe");
    }

    #[test]
    fn clean_text_removes_every_listed_invisible_character() {
        for c in [
            '\u{061C}',
            '\u{200B}',
            '\u{200F}',
            '\u{202A}',
            '\u{202E}',
            '\u{2060}',
            '\u{2064}',
            '\u{2066}',
            '\u{2069}',
            '\u{FEFF}',
            '\u{E0041}',
            '\u{00AD}',
            '\u{034F}',
            '\u{115F}',
            '\u{1160}',
            '\u{180E}',
            '\u{206A}',
            '\u{206F}',
            '\u{3164}',
            '\u{FFA0}',
            '\u{FFF9}',
            '\u{FFFB}',
        ] {
            assert_eq!(clean_text(&format!("a{c}b"), 10), "ab", "U+{:04X}", u32::from(c));
        }
    }

    #[test]
    fn clean_text_makes_each_run_of_control_characters_one_space() {
        assert_eq!(clean_text("a\0b", 10), "a b");
        assert_eq!(clean_text("a\r\n\r\n\tb\u{2028}c", 20), "a b c");
        assert_eq!(clean_text("a\u{2029}b", 10), "a b");
        assert_eq!(clean_text("a\r\u{200B}\nb", 10), "a b");
        assert_eq!(clean_text("\r\n a \0", 10), "a");
    }

    #[test]
    fn clean_text_cuts_between_characters_with_an_ellipsis_inside_the_limit() {
        assert_eq!(clean_text("Ảnh đẹp", 7), "Ảnh đẹp");
        assert_eq!(clean_text("Ảnh đẹp", 6), "Ảnh đ\u{2026}");
        assert_eq!(clean_text("ab", 1), "\u{2026}");
        assert_eq!(clean_text("ab", 0), "");
        assert_eq!(clean_text("", 0), "");
    }

    #[test]
    fn clean_text_keeps_one_variation_selector_after_a_visible_character() {
        for kept in ["\u{261D}\u{FE0F}", "1\u{FE0F}\u{20E3}", "\u{845B}\u{E0100}"] {
            assert_eq!(clean_text(kept, 10), kept);
        }
        assert_eq!(clean_text("a\u{E0148}\u{E0159}\u{FE00}b", 10), "a\u{E0148}b");
        assert_eq!(clean_text("a\u{FE0F}\u{200B}\u{FE0F}", 10), "a\u{FE0F}");
        assert_eq!(clean_text("\u{FE0F}a \u{E0100}b\n\u{FE01}c", 20), "a b c");
    }

    #[test]
    fn hidden_text_is_tags_bidi_controls_and_selectors_with_nothing_to_vary() {
        for hidden in [
            "a\u{E0041}.jpg",
            "\u{1F3F4}\u{E0068}\u{E0069}\u{E007F}.jpg",
            "\u{1F3F4}\u{E0067}\u{E0062}\u{E0073}\u{E0063}\u{E0074}\u{E007F}\u{E0041}.jpg",
            "a\u{202A}.jpg",
            "a\u{202E}.jpg",
            "a\u{2066}.jpg",
            "a\u{2069}.jpg",
            "a\0.jpg",
            "a\u{E0100}\u{E0101}.jpg",
            "a\u{FE0F}\u{FE0F}.jpg",
            "a \u{FE0F}.jpg",
            "\u{FE0F}a.jpg",
        ] {
            assert!(has_hidden_text(hidden), "{hidden:?}");
        }
        for plain in [
            r"D:\Photos\a.jpg",
            "\u{845B}\u{E0100}.jpg",
            "\u{2764}\u{FE0F}\u{200D}\u{1F525}.jpg",
            "a\u{200C}\u{200E}\u{200F}.jpg",
            "\u{1F3F4}\u{E0067}\u{E0062}\u{E0065}\u{E006E}\u{E0067}\u{E007F}.jpg",
            "trip \u{1F3F4}\u{E0067}\u{E0062}\u{E0073}\u{E0063}\u{E0074}\u{E007F}.jpg",
            "\u{1F3F4}\u{E0067}\u{E0062}\u{E0077}\u{E006C}\u{E0073}\u{E007F}.jpg",
        ] {
            assert!(!has_hidden_text(plain), "{plain:?}");
        }
    }

    #[test]
    fn clean_lines_keeps_single_line_feeds() {
        assert_eq!(clean_lines("\na\r\n\r\nb\tc\nd\u{202E}\n", 20), "a\nb c\nd");
        assert_eq!(clean_lines("ab\ncd", 4), "ab\n\u{2026}");
    }
}
