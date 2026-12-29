//! XMP reader and byte patcher (`pr_core::metadata`). Rust-only, no C# test to mirror.
//! All documents are synthetic.

use pr_core::metadata::{
    Flag, Label, LabelNames, MAX_XMP_BYTES, Rating, XmpChange, XmpError, XmpMetadata, patch, read,
};

const DATE: &str = "2030-01-02T03:04:05+07:00";
const OLD_DATE: &str = "2020-05-06T07:08:09+07:00";

const RDF: &str = "xmlns:rdf=\"http://www.w3.org/1999/02/22-rdf-syntax-ns#\"";
const XMP: &str = "xmlns:xmp=\"http://ns.adobe.com/xap/1.0/\"";
const DM: &str = "xmlns:xmpDM=\"http://ns.adobe.com/xmp/1.0/DynamicMedia/\"";

fn wrap(body: &str) -> String {
    format!("<x:xmpmeta xmlns:x=\"adobe:ns:meta/\"><rdf:RDF {RDF}>{body}</rdf:RDF></x:xmpmeta>")
}

fn names() -> LabelNames {
    LabelNames::default()
}

fn stars(n: u8) -> XmpChange {
    XmpChange::Rating(Rating::new(n).unwrap())
}

fn read_ok(text: &str) -> XmpMetadata {
    read(text.as_bytes(), &names()).unwrap()
}

/// The patched text, or the input when the patch is a no-op.
fn patched(text: &str, change: &XmpChange) -> String {
    match patch(text.as_bytes(), change, &names(), DATE).unwrap() {
        Some(bytes) => String::from_utf8(bytes).unwrap(),
        None => text.to_owned(),
    }
}

/// A Lightroom-like sidecar: BOM, CRLF, attribute per line, `crs:` data, history, padding.
fn lightroom_like() -> String {
    let body = [
        "<?xpacket begin=\"\u{feff}\" id=\"W5M0MpCehiHzreSzNTczkc9d\"?>",
        "<x:xmpmeta xmlns:x=\"adobe:ns:meta/\" x:xmptk=\"Synthetic 1.0\">",
        &format!(" <rdf:RDF {RDF}>"),
        "  <rdf:Description rdf:about=\"\"",
        &format!("    {XMP}"),
        "    xmlns:crs=\"http://ns.adobe.com/camera-raw-settings/1.0/\"",
        "    xmlns:xmpMM=\"http://ns.adobe.com/xap/1.0/mm/\"",
        "   xmp:Rating=\"2\"",
        &format!("   xmp:MetadataDate=\"{OLD_DATE}\""),
        "   xmp:Label=\"Green\"",
        "   crs:Exposure2012=\"+0.35\"",
        "   crs:Look='a \"quoted\" name &amp; more'>",
        "   <xmpMM:History><rdf:Seq><rdf:li xmp:Rating=\"5\" rdf:parseType=\"Resource\">",
        "     <xmp:Label>not mine</xmp:Label>",
        "   </rdf:li></rdf:Seq></xmpMM:History>",
        "  </rdf:Description>",
        " </rdf:RDF>",
        "</x:xmpmeta>",
        "                                        ",
        "<?xpacket end=\"w\"?>",
    ]
    .join("\r\n");
    format!("\u{feff}{body}")
}

