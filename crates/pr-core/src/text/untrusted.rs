//! Rust-only, no C# counterpart: cleaning of text that comes from photos, file names, metadata, collection names or a
//! model before it leaves the process or is shown. Such text is data.

const ELLIPSIS: char = '\u{2026}';

/// Characters that show nothing and can reorder or hide what follows.
fn is_invisible(c: char) -> bool {
    matches!(
        c,
        '\u{061C}'
            | '\u{200B}'..='\u{200F}'
            | '\u{202A}'..='\u{202E}'
            | '\u{2060}'..='\u{2064}'
            | '\u{2066}'..='\u{2069}'
            | '\u{FEFF}'
            // Tag characters: invisible copies of ASCII.
            | '\u{E0000}'..='\u{E007F}'
    )
}

/// Control characters and the Unicode line and paragraph separators, which break a line too.
fn is_break(c: char) -> bool {
    c.is_control() || matches!(c, '\u{2028}' | '\u{2029}')
}

/// `text` on one line: each run of control characters is one space, invisible characters are gone, the ends are
/// trimmed. At most `max_chars` characters; a cut text ends with an ellipsis inside that limit.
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
    use super::{clean_lines, clean_text};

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
    fn clean_lines_keeps_single_line_feeds() {
        assert_eq!(clean_lines("\na\r\n\r\nb\tc\nd\u{202E}\n", 20), "a\nb c\nd");
        assert_eq!(clean_lines("ab\ncd", 4), "ab\n\u{2026}");
    }
}
