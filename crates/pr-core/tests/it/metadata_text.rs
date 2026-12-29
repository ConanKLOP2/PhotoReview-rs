//! The text properties of XMP (`pr_core::metadata`): typed limits, reading, patching and writing to disk. Rust-only, no C# test to
//! mirror. All documents are synthetic.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use pr_core::abstractions::SystemClock;
use pr_core::metadata::{
    BackupStore, Flag, JpegXmpError, Label, LabelNames, Rating, Replaced, SidecarError, SidecarWriter, TextEdit,
    TextError, TextField, TextValues, WriteOutcome, XmpChange, XmpError, XmpMetadata, export_marks, export_packet,
    export_packet_with, export_text, parse_text, patch, patch_text, read, read_jpeg_xmp, read_text,
};
use pr_core::settings::metadata_settings::MIN_BACKUP_CAP_BYTES;
use pr_test_support::FakeFileSystem;

use crate::metadata_writer::FakeReplacer;

const IMAGE: &str = r"C:\photos\a.cr3";
const SIDECAR: &str = r"C:\photos\a.xmp";
const JPEG: &str = r"C:\photos\a.jpg";
const BACKUPS: &str = r"C:\data\xmp-backup";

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
        only_if: Vec::new(),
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
        only_if: Vec::new(),
    };
    let out = patched(&start, &set);
    for (field, sample) in samples() {
        assert_eq!(values(&out, field), strings(&sample), "{field:?}: {out}");
    }
    let names = LabelNames::default();
    let without_texts = |text: &str| {
        let mut values = read(text.as_bytes(), &names).unwrap();
        values.text = None;
        values
    };
    assert_eq!(without_texts(&out), without_texts(&start));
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

// ---- through the writer -----------------------------------------------------------------------------------------------------

fn change(set: &[(TextField, &[&str])]) -> XmpChange {
    XmpChange::Text(edit(set))
}

fn stars(count: u8) -> XmpChange {
    XmpChange::Rating(Rating::new(count).unwrap())
}

fn disk() -> (Arc<FakeFileSystem>, SidecarWriter) {
    let disk = Arc::new(FakeFileSystem::new());
    disk.add_file(IMAGE, b"raw");
    disk.add_dir(r"C:\data");
    let replacer = Arc::new(FakeReplacer {
        disk: disk.clone(),
        ..Default::default()
    });
    let backups = BackupStore::new(disk.clone(), PathBuf::from(BACKUPS), MIN_BACKUP_CAP_BYTES);
    let writer = SidecarWriter::new(disk.clone(), replacer, Arc::new(SystemClock), backups);
    (disk, writer)
}

fn write(
    writer: &SidecarWriter,
    change: &XmpChange,
    expected: Option<&XmpChange>,
) -> Result<(WriteOutcome, Replaced), SidecarError> {
    let names = LabelNames::default();
    writer.write_replacing(Path::new(IMAGE), Path::new(SIDECAR), change, &names, expected)
}

fn backup_count(disk: &FakeFileSystem) -> usize {
    disk.all_files()
        .into_iter()
        .filter(|path| path.starts_with(BACKUPS) && path.extension().is_some_and(|e| e == "xmp"))
        .count()
}

fn read_disk(disk: &FakeFileSystem) -> XmpMetadata {
    read(&disk.file_content(SIDECAR).expect("sidecar"), &LabelNames::default()).unwrap()
}

fn held(values: &XmpMetadata, field: TextField) -> Vec<String> {
    values
        .text
        .as_deref()
        .map(|text| text.get(field).to_vec())
        .unwrap_or_default()
}

/// A JPEG without XMP.
fn jpeg() -> Vec<u8> {
    let segment = |code: u8, payload: &[u8]| {
        let length = u16::try_from(payload.len() + 2).unwrap();
        [&[0xFF, code][..], &length.to_be_bytes(), payload].concat()
    };
    [
        vec![0xFF, 0xD8],
        segment(0xC0, &[8, 0, 1, 0, 1, 1, 1, 0x11, 0]),
        segment(0xDA, &[1, 1, 0, 0, 63, 0]),
        vec![7, 0xFF, 0xD9],
    ]
    .concat()
}

#[test]
fn reading_a_document_gives_its_texts_and_none_without_any() {
    let names = LabelNames::default();
    assert_eq!(read(TEMPLATE.as_bytes(), &names).unwrap().text, None);
    let read = read(several_descriptions().as_bytes(), &names).unwrap();
    assert_eq!(held(&read, TextField::City), ["Hue"]);
}

