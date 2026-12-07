//! Display-only text rules of the Settings window (UI review 2026-12-07, [ADR](../../../../../docs/adr/ADR-D-2026-12-07-settings-ui-divergences.md)): no C# source,
//! these are intentional divergences. Declarations, settings and catalogs keep the original strings; only what a control shows changes. Pure.

use pr_l10n::tr;

/// The character that marks a cut text.
const ELLIPSIS: char = '\u{2026}';
/// The longest run without white space a warning line may show (a longer one cannot wrap and is clipped by the control).
const MAX_TOKEN_CHARS: usize = 40;
/// The longest warning text before the list of names is cut.
const MAX_WARNING_CHARS: usize = 300;

/// The text a page control shows for its declared `text`: a group box whose caption repeats a page title (General, Display, Performance, Diagnostics) shows none,
/// and the second half of the C# Shortcuts header (lower case on purpose in the catalog) starts with a capital because it is a line of its own here.
pub fn shown_text(is_group_box: bool, text: &str) -> String {
    if is_group_box
        && [
            tr::settings_nav_general(),
            tr::settings_nav_display(),
            tr::settings_nav_performance(),
            tr::settings_nav_diagnostics(),
        ]
        .iter()
        .any(|title| title == text)
    {
        return String::new();
    }
    if text == tr::settings_group_shortcuts_hint() {
        return capitalized(text);
    }
    text.to_owned()
}

/// `text` with its first character in upper case.
fn capitalized(text: &str) -> String {
    let mut chars = text.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().chain(chars).collect(),
        None => String::new(),
    }
}

/// `text` in at most `max_chars` characters, the last one being an ellipsis when something was cut.
pub fn elide(text: &str, max_chars: usize) -> String {
    if text.chars().count() <= max_chars {
        return text.to_owned();
    }
    let mut out: String = text.chars().take(max_chars.saturating_sub(1)).collect();
    if max_chars > 0 {
        out.push(ELLIPSIS);
    }
    out
}

/// A warning line that fits its control: every run without white space is at most 40 characters (a comma or full stop that ends it is kept after the cut, so
/// the list of names stays separated), and a text longer than 300 characters is cut after the last whole name before the limit (`", …"`), else at the limit.
/// White space and line breaks are kept.
pub fn compact_warning(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for piece in text.split_inclusive(char::is_whitespace) {
        let token = piece.trim_end_matches(char::is_whitespace);
        let word = token.strip_suffix([',', '.']).unwrap_or(token);
        out.push_str(&elide(word, MAX_TOKEN_CHARS));
        out.push_str(&piece[word.len()..]);
    }
    let Some((limit, _)) = out.char_indices().nth(MAX_WARNING_CHARS) else {
        return out;
    };
    match out[..limit].rfind(", ") {
        Some(separator) => {
            out.truncate(separator + 2);
        }
        None => out.truncate(limit),
    }
    out.push(ELLIPSIS);
    out
}

/// A sentence that ends with a cut name reads `"name…"`, not `"name…."`: the full stop after an ellipsis is dropped.
pub fn without_stop_after_ellipsis(mut sentence: String) -> String {
    if sentence.ends_with("\u{2026}.") {
        sentence.pop();
    }
    sentence
}
