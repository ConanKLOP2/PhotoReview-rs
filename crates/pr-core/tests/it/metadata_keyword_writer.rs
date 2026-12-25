//! Keyword writes into sidecars and JPEG files over the in-memory disk. Rust-only, no C# counterpart. All documents
//! and JPEGs are synthetic.

use std::collections::BTreeSet;
use std::io::{self, Cursor};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use pr_core::abstractions::{FileSystem, SystemClock};
use pr_core::edit::store::identify;
use pr_core::metadata::{
    BackupStore, JpegXmpError, KeywordEdit, Label, LabelNames, Rating, Replaced, SidecarError, SidecarWriter,
    WriteOutcome, XmpChange, XmpError, XmpMetadata, patch, patch_jpeg, read, read_jpeg_xmp,
};
use pr_core::settings::metadata_settings::MIN_BACKUP_CAP_BYTES;
use pr_test_support::{FakeFileSystem, HookFileSystem};

use crate::metadata_writer::FakeReplacer;

const IMAGE: &str = r"C:\photos\a.cr3";
const SIDECAR: &str = r"C:\photos\a.xmp";
const JPEG: &str = r"C:\photos\a.jpg";
const BACKUPS: &str = r"C:\data\xmp-backup";
const DATE: &str = "2030-01-01T00:00:00Z";
const RDF_NS: &str = "http://www.w3.org/1999/02/22-rdf-syntax-ns#";
const HEADER: &[u8] = b"http://ns.adobe.com/xap/1.0/\0";

// ---- documents --------------------------------------------------------------------------------------------------------------

/// A CRLF sidecar of another program with `inside` in its Description; `extra` are more attributes of it.
fn lightroom(extra: &str, inside: &str) -> String {
    format!(
        "<x:xmpmeta xmlns:x=\"adobe:ns:meta/\">\r\n <rdf:RDF xmlns:rdf=\"{RDF_NS}\">\r\n  \
         <rdf:Description rdf:about=\"\"\r\n    xmlns:xmp=\"http://ns.adobe.com/xap/1.0/\"\r\n    \
         xmlns:dc=\"http://purl.org/dc/elements/1.1/\"\r\n    xmlns:lr=\"http://ns.adobe.com/lightroom/1.0/\"\r\n    \
         xmlns:crs=\"http://ns.adobe.com/camera-raw-settings/1.0/\"\r\n    xmp:Rating=\"2\"{extra}\r\n    \
         crs:Exposure2012=\"+0.5\">{inside}\r\n  </rdf:Description>\r\n </rdf:RDF>\r\n</x:xmpmeta>\r\n"
    )
}

fn list(name: &str, entries: &[&str]) -> String {
    let items: String = entries
        .iter()
        .map(|entry| format!("\r\n     <rdf:li>{entry}</rdf:li>"))
        .collect();
    format!("\r\n   <{name}>\r\n    <rdf:Bag>{items}\r\n    </rdf:Bag>\r\n   </{name}>")
}

fn subject(words: &[&str]) -> String {
    list("dc:subject", words)
}

fn hierarchy(paths: &[&str]) -> String {
    list("lr:hierarchicalSubject", paths)
}

fn strings(words: &[&str]) -> Vec<String> {
    words.iter().map(|word| (*word).to_owned()).collect()
}

fn add(words: &[&str]) -> XmpChange {
    XmpChange::Keywords(KeywordEdit::adding(strings(words)))
}

fn remove(words: &[&str]) -> XmpChange {
    XmpChange::Keywords(KeywordEdit::removing(strings(words)))
}

fn stars(n: u8) -> XmpChange {
    XmpChange::Rating(Rating::new(n).unwrap())
}

fn words_of(bytes: &[u8]) -> Vec<String> {
    read(bytes, &LabelNames::default()).unwrap().keywords.to_vec()
}

fn patched(document: &str, change: &XmpChange) -> String {
    let bytes = patch(document.as_bytes(), change, &LabelNames::default(), DATE)
        .unwrap()
        .expect("a change");
    String::from_utf8(bytes).unwrap()
}

/// The `written` change and the `previous` one of a write.
fn both_ways(replaced: Replaced) -> (XmpChange, XmpChange) {
    match replaced {
        Replaced::Value { previous, written } => (previous, written),
        other => panic!("{other:?}"),
    }
}

// ---- sidecar rig ------------------------------------------------------------------------------------------------------------