#[test]
fn read_attribute_and_element_forms() {
    let expected = XmpMetadata {
        rating: Rating::new(4),
        flag: Some(Flag::Picked),
        label: Some(Label::Red),
        ..XmpMetadata::default()
    };
    let attributes = wrap(&format!(
        "<rdf:Description {XMP} {DM} xmp:Rating=\"4\" xmpDM:pick='1' xmp:Label = \"Red\"/>"
    ));
    let elements = wrap(&format!(
        "<rdf:Description {XMP} {DM}><xmp:Rating> 4 </xmp:Rating><xmpDM:pick>1</xmpDM:pick>\
         <xmp:Label><![CDATA[Red]]></xmp:Label></rdf:Description>"
    ));
    let split = wrap(&format!(
        "<rdf:Description {XMP} xmp:Rating=\"4\"/><rdf:Description {DM} xmpDM:pick=\"1\"/>\
         <rdf:Description {XMP} xmp:Label=\"Red\" xmp:Rating=\"4\"/>"
    ));
    let prefixes = "<r:RDF xmlns:r=\"http://www.w3.org/1999/02/22-rdf-syntax-ns#\">\
         <r:Description xmlns:a=\"http://ns.adobe.com/xap/1.0/\" \
         xmlns:b=\"http://ns.adobe.com/xmp/1.0/DynamicMedia/\" a:Rating=\"4\" b:pick=\"1\">\
         <a:Label>Red</a:Label></r:Description></r:RDF>"
        .to_string();
    for text in [attributes, elements, split, prefixes] {
        assert_eq!(read_ok(&text), expected, "{text}");
    }
}

#[test]
fn read_unknown_values_are_unrated_unflagged_unknown_or_custom() {
    let cases = [
        ("", None, None, None),
        ("xmp:Rating=\"-1\"", None, None, None),
        ("xmp:Rating=\"6\" xmpDM:pick=\"2\"", None, None, None),
        (
            "xmp:Rating=\"0\" xmpDM:pick=\"0\"",
            Some(0),
            Some(Flag::Unflagged),
            None,
        ),
        (
            "xmpDM:pick=\"-1\" xmpDM:good=\"true\"",
            None,
            Some(Flag::Rejected),
            None,
        ),
        (
            "xmp:Label=\"To &lt;print&gt;\"",
            None,
            None,
            Some(Label::Custom("To <print>".to_owned())),
        ),
        ("xmp:Label=\"\"", None, None, None),
    ];
    for (attributes, rating, flag, label) in cases {
        let text = wrap(&format!("<rdf:Description {XMP} {DM} {attributes}/>"));
        let got = read_ok(&text);
        assert_eq!(got.rating, rating.and_then(Rating::new), "{attributes}");
        assert_eq!(got.flag, flag, "{attributes}");
        assert_eq!(got.label, label, "{attributes}");
    }
}

#[test]
fn read_configured_label_names() {
    let names = LabelNames {
        blue: "Xanh".to_owned(),
        ..LabelNames::default()
    };
    let text = wrap(&format!("<rdf:Description {XMP} xmp:Label=\"Xanh\"/>"));
    assert_eq!(read(text.as_bytes(), &names).unwrap().label, Some(Label::Blue));
    let out = patch(text.as_bytes(), &XmpChange::Label(Some(Label::Red)), &names, DATE);
    assert!(String::from_utf8(out.unwrap().unwrap()).unwrap().contains("\"Red\""));
}

#[test]
fn rating_new_above_five_is_refused() {
    assert_eq!(Rating::new(5), Some(Rating::MAX));
    assert_eq!(Rating::new(6), None);
}

#[test]
fn patch_changes_only_target_and_metadata_date() {
    let original = lightroom_like();
    let date = |text: &str| text.replacen(OLD_DATE, DATE, 1);

    assert_eq!(
        patched(&original, &stars(5)),
        date(&original).replacen("xmp:Rating=\"2\"", "xmp:Rating=\"5\"", 1)
    );
    assert_eq!(
        patched(&original, &XmpChange::Label(Some(Label::Blue))),
        date(&original).replacen("\"Green\"", "\"Blue\"", 1)
    );
    assert_eq!(
        patched(&original, &XmpChange::Label(None)),
        date(&original).replacen("\r\n   xmp:Label=\"Green\"", "", 1)
    );
    let flagged = date(&original).replacen(
        "name &amp; more'",
        &format!("name &amp; more'\r\n   {DM}\r\n   xmpDM:pick=\"1\"\r\n   xmpDM:good=\"true\""),
        1,
    );
    assert_eq!(patched(&original, &XmpChange::Flag(Flag::Picked)), flagged);
}