#[test]
fn a_rating_of_a_document_without_texts_changes_only_the_rating() {
    let out = patch(TEMPLATE.as_bytes(), &stars(3), &LabelNames::default(), DATE)
        .unwrap()
        .unwrap();
    let expected = TEMPLATE.replace("1970-01-01T00:00:00Z\">", &format!("{DATE}\"\r\n    xmp:Rating=\"3\">"));
    assert_eq!(String::from_utf8(out).unwrap(), expected);
}

#[test]
fn a_new_sidecar_is_created_without_a_backup_and_an_update_keeps_one() {
    let (disk, writer) = disk();
    let (outcome, _) = write(&writer, &change(&[(TextField::Title, &["T"])]), None).unwrap();
    assert_eq!((outcome, backup_count(&disk)), (WriteOutcome::Created, 0));
    let (outcome, _) = write(&writer, &change(&[(TextField::City, &["Hue"])]), None).unwrap();
    assert_eq!((outcome, backup_count(&disk)), (WriteOutcome::Updated, 1));
    let values = read_disk(&disk);
    assert_eq!(held(&values, TextField::Title), ["T"]);
    assert_eq!(held(&values, TextField::City), ["Hue"]);
}

#[test]
fn a_removal_alone_creates_no_sidecar() {
    let (disk, writer) = disk();
    let removal = change(&[(TextField::Title, &[]), (TextField::City, &[])]);
    assert!(removal.clears());
    assert!(!change(&[(TextField::Title, &[]), (TextField::City, &["x"])]).clears());
    assert_eq!(
        write(&writer, &removal, None).unwrap(),
        (WriteOutcome::Unchanged, Replaced::Nothing)
    );
    assert_eq!(disk.file_content(SIDECAR), None);
}

#[test]
fn an_undo_takes_back_only_the_fields_that_changed() {
    let (disk, writer) = disk();
    write(
        &writer,
        &change(&[(TextField::Title, &["Old"]), (TextField::City, &["Hue"])]),
        None,
    )
    .unwrap();
    let asked = change(&[(TextField::Title, &["New"]), (TextField::City, &["Hue"])]);
    let (_, replaced) = write(&writer, &asked, None).unwrap();
    let previous = change(&[(TextField::Title, &["Old"])]);
    let written = change(&[(TextField::Title, &["New"])]);
    assert_eq!(
        replaced,
        Replaced::Value {
            previous: previous.clone(),
            written: written.clone()
        }
    );

    write(&writer, &previous, Some(&written)).unwrap();
    let values = read_disk(&disk);
    assert_eq!(held(&values, TextField::Title), ["Old"]);
    assert_eq!(held(&values, TextField::City), ["Hue"]);
}

#[test]
fn an_undo_after_an_outside_edit_leaves_the_file() {
    let (disk, writer) = disk();
    let written = change(&[(TextField::Title, &["Mine"])]);
    write(&writer, &written, None).unwrap();
    let theirs = patched(
        std::str::from_utf8(&disk.file_content(SIDECAR).unwrap()).unwrap(),
        &edit(&[(TextField::Title, &["Theirs"])]),
    );
    disk.add_file(SIDECAR, theirs.as_bytes());
    let result = write(&writer, &change(&[(TextField::Title, &[])]), Some(&written));
    assert!(matches!(result, Err(SidecarError::NotExpected)), "{result:?}");
    assert_eq!(disk.file_content(SIDECAR).unwrap(), theirs.as_bytes());
}

#[test]
fn a_refused_field_is_never_written_and_the_others_still_are() {
    let (disk, writer) = disk();
    let odd = document("", "<dc:title><rdf:Bag/></dc:title>");
    disk.add_file(SIDECAR, odd.as_bytes());
    let values = read_disk(&disk);
    assert!(values.text.as_deref().unwrap().is_refused(TextField::Title));

    let result = write(&writer, &change(&[(TextField::Title, &["T"])]), None);
    assert!(
        matches!(result, Err(SidecarError::Xmp(XmpError::UnsupportedValue("dc:title")))),
        "{result:?}"
    );
    assert_eq!(disk.file_content(SIDECAR).unwrap(), odd.as_bytes());
    write(&writer, &change(&[(TextField::City, &["Hue"])]), None).unwrap();
    assert_eq!(held(&read_disk(&disk), TextField::City), ["Hue"]);
}