struct Rig {
    disk: Arc<FakeFileSystem>,
    replacer: Arc<FakeReplacer>,
}

impl Rig {
    fn new() -> Self {
        let disk = Arc::new(FakeFileSystem::new());
        disk.add_file(IMAGE, b"raw");
        disk.add_dir(r"C:\data");
        let replacer = Arc::new(FakeReplacer {
            disk: disk.clone(),
            ..Default::default()
        });
        Self { disk, replacer }
    }

    fn with_sidecar(document: &str) -> Self {
        let rig = Self::new();
        rig.disk.add_file(SIDECAR, document.as_bytes());
        rig
    }

    fn writer_on(&self, file_system: Arc<dyn FileSystem>) -> SidecarWriter {
        let backups = BackupStore::new(file_system.clone(), PathBuf::from(BACKUPS), MIN_BACKUP_CAP_BYTES);
        SidecarWriter::new(file_system, self.replacer.clone(), Arc::new(SystemClock), backups)
    }

    fn writer(&self) -> SidecarWriter {
        self.writer_on(self.disk.clone())
    }

    fn write(&self, change: &XmpChange) -> Result<(WriteOutcome, Replaced), SidecarError> {
        write(&self.writer(), change, None)
    }

    fn undo(&self, previous: &XmpChange, written: &XmpChange) -> Result<(WriteOutcome, Replaced), SidecarError> {
        write(&self.writer(), previous, Some(written))
    }

    fn sidecar(&self) -> Option<Vec<u8>> {
        self.disk.file_content(SIDECAR)
    }

    fn words(&self) -> Vec<String> {
        words_of(&self.sidecar().expect("sidecar"))
    }

    fn photo_files(&self) -> BTreeSet<String> {
        self.disk
            .all_files()
            .into_iter()
            .filter(|path| path.parent() == Some(Path::new(r"C:\photos")))
            .map(|path| path.file_name().unwrap().to_string_lossy().into_owned())
            .collect()
    }

    fn backups(&self) -> Vec<Vec<u8>> {
        self.disk
            .all_files()
            .into_iter()
            .filter(|path| path.starts_with(BACKUPS) && path.extension().is_some_and(|e| e == "xmp"))
            .map(|path| self.disk.file_content(path).unwrap())
            .collect()
    }
}

fn write(
    writer: &SidecarWriter,
    change: &XmpChange,
    expected: Option<&XmpChange>,
) -> Result<(WriteOutcome, Replaced), SidecarError> {
    writer.write_replacing(
        Path::new(IMAGE),
        Path::new(SIDECAR),
        change,
        &LabelNames::default(),
        expected,
    )
}

fn alone() -> BTreeSet<String> {
    ["a.cr3".to_owned()].into()
}

fn with_sidecar_file() -> BTreeSet<String> {
    ["a.cr3", "a.xmp"].map(str::to_owned).into()
}

// ---- tests ------------------------------------------------------------------------------------------------------------------

#[test]
fn adding_keeps_every_other_byte_and_reports_what_was_really_added() {
    let old = lightroom(
        "\r\n    xmp:MetadataDate=\"2000-01-01T00:00:00Z\"",
        &subject(&["A", "B"]).replace("<rdf:li>A", "<rdf:li xml:lang=\"x-default\">A"),
    );
    let rig = Rig::with_sidecar(&old);
    let (outcome, replaced) = rig.write(&add(&["b", "C"])).unwrap();
    assert_eq!(outcome, WriteOutcome::Updated);
    let (_, written) = both_ways(replaced);
    let XmpChange::Keywords(edit) = written else {
        panic!("not a keyword change")
    };
    assert_eq!((edit.add, edit.remove), (strings(&["C"]), Vec::new()));
    assert_eq!(rig.words(), ["A", "B", "C"]);

    let now = String::from_utf8(rig.sidecar().unwrap()).unwrap();
    let from = now.find("MetadataDate=\"").unwrap() + "MetadataDate=\"".len();
    let date = &now[from..from + now[from..].find('"').unwrap()];
    assert_ne!(date, "2000-01-01T00:00:00Z");
    let expected = old
        .replace("2000-01-01T00:00:00Z", date)
        .replace("<rdf:li>B</rdf:li>", "<rdf:li>B</rdf:li>\r\n     <rdf:li>C</rdf:li>");
    assert_eq!(now, expected);
}

