//! Exact values of what `SidecarWriter::write_replacing` reports and guards (R6): the old text of each field, the
//! written change, and the `expected` check. Rust-only, no C# counterpart.

use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use pr_core::abstractions::{FileReplacer, FileSystem, SystemClock};
use pr_core::metadata::{
    BackupStore, Flag, Label, LabelNames, Rating, Replaced, SidecarError, SidecarWriter, WriteOutcome, XmpChange,
};
use pr_core::settings::metadata_settings::MIN_BACKUP_CAP_BYTES;
use pr_test_support::FakeFileSystem;

const IMAGE: &str = r"C:\photos\a.cr3";
const SIDECAR: &str = r"C:\photos\a.xmp";
const BACKUPS: &str = r"C:\data\xmp-backup";

struct MoveReplacer(Arc<FakeFileSystem>);

impl FileReplacer for MoveReplacer {
    fn is_read_only(&self, _path: &Path) -> io::Result<bool> {
        Ok(false)
    }

    fn replace(&self, target: &Path, replacement: &Path, displaced: &Path) -> io::Result<()> {
        self.0.move_file(target, displaced)?;
        self.0.move_file(replacement, target)
    }
}

/// A sidecar with the given attributes on its description (for example `xmp:Rating="3"`).
fn document(attributes: &[&str]) -> Vec<u8> {
    let attributes: String = attributes.iter().map(|a| format!("\r\n    {a}")).collect();
    format!(
        "<x:xmpmeta xmlns:x=\"adobe:ns:meta/\">\r\n <rdf:RDF xmlns:rdf=\"http://www.w3.org/1999/02/22-rdf-syntax-ns#\">\r\n  \
         <rdf:Description rdf:about=\"\"\r\n    xmlns:xmp=\"http://ns.adobe.com/xap/1.0/\"\r\n    \
         xmlns:xmpDM=\"http://ns.adobe.com/xmp/1.0/DynamicMedia/\"{attributes}/>\r\n </rdf:RDF>\r\n</x:xmpmeta>\r\n"
    )
    .into_bytes()
}

struct Rig {
    disk: Arc<FakeFileSystem>,
    writer: SidecarWriter,
}

impl Rig {
    fn new(sidecar: Option<&[&str]>) -> Self {
        let disk = Arc::new(FakeFileSystem::new());
        disk.add_file(IMAGE, b"raw");
        disk.add_dir(r"C:\data");
        if let Some(attributes) = sidecar {
            disk.add_file(SIDECAR, &document(attributes));
        }
        let backups = BackupStore::new(disk.clone(), PathBuf::from(BACKUPS), MIN_BACKUP_CAP_BYTES);
        let writer = SidecarWriter::new(
            disk.clone(),
            Arc::new(MoveReplacer(disk.clone())),
            Arc::new(SystemClock),
            backups,
        );
        Self { disk, writer }
    }

    fn replacing(
        &self,
        change: &XmpChange,
        names: &LabelNames,
        expected: Option<&XmpChange>,
    ) -> Result<(WriteOutcome, Replaced), SidecarError> {
        self.writer
            .write_replacing(Path::new(IMAGE), Path::new(SIDECAR), change, names, expected)
    }

    fn replaced(&self, change: &XmpChange) -> Replaced {
        self.replacing(change, &LabelNames::default(), None)
            .expect("the write succeeds")
            .1
    }

    fn sidecar(&self) -> Option<Vec<u8>> {
        self.disk.file_content(SIDECAR)
    }
}

fn stars(n: u8) -> XmpChange {
    XmpChange::Rating(Rating::new(n).expect("a valid rating"))
}

fn value(previous: XmpChange, written: XmpChange) -> Replaced {
    Replaced::Value { previous, written }
}

fn custom(text: &str) -> XmpChange {
    XmpChange::Label(Some(Label::Custom(text.to_owned())))
}

