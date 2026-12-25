//! Keywords (`pr_core::metadata`): typed text, the lists of a document and what one change does to them. Rust-only,
//! no C# test to mirror. All documents are synthetic.

use pr_core::metadata::{
    KeywordEdit, KeywordError, KeywordLists, LabelNames, MAX_KEYWORD_CHARS, MAX_KEYWORDS_PER_ENTRY, Rating, XmpChange,
    XmpMetadata, parse_keywords, patch, read,
};

const RDF: &str = "xmlns:rdf=\"http://www.w3.org/1999/02/22-rdf-syntax-ns#\"";
const XMP: &str = "xmlns:xmp=\"http://ns.adobe.com/xap/1.0/\"";
const DC: &str = "xmlns:dc=\"http://purl.org/dc/elements/1.1/\"";
const LR: &str = "xmlns:lr=\"http://ns.adobe.com/lightroom/1.0/\"";

fn strings(words: &[&str]) -> Vec<String> {
    words.iter().map(|word| (*word).to_owned()).collect()
}

fn lists(words: &[&str], paths: &[&str]) -> KeywordLists {
    KeywordLists {
        words: strings(words),
        paths: strings(paths),
    }
}

/// A rated sidecar with `inside` in its Description and `attributes` on it.
fn document(attributes: &str, inside: &str) -> String {
    format!(
        "<x:xmpmeta xmlns:x=\"adobe:ns:meta/\"><rdf:RDF {RDF}><rdf:Description {XMP} {DC} {LR} xmp:Rating=\"2\" \
         {attributes}>{inside}</rdf:Description></rdf:RDF></x:xmpmeta>"
    )
}

fn read_ok(text: &str) -> XmpMetadata {
    read(text.as_bytes(), &LabelNames::default()).unwrap()
}

#[test]
fn typed_words_are_split_trimmed_and_merged_ignoring_case() {
    assert_eq!(
        parse_keywords("  Ha   Noi ; dog,Dog,, "),
        Ok(strings(&["Ha Noi", "dog"]))
    );
    assert_eq!(parse_keywords("a\tb\u{a0}c\nd"), Ok(strings(&["a b c d"])));
}

#[test]
fn typed_words_are_limited() {
    // Characters, not bytes.
    let longest = "ả".repeat(MAX_KEYWORD_CHARS);
    assert_eq!(MAX_KEYWORD_CHARS, 64);
    assert_eq!(parse_keywords(&longest), Ok(vec![longest.clone()]));
    assert_eq!(parse_keywords(&format!("{longest}a")), Err(KeywordError::TooLong));
    assert_eq!(parse_keywords("a|b"), Err(KeywordError::Hierarchy));
    let numbered = |count: usize| (0..count).map(|n| format!("w{n}")).collect::<Vec<_>>().join(",");
    assert_eq!(MAX_KEYWORDS_PER_ENTRY, 32);
    assert_eq!(parse_keywords(&numbered(32)).map(|words| words.len()), Ok(32));
    assert_eq!(parse_keywords(&numbered(33)), Err(KeywordError::TooMany));
    assert_eq!(parse_keywords(" , ;"), Err(KeywordError::Empty));
    assert_eq!(parse_keywords("a\u{ffff}"), Err(KeywordError::BadCharacter));
    assert_eq!(parse_keywords("a\u{1}b"), Err(KeywordError::BadCharacter));
}

#[test]
fn resolving_keeps_only_what_really_changes() {
    let added = KeywordEdit::adding(strings(&["b", "C", "c"])).resolved(&lists(&["A", "B"], &[]));
    assert_eq!(added.add, ["C"]);
    assert!(added.exact);

    let removed = KeywordEdit::removing(strings(&["DOG"])).resolved(&lists(&["dog", "Dog", "cat"], &[]));
    assert_eq!(removed.remove, ["dog", "Dog"]);

    let paths = lists(&[], &["Animal| Dog ", "Dog|Puppy"]);
    let removed = KeywordEdit::removing(strings(&["dog"])).resolved(&paths);
    assert_eq!(removed.remove_paths, ["Animal| Dog "]);
    assert!(removed.remove.is_empty());

    assert!(
        KeywordEdit::adding(strings(&["a"]))
            .resolved(&lists(&["A"], &[]))
            .is_nothing()
    );
}

#[test]
fn an_exact_edit_touches_only_the_listed_paths() {
    let edit = KeywordEdit {
        remove_paths: strings(&["a|b"]),
        add_paths: strings(&["c|d", "e|f"]),
        exact: true,
        ..KeywordEdit::default()
    };
    let done = edit.resolved(&lists(&[], &["a|b", "A|b", "c|d"]));
    assert_eq!(done.remove_paths, ["a|b"]);
    assert_eq!(done.add_paths, ["e|f"]);
}

#[test]
fn undoing_an_added_word_keeps_the_path_that_was_there_before() {
    let before = lists(&[], &["Animal|Dog"]);
    let edit = KeywordEdit::adding(strings(&["Dog"])).resolved(&before);
    let after = edit.applied(&before);
    assert_eq!(after, lists(&["Dog"], &["Animal|Dog"]));
    let undo = edit.inverse().resolved(&after);
    assert_eq!(undo.applied(&after), before);
}

