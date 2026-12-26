//! The reader of the Lensfun database (Rust-only): hand-written documents, hostile files, the store, and every shipped
//! file.

use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::Instant;

use pr_core::abstractions::NullLog;
use pr_core::lens::{DocumentError, LensAnswer, LensDatabase, LensStore, MAX_FILE_BYTES, PhotoLens};
use pr_test_support::{LogLevel, RecordingLog, TempRoot};

fn shipped_folder() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("..")
        .join("assets")
        .join("lensfun")
        .join("db")
}

/// The shipped database, read once for all tests.
pub fn shipped() -> &'static LensDatabase {
    static DATABASE: OnceLock<LensDatabase> = OnceLock::new();
    DATABASE.get_or_init(|| LensDatabase::load_folder(&shipped_folder(), &NullLog).expect("the shipped database"))
}

pub const SMALL: &str = r#"<?xml version="1.0"?>
<!DOCTYPE lensdatabase SYSTEM "lensfun-database.dtd">
<lensdatabase version="2">
    <mount><name>Acme A</name><compat>M42</compat><compat>m42</compat></mount>
    <camera>
        <maker>Acme Corporation</maker><maker lang="en">Acme</maker>
        <model>Acme One</model><mount>Acme A</mount><cropfactor>1.5</cropfactor>
    </camera>
    <lens>
        <maker>Acme</maker><model>Acme 50mm f/2</model><model lang="en">Fifty</model>
        <mount>Acme A</mount><cropfactor>1.5</cropfactor><unknown attribute="1"/>
        <calibration>
            <distortion model="poly3" focal="50" k1="0.01"/>
            <distortion model="acm" focal="50" k1="0.01"/>
            <distortion model="poly3" focal="nonsense" k1="0.01"/>
            <distortion model="poly3" focal="50" k1="1e30"/>
            <tca model="linear" focal="50" kr="NaN" kb="1"/>
            <vignetting model="pa" focal="50" aperture="2" distance="10" k1="-0.1" k2="0"/>
        </calibration>
    </lens>
</lensdatabase>"#;

fn database(text: &str) -> LensDatabase {
    let mut database = LensDatabase::default();
    database.add_document(text).expect("a readable document");
    database
}

fn photo(focal: f64) -> PhotoLens<'static> {
    PhotoLens {
        camera_maker: Some("ACME CORPORATION"),
        camera_model: Some("ACME ONE"),
        lens: Some("Acme 50mm f/2"),
        focal_length: Some(focal),
        aperture: Some(2.0),
        distance: None,
    }
}

#[test]
fn a_document_with_a_doctype_gives_its_entries_and_ignores_what_it_does_not_know() {
    let database = database(SMALL);
    assert_eq!(database.mount_count(), 1);
    assert_eq!(database.cameras().len(), 1);
    let camera = &database.cameras()[0];
    assert_eq!(
        (camera.maker(), camera.model(), camera.mount()),
        ("Acme Corporation", "Acme One", "Acme A")
    );
    assert_eq!(camera.crop_factor(), 1.5);
    let lens = &database.lenses()[0];
    assert_eq!((lens.model(), lens.shown_name()), ("Acme 50mm f/2", "Fifty"));
    assert!(lens.is_rectilinear() && lens.has_calibration());
    // The unknown model, the unreadable focal length, the huge and the not-a-number coefficient and the vignetting
    // without k3 are left out; the one good distortion stays.
    let profile = lens.profile(1.5, &photo(50.0)).expect("a profile");
    assert!(profile.has_distortion() && !profile.has_colour_edges() && !profile.has_vignetting());
}

#[test]
fn a_lens_or_camera_that_lacks_what_it_needs_is_skipped() {
    let database = database(
        r#"<lensdatabase>
            <camera><maker>Acme</maker><model>No crop</model><mount>Acme A</mount></camera>
            <camera><maker>Acme</maker><model>Zero</model><mount>Acme A</mount><cropfactor>0</cropfactor></camera>
            <lens><maker>Acme</maker><model>No mount</model><cropfactor>1</cropfactor></lens>
            <lens><maker>Acme</maker><mount>Acme A</mount><cropfactor>1</cropfactor></lens>
            <lens><maker>Acme</maker><model>Good</model><mount>Acme A</mount><cropfactor>1</cropfactor></lens>
        </lensdatabase>"#,
    );
    assert_eq!(database.cameras().len(), 0);
    assert_eq!(database.lenses().len(), 1);
    assert_eq!(database.lenses()[0].model(), "Good");
}

#[test]
fn hostile_documents_are_refused_as_a_whole() {
    let mut database = LensDatabase::default();
    let mut refuse = |text: &str, why: DocumentError| assert_eq!(database.add_document(text), Err(why));
    refuse("not xml", DocumentError::Malformed);
    refuse("<lensdatabase><lens></lensdatabase>", DocumentError::Malformed);
    refuse("<other/>", DocumentError::NotADatabase);
    refuse(
        r#"<!DOCTYPE lensdatabase [<!ENTITY a "aaaaaaaaaa"><!ENTITY b "&a;&a;&a;&a;&a;&a;">]><lensdatabase>&b;</lensdatabase>"#,
        DocumentError::Entities,
    );
    let attributes: String = (0..100).map(|index| format!(" a{index}=\"1\"")).collect();
    refuse(
        &format!("<lensdatabase><lens{attributes}/></lensdatabase>"),
        DocumentError::TooComplex,
    );
    refuse(&" ".repeat(MAX_FILE_BYTES + 1), DocumentError::TooLarge);
    let many = "<a/>".repeat(250_000);
    refuse(
        &format!("<lensdatabase>{many}</lensdatabase>"),
        DocumentError::TooComplex,
    );
    assert!(database.cameras().is_empty() && database.lenses().is_empty());
}