#[test]
fn a_sidecar_that_a_rating_creates_starts_with_the_texts_that_can_be_written() {
    let (disk, writer) = disk();
    let mut seed = read(
        patched(TEMPLATE, &edit(&[(TextField::Creator, &["An", "Bo"])])).as_bytes(),
        &LabelNames::default(),
    )
    .unwrap();
    let mut texts = seed.text.as_deref().cloned().unwrap();
    texts.values[TextField::Title.index()] = strings(&[" not trimmed "]);
    texts.values[TextField::City.index()] = strings(&["Hue"]);
    texts.refused = 1 << TextField::City.index();
    seed.text = Some(Arc::new(texts));

    let names = LabelNames::default();
    writer
        .write_seeded(Path::new(IMAGE), Path::new(SIDECAR), &stars(2), &names, None, &seed)
        .unwrap();
    let values = read_disk(&disk);
    assert_eq!(values.rating, Rating::new(2));
    assert_eq!(held(&values, TextField::Creator), ["An", "Bo"]);
    assert_eq!(held(&values, TextField::Title), Vec::<String>::new());
    assert_eq!(held(&values, TextField::City), Vec::<String>::new());
}

#[test]
fn a_jpeg_takes_a_text_and_gives_it_back() {
    let (disk, writer) = disk();
    disk.add_file(JPEG, &jpeg());
    let names = LabelNames::default();
    let caption = change(&[(TextField::Caption, &["C"])]);
    let (outcome, replaced) = writer
        .write_jpeg_replacing(Path::new(JPEG), &caption, &names, None)
        .unwrap();
    assert_eq!(outcome, WriteOutcome::Updated);
    let shown = read_jpeg_xmp(disk.as_ref(), JPEG, &names).unwrap();
    assert_eq!(held(&shown, TextField::Caption), ["C"]);

    let Replaced::Value { previous, written } = replaced else {
        panic!("{replaced:?}")
    };
    writer
        .write_jpeg_replacing(Path::new(JPEG), &previous, &names, Some(&written))
        .unwrap();
    assert_eq!(read_jpeg_xmp(disk.as_ref(), JPEG, &names).unwrap().text, None);
}

#[test]
fn a_text_too_large_for_a_jpeg_changes_nothing() {
    let (disk, writer) = disk();
    disk.add_file(JPEG, &jpeg());
    let long = "x".repeat(70_000);
    let caption = change(&[(TextField::Caption, &[long.as_str()])]);
    let result = writer.write_jpeg_replacing(Path::new(JPEG), &caption, &LabelNames::default(), None);
    assert!(
        matches!(result, Err(SidecarError::Jpeg(JpegXmpError::SegmentTooLarge))),
        "{result:?}"
    );
    assert_eq!(disk.file_content(JPEG).unwrap(), jpeg());
}

// ---- what an export keeps ---------------------------------------------------------------------------------------------

fn texts(set: &[(TextField, &[&str])]) -> TextValues {
    let mut texts = TextValues::default();
    for (field, values) in set {
        texts.values[field.index()] = strings(values);
    }
    texts
}

/// SOI, `packet` as the XMP segment, EOI.
fn jpeg_with_xmp(packet: &str) -> Vec<u8> {
    let header = b"http://ns.adobe.com/xap/1.0/\0";
    let length = u16::try_from(2 + header.len() + packet.len()).expect("one segment");
    let mut jpeg = vec![0xFF, 0xD8, 0xFF, 0xE1];
    jpeg.extend_from_slice(&length.to_be_bytes());
    jpeg.extend_from_slice(header);
    jpeg.extend_from_slice(packet.as_bytes());
    jpeg.extend_from_slice(&[0xFF, 0xD9]);
    jpeg
}

fn rights(text: &str) -> String {
    format!("<dc:rights><rdf:Alt><rdf:li xml:lang=\"x-default\">{text}</rdf:li></rdf:Alt></dc:rights>")
}

fn creator(name: &str) -> String {
    format!("<dc:creator><rdf:Seq><rdf:li>{name}</rdf:li></rdf:Seq></dc:creator>")
}

/// The disk of a pair `a.jpg` + `a.cr3` with the sidecar `sidecar`.
fn pair(sidecar: &str) -> FakeFileSystem {
    let disk = FakeFileSystem::new();
    disk.add_file(JPEG, b"jpeg");
    disk.add_file(IMAGE, b"raw");
    disk.add_file(SIDECAR, sidecar.as_bytes());
    disk
}