#[test]
fn undoing_a_removal_gives_back_every_spelling() {
    let before = lists(&["dog", "Dog", "cat"], &["Animal|Dog"]);
    let edit = KeywordEdit::removing(strings(&["dog"])).resolved(&before);
    let after = edit.applied(&before);
    assert_eq!(after, lists(&["cat"], &[]));
    let undo = edit.inverse().resolved(&after);
    assert_eq!(undo.applied(&after), lists(&["cat", "dog", "Dog"], &["Animal|Dog"]));
}

#[test]
fn holds_ignores_the_words_of_other_programs() {
    let edit = KeywordEdit {
        add: strings(&["new"]),
        remove: strings(&["old"]),
        ..KeywordEdit::default()
    };
    assert!(edit.holds(&lists(&["foreign", "NEW"], &["other|path"])));
    assert!(!edit.holds(&lists(&["foreign"], &[])));
    assert!(!edit.holds(&lists(&["new", "Old"], &[])));

    let paths = KeywordEdit {
        add_paths: strings(&["a|b"]),
        remove_paths: strings(&["c|d"]),
        exact: true,
        ..KeywordEdit::default()
    };
    assert!(paths.holds(&lists(&[], &["a|b", "C|D"])));
    assert!(!paths.holds(&lists(&[], &["A|B"])));
    assert!(!paths.holds(&lists(&[], &["a|b", "c|d"])));
}

#[test]
fn the_keywords_of_a_document_are_read() {
    let cases = [
        (
            "<dc:subject><rdf:Bag>\n <rdf:li> Ha Noi </rdf:li>\n <rdf:li/>\n <rdf:li>dog</rdf:li>\
             <rdf:li>Dog</rdf:li></rdf:Bag></dc:subject>",
            vec!["Ha Noi", "dog"],
        ),
        (
            "<dc:subject><rdf:Seq><rdf:li>a</rdf:li></rdf:Seq></dc:subject>",
            vec!["a"],
        ),
        (
            "<dc:subject><rdf:Bag><rdf:li xml:lang=\"vi\"><![CDATA[a]]></rdf:li></rdf:Bag></dc:subject>",
            vec!["a"],
        ),
        ("<dc:subject>  </dc:subject>", vec![]),
        ("<dc:subject></dc:subject>", vec![]),
        ("<dc:subject/>", vec![]),
        ("<dc:subject><rdf:Bag/></dc:subject>", vec![]),
        (
            "<lr:hierarchicalSubject><rdf:Bag><rdf:li>x|y</rdf:li></rdf:Bag></lr:hierarchicalSubject>",
            vec![],
        ),
    ];
    for (inside, words) in cases {
        let got = read_ok(&document("", inside));
        assert!(!got.keywords_refused, "{inside}");
        assert_eq!(got.keywords.to_vec(), strings(&words), "{inside}");
    }

    let foreign = "<r:RDF xmlns:r=\"http://www.w3.org/1999/02/22-rdf-syntax-ns#\"><r:Description \
                   xmlns:d=\"http://purl.org/dc/elements/1.1/\"><d:subject><r:Bag><r:li>a</r:li></r:Bag></d:subject>\
                   </r:Description></r:RDF>";
    assert_eq!(read_ok(foreign).keywords.to_vec(), strings(&["a"]));
}

#[test]
fn keywords_that_are_not_understood_never_harm_the_rating() {
    let cases = [
        ("dc:subject=\"a\"", ""),
        ("lr:hierarchicalSubject=\"a\"", ""),
        (
            "",
            "<dc:subject><rdf:Bag><rdf:li>a</rdf:li></rdf:Bag></dc:subject><dc:subject/>",
        ),
        (
            "",
            "<dc:subject><rdf:Bag><rdf:li rdf:resource=\"a\"/></rdf:Bag></dc:subject>",
        ),
        ("", "<dc:subject><rdf:Alt><rdf:li>a</rdf:li></rdf:Alt></dc:subject>"),
        (
            "",
            "<dc:subject><rdf:Bag><!-- c --><rdf:li>a</rdf:li></rdf:Bag></dc:subject>",
        ),
        ("", "<dc:subject>a</dc:subject>"),
        ("", "<dc:subject rdf:parseType=\"Resource\"/>"),
    ];
    let change = XmpChange::Rating(Rating::new(4).unwrap());
    for (attributes, inside) in cases {
        let text = document(attributes, inside);
        let got = read_ok(&text);
        assert!(got.keywords_refused, "{text}");
        assert!(got.keywords.is_empty(), "{text}");
        assert_eq!(got.rating, Rating::new(2), "{text}");

        let patched = patch(
            text.as_bytes(),
            &change,
            &LabelNames::default(),
            "2030-01-02T03:04:05+07:00",
        )
        .unwrap()
        .unwrap();
        let patched = String::from_utf8(patched).unwrap();
        assert!(patched.contains(attributes) && patched.contains(inside), "{patched}");
        assert_eq!(read_ok(&patched).rating, Rating::new(4), "{patched}");
    }
}

#[test]
fn at_most_256_words_of_a_photo_are_shown() {
    let items: String = (0..300).map(|n| format!("<rdf:li>w{n}</rdf:li>")).collect();
    let got = read_ok(&document(
        "",
        &format!("<dc:subject><rdf:Bag>{items}</rdf:Bag></dc:subject>"),
    ));
    assert_eq!(got.keywords.len(), 256);
    assert_eq!(got.keywords.last().map(String::as_str), Some("w255"));
}