#[test]
fn adding_and_undoing_gives_the_old_bytes_back() {
    let old = lightroom("", &subject(&["A", "B"]));
    let rig = Rig::with_sidecar(&old);
    let (previous, written) = both_ways(rig.write(&add(&["x"])).unwrap().1);
    assert_eq!(rig.words(), ["A", "B", "x"]);
    assert_eq!(rig.undo(&previous, &written).unwrap().0, WriteOutcome::Updated);
    assert_eq!(rig.sidecar().unwrap(), old.into_bytes());
}

#[test]
fn removing_a_word_removes_the_paths_ending_in_it_and_undo_gives_both_back() {
    let old = lightroom(
        "",
        &format!(
            "{}{}",
            subject(&["dog", "cat"]),
            hierarchy(&["Animal|Dog", "Dog|Puppy"])
        ),
    );
    let rig = Rig::with_sidecar(&old);
    let (previous, written) = both_ways(rig.write(&remove(&["dog"])).unwrap().1);
    let now = String::from_utf8(rig.sidecar().unwrap()).unwrap();
    assert_eq!(rig.words(), ["cat"]);
    assert!(!now.contains("Animal|Dog") && now.contains("Dog|Puppy"), "{now}");

    rig.undo(&previous, &written).unwrap();
    let now = String::from_utf8(rig.sidecar().unwrap()).unwrap();
    assert_eq!(rig.words(), ["cat", "dog"]);
    assert!(now.contains("Animal|Dog") && now.contains("Dog|Puppy"), "{now}");
}

#[test]
fn undoing_an_added_word_keeps_a_path_that_was_there_before() {
    let old = lightroom("", &hierarchy(&["Animal|Dog"]));
    let rig = Rig::with_sidecar(&old);
    let (previous, written) = both_ways(rig.write(&add(&["Dog"])).unwrap().1);
    assert_eq!(rig.words(), ["Dog"]);
    rig.undo(&previous, &written).unwrap();
    assert_eq!(rig.sidecar().unwrap(), old.into_bytes());
}

#[test]
fn every_document_shape_takes_both_new_lists() {
    let both = XmpChange::Keywords(KeywordEdit {
        add: strings(&["w & <1> \"q\" 'r'"]),
        add_paths: strings(&["A|w"]),
        exact: true,
        ..KeywordEdit::default()
    });
    let xmp = "xmlns:xmp=\"http://ns.adobe.com/xap/1.0/\"";
    let wrap = |description: &str| {
        format!(
            "<x:xmpmeta xmlns:x=\"adobe:ns:meta/\">\n <rdf:RDF xmlns:rdf=\"{RDF_NS}\">\n  {description}\n \
             </rdf:RDF>\n</x:xmpmeta>"
        )
    };
    let documents = [
        // A self-closing Description gets one splice for both lists.
        wrap(&format!("<rdf:Description {xmp} xmp:Rating=\"2\"/>")),
        wrap(&format!("<rdf:Description {xmp}>\n  </rdf:Description>")),
        // `dc` means something else here.
        wrap(&format!(
            "<rdf:Description {xmp} xmlns:dc=\"http://example.com/\"></rdf:Description>"
        )),
        format!("<r:RDF xmlns:r=\"{RDF_NS}\"><r:Description {xmp}/></r:RDF>"),
        format!("<RDF xmlns=\"{RDF_NS}\"><Description {xmp}></Description></RDF>"),
    ];
    for document in &documents {
        let once = patched(document, &both);
        assert_eq!(words_of(once.as_bytes()), ["w & <1> \"q\" 'r'"], "{once}");
        assert!(once.contains(">A|w</"), "{once}");
        assert_eq!(
            patch(once.as_bytes(), &both, &LabelNames::default(), DATE),
            Ok(None),
            "{once}"
        );
    }
    assert!(patched(&documents[2], &both).contains("<dc1:subject xmlns:dc1="));
    assert!(patched(&documents[3], &both).contains("<r:Bag>"));
    assert!(patched(&documents[4], &both).contains("<Bag>"));
}

#[test]
fn a_new_list_follows_the_line_breaks_and_the_indent_of_the_document() {
    let wrap = |description: &str| {
        format!(
            "<x:xmpmeta xmlns:x=\"adobe:ns:meta/\">\r\n <rdf:RDF xmlns:rdf=\"{RDF_NS}\">\r\n  {description}\r\n \
             </rdf:RDF>\r\n</x:xmpmeta>\r\n"
        )
    };
    let dc = "xmlns:dc=\"http://purl.org/dc/elements/1.1/\"";
    let old = wrap(&format!("<rdf:Description {dc}/>"));
    let new = wrap(&format!(
        "<rdf:Description {dc}>{}\r\n  </rdf:Description>",
        subject(&["a"])
    ));
    assert_eq!(patched(&old, &add(&["a"])), new);
}

