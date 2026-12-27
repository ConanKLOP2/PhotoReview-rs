//! The web gallery page (Rust-only).

use pr_core::output::gallery::{GalleryItem, GalleryTexts, build};
use pr_core::session::store::sha256;
use pr_core::text::base64;

const TEXTS: GalleryTexts<'static> = GalleryTexts {
    close: "Đóng",
    next: "Ảnh sau",
    previous: "Ảnh trước",
    language: "vi",
};

fn item(number: usize, caption: Option<&str>) -> GalleryItem {
    GalleryItem {
        thumb: format!("thumbs/{number:04}.jpg"),
        picture: format!("pictures/{number:04}.jpg"),
        width: 1600,
        height: 1200,
        caption: caption.map(str::to_owned),
    }
}

fn between<'a>(page: &'a str, open: &str, close: &str) -> &'a str {
    let start = page.find(open).expect("open") + open.len();
    let end = start + page[start..].find(close).expect("close");
    &page[start..end]
}

#[test]
fn hostile_captions_and_titles_stay_text() {
    let captions = [
        "</script><script>alert(1)</script>",
        "\" onerror=\"alert(1)",
        "' autofocus onfocus='x",
        "a & b </figcaption></figure>",
        "\u{202E}gpj.exe",
    ];
    let items: Vec<GalleryItem> = captions.iter().enumerate().map(|(i, c)| item(i + 1, Some(c))).collect();
    let page = build("</title><script>x</script>", &items, &TEXTS);
    assert_eq!(page.matches("<script").count(), 1);
    assert_eq!(page.matches("</script>").count(), 1);
    assert_eq!(page.matches("</title>").count(), 1);
    assert_eq!(page.matches("</figure>").count(), captions.len());
    assert!(!page.contains("onerror=\""));
    assert!(!page.contains("onfocus='"));
    assert!(page.contains("&lt;/script&gt;&lt;script&gt;alert(1)&lt;/script&gt;"));
    assert!(page.contains("alt=\"&quot; onerror=&quot;alert(1)\""));
    assert!(page.contains("&#39; autofocus onfocus=&#39;x"));
    assert!(page.contains("a &amp; b"));
    assert!(page.contains("<figcaption dir=\"auto\">\u{202E}gpj.exe</figcaption>"));
}

#[test]
fn the_page_names_no_external_address() {
    let page = build("Đám cưới", &[item(1, Some("Ảnh đẹp"))], &TEXTS);
    // The one "http" is the name of the attribute that carries the content security policy.
    assert_eq!(page.matches("http").count(), 1);
    assert!(page.contains("<meta http-equiv=\"Content-Security-Policy\""));
    assert!(!page.contains("//www"));
    assert!(!page.contains("url("));
    assert!(page.contains("<html lang=\"vi\">"));
    assert!(page.contains("<a href=\"pictures/0001.jpg\"><img src=\"thumbs/0001.jpg\" alt=\"Ảnh đẹp\""));
    for text in ["Đóng", "Ảnh sau", "Ảnh trước", "Đám cưới"] {
        assert!(page.contains(text), "{text}");
    }
}

#[test]
fn a_file_name_cannot_become_a_scheme_or_another_host() {
    let hostile = GalleryItem {
        picture: "javascript:alert(1)".into(),
        thumb: "//host/a \"b.jpg".into(),
        ..item(1, None)
    };
    let page = build("t", &[hostile], &TEXTS);
    assert!(page.contains("href=\"javascript%3Aalert%281%29\""));
    assert!(page.contains("src=\"host/a%20%22b.jpg\""));
}

#[test]
fn the_policy_names_the_hashes_of_the_inlined_blocks() {
    let page = build("t", &[item(1, None)], &TEXTS);
    let style = between(&page, "<style>", "</style>");
    let script = between(&page, "<script>", "</script>");
    // A browser hashes the text with line feeds only.
    assert!(!style.contains('\r') && !script.contains('\r'));
    assert!(style.contains(":focus-visible"));
    let style_hash = base64::encode(&sha256(style.as_bytes()));
    let script_hash = base64::encode(&sha256(script.as_bytes()));
    assert!(page.contains(&format!(
        "default-src 'none'; img-src 'self' file: data:; style-src 'sha256-{style_hash}'; \
         script-src 'sha256-{script_hash}'\""
    )));
    // An inline style or handler attribute would be blocked by that policy.
    assert!(!page.contains(" style=\""));
}

#[test]
fn empty_and_large_galleries_are_built() {
    let empty = build("", &[], &TEXTS);
    assert!(empty.contains("<title></title>"));
    assert!(!empty.contains("<h1"));
    assert!(!empty.contains("<figure"));

    let many: Vec<GalleryItem> = (1..=5_000).map(|number| item(number, None)).collect();
    let page = build("t", &many, &TEXTS);
    assert_eq!(page.matches("<figure>").count(), 5_000);
    assert!(page.contains("pictures/5000.jpg"));
    assert!(page.contains("alt=\"5000\""));
    assert!(!page.contains("<figcaption"));
}