#[test]
fn patch_same_value_is_a_no_op_and_keeps_the_date() {
    let original = lightroom_like();
    for change in [stars(2), XmpChange::Label(Some(Label::Green))] {
        assert_eq!(patch(original.as_bytes(), &change, &names(), DATE), Ok(None));
    }
}

#[test]
fn patch_twice_changes_nothing_more() {
    let changes = [
        stars(0),
        stars(3),
        XmpChange::Flag(Flag::Rejected),
        XmpChange::Flag(Flag::Unflagged),
        XmpChange::Flag(Flag::Picked),
        XmpChange::Label(None),
        XmpChange::Label(Some(Label::Yellow)),
        XmpChange::Label(Some(Label::Custom("a<b>&\"c'\td".to_owned()))),
    ];
    let documents = [
        lightroom_like(),
        wrap("<rdf:Description/>"),
        wrap(&format!(
            "<rdf:Description {XMP} {DM}>\n <xmp:Rating/>\n <xmp:Label>Red</xmp:Label>\n \
             <xmpDM:pick>-1</xmpDM:pick>\n <xmpDM:good>False</xmpDM:good>\n</rdf:Description>"
        )),
    ];
    for document in &documents {
        for change in &changes {
            let once = patched(document, change);
            assert_eq!(
                patch(once.as_bytes(), change, &names(), OLD_DATE),
                Ok(None),
                "{change:?} {once}"
            );
            let got = read_ok(&once);
            match change {
                XmpChange::Rating(rating) => assert_eq!(got.rating, Some(*rating)),
                XmpChange::Flag(flag) => assert_eq!(got.flag, Some(*flag)),
                XmpChange::Label(label) => assert_eq!(&got.label, label),
                XmpChange::Keywords(_) | XmpChange::Text(_) => {}
            }
        }
    }
}

#[test]
fn patch_flag_writes_and_removes_good() {
    let text = wrap(&format!("<rdf:Description {DM}/>"));
    let picked = patched(&text, &XmpChange::Flag(Flag::Picked));
    assert!(picked.contains("xmpDM:pick=\"1\" xmpDM:good=\"true\""), "{picked}");
    let rejected = patched(&picked, &XmpChange::Flag(Flag::Rejected));
    assert!(
        rejected.contains("xmpDM:pick=\"-1\" xmpDM:good=\"false\""),
        "{rejected}"
    );
    let cleared = patched(&rejected, &XmpChange::Flag(Flag::Unflagged));
    assert_eq!(cleared, text.replacen("/>", " xmpDM:pick=\"0\"/>", 1));
    // `good` present without `pick`: one is removed where the other is added.
    let only_good = wrap(&format!("<rdf:Description {DM} xmpDM:good=\"true\"/>"));
    assert_eq!(
        patched(&only_good, &XmpChange::Flag(Flag::Unflagged)),
        wrap(&format!("<rdf:Description {DM} xmpDM:pick=\"0\"/>"))
    );
}

#[test]
fn patch_element_form_replaces_and_removes_elements() {
    let text = wrap(&format!(
        "<rdf:Description {XMP}>\r\n  <xmp:Rating>1</xmp:Rating>\r\n  <xmp:Label>Red</xmp:Label>\r\n\
         </rdf:Description>"
    ));
    assert_eq!(patched(&text, &stars(4)), text.replacen(">1<", ">4<", 1));
    assert_eq!(
        patched(&text, &XmpChange::Label(None)),
        text.replacen("\r\n  <xmp:Label>Red</xmp:Label>", "", 1)
    );
    let empty = wrap(&format!("<rdf:Description {XMP}><xmp:Rating /></rdf:Description>"));
    assert_eq!(
        patched(&empty, &stars(4)),
        empty.replacen("<xmp:Rating />", "<xmp:Rating >4</xmp:Rating>", 1)
    );
}