#[test]
fn a_property_without_items_is_replaced_and_an_emptied_one_removed() {
    for empty in [
        "<dc:subject/>",
        "<dc:subject></dc:subject>",
        "<dc:subject><rdf:Bag/></dc:subject>",
    ] {
        let old = lightroom("", &format!("\r\n   {empty}"));
        let once = patched(&old, &add(&["a"]));
        assert_eq!(words_of(once.as_bytes()), ["a"], "{once}");
        let cleared = patched(&once, &remove(&["a"]));
        assert!(!cleared.contains("dc:subject"), "{cleared}");
    }
}

#[test]
fn a_structure_that_is_not_understood_refuses_keywords_but_not_ratings() {
    let cases = [
        (
            lightroom("\r\n    dc:subject=\"x\"", ""),
            XmpError::UnsupportedValue("dc:subject"),
        ),
        (
            lightroom("", &format!("{}{}", subject(&["a"]), subject(&["b"]))),
            XmpError::Contradictory("dc:subject"),
        ),
        (
            lightroom(
                "",
                &subject(&["a"]).replace("<rdf:li>a</rdf:li>", "<rdf:li rdf:resource=\"u\"/>"),
            ),
            XmpError::UnsupportedValue("dc:subject"),
        ),
    ];
    for (old, error) in cases {
        let rig = Rig::with_sidecar(&old);
        let result = rig.write(&add(&["c"]));
        assert!(
            matches!(&result, Err(SidecarError::Xmp(found)) if *found == error),
            "{result:?}"
        );
        assert_eq!(rig.sidecar().unwrap(), old.clone().into_bytes());
        assert!(rig.backups().is_empty());
        assert_eq!(rig.photo_files(), with_sidecar_file());
        assert_eq!(rig.write(&stars(4)).unwrap().0, WriteOutcome::Updated);
    }
}

#[test]
fn only_removing_makes_no_sidecar_and_adding_creates_one() {
    let rig = Rig::new();
    assert_eq!(rig.write(&remove(&["a"])).unwrap().0, WriteOutcome::Unchanged);
    assert_eq!(rig.photo_files(), alone());
    assert_eq!(rig.write(&add(&["a", "b"])).unwrap().0, WriteOutcome::Created);
    assert_eq!(rig.words(), ["a", "b"]);
    assert_eq!(rig.photo_files(), with_sidecar_file());
}

#[test]
fn a_new_sidecar_starts_with_the_seed_and_undo_goes_back_to_it() {
    let rig = Rig::new();
    let seed = XmpMetadata {
        rating: Rating::new(4),
        label: Some(Label::Red),
        keywords: strings(&["x", "y"]).into(),
        ..XmpMetadata::default()
    };
    let writer = rig.writer();
    let seeded = |change: &XmpChange| {
        writer.write_seeded(
            Path::new(IMAGE),
            Path::new(SIDECAR),
            change,
            &LabelNames::default(),
            None,
            &seed,
        )
    };
    let (outcome, replaced) = seeded(&add(&["Y", "z"])).unwrap();
    assert_eq!(outcome, WriteOutcome::Created);
    assert_eq!(rig.words(), ["x", "y", "z"]);
    let (previous, written) = both_ways(replaced);
    rig.undo(&previous, &written).unwrap();
    assert_eq!(rig.words(), ["x", "y"]);
    let shown = read(&rig.sidecar().unwrap(), &LabelNames::default()).unwrap();
    assert_eq!((shown.rating, shown.label), (Rating::new(4), Some(Label::Red)));

    // An existing sidecar gets only what was asked.
    rig.write(&remove(&["x"])).unwrap();
    seeded(&add(&["q"])).unwrap();
    assert_eq!(rig.words(), ["y", "q"]);
}

#[test]
fn only_removing_makes_no_sidecar_even_with_seed_words() {
    let rig = Rig::new();
    let (outcome, _) = rig
        .writer()
        .write_seeded(
            Path::new(IMAGE),
            Path::new(SIDECAR),
            &remove(&["a"]),
            &LabelNames::default(),
            None,
            &XmpMetadata {
                keywords: strings(&["x"]).into(),
                ..XmpMetadata::default()
            },
        )
        .unwrap();
    assert_eq!(outcome, WriteOutcome::Unchanged);
    assert_eq!(rig.photo_files(), alone());
}