#[test]
fn the_export_packet_holds_the_five_texts_and_no_place_or_date() {
    let all = texts(&[
        (TextField::Title, &["A & <b>"]),
        (TextField::Caption, &["two\r\nlines"]),
        (TextField::Creator, &["Ann", "Bo"]),
        (TextField::Copyright, &["\u{a9} Ann"]),
        (TextField::UsageTerms, &["ask first"]),
        (TextField::City, &["Hue"]),
        (TextField::Country, &["Vietnam"]),
    ]);

    let packet = export_packet(&all).expect("packet").expect("not empty");

    let written = String::from_utf8(packet).expect("UTF-8");
    let mut expected = all.clone();
    expected.values[TextField::City.index()].clear();
    expected.values[TextField::Country.index()].clear();
    assert_eq!(read_text(written.as_bytes()), Ok(expected));
    for absent in ["Hue", "Vietnam", "MetadataDate"] {
        assert!(!written.contains(absent), "{absent}");
    }
}

#[test]
fn an_export_packet_without_a_text_is_none_and_a_too_long_one_is_refused() {
    assert_eq!(export_packet(&TextValues::default()), Ok(None));
    assert_eq!(export_packet(&texts(&[(TextField::City, &["Hue"])])), Ok(None));

    let long = "x".repeat(65_502);
    assert_eq!(
        export_packet(&texts(&[(TextField::Caption, &[&long])])),
        Err(XmpError::TooLarge)
    );
}

#[test]
fn export_text_takes_each_field_from_the_sidecar_and_else_from_the_jpeg() {
    // A star alone made this sidecar; its rating contradicts itself, which must not cost the copyright.
    let sidecar = document(
        "photoshop:City=\"Hue\"",
        &format!(
            "<xmp:Rating>1</xmp:Rating><xmp:Rating>2</xmp:Rating>{}",
            creator("Side")
        ),
    );
    let jpeg = jpeg_with_xmp(&document("", &format!("{}{}", creator("Inner"), rights("(c) Inner"))));

    let read = export_text(&pair(&sidecar), JPEG, &jpeg).expect("texts");

    assert_eq!(
        read,
        texts(&[(TextField::Creator, &["Side"]), (TextField::Copyright, &["(c) Inner"])])
    );
}

#[test]
fn export_text_of_a_raw_reads_its_sidecar_and_of_a_lone_jpeg_its_own_xmp() {
    let disk = pair(&document("", &rights("(c) Side")));
    assert_eq!(
        export_text(&disk, IMAGE, b"not looked at").expect("RAW"),
        texts(&[(TextField::Copyright, &["(c) Side"])])
    );

    let lone = FakeFileSystem::new();
    lone.add_file(JPEG, b"jpeg");
    let jpeg = jpeg_with_xmp(&document("", &creator("Inner")));
    assert_eq!(
        export_text(&lone, JPEG, &jpeg).expect("JPEG"),
        texts(&[(TextField::Creator, &["Inner"])])
    );
    let broken = jpeg_with_xmp("<x:xmpmeta");
    assert_eq!(
        export_text(&lone, JPEG, &broken).expect("a broken packet gives nothing"),
        TextValues::default()
    );
}

#[test]
fn export_text_fails_for_a_sidecar_that_would_lose_the_creator_or_copyright() {
    for sidecar in [
        "not XML".to_owned(),
        document("dc:rights=\"x\"", ""),
        document("dc:creator=\"x\"", ""),
    ] {
        let result = export_text(&pair(&sidecar), IMAGE, b"");
        assert_eq!(
            result.map_err(|error| error.kind()),
            Err(std::io::ErrorKind::InvalidData),
            "{sidecar}"
        );
    }
    // A refused title is left out, also where the JPEG has one.
    let sidecar = document("dc:title=\"x\"", "");
    let inner = document(
        "",
        "<dc:title><rdf:Alt><rdf:li xml:lang=\"x-default\">Inner</rdf:li></rdf:Alt></dc:title>",
    );
    assert_eq!(
        export_text(&pair(&sidecar), JPEG, &jpeg_with_xmp(&inner)).expect("texts"),
        TextValues::default()
    );
}

// ---- writes with a condition ------------------------------------------------------------------------------------------------