#[test]
fn a_rating_replaces_the_text_of_the_rating_field_only() {
    // Flag, label and good are set too: only xmp:Rating counts for a rating.
    let rig = Rig::new(Some(&[r#"xmp:Rating="3""#, r#"xmpDM:pick="1""#, r#"xmp:Label="Red""#]));
    assert_eq!(rig.replaced(&stars(5)), value(stars(3), stars(5)));
}

#[test]
fn a_flag_replaces_the_text_of_the_pick_field_only() {
    let rig = Rig::new(Some(&[r#"xmp:Rating="3""#, r#"xmpDM:pick="1""#, r#"xmp:Label="Red""#]));
    assert_eq!(
        rig.replaced(&XmpChange::Flag(Flag::Rejected)),
        value(XmpChange::Flag(Flag::Picked), XmpChange::Flag(Flag::Rejected))
    );
}

#[test]
fn a_label_replaces_the_text_of_the_label_field_only() {
    let rig = Rig::new(Some(&[
        r#"xmp:Rating="3""#,
        r#"xmpDM:pick="1""#,
        r#"xmp:Label="Second""#,
    ]));
    assert_eq!(
        rig.replaced(&XmpChange::Label(Some(Label::Blue))),
        value(custom("Second"), custom("Blue"))
    );
}

#[test]
fn an_absent_field_comes_back_as_its_neutral_value() {
    let rig = Rig::new(Some(&[]));
    assert_eq!(rig.replaced(&stars(2)), value(stars(0), stars(2)));
    assert_eq!(
        rig.replaced(&XmpChange::Flag(Flag::Picked)),
        value(XmpChange::Flag(Flag::Unflagged), XmpChange::Flag(Flag::Picked))
    );
    assert_eq!(
        rig.replaced(&XmpChange::Label(Some(Label::Green))),
        value(XmpChange::Label(None), custom("Green"))
    );
}

#[test]
fn an_empty_field_is_absent() {
    let rig = Rig::new(Some(&[r#"xmp:Rating="""#, r#"xmpDM:pick="""#, r#"xmp:Label="""#]));
    assert_eq!(rig.replaced(&stars(4)), value(stars(0), stars(4)));
    assert_eq!(
        rig.replaced(&XmpChange::Flag(Flag::Rejected)),
        value(XmpChange::Flag(Flag::Unflagged), XmpChange::Flag(Flag::Rejected))
    );
    assert_eq!(
        rig.replaced(&XmpChange::Label(Some(Label::Red))),
        value(XmpChange::Label(None), custom("Red"))
    );
}

#[test]
fn every_rating_text_this_app_writes_comes_back() {
    for old in 0..=5u8 {
        let rig = Rig::new(Some(&[&format!(r#"xmp:Rating="{old}""#)]));
        let new = if old == 5 { 4 } else { 5 };
        assert_eq!(rig.replaced(&stars(new)), value(stars(old), stars(new)), "old {old}");
    }
}

#[test]
fn a_rating_text_this_app_never_writes_is_unknown() {
    for old in ["-1", "6", "03", "+3", "3.0", "abc"] {
        let rig = Rig::new(Some(&[&format!(r#"xmp:Rating="{old}""#)]));
        // A rating the reader treats as unrated is still changed, and its text cannot be put back.
        let result = rig.replacing(&stars(2), &LabelNames::default(), None);
        if let Ok((_, replaced)) = result {
            assert_eq!(replaced, Replaced::Unknown, "old {old:?}");
        }
    }
}

#[test]
fn a_rating_of_minus_one_is_unknown_and_is_overwritten() {
    let rig = Rig::new(Some(&[r#"xmp:Rating="-1""#]));
    let (outcome, replaced) = rig
        .replacing(&stars(2), &LabelNames::default(), None)
        .expect("the write succeeds");
    assert_eq!(outcome, WriteOutcome::Updated);
    assert_eq!(replaced, Replaced::Unknown);
}

#[test]
fn every_pick_text_this_app_writes_comes_back() {
    for (text, flag) in [("-1", Flag::Rejected), ("0", Flag::Unflagged), ("1", Flag::Picked)] {
        let rig = Rig::new(Some(&[&format!(r#"xmpDM:pick="{text}""#)]));
        let new = if flag == Flag::Picked {
            Flag::Rejected
        } else {
            Flag::Picked
        };
        assert_eq!(
            rig.replaced(&XmpChange::Flag(new)),
            value(XmpChange::Flag(flag), XmpChange::Flag(new)),
            "old {text}"
        );
    }
}

#[test]
fn a_pick_text_this_app_never_writes_is_unknown() {
    let rig = Rig::new(Some(&[r#"xmpDM:pick="2""#]));
    assert_eq!(rig.replaced(&XmpChange::Flag(Flag::Picked)), Replaced::Unknown);
}

#[test]
fn a_replaced_label_keeps_its_old_text_whatever_the_names_are() {
    let rig = Rig::new(Some(&[r#"xmp:Label="Rouge""#]));
    let names = LabelNames {
        red: "Rouge".to_owned(),
        ..LabelNames::default()
    };
    let (_, replaced) = rig
        .replacing(&XmpChange::Label(Some(Label::Blue)), &names, None)
        .expect("the write succeeds");
    // The old text is not turned into Label::Red, the colour it names now.
    assert_eq!(replaced, value(custom("Rouge"), custom("Blue")));
}

#[test]
fn the_written_label_is_reported_by_the_text_written_under_the_names() {
    let rig = Rig::new(Some(&[]));
    let names = LabelNames {
        yellow: "Jaune".to_owned(),
        ..LabelNames::default()
    };
    let (_, replaced) = rig
        .replacing(&XmpChange::Label(Some(Label::Yellow)), &names, None)
        .expect("the write succeeds");
    assert_eq!(replaced, value(XmpChange::Label(None), custom("Jaune")));
}

#[test]
fn a_removed_label_is_reported_as_no_label() {
    let rig = Rig::new(Some(&[r#"xmp:Label="Red""#]));
    assert_eq!(
        rig.replaced(&XmpChange::Label(None)),
        value(custom("Red"), XmpChange::Label(None))
    );
}

#[test]
fn a_write_that_changes_nothing_replaces_nothing() {
    let rig = Rig::new(Some(&[
        r#"xmp:Rating="3""#,
        r#"xmpDM:pick="1""#,
        r#"xmpDM:good="true""#,
        r#"xmp:Label="Red""#,
    ]));
    let before = rig.sidecar();
    for change in [
        stars(3),
        XmpChange::Flag(Flag::Picked),
        XmpChange::Label(Some(Label::Red)),
    ] {
        let (outcome, replaced) = rig
            .replacing(&change, &LabelNames::default(), None)
            .expect("the write succeeds");
        assert_eq!(outcome, WriteOutcome::Unchanged);
        assert_eq!(replaced, Replaced::Nothing);
    }
    assert_eq!(rig.sidecar(), before);
}

#[test]
fn clearing_a_field_of_a_photo_without_a_sidecar_replaces_nothing_and_creates_nothing() {
    let rig = Rig::new(None);
    for change in [stars(0), XmpChange::Flag(Flag::Unflagged), XmpChange::Label(None)] {
        let (outcome, replaced) = rig
            .replacing(&change, &LabelNames::default(), None)
            .expect("the write succeeds");
        assert_eq!(outcome, WriteOutcome::Unchanged);
        assert_eq!(replaced, Replaced::Nothing);
    }
    assert!(rig.sidecar().is_none());
}

#[test]
fn creating_a_sidecar_reports_the_neutral_value_it_replaced() {
    for (change, previous, written) in [
        (stars(4), stars(0), stars(4)),
        (
            XmpChange::Flag(Flag::Rejected),
            XmpChange::Flag(Flag::Unflagged),
            XmpChange::Flag(Flag::Rejected),
        ),
        (
            XmpChange::Label(Some(Label::Green)),
            XmpChange::Label(None),
            custom("Green"),
        ),
    ] {
        let rig = Rig::new(None);
        let (outcome, replaced) = rig
            .replacing(&change, &LabelNames::default(), None)
            .expect("the write succeeds");
        assert_eq!(outcome, WriteOutcome::Created);
        assert_eq!(replaced, value(previous, written));
        assert!(rig.sidecar().is_some());
    }
}

#[test]
fn an_expected_value_lets_the_write_through_when_the_field_holds_it() {
    let names = LabelNames::default();
    let rig = Rig::new(Some(&[
        r#"xmp:Rating="4""#,
        r#"xmpDM:pick="-1""#,
        r#"xmp:Label="Blue""#,
    ]));
    let (outcome, _) = rig
        .replacing(&stars(1), &names, Some(&stars(4)))
        .expect("rating as expected");
    assert_eq!(outcome, WriteOutcome::Updated);
    let (outcome, _) = rig
        .replacing(
            &XmpChange::Flag(Flag::Picked),
            &names,
            Some(&XmpChange::Flag(Flag::Rejected)),
        )
        .expect("flag as expected");
    assert_eq!(outcome, WriteOutcome::Updated);
    let (outcome, _) = rig
        .replacing(
            &XmpChange::Label(Some(Label::Red)),
            &names,
            Some(&XmpChange::Label(Some(Label::Blue))),
        )
        .expect("label as expected");
    assert_eq!(outcome, WriteOutcome::Updated);
}

#[test]
fn an_expected_value_that_is_not_there_refuses_and_leaves_everything_as_it_is() {
    let names = LabelNames::default();
    let rig = Rig::new(Some(&[
        r#"xmp:Rating="4""#,
        r#"xmpDM:pick="-1""#,
        r#"xmp:Label="Blue""#,
    ]));
    let before = rig.sidecar();
    let refused = [
        (stars(1), stars(3)),
        (XmpChange::Flag(Flag::Picked), XmpChange::Flag(Flag::Picked)),
        (XmpChange::Label(Some(Label::Red)), XmpChange::Label(Some(Label::Green))),
        (XmpChange::Label(Some(Label::Red)), XmpChange::Label(None)),
    ];
    for (change, expected) in refused {
        let result = rig.replacing(&change, &names, Some(&expected));
        assert!(
            matches!(result, Err(SidecarError::NotExpected)),
            "{expected:?}: {result:?}"
        );
    }
    assert_eq!(rig.sidecar(), before);
    assert!(
        rig.disk.all_files().iter().all(|path| !path.starts_with(BACKUPS)),
        "a refused write makes no backup"
    );
}

#[test]
fn an_expected_field_is_compared_to_its_own_property() {
    // The rating is what the flag change expects as a pick text, and the other way round.
    let rig = Rig::new(Some(&[r#"xmp:Rating="1""#, r#"xmpDM:pick="0""#]));
    let result = rig.replacing(
        &XmpChange::Flag(Flag::Picked),
        &LabelNames::default(),
        Some(&XmpChange::Flag(Flag::Picked)),
    );
    assert!(matches!(result, Err(SidecarError::NotExpected)), "{result:?}");
    let (outcome, _) = rig
        .replacing(
            &XmpChange::Flag(Flag::Picked),
            &LabelNames::default(),
            Some(&XmpChange::Flag(Flag::Unflagged)),
        )
        .expect("the pick text is 0");
    assert_eq!(outcome, WriteOutcome::Updated);
}

#[test]
fn an_expected_absent_label_matches_a_sidecar_without_one() {
    let rig = Rig::new(Some(&[r#"xmp:Rating="2""#]));
    let (outcome, replaced) = rig
        .replacing(
            &XmpChange::Label(Some(Label::Red)),
            &LabelNames::default(),
            Some(&XmpChange::Label(None)),
        )
        .expect("no label is what was expected");
    assert_eq!(outcome, WriteOutcome::Updated);
    assert_eq!(replaced, value(XmpChange::Label(None), custom("Red")));
}

#[test]
fn an_expected_rating_of_zero_is_not_an_absent_rating() {
    // Writing 0 leaves the text "0", so an absent field is not what that write left.
    let rig = Rig::new(Some(&[]));
    let result = rig.replacing(&stars(3), &LabelNames::default(), Some(&stars(0)));
    assert!(matches!(result, Err(SidecarError::NotExpected)), "{result:?}");
}

#[test]
fn an_expected_value_without_a_sidecar_refuses_and_creates_nothing() {
    let rig = Rig::new(None);
    for expected in [XmpChange::Label(None), stars(0)] {
        let result = rig.replacing(&stars(3), &LabelNames::default(), Some(&expected));
        assert!(matches!(result, Err(SidecarError::NotExpected)), "{result:?}");
    }
    assert!(rig.sidecar().is_none());
    assert!(rig.disk.all_files().iter().all(|path| path != Path::new(SIDECAR)));
}

#[test]
fn an_expected_label_is_compared_by_the_text_the_names_give_it() {
    let names = LabelNames {
        red: "Rouge".to_owned(),
        ..LabelNames::default()
    };
    let rig = Rig::new(Some(&[r#"xmp:Label="Rouge""#]));
    let (outcome, _) = rig
        .replacing(
            &XmpChange::Label(None),
            &names,
            Some(&XmpChange::Label(Some(Label::Red))),
        )
        .expect("the label text is Rouge");
    assert_eq!(outcome, WriteOutcome::Updated);

    let rig = Rig::new(Some(&[r#"xmp:Label="Red""#]));
    let result = rig.replacing(
        &XmpChange::Label(None),
        &names,
        Some(&XmpChange::Label(Some(Label::Red))),
    );
    assert!(matches!(result, Err(SidecarError::NotExpected)), "{result:?}");
}

#[test]
fn write_still_reports_only_the_outcome() {
    let rig = Rig::new(Some(&[r#"xmp:Rating="1""#]));
    let names = LabelNames::default();
    let (image, sidecar) = (Path::new(IMAGE), Path::new(SIDECAR));
    assert_eq!(
        rig.writer.write(image, sidecar, &stars(2), &names).expect("writes"),
        WriteOutcome::Updated
    );
    assert_eq!(
        rig.writer.write(image, sidecar, &stars(2), &names).expect("writes"),
        WriteOutcome::Unchanged
    );
}

#[test]
fn a_refused_write_says_so_in_words() {
    let rig = Rig::new(Some(&[r#"xmp:Rating="1""#]));
    let Err(error) = rig.replacing(&stars(2), &LabelNames::default(), Some(&stars(5))) else {
        panic!("the write is refused");
    };
    assert_eq!(error.to_string(), "the value in the XMP file has been changed since");
}