#[test]
fn a_replaced_sidecar_that_cannot_be_read_back_is_kept_and_the_write_succeeds() {
    let old = lightroom("", &subject(&["A"]));
    let rig = Rig::with_sidecar(&old);
    let faults = Arc::new(HookFileSystem::new(rig.disk.clone()));
    faults.set_open_read_hook(Some(Arc::new(|path: &Path| {
        path.extension()
            .is_some_and(|e| e == "old")
            .then(|| io::Error::other("locked"))
    })));
    let (outcome, _) = write(&rig.writer_on(faults), &add(&["C"]), None).unwrap();
    assert_eq!(outcome, WriteOutcome::Updated);
    assert_eq!(rig.words(), ["A", "C"]);
    let kept: Vec<PathBuf> = rig
        .disk
        .all_files()
        .into_iter()
        .filter(|path| path.extension().is_some_and(|e| e == "old"))
        .collect();
    assert_eq!(kept.len(), 1, "{kept:?}");
    assert_eq!(rig.disk.file_content(&kept[0]).unwrap(), old.into_bytes());
}

#[test]
fn the_backup_and_the_refusals_are_those_of_a_rating() {
    let old = lightroom("", &subject(&["A"]));
    let rig = Rig::with_sidecar(&old);
    rig.replacer.read_only.store(true, Ordering::SeqCst);
    assert!(matches!(rig.write(&add(&["C"])), Err(SidecarError::ReadOnly)));
    rig.replacer.read_only.store(false, Ordering::SeqCst);

    let faults = Arc::new(HookFileSystem::new(rig.disk.clone()));
    faults.set_open_append_hook(Some(Arc::new(|path: &Path| {
        path.starts_with(BACKUPS).then(|| io::Error::other("disk full"))
    })));
    let result = write(&rig.writer_on(faults), &add(&["C"]), None);
    assert!(matches!(result, Err(SidecarError::Backup(_))), "{result:?}");
    assert_eq!(rig.sidecar().unwrap(), old.clone().into_bytes());
    assert_eq!(rig.photo_files(), with_sidecar_file());

    rig.write(&add(&["C"])).unwrap();
    assert_eq!(rig.backups(), [old.into_bytes()]);
}

#[test]
fn a_save_between_the_read_and_the_swap_is_patched_and_kept() {
    let rig = Rig::with_sidecar(&lightroom("", &subject(&["A"])));
    let hooks = Arc::new(HookFileSystem::new(rig.disk.clone()));
    let disk = rig.disk.clone();
    let reads = AtomicUsize::new(0);
    hooks.set_open_read_hook(Some(Arc::new(move |path: &Path| {
        // The second read of the sidecar is the check before the swap.
        if path == Path::new(SIDECAR) && reads.fetch_add(1, Ordering::SeqCst) == 1 {
            disk.add_file(SIDECAR, lightroom("", &subject(&["other"])).as_bytes());
        }
        None
    })));
    write(&rig.writer_on(hooks), &add(&["C"]), None).unwrap();
    assert_eq!(rig.words(), ["other", "C"]);
}

#[test]
fn undo_is_refused_when_the_added_word_is_gone_and_keeps_words_added_since() {
    let rig = Rig::with_sidecar(&lightroom("", &subject(&["A", "B"])));
    let (previous, written) = both_ways(rig.write(&add(&["C"])).unwrap().1);

    rig.disk
        .add_file(SIDECAR, lightroom("", &subject(&["A", "B"])).as_bytes());
    assert!(matches!(rig.undo(&previous, &written), Err(SidecarError::NotExpected)));

    rig.disk
        .add_file(SIDECAR, lightroom("", &subject(&["A", "B", "C", "D"])).as_bytes());
    rig.undo(&previous, &written).unwrap();
    assert_eq!(rig.words(), ["A", "B", "D"]);
}

// ---- JPEG -------------------------------------------------------------------------------------------------------------------

fn segment(code: u8, payload: &[u8]) -> Vec<u8> {
    let length = u16::try_from(payload.len() + 2).unwrap();
    [&[0xFF, code][..], &length.to_be_bytes(), payload].concat()
}

