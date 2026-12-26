//! The text properties of XMP (`pr_core::metadata`): typed limits, reading and patching. Rust-only, no C# test to
//! mirror. All documents are synthetic.

use pr_core::metadata::{
    LabelNames, TextEdit, TextError, TextField, XmpError, parse_text, patch_text, read, read_text,
};

const DATE: &str = "2030-01-02T03:04:05+07:00";
const OLD_DATE: &str = "2020-05-06T07:08:09+07:00";

const RDF: &str = "xmlns:rdf=\"http://www.w3.org/1999/02/22-rdf-syntax-ns#\"";
const XMP: &str = "xmlns:xmp=\"http://ns.adobe.com/xap/1.0/\"";
const DC: &str = "xmlns:dc=\"http://purl.org/dc/elements/1.1/\"";
const PS: &str = "xmlns:photoshop=\"http://ns.adobe.com/photoshop/1.0/\"";

/// The document the app starts a new sidecar with (`sidecar.rs`).
const TEMPLATE: &str = "<?xpacket begin=\"\u{feff}\" id=\"W5M0MpCehiHzreSzNTczkc9d\"?>\r
<x:xmpmeta xmlns:x=\"adobe:ns:meta/\">\r
 <rdf:RDF xmlns:rdf=\"http://www.w3.org/1999/02/22-rdf-syntax-ns#\">\r
  <rdf:Description rdf:about=\"\"\r
    xmlns:xmp=\"http://ns.adobe.com/xap/1.0/\"\r
    xmlns:xmpDM=\"http://ns.adobe.com/xmp/1.0/DynamicMedia/\"\r
    xmp:MetadataDate=\"1970-01-01T00:00:00Z\">\r
  </rdf:Description>\r
 </rdf:RDF>\r
</x:xmpmeta>\r
<?xpacket end=\"w\"?>";

/// Several Descriptions, two of them closed with `/>`, BOM and CRLF.
fn several_descriptions() -> String {
    let body = [
        "<x:xmpmeta xmlns:x=\"adobe:ns:meta/\">",
        &format!(" <rdf:RDF {RDF}>"),
        "  <rdf:Description rdf:about=\"\"",
        &format!("    {XMP}"),
        "   xmp:Rating=\"3\"",
        &format!("   xmp:MetadataDate=\"{OLD_DATE}\"/>"),
        "  <rdf:Description rdf:about=\"\"",
        &format!("    {DC}>"),
        "   <dc:subject>",
        "    <rdf:Bag>",
        "     <rdf:li>dog</rdf:li>",
        "    </rdf:Bag>",
        "   </dc:subject>",
        "  </rdf:Description>",
        "  <rdf:Description rdf:about=\"\"",
        &format!("    {PS}"),
        "   photoshop:City=\"Hue\"",
        "   photoshop:DateCreated=\"2020-05-06\"/>",
        " </rdf:RDF>",
        "</x:xmpmeta>",
    ]
    .join("\r\n");
    format!("\u{feff}{body}")
}

/// One Description with `attributes` on it and `inside` in it.
fn document(attributes: &str, inside: &str) -> String {
    format!(
        "<x:xmpmeta xmlns:x=\"adobe:ns:meta/\"><rdf:RDF {RDF}><rdf:Description {XMP} {DC} {PS} {attributes}>{inside}\
         </rdf:Description></rdf:RDF></x:xmpmeta>"
    )
}

fn strings(values: &[&str]) -> Vec<String> {
    values.iter().map(|value| (*value).to_owned()).collect()
}

fn edit(set: &[(TextField, &[&str])]) -> TextEdit {
    TextEdit {
        set: set.iter().map(|(field, values)| (*field, strings(values))).collect(),
    }
}

/// The patched text, or the input when the patch is a no-op.
fn patched(text: &str, change: &TextEdit) -> String {
    match patch_text(text.as_bytes(), change, DATE).unwrap() {
        Some(bytes) => String::from_utf8(bytes).unwrap(),
        None => text.to_owned(),
    }
}