/// `set`, each field of `only_if` written only over the values given there.
fn only_if(set: &[(TextField, &[&str])], conditions: &[(TextField, &[&str])]) -> XmpChange {
    XmpChange::Text(TextEdit {
        only_if: edit(conditions).set,
        ..edit(set)
    })
}

/// A sidecar with these texts.
fn sidecar_with(set: &[(TextField, &[&str])]) -> Vec<u8> {
    patched(TEMPLATE, &edit(set)).into_bytes()
}

fn seed_with(set: &[(TextField, &[&str])]) -> XmpMetadata {
    XmpMetadata {
        text: Some(Arc::new(texts(set))),
        ..XmpMetadata::default()
    }
}

fn write_over_seed(
    writer: &SidecarWriter,
    change: &XmpChange,
    seed: &XmpMetadata,
) -> Result<(WriteOutcome, Replaced), SidecarError> {
    let names = LabelNames::default();
    writer.write_seeded(Path::new(IMAGE), Path::new(SIDECAR), change, &names, None, seed)
}

fn backups(disk: &FakeFileSystem) -> usize {
    disk.all_files()
        .into_iter()
        .filter(|path| path.starts_with(BACKUPS))
        .count()
}

const NONE: &[&str] = &[];

#[test]
fn a_write_over_an_empty_field_only_is_made_while_there_is_no_value() {
    let change = only_if(&[(TextField::Caption, &["New"])], &[(TextField::Caption, NONE)]);

    let (disk, writer) = disk();
    let (outcome, _) = write(&writer, &change, None).unwrap();
    assert_eq!(outcome, WriteOutcome::Created);
    assert_eq!(held(&read_disk(&disk), TextField::Caption), ["New"]);

    disk.add_file(SIDECAR, &sidecar_with(&[(TextField::City, &["Hue"])]));
    let (outcome, _) = write(&writer, &change, None).unwrap();
    assert_eq!(outcome, WriteOutcome::Updated);
    assert_eq!(held(&read_disk(&disk), TextField::Caption), ["New"]);
}

#[test]
fn a_held_back_write_leaves_the_file_and_makes_no_backup() {
    let (disk, writer) = disk();
    let theirs = sidecar_with(&[(TextField::Caption, &["Theirs"])]);
    disk.add_file(SIDECAR, &theirs);

    let change = only_if(&[(TextField::Caption, &["New"])], &[(TextField::Caption, NONE)]);
    let result = write(&writer, &change, None);
    assert!(matches!(result, Err(SidecarError::HeldBack)), "{result:?}");
    let differing = only_if(&[(TextField::Caption, &["New"])], &[(TextField::Caption, &["Old"])]);
    let result = write(&writer, &differing, None);
    assert!(matches!(result, Err(SidecarError::HeldBack)), "{result:?}");

    assert_eq!(disk.file_content(SIDECAR).unwrap(), theirs);
    assert_eq!(backups(&disk), 0);
}

#[test]
fn a_write_over_the_named_value_is_made() {
    let (disk, writer) = disk();
    disk.add_file(SIDECAR, &sidecar_with(&[(TextField::Caption, &["Old"])]));
    let change = only_if(&[(TextField::Caption, &["New"])], &[(TextField::Caption, &["Old"])]);
    let (outcome, replaced) = write(&writer, &change, None).unwrap();
    assert_eq!(outcome, WriteOutcome::Updated);
    assert_eq!(
        replaced,
        Replaced::Value {
            previous: self::change(&[(TextField::Caption, &["Old"])]),
            written: self::change(&[(TextField::Caption, &["New"])]),
        }
    );
}

#[test]
fn a_value_that_only_the_seed_holds_counts_as_present() {
    let (disk, writer) = disk();
    let seed = seed_with(&[(TextField::Caption, &["From the JPEG"])]);
    let change = only_if(&[(TextField::Caption, &["New"])], &[(TextField::Caption, NONE)]);
    let result = write_over_seed(&writer, &change, &seed);
    assert!(matches!(result, Err(SidecarError::HeldBack)), "{result:?}");
    assert_eq!(disk.file_content(SIDECAR), None);

    // A shape that is not taken over into the sidecar is still not an empty field.
    let refused = TextValues {
        refused: 1 << TextField::Caption.index(),
        ..TextValues::default()
    };
    let seed = XmpMetadata {
        text: Some(Arc::new(refused)),
        ..XmpMetadata::default()
    };
    let result = write_over_seed(&writer, &change, &seed);
    assert!(matches!(result, Err(SidecarError::HeldBack)), "{result:?}");
    assert_eq!(disk.file_content(SIDECAR), None);
}

