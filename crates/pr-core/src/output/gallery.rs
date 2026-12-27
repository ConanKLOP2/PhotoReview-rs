//! Rust-only (no C# counterpart): the files of a web gallery.
//!
//! One static `index.html` that works from disk: thumbnails that are plain links to their pictures, and on top of
//! that a lightbox when scripts run. Style and script are inlined and allowed by their hashes only; the page names no
//! external address.

use std::fmt::Write as _;

use crate::session::store::sha256;
use crate::text::base64;

const CSS: &str = include_str!("gallery.css");
const JS: &str = include_str!("gallery.js");

/// One photo of the gallery. The file names are paths relative to the page, with `/` between folders.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GalleryItem {
    pub thumb: String,
    pub picture: String,
    /// Size of the picture in pixels; zero when not known.
    pub width: u32,
    pub height: u32,
    pub caption: Option<String>,
}

/// The words of the page, in the language named by `language` (`en`, `vi`).
#[derive(Debug, Clone, Copy)]
pub struct GalleryTexts<'a> {
    pub close: &'a str,
    pub next: &'a str,
    pub previous: &'a str,
    pub language: &'a str,
}

/// The text of `index.html`.
#[must_use]
pub fn build(title: &str, items: &[GalleryItem], texts: &GalleryTexts<'_>) -> String {
    let title = escape(title);
    let language = escape(texts.language);
    let style_hash = base64::encode(&sha256(CSS.as_bytes()));
    let script_hash = base64::encode(&sha256(JS.as_bytes()));
    let mut page = format!(
        "<!DOCTYPE html>\n<html lang=\"{language}\">\n<head>\n<meta charset=\"utf-8\">\n\
         <meta http-equiv=\"Content-Security-Policy\" content=\"default-src 'none'; img-src 'self' file: data:; \
         style-src 'sha256-{style_hash}'; script-src 'sha256-{script_hash}'\">\n\
         <meta name=\"viewport\" content=\"width=device-width, initial-scale=1\">\n\
         <title>{title}</title>\n<style>{CSS}</style>\n</head>\n<body>\n"
    );
    if !title.is_empty() {
        // Writing to a String cannot fail.
        let _ = writeln!(page, "<h1 dir=\"auto\">{title}</h1>");
    }
    page.push_str("<main>\n");
    for (index, item) in items.iter().enumerate() {
        push_item(&mut page, index, item);
    }
    page.push_str("</main>\n");
    let _ = write!(
        page,
        "<dialog id=\"box\">\n<button type=\"button\" id=\"close\">{}</button>\n<img id=\"full\" alt=\"\">\n\
         <p id=\"caption\" dir=\"auto\"></p>\n<nav>\n<button type=\"button\" id=\"previous\">{}</button>\n\
         <button type=\"button\" id=\"next\">{}</button>\n</nav>\n</dialog>\n<script>{JS}</script>\n</body>\n</html>\n",
        escape(texts.close),
        escape(texts.previous),
        escape(texts.next),
    );
    page
}

fn push_item(page: &mut String, index: usize, item: &GalleryItem) {
    let caption = item.caption.as_deref().filter(|text| !text.is_empty()).map(escape);
    let alt = caption.clone().unwrap_or_else(|| (index + 1).to_string());
    let size = if item.width > 0 && item.height > 0 {
        format!(" width=\"{}\" height=\"{}\"", item.width, item.height)
    } else {
        String::new()
    };
    // Writing to a String cannot fail.
    let _ = write!(
        page,
        "<figure>\n<a href=\"{}\"><img src=\"{}\" alt=\"{alt}\"{size} loading=\"lazy\" decoding=\"async\"></a>\n",
        link(&item.picture),
        link(&item.thumb),
    );
    if let Some(caption) = caption {
        let _ = writeln!(page, "<figcaption dir=\"auto\">{caption}</figcaption>");
    }
    page.push_str("</figure>\n");
}

/// `path` as a relative link: every byte that could start a scheme, a query or leave the attribute is percent-encoded.
fn link(path: &str) -> String {
    let mut text = String::with_capacity(path.len());
    for byte in path.trim_start_matches('/').bytes() {
        if byte.is_ascii_alphanumeric() || b"._-~/".contains(&byte) {
            text.push(char::from(byte));
        } else {
            let _ = write!(text, "%{byte:02X}");
        }
    }
    text
}

/// `value` for element content and for a quoted attribute.
fn escape(value: &str) -> String {
    let mut text = String::with_capacity(value.len());
    for character in value.chars() {
        match character {
            '&' => text.push_str("&amp;"),
            '<' => text.push_str("&lt;"),
            '>' => text.push_str("&gt;"),
            '"' => text.push_str("&quot;"),
            '\'' => text.push_str("&#39;"),
            '\0' => text.push('\u{FFFD}'),
            other => text.push(other),
        }
    }
    text
}