#[test]
fn a_bad_file_is_logged_and_the_others_are_read() {
    let root = TempRoot::new("lens-bad-file");
    std::fs::write(root.join("a-bad.xml"), "<lensdatabase>").expect("write");
    std::fs::write(root.join("b-good.xml"), SMALL).expect("write");
    std::fs::write(root.join("c-bytes.xml"), [0xff_u8, 0xfe, 0x00]).expect("write");
    std::fs::write(root.join("notes.txt"), "not read").expect("write");
    let log = RecordingLog::new();
    let database = LensDatabase::load_folder(root.path(), &log).expect("one good file");
    assert_eq!(database.lenses().len(), 1);
    assert!(log.contains(LogLevel::Warn, "a-bad.xml"));
    assert!(log.contains(LogLevel::Warn, "c-bytes.xml"));
    assert_eq!(log.entries().len(), 2);
}

#[test]
fn the_store_reads_only_when_a_photo_asks_and_only_once() {
    let root = TempRoot::new("lens-store");
    let folder = root.join("Lensfun").join("db");
    std::fs::create_dir_all(&folder).expect("folder");
    std::fs::write(folder.join("small.xml"), SMALL).expect("write");
    let store = LensStore::beside(&root.join("PhotoReviewRs.exe"));
    assert_eq!(store.folder(), folder);
    assert!(!store.is_loaded());
    assert_eq!(store.answer(&PhotoLens::default(), &NullLog), LensAnswer::NoCamera);
    assert!(!store.is_loaded(), "a photo without a camera reads nothing");
    assert!(matches!(store.answer(&photo(50.0), &NullLog), LensAnswer::Found(_)));
    std::fs::remove_file(folder.join("small.xml")).expect("remove");
    assert!(matches!(store.answer(&photo(50.0), &NullLog), LensAnswer::Found(_)));
}

#[test]
fn a_missing_or_empty_folder_says_the_data_is_not_installed() {
    let root = TempRoot::new("lens-missing");
    let missing = LensStore::new(root.join("nothing"));
    assert_eq!(missing.answer(&photo(50.0), &NullLog), LensAnswer::NotInstalled);
    let empty = LensStore::new(root.path().to_path_buf());
    assert_eq!(empty.answer(&photo(50.0), &NullLog), LensAnswer::NotInstalled);
}

#[test]
fn every_shipped_file_is_read() {
    let log = RecordingLog::new();
    let database = LensDatabase::load_folder(&shipped_folder(), &log).expect("the shipped database");
    assert_eq!(log.entries(), Vec::new());
    assert_eq!(database.mount_count(), 52);
    assert_eq!(database.cameras().len(), 1062);
    assert_eq!(database.lenses().len(), 1583);
    assert_eq!(
        database.lenses().iter().filter(|lens| lens.has_calibration()).count(),
        1580
    );
    let bytes = database.memory_bytes();
    assert!((1_000_000..2_000_000).contains(&bytes), "{bytes} bytes");
}

#[test]
fn every_shipped_rectilinear_calibration_evaluates_over_its_focal_range() {
    let mut evaluated = 0;
    for lens in shipped().lenses().iter().filter(|lens| lens.is_rectilinear()) {
        let focals = lens.calibrated_focals();
        let between = focals.windows(2).map(|pair| (pair[0] + pair[1]) / 2.0);
        for focal in focals.iter().copied().chain(between) {
            let photo = PhotoLens {
                focal_length: Some(focal),
                aperture: Some(4.0),
                ..PhotoLens::default()
            };
            // A focal length between two calibrations of one kind may lie outside another kind's range.
            let Some(profile) = lens.profile(lens.crop_factor(), &photo) else {
                panic!("{} at {focal} mm", lens.model());
            };
            for step in 0..=10 {
                let r = f64::from(step) / 10.0;
                for value in [profile.distortion(r), profile.red(r), profile.blue(r), profile.gain(r)] {
                    assert!(
                        value.is_finite() && value > 0.0,
                        "{} at {focal} mm: {value}",
                        lens.model()
                    );
                }
            }
            // The fill is slow in a debug build: the ends of the range are enough.
            if Some(&focal) == focals.first() || Some(&focal) == focals.last() {
                let fill = profile.fill(6000, 4000);
                assert!((0.8..1.1).contains(&fill), "{} at {focal} mm: {fill}", lens.model());
            }
            assert!(profile.monotone_limit() > 1.0, "{} at {focal} mm", lens.model());
            evaluated += 1;
        }
    }
    assert!(evaluated > 5000, "{evaluated}");
}

#[test]
#[ignore = "slow: a timing, run by hand in release"]
fn timing_of_reading_the_shipped_database() {
    let started = Instant::now();
    let database = LensDatabase::load_folder(&shipped_folder(), &NullLog).expect("the shipped database");
    let elapsed = started.elapsed();
    println!("read in {elapsed:?}, {} bytes kept", database.memory_bytes());
}