fn values(text: &str, field: TextField) -> Vec<String> {
    let read = read_text(text.as_bytes()).unwrap();
    assert!(!read.is_refused(field), "{field:?}: {text}");
    read.get(field).to_vec()
}

/// A sample of each field, in field order.
fn samples() -> [(TextField, Vec<&'static str>); 7] {
    [
        (TextField::Title, vec!["Old town"]),
        (TextField::Caption, vec!["A < b & \"c\"\r\nsecond\tline"]),
        (TextField::Creator, vec!["Nguyễn, An", "B"]),
        (TextField::Copyright, vec!["(c) 2030"]),
        (TextField::UsageTerms, vec!["No reuse"]),
        (TextField::City, vec!["Đà Nẵng"]),
        (TextField::Country, vec!["Việt Nam"]),
    ]
}

#[test]
fn fields_are_in_the_order_of_their_index() {
    for (position, field) in TextField::ALL.into_iter().enumerate() {
        assert_eq!(field.index(), position);
    }
}

#[test]
fn typed_text_is_trimmed_and_only_the_creator_is_split() {
    assert_eq!(parse_text(TextField::Title, "  a; b, c "), Ok(strings(&["a; b, c"])));
    assert_eq!(
        parse_text(TextField::Creator, " Doe, Jane ; ;Bo; "),
        Ok(strings(&["Doe, Jane", "Bo"]))
    );
    assert_eq!(parse_text(TextField::Caption, "a\r\n\tb"), Ok(strings(&["a\r\n\tb"])));
    for field in TextField::ALL {
        assert_eq!(parse_text(field, " \r\n "), Ok(Vec::new()));
        assert_eq!(parse_text(field, "a\u{1}b"), Err(TextError::BadCharacter));
        assert_eq!(parse_text(field, "a\u{fffe}"), Err(TextError::BadCharacter));
        assert_eq!(parse_text(field, "a\u{ffff}"), Err(TextError::BadCharacter));
    }
}

#[test]
fn typed_text_is_limited_in_characters() {
    let limits = [
        (TextField::Title, 256),
        (TextField::Caption, 2000),
        (TextField::Creator, 128),
        (TextField::Copyright, 512),
        (TextField::UsageTerms, 1000),
        (TextField::City, 64),
        (TextField::Country, 64),
    ];
    for (field, limit) in limits {
        let longest = "ả".repeat(limit);
        assert_eq!(parse_text(field, &longest), Ok(vec![longest.clone()]));
        assert_eq!(parse_text(field, &format!("{longest}a")), Err(TextError::TooLong));
    }
    let names = |count: usize| vec!["n"; count].join(";");
    assert_eq!(
        parse_text(TextField::Creator, &names(16)).map(|names| names.len()),
        Ok(16)
    );
    assert_eq!(parse_text(TextField::Creator, &names(17)), Err(TextError::TooMany));
}

#[test]
fn a_new_title_is_one_element_and_everything_else_stays() {
    let out = patched(TEMPLATE, &edit(&[(TextField::Title, &["T"])]));
    let element = "<dc:title xmlns:dc=\"http://purl.org/dc/elements/1.1/\">\r\n    <rdf:Alt>\r\n     \
                   <rdf:li xml:lang=\"x-default\">T</rdf:li>\r\n    </rdf:Alt>\r\n   </dc:title>";
    let expected = TEMPLATE.replace("1970-01-01T00:00:00Z", DATE).replace(
        "\">\r\n  </rdf:Description>",
        &format!("\">\r\n   {element}\r\n  </rdf:Description>"),
    );
    assert_eq!(out, expected);
}

#[test]
fn each_field_is_written_read_and_removed() {
    for (field, sample) in samples() {
        for start in [TEMPLATE.to_owned(), several_descriptions()] {
            let set = edit(&[(field, &sample)]);
            let out = patched(&start, &set);
            assert_eq!(values(&out, field), strings(&sample), "{field:?}: {out}");
            assert_eq!(patch_text(out.as_bytes(), &set, "2040-01-01T00:00:00Z"), Ok(None));
            let cleared = patched(&out, &edit(&[(field, &[])]));
            assert_eq!(values(&cleared, field), Vec::<String>::new(), "{field:?}: {cleared}");
        }
        let out = patched(TEMPLATE, &edit(&[(field, &sample)]));
        let cleared = patched(&out, &edit(&[(field, &[])]));
        assert_eq!(cleared, TEMPLATE.replace("1970-01-01T00:00:00Z", DATE), "{field:?}");
    }
}

#[test]
fn all_fields_at_once_keep_the_rest_of_the_packet() {
    let start = several_descriptions();
    let set = TextEdit {
        set: samples()
            .into_iter()
            .map(|(field, sample)| (field, strings(&sample)))
            .collect(),
    };
    let out = patched(&start, &set);
    for (field, sample) in samples() {
        assert_eq!(values(&out, field), strings(&sample), "{field:?}: {out}");
    }
    let names = LabelNames::default();
    assert_eq!(read(out.as_bytes(), &names), read(start.as_bytes(), &names));
    assert!(out.starts_with('\u{feff}'));
    assert!(!out.replace("\r\n", "").contains('\n'), "{out}");
    assert!(out.contains(&format!("xmp:MetadataDate=\"{DATE}\"")));
    assert!(
        out.contains(
            "<dc:subject>\r\n    <rdf:Bag>\r\n     <rdf:li>dog</rdf:li>\r\n    </rdf:Bag>\r\n   </dc:subject>"
        )
    );
    assert!(out.contains("photoshop:City=\"Đà Nẵng\"\r\n   photoshop:DateCreated=\"2020-05-06\">"));
    assert_eq!(patch_text(out.as_bytes(), &set, DATE), Ok(None));
}

#[test]
fn an_attribute_city_is_replaced_in_place() {
    let text = document(&format!("photoshop:City='Hue' xmp:MetadataDate=\"{OLD_DATE}\""), "");
    let out = patched(&text, &edit(&[(TextField::City, &["A&B"])]));
    assert_eq!(out, text.replace("'Hue'", "'A&amp;B'").replace(OLD_DATE, DATE));
    assert_eq!(values(&out, TextField::City), strings(&["A&B"]));
}

#[test]
fn an_unchanged_value_changes_nothing_not_even_the_date() {
    let text = document(
        &format!("photoshop:City=\" Hue \" xmp:MetadataDate=\"{OLD_DATE}\""),
        "<dc:creator><rdf:Bag><rdf:li>A</rdf:li><rdf:li> B </rdf:li></rdf:Bag></dc:creator>",
    );
    assert_eq!(values(&text, TextField::Creator), strings(&["A", "B"]));
    let same = edit(&[
        (TextField::Title, &[]),
        (TextField::Creator, &["A", "B"]),
        (TextField::City, &["Hue"]),
    ]);
    assert_eq!(patch_text(text.as_bytes(), &same, DATE), Ok(None));
    let out = patched(&text, &edit(&[(TextField::Creator, &["C"])]));
    assert!(out.contains("<rdf:Seq>"), "{out}");
    assert!(!out.contains("<rdf:Bag>"), "{out}");
    assert_eq!(values(&out, TextField::Creator), strings(&["C"]));
}

#[test]
fn other_languages_are_kept_and_block_removal() {
    let title = "<dc:title><rdf:Alt><rdf:li xml:lang=\"de\">Alt</rdf:li>\
                 <rdf:li xml:lang=\"x-default\">Old</rdf:li></rdf:Alt></dc:title>";
    let text = document("", title);
    assert_eq!(values(&text, TextField::Title), strings(&["Old"]));
    let out = patched(&text, &edit(&[(TextField::Title, &["New"])]));
    assert_eq!(out, text.replace(">Old<", ">New<"));
    assert_eq!(
        patch_text(text.as_bytes(), &edit(&[(TextField::Title, &[])]), DATE),
        Err(XmpError::UnsupportedValue("dc:title"))
    );
}

/// Spelled out, not taken from the app's constants: these are the names other programs use.
#[test]
fn the_properties_of_other_programs_are_read_by_their_literal_names() {
    let inside = [
        "<dc:title><rdf:Alt><rdf:li xml:lang=\"x-default\">t</rdf:li></rdf:Alt></dc:title>",
        "<dc:description><rdf:Alt><rdf:li xml:lang=\"x-default\">c</rdf:li></rdf:Alt></dc:description>",
        "<dc:creator><rdf:Seq><rdf:li>a</rdf:li><rdf:li>b</rdf:li></rdf:Seq></dc:creator>",
        "<dc:rights><rdf:Alt><rdf:li xml:lang=\"x-default\">r</rdf:li></rdf:Alt></dc:rights>",
        "<xmpRights:UsageTerms xmlns:xmpRights=\"http://ns.adobe.com/xap/1.0/rights/\"><rdf:Alt>\
         <rdf:li xml:lang=\"x-default\">u</rdf:li></rdf:Alt></xmpRights:UsageTerms>",
        "<photoshop:City>y</photoshop:City>",
        "<photoshop:Country>z</photoshop:Country>",
    ]
    .concat();
    let text = document("", &inside);
    let expected: [(TextField, &[&str]); 7] = [
        (TextField::Title, &["t"]),
        (TextField::Caption, &["c"]),
        (TextField::Creator, &["a", "b"]),
        (TextField::Copyright, &["r"]),
        (TextField::UsageTerms, &["u"]),
        (TextField::City, &["y"]),
        (TextField::Country, &["z"]),
    ];
    for (field, value) in expected {
        assert_eq!(values(&text, field), strings(value), "{field:?}");
    }
}

#[test]
fn a_sole_alternative_is_the_value_whatever_its_language() {
    for language in ["", " xml:lang=\"de\""] {
        let title = format!("<dc:title><rdf:Alt><rdf:li{language}>Old</rdf:li></rdf:Alt></dc:title>");
        let text = document("", &title);
        assert_eq!(values(&text, TextField::Title), strings(&["Old"]), "{text}");
        let out = patched(&text, &edit(&[(TextField::Title, &["New"])]));
        assert_eq!(out, text.replace(">Old<", ">New<"));
        let cleared = patched(&text, &edit(&[(TextField::Title, &[])]));
        assert_eq!(cleared, document("", ""));
    }
}

#[test]
fn an_empty_alternative_takes_the_value() {
    for title in [
        "<dc:title/>",
        "<dc:title></dc:title>",
        "<dc:title><rdf:Alt/></dc:title>",
        "<dc:title><rdf:Alt><rdf:li xml:lang=\"x-default\"/></rdf:Alt></dc:title>",
    ] {
        let text = document("", title);
        assert_eq!(values(&text, TextField::Title), Vec::<String>::new(), "{title}");
        let out = patched(&text, &edit(&[(TextField::Title, &["T"])]));
        assert_eq!(values(&out, TextField::Title), strings(&["T"]), "{out}");
        assert_eq!(out.matches("</dc:title>").count(), 1, "{out}");
    }
}

#[test]
fn a_prefix_bound_to_another_namespace_is_not_reused() {
    let text = format!(
        "<x:xmpmeta xmlns:x=\"adobe:ns:meta/\"><rdf:RDF {RDF}>\
         <rdf:Description xmlns:photoshop=\"urn:other\" photoshop:City=\"X\"/></rdf:RDF></x:xmpmeta>"
    );
    assert_eq!(values(&text, TextField::City), Vec::<String>::new());
    let out = patched(&text, &edit(&[(TextField::City, &["Hue"])]));
    assert!(out.contains("photoshop:City=\"X\""), "{out}");
    assert!(
        out.contains("<photoshop1:City xmlns:photoshop1=\"http://ns.adobe.com/photoshop/1.0/\">Hue</photoshop1:City>"),
        "{out}"
    );
}

#[test]
fn shapes_that_are_not_understood_are_refused_and_left_alone() {
    let alternatives = [
        ("dc:title=\"a\"", ""),
        ("", "<dc:title>a</dc:title>"),
        ("", "<dc:title rdf:parseType=\"Resource\"/>"),
        ("", "<dc:title><rdf:Bag><rdf:li>a</rdf:li></rdf:Bag></dc:title>"),
        (
            "",
            "<dc:title><rdf:Alt><rdf:li>a</rdf:li><rdf:li>b</rdf:li></rdf:Alt></dc:title>",
        ),
        (
            "",
            "<dc:title><rdf:Alt><rdf:li xml:lang=\"x-default\">a</rdf:li><rdf:li xml:lang=\"x-default\">b</rdf:li>\
             </rdf:Alt></dc:title>",
        ),
        (
            "",
            "<dc:title><rdf:Alt><rdf:li rdf:resource=\"a\"/></rdf:Alt></dc:title>",
        ),
        ("", "<dc:title><rdf:Alt><rdf:li><b>a</b></rdf:li></rdf:Alt></dc:title>"),
        ("", "<dc:title/><dc:title/>"),
    ];
    for (attributes, inside) in alternatives {
        let text = document(attributes, inside);
        let read = read_text(text.as_bytes()).unwrap();
        assert!(read.is_refused(TextField::Title), "{text}");
        assert!(read.get(TextField::Title).is_empty(), "{text}");
        assert!(!read.is_refused(TextField::Country), "{text}");
        let both = edit(&[(TextField::Title, &["T"]), (TextField::Country, &["VN"])]);
        assert_eq!(
            patch_text(text.as_bytes(), &both, DATE),
            Err(XmpError::UnsupportedValue("dc:title")),
            "{text}"
        );
        let out = patched(&text, &edit(&[(TextField::Country, &["VN"])]));
        assert!(out.contains(inside), "{out}");
    }
}

#[test]
fn hostile_places_and_creators_are_refused() {
    let contradicting = document(
        "photoshop:City=\"a\"",
        "<photoshop:City>b</photoshop:City><dc:creator><rdf:Seq><rdf:li><rdf:Seq/></rdf:li></rdf:Seq></dc:creator>",
    );
    let read = read_text(contradicting.as_bytes()).unwrap();
    assert!(read.is_refused(TextField::City));
    assert!(read.is_refused(TextField::Creator));
    for (field, name) in [(TextField::City, "photoshop:City"), (TextField::Creator, "dc:creator")] {
        assert_eq!(
            patch_text(contradicting.as_bytes(), &edit(&[(field, &[])]), DATE),
            Err(XmpError::UnsupportedValue(name))
        );
    }

    let many = document(
        "",
        &format!(
            "<dc:creator><rdf:Seq>{}</rdf:Seq></dc:creator>",
            "<rdf:li>n</rdf:li>".repeat(5000)
        ),
    );
    assert_eq!(values(&many, TextField::Creator).len(), 5000);
}

#[test]
fn a_contradicting_rating_does_not_hide_the_copyright() {
    let text = document(
        "xmp:Rating=\"1\"",
        "<xmp:Rating>2</xmp:Rating><dc:rights><rdf:Alt><rdf:li xml:lang=\"x-default\">me</rdf:li></rdf:Alt>\
         </dc:rights>",
    );
    assert_eq!(values(&text, TextField::Copyright), strings(&["me"]));
    assert_eq!(
        patch_text(text.as_bytes(), &edit(&[(TextField::Copyright, &["you"])]), DATE),
        Err(XmpError::Contradictory("xmp:Rating"))
    );
}

#[test]
fn text_that_cannot_be_written_is_refused() {
    for values in [&[""] as &[&str], &[" a"], &["a\u{1}"], &["a", "b"]] {
        assert_eq!(
            patch_text(TEMPLATE.as_bytes(), &edit(&[(TextField::Title, values)]), DATE),
            Err(XmpError::InvalidText),
            "{values:?}"
        );
    }
}

#[test]
fn input_cut_at_every_position_never_panics() {
    let text = several_descriptions();
    let set = edit(&[(TextField::Title, &["T"]), (TextField::City, &[])]);
    for end in 0..=text.len() {
        let cut = &text.as_bytes()[..end];
        let _ = read_text(cut);
        let _ = patch_text(cut, &set, DATE);
    }
}