fn packet(attributes: &str) -> Vec<u8> {
    let packet = format!(
        "<x:xmpmeta xmlns:x=\"adobe:ns:meta/\"><rdf:RDF xmlns:rdf=\"{RDF_NS}\"><rdf:Description \
         xmlns:xmp=\"http://ns.adobe.com/xap/1.0/\" {attributes}/></rdf:RDF></x:xmpmeta>"
    );
    segment(0xE1, &[HEADER, packet.as_bytes()].concat())
}

/// Tables, image data and end of image.
fn picture() -> Vec<u8> {
    [
        segment(0xC0, &[8, 0, 1, 0, 1, 1, 1, 0x11, 0]),
        segment(0xDA, &[1, 1, 0, 0, 63, 0]),
        vec![7, 0xFF, 0xD9],
    ]
    .concat()
}

fn jpeg_with(extra: &[Vec<u8>]) -> Vec<u8> {
    [vec![0xFF, 0xD8], extra.concat(), picture()].concat()
}

fn jpeg_rig(photo: &[u8]) -> Rig {
    let rig = Rig::new();
    rig.disk.add_file(JPEG, photo);
    rig
}

fn write_jpeg(rig: &Rig, change: &XmpChange) -> Result<(WriteOutcome, Replaced), SidecarError> {
    rig.writer()
        .write_jpeg_replacing(Path::new(JPEG), change, &LabelNames::default(), None)
}

#[test]
fn a_jpeg_keeps_its_picture_and_undo_takes_the_word_back() {
    for old in [jpeg_with(&[]), jpeg_with(&[packet("xmp:Rating=\"2\"")])] {
        let rig = jpeg_rig(&old);
        let (outcome, replaced) = write_jpeg(&rig, &add(&["a"])).unwrap();
        assert_eq!(outcome, WriteOutcome::Updated);
        let new = rig.disk.file_content(JPEG).unwrap();
        assert!(new.ends_with(&picture()));
        assert_eq!(
            identify(&mut Cursor::new(&old)).unwrap().fingerprint,
            identify(&mut Cursor::new(&new)).unwrap().fingerprint
        );
        let shown = |rig: &Rig| {
            read_jpeg_xmp(rig.disk.as_ref(), JPEG, &LabelNames::default())
                .unwrap()
                .keywords
                .to_vec()
        };
        assert_eq!(shown(&rig), ["a"]);

        let (previous, written) = both_ways(replaced);
        rig.writer()
            .write_jpeg_replacing(Path::new(JPEG), &previous, &LabelNames::default(), Some(&written))
            .unwrap();
        assert!(shown(&rig).is_empty());
    }
}

#[test]
fn removing_from_a_jpeg_without_xmp_writes_nothing() {
    let old = jpeg_with(&[]);
    let rig = jpeg_rig(&old);
    assert_eq!(write_jpeg(&rig, &remove(&["a"])).unwrap().0, WriteOutcome::Unchanged);
    assert_eq!(rig.disk.file_content(JPEG).unwrap(), old);
}

#[test]
fn a_refused_jpeg_keyword_write_leaves_the_file_as_it_was() {
    let long = "a".repeat(70_000);
    let maker_note = segment(0xE1, b"Exif\0\0XX*\0\0\0\0\x08\0\0");
    let extended = packet("xmlns:xmpNote=\"http://ns.adobe.com/xmp/note/\" xmpNote:HasExtendedXMP=\"AB\"");
    let cases = [
        (jpeg_with(&[packet("")]), add(&[&long]), JpegXmpError::SegmentTooLarge),
        (jpeg_with(&[extended]), add(&["a"]), JpegXmpError::ExtendedXmp),
        (
            jpeg_with(&[segment(0xEB, b"JP\0\x01")]),
            add(&["a"]),
            JpegXmpError::Signed,
        ),
        (
            [jpeg_with(&[maker_note]), b"preview".to_vec()].concat(),
            add(&["a"]),
            JpegXmpError::MakerNote,
        ),
    ];
    for (old, change, error) in cases {
        let rig = jpeg_rig(&old);
        let result = write_jpeg(&rig, &change);
        assert!(
            matches!(&result, Err(SidecarError::Jpeg(found)) if *found == error),
            "{error:?}: {result:?}"
        );
        assert_eq!(rig.disk.file_content(JPEG).unwrap(), old);
        assert_eq!(
            patch_jpeg(&old, &change, &LabelNames::default(), DATE),
            Err(error),
            "refused before any file is touched"
        );
    }
}