#[test]
fn a_removal_next_to_a_held_back_field_is_made_in_the_new_sidecar() {
    let (disk, writer) = disk();
    let seed = seed_with(&[(TextField::Title, &["t"]), (TextField::Caption, &["c"])]);
    let change = only_if(
        &[(TextField::Title, &["x"]), (TextField::Caption, NONE)],
        &[(TextField::Title, NONE)],
    );

    let (outcome, replaced) = write_over_seed(&writer, &change, &seed).unwrap();

    assert_eq!(outcome, WriteOutcome::Created);
    assert_eq!(
        replaced,
        Replaced::Value {
            previous: self::change(&[(TextField::Caption, &["c"])]),
            written: self::change(&[(TextField::Caption, &[])]),
        }
    );
    assert_eq!(held(&read_disk(&disk), TextField::Title), ["t"]);
    assert_eq!(held(&read_disk(&disk), TextField::Caption), Vec::<String>::new());
}

#[test]
fn only_the_fields_that_are_not_held_back_are_written_and_undone() {
    let (disk, writer) = disk();
    disk.add_file(SIDECAR, &sidecar_with(&[(TextField::Title, &["Theirs"])]));
    let change = only_if(
        &[(TextField::Title, &["Mine"]), (TextField::City, &["Hue"])],
        &[(TextField::Title, NONE), (TextField::City, NONE)],
    );

    let (outcome, replaced) = write(&writer, &change, None).unwrap();

    assert_eq!(outcome, WriteOutcome::Updated);
    let previous = self::change(&[(TextField::City, &[])]);
    let written = self::change(&[(TextField::City, &["Hue"])]);
    assert_eq!(
        replaced,
        Replaced::Value {
            previous: previous.clone(),
            written: written.clone(),
        }
    );
    assert_eq!(held(&read_disk(&disk), TextField::Title), ["Theirs"]);
    assert_eq!(held(&read_disk(&disk), TextField::City), ["Hue"]);

    write(&writer, &previous, Some(&written)).unwrap();
    assert_eq!(held(&read_disk(&disk), TextField::Title), ["Theirs"]);
    assert_eq!(held(&read_disk(&disk), TextField::City), Vec::<String>::new());
}

#[test]
fn a_field_that_already_holds_the_wanted_value_is_unchanged_not_held_back() {
    let (disk, writer) = disk();
    let theirs = sidecar_with(&[(TextField::Title, &["T"]), (TextField::Caption, &["C"])]);
    disk.add_file(SIDECAR, &theirs);

    let same = only_if(&[(TextField::Title, &["T"])], &[(TextField::Title, NONE)]);
    assert_eq!(
        write(&writer, &same, None).unwrap(),
        (WriteOutcome::Unchanged, Replaced::Nothing)
    );
    // Next to a field that is held back, nothing is written and that is what is said.
    let mixed = only_if(
        &[(TextField::Title, &["T"]), (TextField::Caption, &["D"])],
        &[(TextField::Title, NONE), (TextField::Caption, NONE)],
    );
    let result = write(&writer, &mixed, None);
    assert!(matches!(result, Err(SidecarError::HeldBack)), "{result:?}");
    assert_eq!(disk.file_content(SIDECAR).unwrap(), theirs);
}

#[test]
fn a_write_with_a_condition_keeps_the_other_languages() {
    let (disk, writer) = disk();
    let title = "<dc:title><rdf:Alt><rdf:li xml:lang=\"x-default\">Old</rdf:li>\
                 <rdf:li xml:lang=\"fr\">Vieux</rdf:li></rdf:Alt></dc:title>";
    disk.add_file(SIDECAR, document("", title).as_bytes());
    let change = only_if(&[(TextField::Title, &["New"])], &[(TextField::Title, &["Old"])]);
    write(&writer, &change, None).unwrap();
    let out = String::from_utf8(disk.file_content(SIDECAR).unwrap()).unwrap();
    assert!(out.contains("xml:lang=\"fr\">Vieux<"), "{out}");
    assert_eq!(values(&out, TextField::Title), ["New"]);
}