#[test]
fn patch_updates_every_equal_duplicate() {
    let text = wrap(&format!(
        "<rdf:Description {XMP} xmp:Rating=\"1\"/>\
         <rdf:Description {XMP}><xmp:Rating>1</xmp:Rating></rdf:Description>"
    ));
    let out = patched(&text, &stars(3));
    assert_eq!(out, text.replace("\"1\"", "\"3\"").replace(">1<", ">3<"));
}

#[test]
fn patch_adds_to_the_description_that_has_the_namespace() {
    let text = wrap(&format!(
        "<rdf:Description rdf:about=\"\"/><rdf:Description {XMP} xmp:Label=\"Red\" />"
    ));
    assert_eq!(
        patched(&text, &stars(1)),
        text.replacen("\"Red\" />", "\"Red\" xmp:Rating=\"1\" />", 1)
    );
}

#[test]
fn patch_declares_a_free_prefix() {
    let text = wrap("<rdf:Description xmlns:xmp=\"urn:other\" xmp:Rating=\"9\"/>");
    let out = patched(&text, &stars(2));
    assert_eq!(
        out,
        text.replacen(
            "\"9\"/>",
            "\"9\" xmlns:xmp1=\"http://ns.adobe.com/xap/1.0/\" xmp1:Rating=\"2\"/>",
            1
        )
    );
    assert_eq!(read_ok(&out).rating, Rating::new(2));
}

#[test]
fn refuses_bad_documents() {
    let dtd = format!("<!DOCTYPE x [<!ENTITY a \"b\">]>{}", wrap("<rdf:Description/>"));
    let latin1 = format!("<?xml version=\"1.0\" encoding=\"ISO-8859-1\"?>{}", wrap(""));
    let two = |a: &str, b: &str| wrap(&format!("<rdf:Description {XMP} {DM} {a}>{b}</rdf:Description>"));
    let cases: Vec<(String, XmpError)> = vec![
        (dtd, XmpError::Dtd),
        (latin1, XmpError::NotUtf8),
        ("<a><b></a>".to_owned(), XmpError::Malformed),
        (String::new(), XmpError::Malformed),
        ("<a/>".to_owned(), XmpError::NotXmp),
        (format!("<a {RDF}><rdf:RDF/><rdf:RDF/></a>"), XmpError::NotXmp),
        (
            two("xmp:Rating=\"1\"", "<xmp:Rating>2</xmp:Rating>"),
            XmpError::Contradictory("xmp:Rating"),
        ),
        (
            two("xmpDM:pick=\"1\"", "<xmpDM:pick>-1</xmpDM:pick>"),
            XmpError::Contradictory("xmpDM:pick"),
        ),
        (
            two("xmp:Label=\"Red\"", "<xmp:Label>Blue</xmp:Label>"),
            XmpError::Contradictory("xmp:Label"),
        ),
        (
            two("", "<xmp:Label><rdf:Description/></xmp:Label>"),
            XmpError::UnsupportedValue("xmp:Label"),
        ),
        (
            two("", "<xmp:Rating rdf:resource=\"urn:x\"/>"),
            XmpError::UnsupportedValue("xmp:Rating"),
        ),
        (format!("{}{}", wrap(""), " ".repeat(MAX_XMP_BYTES)), XmpError::TooLarge),
        (wrap(&"<a xmlns:p=\"u\"/>".repeat(1_001)), XmpError::TooComplex),
        (
            wrap(&format!("<a b=\"{}\"/>", "=".repeat(20_001))),
            XmpError::TooComplex,
        ),
    ];
    for (text, expected) in cases {
        let shown: String = text.chars().take(200).collect();
        assert_eq!(read(text.as_bytes(), &names()), Err(expected.clone()), "{shown}");
        assert_eq!(
            patch(text.as_bytes(), &stars(1), &names(), DATE),
            Err(expected),
            "{shown}"
        );
    }
    let mut utf16 = vec![0xFF, 0xFE];
    utf16.extend(wrap("").encode_utf16().flat_map(u16::to_le_bytes));
    assert_eq!(read(&utf16, &names()), Err(XmpError::NotUtf8));
}