#[test]
fn a_refused_field_with_a_condition_is_held_back_and_without_one_stays_an_error() {
    let (disk, writer) = disk();
    let odd = document("", "<dc:title><rdf:Bag/></dc:title>");
    disk.add_file(SIDECAR, odd.as_bytes());
    let title = only_if(&[(TextField::Title, &["T"])], &[(TextField::Title, NONE)]);
    let result = write(&writer, &title, None);
    assert!(matches!(result, Err(SidecarError::HeldBack)), "{result:?}");

    // The city is held back and the title has no condition.
    disk.add_file(
        SIDECAR,
        document("photoshop:City=\"Hue\"", "<dc:title><rdf:Bag/></dc:title>").as_bytes(),
    );
    let unconditioned = only_if(
        &[(TextField::Title, &["T"]), (TextField::City, &["Vinh"])],
        &[(TextField::City, NONE)],
    );
    let result = write(&writer, &unconditioned, None);
    assert!(
        matches!(result, Err(SidecarError::Xmp(XmpError::UnsupportedValue("dc:title")))),
        "{result:?}"
    );

    disk.add_file(SIDECAR, odd.as_bytes());
    let both = only_if(
        &[(TextField::Title, &["T"]), (TextField::City, &["Vinh"])],
        &[(TextField::Title, NONE), (TextField::City, NONE)],
    );
    let (_, replaced) = write(&writer, &both, None).unwrap();
    assert_eq!(
        replaced,
        Replaced::Value {
            previous: change(&[(TextField::City, &[])]),
            written: change(&[(TextField::City, &["Vinh"])]),
        }
    );
}

#[test]
fn a_value_saved_by_another_program_meanwhile_is_judged_again() {
    let disk = Arc::new(FakeFileSystem::new());
    disk.add_file(IMAGE, b"raw");
    disk.add_dir(r"C:\data");
    disk.add_file(SIDECAR, &sidecar_with(&[(TextField::City, &["Hue"])]));
    let replacer = Arc::new(FakeReplacer {
        disk: disk.clone(),
        ..Default::default()
    });
    let theirs = sidecar_with(&[(TextField::Title, &["Theirs"])]);
    let saved = theirs.clone();
    let mut done = false;
    *replacer.before.lock().unwrap() = Some(Box::new(move |disk: &FakeFileSystem| {
        if !std::mem::replace(&mut done, true) {
            disk.add_file(SIDECAR, &saved);
        }
    }));
    let backup_store = BackupStore::new(disk.clone(), PathBuf::from(BACKUPS), MIN_BACKUP_CAP_BYTES);
    let writer = SidecarWriter::new(disk.clone(), replacer, Arc::new(SystemClock), backup_store);

    let change = only_if(&[(TextField::Title, &["Mine"])], &[(TextField::Title, NONE)]);
    let result = write(&writer, &change, None);

    assert!(matches!(result, Err(SidecarError::HeldBack)), "{result:?}");
    assert_eq!(disk.file_content(SIDECAR).unwrap(), theirs);
}

#[test]
fn a_jpeg_is_judged_by_its_own_values() {
    let (disk, writer) = disk();
    disk.add_file(JPEG, &jpeg());
    let names = LabelNames::default();
    let put = |change: &XmpChange| writer.write_jpeg_replacing(Path::new(JPEG), change, &names, None);

    let empty_only = only_if(&[(TextField::Caption, &["C"])], &[(TextField::Caption, NONE)]);
    assert_eq!(put(&empty_only).unwrap().0, WriteOutcome::Updated);
    let held_jpeg = disk.file_content(JPEG).unwrap();

    let other = only_if(&[(TextField::Caption, &["D"])], &[(TextField::Caption, NONE)]);
    let result = put(&other);
    assert!(matches!(result, Err(SidecarError::HeldBack)), "{result:?}");
    assert_eq!(disk.file_content(JPEG).unwrap(), held_jpeg);
    assert_eq!(backups(&disk), 0);

    let mixed = only_if(
        &[(TextField::Caption, &["D"]), (TextField::City, &["Hue"])],
        &[(TextField::Caption, NONE)],
    );
    let (_, replaced) = put(&mixed).unwrap();
    assert_eq!(
        replaced,
        Replaced::Value {
            previous: change(&[(TextField::City, &[])]),
            written: change(&[(TextField::City, &["Hue"])]),
        }
    );
    let shown = read_jpeg_xmp(disk.as_ref(), JPEG, &names).unwrap();
    assert_eq!(held(&shown, TextField::Caption), ["C"]);
}

fn marks_of(packet: &[u8]) -> XmpMetadata {
    pr_core::metadata::read(packet, &Default::default()).expect("read")
}

#[test]
fn an_export_packet_holds_the_rating_label_and_keywords_and_nothing_else_of_the_marks() {
    let marks = XmpMetadata {
        rating: Rating::new(4),
        flag: Some(Flag::Picked),
        label: Some(Label::Custom("To print & frame".to_owned())),
        keywords: strings(&["Dog", "a<b", "dog"]).into(),
        ..XmpMetadata::default()
    };

    let packet = export_packet_with(&TextValues::default(), &marks)
        .expect("packet")
        .expect("something to write");

    let read = marks_of(&packet);
    assert_eq!(read.rating, Rating::new(4));
    assert_eq!(read.label, marks.label);
    assert_eq!(read.keywords.to_vec(), strings(&["Dog", "a<b"]));
    assert_eq!(read.flag, None, "the pick flag is not asked for");
    let text = String::from_utf8(packet).expect("UTF-8");
    for absent in ["MetadataDate", "hierarchicalSubject", "xmpDM:pick", "City"] {
        assert!(!text.contains(absent), "{absent}: {text}");
    }
}

#[test]
fn marks_are_added_beside_the_texts_and_nothing_at_all_gives_no_packet() {
    let mut texts = TextValues::default();
    texts.values[TextField::Title.index()] = strings(&["T"]);
    let marks = XmpMetadata {
        rating: Rating::new(1),
        ..XmpMetadata::default()
    };

    let packet = export_packet_with(&texts, &marks).expect("packet").expect("written");

    let read = marks_of(&packet);
    assert_eq!(read.rating, Rating::new(1));
    assert_eq!(read.text.expect("texts").get(TextField::Title), strings(&["T"]));
    // Without marks the packet is that of the texts alone, and unrated is no mark.
    assert_eq!(
        export_packet_with(&texts, &XmpMetadata::default()),
        export_packet(&texts)
    );
    let unrated = XmpMetadata {
        rating: Some(Rating::UNRATED),
        ..XmpMetadata::default()
    };
    assert_eq!(export_packet_with(&TextValues::default(), &unrated), Ok(None));
}

#[test]
fn the_marks_of_an_export_are_those_of_the_sidecar_else_of_the_jpeg() {
    let sidecar = document(r#"xmp:Rating="2""#, "");
    let mut jpeg = vec![0xFF, 0xD8, 0xFF, 0xE1];
    let mut payload = b"http://ns.adobe.com/xap/1.0/\0".to_vec();
    payload.extend_from_slice(document(r#"xmp:Rating="5" xmp:Label="Red""#, "").as_bytes());
    jpeg.extend_from_slice(&u16::try_from(payload.len() + 2).expect("short").to_be_bytes());
    jpeg.extend_from_slice(&payload);
    jpeg.extend_from_slice(&[0xFF, 0xD9]);

    let with_sidecar = export_marks(r"C:\p\a.jpg", Some(sidecar.as_bytes()), &jpeg).expect("marks");
    assert_eq!((with_sidecar.rating, with_sidecar.label), (Rating::new(2), None));
    let without = export_marks(r"C:\p\a.jpg", None, &jpeg).expect("marks");
    assert_eq!((without.rating, without.label), (Rating::new(5), Some(Label::Red)));
    assert_eq!(
        export_marks(r"C:\p\a.tif", None, &jpeg).expect("marks"),
        XmpMetadata::default()
    );

    assert!(export_marks(r"C:\p\a.jpg", Some(b"<x:xmpmeta"), &jpeg).is_err());
    let structured = document("", "<dc:subject>one</dc:subject>");
    assert!(export_marks(r"C:\p\a.jpg", Some(structured.as_bytes()), &jpeg).is_err());
}

#[test]
fn keywords_of_a_jpeg_that_are_not_understood_are_not_dropped_silently() {
    let packet = document(r#"xmp:Rating="5""#, "<dc:subject>one</dc:subject>");
    let mut payload = b"http://ns.adobe.com/xap/1.0/\0".to_vec();
    payload.extend_from_slice(packet.as_bytes());
    let mut jpeg = vec![0xFF, 0xD8, 0xFF, 0xE1];
    jpeg.extend_from_slice(&u16::try_from(payload.len() + 2).expect("short").to_be_bytes());
    jpeg.extend_from_slice(&payload);
    jpeg.extend_from_slice(&[0xFF, 0xD9]);

    let marks = export_marks(r"C:\p\a.jpg", None, &jpeg);

    assert!(marks.is_err(), "{marks:?}");
}