#[test]
fn patch_refuses_what_it_cannot_write() {
    let empty = wrap("");
    assert_eq!(
        patch(empty.as_bytes(), &stars(1), &names(), DATE),
        Err(XmpError::NoDescription)
    );
    assert_eq!(
        patch(empty.as_bytes(), &XmpChange::Label(None), &names(), DATE),
        Ok(None)
    );
    let text = wrap("<rdf:Description/>");
    for label in ["", "a\u{1}b", "  ", "Review ", " Review", "\u{a0}Review"] {
        let change = XmpChange::Label(Some(Label::Custom(label.to_owned())));
        assert_eq!(
            patch(text.as_bytes(), &change, &names(), DATE),
            Err(XmpError::InvalidText)
        );
    }
    // A configured name with surrounding white space would read back as a custom label.
    let spaced = LabelNames {
        red: "Red ".to_owned(),
        ..names()
    };
    assert_eq!(
        patch(text.as_bytes(), &XmpChange::Label(Some(Label::Red)), &spaced, DATE),
        Err(XmpError::InvalidText)
    );
    // Structured values that a change would overwrite, whichever field is changed.
    for (body, name) in [
        (
            "<xmpDM:good><rdf:Bag><rdf:li>keep</rdf:li></rdf:Bag></xmpDM:good>",
            "xmpDM:good",
        ),
        (
            "<xmp:MetadataDate rdf:parseType=\"Resource\"><rdf:value>d</rdf:value></xmp:MetadataDate>",
            "xmp:MetadataDate",
        ),
    ] {
        let structured = wrap(&format!("<rdf:Description {XMP} {DM}>{body}</rdf:Description>"));
        for change in [
            stars(1),
            XmpChange::Flag(Flag::Picked),
            XmpChange::Flag(Flag::Unflagged),
        ] {
            assert_eq!(
                patch(structured.as_bytes(), &change, &names(), DATE),
                Err(XmpError::UnsupportedValue(name)),
                "{change:?} {body}"
            );
        }
    }
    // Adding a property must not push a document over the limit.
    let head = wrap("<rdf:Description/>");
    let full = format!("{head}{}", " ".repeat(MAX_XMP_BYTES - head.len()));
    assert_eq!(
        patch(full.as_bytes(), &stars(1), &names(), DATE),
        Err(XmpError::TooLarge)
    );
}

#[test]
fn input_cut_at_every_position_never_panics() {
    let full = lightroom_like();
    let bytes = full.as_bytes();
    for end in 0..=bytes.len() {
        for cut in [&bytes[..end], &bytes[end..]] {
            let _ = read(cut, &names());
            let _ = patch(cut, &XmpChange::Flag(Flag::Picked), &names(), DATE);
        }
    }
}

// The parser must not recurse per element: a sidecar is another program's file and may nest as deep
// as the node limit allows. A small stack makes a recursion overflow instead of passing by chance.
#[test]
fn very_deeply_nested_xmp_is_read_and_patched_without_exhausting_the_stack() {
    let nested = |depth: usize| {
        wrap(&format!(
            "<rdf:Description {XMP} xmp:Rating=\"2\">{}x{}</rdf:Description>",
            "<a>".repeat(depth),
            "</a>".repeat(depth)
        ))
    };
    let run = move || {
        let text = nested(150_000);
        assert_eq!(read_ok(&text).rating, Rating::new(2));
        let changed = patched(&text, &stars(5));
        assert_eq!(changed, text.replace("xmp:Rating=\"2\"", "xmp:Rating=\"5\""));

        let beyond = nested(250_000);
        assert_eq!(read(beyond.as_bytes(), &names()), Err(XmpError::TooComplex));
        assert_eq!(
            patch(beyond.as_bytes(), &stars(5), &names(), DATE),
            Err(XmpError::TooComplex)
        );
    };
    std::thread::Builder::new()
        .stack_size(256 * 1024)
        .spawn(run)
        .expect("thread")
        .join()
        .expect("nested XMP");
}
