//! The recipe store (`docs/LIGHTROOM-PLAN.md`, E1) on real files under a `TempRoot`, with synthetic picture bytes.
//! Rust-only, no C# counterpart.

use std::fmt::Write as _;
use std::fs;
use std::io::{self, Cursor, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::thread;
use std::time::Duration;

use pr_core::edit::local_store::LocalsKey;
use pr_core::edit::preset::EditClipboard;
use pr_core::edit::recipe::{ColorMix, CropRecipe, Detail, DevelopTone, EditRecipe, Geometry, LensRecipe, Vignette};
use pr_core::edit::store::{
    EditCopy, EditFailure, EditStore, EditTarget, Fingerprint, LocalsChange, Lookup, Match, identify, identify_with,
};
use pr_core::io::physical::PhysicalFileSystem;
use pr_core::library::json_store::StoreError;
use pr_core::session::sha256_stream::{PortableSha256Provider, Sha256Provider, Sha256Stream};
use pr_core::session::store::sha256;
use pr_test_support::{FakeFileSystem, HookFileSystem, PathHook, TempRoot};
use serde_json::{Value, json};

// A whole copy of the older code: not every item of it is called here.
#[allow(dead_code)]
#[path = "../edit_store_656/mod.rs"]
mod old;

use old::recipe::{CropRecipe as OldCrop, EditRecipe as OldRecipe};
use old::store::{EditStore as OldStore, Match as OldMatch, identify as old_identify};

struct Fixture {
    root: TempRoot,
    file: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        let root = TempRoot::new("edits");
        let file = root.path().join("data").join("edits.json");
        Self { root, file }
    }

    fn store(&self) -> EditStore {
        EditStore::new(Arc::new(PhysicalFileSystem), self.file.clone())
    }

    fn path(&self, name: &str) -> String {
        self.root.path().join(name).to_string_lossy().into_owned()
    }

    /// Writes a photo and returns its path.
    fn photo(&self, name: &str, bytes: &[u8]) -> String {
        let path = self.path(name);
        fs::write(&path, bytes).expect("photo");
        path
    }

    fn text(&self) -> String {
        fs::read_to_string(&self.file).expect("edits.json")
    }

    fn put(&self, content: &[u8]) {
        fs::create_dir_all(self.file.parent().expect("folder")).expect("folder");
        fs::write(&self.file, content).expect("write");
    }

    fn lookup(&self, path: &str, bytes: &[u8]) -> Lookup {
        let book = self.store().load().expect("load");
        book.match_photo(path, &mut Cursor::new(bytes), &|other| Path::new(other).exists())
            .expect("match")
    }

    fn found(&self, path: &str, bytes: &[u8]) -> Match {
        self.lookup(path, bytes).found
    }

    fn save(&self, path: &str, bytes: &[u8], recipe: EditRecipe) {
        self.store().save(path, print(bytes), &recipe).expect("save");
    }

    /// What a caller does with a clone: looks up, adopts, returns what it found.
    fn open(&self, path: &str, bytes: &[u8]) -> Match {
        let lookup = self.lookup(path, bytes);
        if let Match::Cloned { from, .. } = &lookup.found {
            let identity = lookup.identity.expect("identity");
            self.store().adopt(path, identity.fingerprint, from).expect("adopt");
        }
        lookup.found
    }
}

fn print(bytes: &[u8]) -> Fingerprint {
    identify(&mut Cursor::new(bytes)).expect("identify").fingerprint
}

fn exposure(value: i32) -> EditRecipe {
    EditRecipe {
        exposure: value,
        ..EditRecipe::default()
    }
}

fn cloned(value: i32, from: &str) -> Match {
    Match::Cloned {
        recipe: exposure(value),
        from: from.to_owned(),
    }
}

fn segment(out: &mut Vec<u8>, marker: u8, body: &[u8]) {
    out.extend([0xFF, marker]);
    out.extend(u16::try_from(body.len() + 2).expect("segment").to_be_bytes());
    out.extend_from_slice(body);
}

/// A JPEG-like file: SOI, an APP1 with `metadata`, DQT, SOF, SOS and `picture`.
fn jpeg(metadata: &[u8], picture: &[u8]) -> Vec<u8> {
    let mut out = vec![0xFF, 0xD8];
    segment(&mut out, 0xE1, metadata);
    segment(&mut out, 0xDB, &[0; 65]);
    segment(&mut out, 0xC0, &[8, 0, 8, 0, 8, 1, 1, 0x11, 0]);
    segment(&mut out, 0xDA, &[1, 1, 0, 0, 63, 0]);
    out.extend_from_slice(picture);
    out
}

fn image_length(bytes: &[u8]) -> u64 {
    print(bytes).length
}

#[test]
fn jpeg_identity_starts_at_the_first_dqt_or_sof() {
    // A thumbnail inside APP1 has its own DQT, which does not count.
    let bytes = jpeg(&[0xFF, 0xDB, 0, 4, 1, 2], b"picture");
    let identity = identify(&mut Cursor::new(&bytes)).expect("identify");
    assert!(identity.jpeg);
    // APP1: 2 marker, 2 length, 6 body; SOI: 2.
    assert_eq!(identity.fingerprint.length, (bytes.len() - 12) as u64);

    let mut sof_first = vec![0xFF, 0xD8, 0xFF];
    segment(&mut sof_first, 0xC2, &[8, 0, 8, 0, 8, 1, 1, 0x11, 0]);
    let identity = identify(&mut Cursor::new(&sof_first)).expect("identify");
    assert!(identity.jpeg);
    // The fill byte is not part of the image data.
    assert_eq!(identity.fingerprint.length, (sof_first.len() - 3) as u64);
}

#[test]
fn rated_jpeg_keeps_its_identity_and_recipe() {
    let f = Fixture::new();
    let plain = jpeg(b"exif", b"picture");
    let rated = jpeg(&vec![b'x'; 3000], b"picture");
    assert_eq!(print(&plain), print(&rated));

    let path = f.photo("a.jpg", &plain);
    f.save(&path, &plain, exposure(50));
    assert_eq!(f.found(&path, &rated), Match::Exact(exposure(50)));
}

#[test]
fn non_jpeg_and_broken_jpeg_hash_from_the_start() {
    for bytes in [
        &b"II*\0 a tiff"[..],
        &[0xFF, 0xD8, 0xFF, 0xE1, 0xFF, 0xFF, 1],
        &[0xFF, 0xD8, 0xFF, 0xE1, 0, 1, 1],
        &[0xFF, 0xD8, 0xFF, 0xDA, 0, 2, 0xFF, 0xDB],
        &[0xFF, 0xD8, 0x12],
        &[0xFF, 0xD8],
        &[],
    ] {
        let identity = identify(&mut Cursor::new(bytes)).expect("identify");
        assert!(!identity.jpeg, "{bytes:?}");
        assert_eq!(identity.fingerprint.length, bytes.len() as u64, "{bytes:?}");
    }
}

#[test]
fn only_the_first_64_kib_are_hashed() {
    let base = vec![7u8; 70_000];
    let mut inside = base.clone();
    inside[65_535] = 8;
    let mut outside = base.clone();
    outside[65_536] = 8;
    assert_ne!(print(&base), print(&inside));
    assert_eq!(print(&base), print(&outside));
}

#[test]
fn burst_files_that_start_alike_but_differ_in_length_do_not_match() {
    let f = Fixture::new();
    let first = vec![7u8; 70_000];
    let second = vec![7u8; 70_001];
    let a = f.photo("a.tif", &first);
    f.save(&a, &first, exposure(50));
    let b = f.photo("b.tif", &second);
    assert_eq!(f.found(&b, &second), Match::None);
}

#[test]
fn a_renamed_photo_gets_the_recipe_and_the_old_entry_is_marked_gone() {
    let f = Fixture::new();
    let bytes = jpeg(b"", b"picture");
    let a = f.photo("a.jpg", &bytes);
    f.save(&a, &bytes, exposure(50));
    let b = f.path("b.jpg");
    fs::rename(&a, &b).expect("rename");

    assert_eq!(f.open(&b, &bytes), cloned(50, &a));

    let book = f.store().load().expect("load");
    assert!(book.entry(&a).expect("old").gone);
    assert!(!book.entry(&b).expect("new").gone);
    assert_eq!(f.found(&b, &bytes), Match::Exact(exposure(50)));
}

#[test]
fn a_copy_gets_its_own_entry_and_editing_it_leaves_the_original() {
    let f = Fixture::new();
    let bytes = jpeg(b"", b"picture");
    let a = f.photo("a.jpg", &bytes);
    f.save(&a, &bytes, exposure(50));
    let b = f.photo("b.jpg", &bytes);

    assert_eq!(f.open(&b, &bytes), cloned(50, &a));
    f.save(&b, &bytes, exposure(-20));

    assert_eq!(f.found(&a, &bytes), Match::Exact(exposure(50)));
    assert_eq!(f.found(&b, &bytes), Match::Exact(exposure(-20)));
    assert!(!f.store().load().expect("load").entry(&a).expect("a").gone);
}

#[test]
fn a_recipe_of_an_offline_volume_is_cloned_not_moved() {
    let f = Fixture::new();
    let bytes = jpeg(b"", b"picture");
    let away = f.path(r"not-there\a.jpg");
    f.save(&away, &bytes, exposure(50));
    let here = f.photo("a.jpg", &bytes);

    assert_eq!(f.open(&here, &bytes), cloned(50, &away));
    assert_eq!(f.found(&away, &bytes), Match::Exact(exposure(50)));
    assert_eq!(f.found(&here, &bytes), Match::Exact(exposure(50)));
}

#[test]
fn a_rename_after_an_edited_rename_follows_the_live_entry() {
    let f = Fixture::new();
    let bytes = jpeg(b"", b"picture");
    let a = f.photo("a.jpg", &bytes);
    f.save(&a, &bytes, exposure(50));
    let b = f.path("b.jpg");
    fs::rename(&a, &b).expect("rename");
    f.open(&b, &bytes);
    f.save(&b, &bytes, exposure(80));
    let c = f.path("c.jpg");
    fs::rename(&b, &c).expect("rename");

    assert_eq!(f.open(&c, &bytes), cloned(80, &b));
}

#[test]
fn a_rename_undone_after_an_edit_gets_the_newer_recipe() {
    let f = Fixture::new();
    let bytes = jpeg(b"", b"picture");
    let a = f.photo("a.jpg", &bytes);
    f.save(&a, &bytes, exposure(50));
    let b = f.path("b.jpg");
    fs::rename(&a, &b).expect("rename");
    f.open(&b, &bytes);
    f.save(&b, &bytes, exposure(80));
    fs::rename(&b, &a).expect("undo");

    assert_eq!(f.open(&a, &bytes), cloned(80, &b));
    assert_eq!(f.found(&a, &bytes), Match::Exact(exposure(80)));
    let book = f.store().load().expect("load");
    assert!(!book.entry(&a).expect("a").gone);
    assert!(book.entry(&b).expect("b").gone);
}

#[test]
fn a_reconnected_original_keeps_its_recipe_while_the_edited_copy_is_there() {
    let f = Fixture::new();
    let bytes = jpeg(b"", b"picture");
    let away = f.path(r"not-there\a.jpg");
    f.save(&away, &bytes, exposure(50));
    let here = f.photo("a.jpg", &bytes);
    f.open(&here, &bytes);
    f.save(&here, &bytes, exposure(80));

    assert_eq!(f.found(&away, &bytes), Match::Exact(exposure(50)));
    f.store().adopt(&away, print(&bytes), &here).expect("adopt");
    assert_eq!(f.found(&away, &bytes), Match::Exact(exposure(50)));
}

#[test]
fn a_returned_picture_with_disagreeing_missing_entries_matches_nothing() {
    let f = Fixture::new();
    let bytes = jpeg(b"", b"picture");
    let (a, b, c) = (f.path("a.jpg"), f.path("b.jpg"), f.path("c.jpg"));
    f.save(&a, &bytes, exposure(50));
    f.store().adopt(&b, print(&bytes), &a).expect("adopt");
    f.save(&b, &bytes, exposure(80));
    f.save(&c, &bytes, exposure(90));

    assert_eq!(f.found(&a, &bytes), Match::Ambiguous);
}

#[test]
fn a_deleted_copy_does_not_outlive_a_rename_of_its_twin() {
    let f = Fixture::new();
    let bytes = jpeg(b"", b"picture");
    let (a, b) = (f.photo("a.jpg", &bytes), f.photo("b.jpg", &bytes));
    f.save(&a, &bytes, exposure(50));
    f.save(&b, &bytes, exposure(50));
    fs::remove_file(&a).expect("delete");
    let c = f.path("c.jpg");
    fs::rename(&b, &c).expect("rename");
    assert_eq!(f.open(&c, &bytes), cloned(50, &b));
    f.save(&c, &bytes, exposure(80));
    let d = f.path("d.jpg");
    fs::rename(&c, &d).expect("rename");

    assert_eq!(f.open(&d, &bytes), cloned(80, &c));
}

#[test]
fn bitmaps_and_tiffs_of_one_size_that_start_alike_do_not_match() {
    let f = Fixture::new();
    for magic in [&b"BM"[..], b"II", b"MM"] {
        let mut first = vec![0u8; 200_000];
        first[..2].copy_from_slice(magic);
        let mut second = first.clone();
        second[150_000] = 1;
        let a = f.photo("a.bmp", &first);
        f.save(&a, &first, exposure(50));
        let b = f.path("b.bmp");
        assert_eq!(f.found(&b, &second), Match::None, "{magic:?}");
        assert_eq!(f.found(&b, &first), cloned(50, &a), "{magic:?}");
    }
}

#[test]
fn candidates_with_different_recipes_match_nothing_and_equal_ones_count_as_one() {
    let f = Fixture::new();
    let bytes = jpeg(b"", b"picture");
    let (a, b, c) = (f.photo("a.jpg", &bytes), f.photo("b.jpg", &bytes), f.path("c.jpg"));
    f.save(&a, &bytes, exposure(50));
    f.save(&b, &bytes, exposure(50));
    assert_eq!(f.found(&c, &bytes), cloned(50, &b));

    f.save(&b, &bytes, exposure(60));
    assert_eq!(f.found(&c, &bytes), Match::Ambiguous);
}

#[test]
fn a_renamed_photo_keeps_its_recipe_although_a_copy_has_another() {
    let f = Fixture::new();
    let bytes = jpeg(b"", b"picture");
    let (a, copy) = (f.photo("a.jpg", &bytes), f.photo("copy.jpg", &bytes));
    f.save(&a, &bytes, exposure(50));
    f.save(&copy, &bytes, exposure(-50));
    let b = f.path("b.jpg");
    fs::rename(&a, &b).expect("rename");

    assert_eq!(f.open(&b, &bytes), cloned(50, &a));

    assert_eq!(f.found(&b, &bytes), Match::Exact(exposure(50)));
    assert_eq!(f.found(&copy, &bytes), Match::Exact(exposure(-50)));
    assert!(f.store().load().expect("load").entry(&a).expect("old").gone);
}

#[test]
fn disagreeing_missing_entries_still_match_nothing() {
    let f = Fixture::new();
    let bytes = jpeg(b"", b"picture");
    let (a, b) = (f.photo("a.jpg", &bytes), f.photo("b.jpg", &bytes));
    let kept = f.photo("k.jpg", &bytes);
    f.save(&a, &bytes, exposure(50));
    f.save(&b, &bytes, exposure(60));
    f.save(&kept, &bytes, exposure(70));
    fs::remove_file(&a).expect("delete");
    fs::remove_file(&b).expect("delete");

    assert_eq!(f.found(&f.path("c.jpg"), &bytes), Match::Ambiguous);
}

#[test]
fn a_non_jpeg_changed_in_place_keeps_the_recipe_and_reports_it() {
    let f = Fixture::new();
    let a = f.photo("a.tif", b"before");
    f.save(&a, b"before", exposure(50));
    assert_eq!(f.found(&a, b"after it"), Match::Changed(exposure(50)));

    f.save(&a, b"after it", EditRecipe::default());
    assert_eq!(f.found(&a, b"after it"), Match::None);
    // The recipe of the former content is kept.
    assert_eq!(f.found(&a, b"before"), Match::Exact(exposure(50)));
}

#[test]
fn another_jpeg_at_the_same_path_matches_nothing_and_its_edit_keeps_the_old_one() {
    let f = Fixture::new();
    let (old, new) = (jpeg(b"", b"old"), jpeg(b"", b"new one"));
    let a = f.photo("a.jpg", &old);
    f.save(&a, &old, exposure(50));
    assert_eq!(f.found(&a, &new), Match::None);

    f.save(&a, &new, exposure(10));
    assert_eq!(f.found(&a, &new), Match::Exact(exposure(10)));
    let elsewhere = f.path("moved-away.jpg");
    assert_eq!(f.found(&elsewhere, &old), cloned(50, &a));
}

#[test]
fn swapped_names_keep_both_recipes() {
    let f = Fixture::new();
    let (one, two) = (jpeg(b"", b"one"), jpeg(b"", b"second"));
    let (a, b) = (f.photo("a.jpg", &one), f.photo("b.jpg", &two));
    f.save(&a, &one, exposure(10));
    f.save(&b, &two, exposure(20));
    f.photo("a.jpg", &two);
    f.photo("b.jpg", &one);

    assert_eq!(f.open(&a, &two), cloned(20, &b));
    assert_eq!(f.open(&b, &one), cloned(10, &a));
    assert_eq!(f.found(&a, &two), Match::Exact(exposure(20)));
    assert_eq!(f.found(&b, &one), Match::Exact(exposure(10)));
}

#[test]
fn paths_are_compared_ignoring_case() {
    let f = Fixture::new();
    let bytes = jpeg(b"", b"picture");
    let a = f.photo("a.jpg", &bytes);
    f.save(&a, &bytes, exposure(50));
    assert_eq!(f.found(&a.to_uppercase(), &bytes), Match::Exact(exposure(50)));
}

/// Counts the bytes handed out.
struct Counting<'a> {
    inner: Cursor<&'a [u8]>,
    read: usize,
}

impl Read for Counting<'_> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        let count = self.inner.read(buffer)?;
        self.read += count;
        Ok(count)
    }
}

impl Seek for Counting<'_> {
    fn seek(&mut self, to: SeekFrom) -> io::Result<u64> {
        self.inner.seek(to)
    }
}

#[test]
fn an_empty_book_reads_nothing_and_an_unrelated_photo_is_not_hashed() {
    let f = Fixture::new();
    let bytes = jpeg(b"", &[1; 10_000]);
    let mut reader = Counting {
        inner: Cursor::new(bytes.as_slice()),
        read: 0,
    };
    let empty = f.store().load().expect("load");
    let lookup = empty.match_photo("x.jpg", &mut reader, &|_| true).expect("match");
    assert_eq!((lookup.identity, lookup.found, reader.read), (None, Match::None, 0));

    let other = jpeg(b"", b"short");
    assert_ne!(image_length(&other), image_length(&bytes));
    f.save(&f.path("other.jpg"), &other, exposure(1));
    let book = f.store().load().expect("load");
    let lookup = book.match_photo("x.jpg", &mut reader, &|_| true).expect("match");
    assert_eq!((lookup.identity, lookup.found), (None, Match::None));
    assert!(reader.read < 100, "only headers: {}", reader.read);
}

#[test]
fn an_endless_run_of_fill_bytes_is_not_walked_to_the_end() {
    let mut bytes = vec![0xFF; 1 << 20];
    bytes[1] = 0xD8;
    let mut reader = Counting {
        inner: Cursor::new(bytes.as_slice()),
        read: 0,
    };
    let identity = identify(&mut reader).expect("identify");
    assert!(!identity.jpeg);
    assert_eq!(identity.fingerprint.length, bytes.len() as u64);
    // At most 64 KiB of fill walked and 64 KiB hashed.
    assert!(reader.read < 140_000, "{}", reader.read);
}

#[test]
fn a_reset_removes_the_entry_and_creates_no_file_when_there_is_none() {
    let f = Fixture::new();
    let a = f.path("a.jpg");
    f.save(&a, b"x", EditRecipe::default());
    assert!(!f.file.parent().expect("folder").exists());

    f.save(&a, b"x", exposure(5));
    f.save(&a, b"x", EditRecipe::default());
    assert!(f.store().load().expect("load").is_empty());
}

#[test]
fn a_reset_of_a_copy_stays_reset() {
    let f = Fixture::new();
    let bytes = jpeg(b"", b"picture");
    let (a, b) = (f.photo("a.jpg", &bytes), f.photo("b.jpg", &bytes));
    f.save(&a, &bytes, exposure(50));
    f.save(&b, &bytes, EditRecipe::default());

    assert_eq!(f.found(&b, &bytes), Match::Exact(EditRecipe::default()));
    assert_eq!(f.found(&a, &bytes), Match::Exact(exposure(50)));
}

#[test]
fn a_crop_is_stored_and_removed() {
    let f = Fixture::new();
    let a = f.path("a.jpg");
    let cropped = EditRecipe {
        temperature: 1,
        tint: 2,
        contrast: 3,
        crop: Some(CropRecipe {
            ratio_width: 3,
            ratio_height: 2,
            size: 900,
            offset_x: -100,
            offset_y: 250,
        }),
        ..exposure(4)
    };
    f.save(&a, b"x", cropped.clone());
    assert_eq!(f.found(&a, b"x"), Match::Exact(cropped));

    f.save(&a, b"x", exposure(4));
    assert_eq!(f.found(&a, b"x"), Match::Exact(exposure(4)));
    assert!(!f.text().contains("crop"));
}

/// An entry as a file may hold it, with `rest` as further members.
fn entry(path: &str, bytes: &[u8], rest: &str) -> String {
    let fingerprint = print(bytes);
    let mut hash = String::new();
    for byte in fingerprint.hash {
        write!(hash, "{byte:02x}").expect("hex");
    }
    let path = serde_json::to_string(path).expect("path");
    format!(
        r#"{{"path":{path},"hash":"{hash}","length":{}{rest}}}"#,
        fingerprint.length
    )
}

#[test]
fn saving_the_same_values_writes_nothing() {
    let f = Fixture::new();
    let values = r#","exposure":5,"temperature":0,"tint":0,"contrast":0"#;
    f.put(format!(r#"{{"version":1,"edits":[{}]}}"#, entry(r"C:\a.jpg", b"x", values)).as_bytes());
    let before = f.text();
    f.save(r"C:\a.jpg", b"x", exposure(5));
    assert_eq!(f.text(), before);
}

#[test]
fn loading_without_a_file_creates_neither_folder_nor_lock() {
    let f = Fixture::new();
    assert!(f.store().load().expect("load").is_empty());
    f.store().adopt(r"C:\b.jpg", print(b"x"), r"C:\a.jpg").expect("adopt");
    assert!(!f.file.parent().expect("folder").exists());
}

#[test]
fn values_out_of_range_in_the_file_are_clamped_on_load() {
    let f = Fixture::new();
    let values = r#","exposure":18446744073709551615,"tint":-5000,"crop":{"ratio_width":-4,"ratio_height":99999999999,"size":500,"offset_x":-99999,"offset_y":18446744073709551615}"#;
    f.put(format!(r#"{{"version":1,"edits":[{}]}}"#, entry(r"C:\a.jpg", b"x", values)).as_bytes());
    let expected = EditRecipe {
        exposure: 200,
        tint: -100,
        crop: Some(CropRecipe {
            size: 500,
            offset_x: -1000,
            offset_y: 1000,
            ..CropRecipe::default()
        }),
        ..EditRecipe::default()
    };
    assert_eq!(f.found(r"C:\a.jpg", b"x"), Match::Exact(expected));
}

/// The recipe the file gives for `C:\a.jpg` with `crop` as its crop object.
fn loaded_with_crop(crop: &str) -> EditRecipe {
    let f = Fixture::new();
    let rest = format!(r#","crop":{crop}"#);
    f.put(format!(r#"{{"version":1,"edits":[{}]}}"#, entry(r"C:\a.jpg", b"x", &rest)).as_bytes());
    match f.found(r"C:\a.jpg", b"x") {
        Match::Exact(recipe) => recipe,
        other => panic!("{other:?}"),
    }
}

#[test]
fn a_crop_without_a_size_fills_the_photo() {
    let full = CropRecipe {
        ratio_width: 1,
        ratio_height: 1,
        ..CropRecipe::default()
    };
    assert_eq!(
        loaded_with_crop(r#"{"ratio_width":1,"ratio_height":1}"#).crop,
        Some(full)
    );
}

#[test]
fn a_square_e1_rectangle_is_read_as_the_photos_own_ratio() {
    for (left, top, x, y) in [
        (25_000, 25_000, 0, 0),
        (0, 50_000, -1000, 1000),
        (50_000, 0, 1000, -1000),
    ] {
        let crop = loaded_with_crop(&format!(
            r#"{{"left":{left},"top":{top},"width":50000,"height":50000}}"#
        ));
        let expected = CropRecipe {
            size: 500,
            offset_x: x,
            offset_y: y,
            ..CropRecipe::default()
        };
        assert_eq!(crop.crop, Some(expected), "{left} {top}");
    }
    for none in [
        r#"{"left":1,"top":1,"width":0,"height":0}"#,
        r#"{"left":7,"top":7,"width":999999,"height":100000}"#,
        "{}",
    ] {
        assert_eq!(loaded_with_crop(none).crop, None, "{none}");
    }
}

#[test]
fn a_converted_e1_rectangle_is_saved_in_the_new_form() {
    let f = Fixture::new();
    let mine = entry(
        r"C:\a.jpg",
        b"x",
        r#","crop":{"left":0,"top":0,"width":50000,"height":50000,"angle":2}"#,
    );
    f.put(format!(r#"{{"version":1,"edits":[{mine}]}}"#).as_bytes());
    let Match::Exact(recipe) = f.found(r"C:\a.jpg", b"x") else {
        panic!("no entry");
    };

    f.save(r"C:\a.jpg", b"x", EditRecipe { exposure: 1, ..recipe });

    let value: serde_json::Value = serde_json::from_str(&f.text()).expect("json");
    let expected = serde_json::json!({
        "ratio_width": 0, "ratio_height": 0, "size": 500, "offset_x": -1000, "offset_y": -1000, "angle": 2
    });
    assert_eq!(value["edits"][0]["crop"], expected);
}

#[test]
fn an_e1_rectangle_of_another_ratio_crops_nothing_and_stays_in_the_file() {
    let f = Fixture::new();
    let rectangle = r#"{"left":1,"top":2,"width":50000,"height":40000}"#;
    let mine = entry(r"C:\a.jpg", b"x", &format!(r#","crop":{rectangle}"#));
    f.put(format!(r#"{{"version":1,"edits":[{mine}]}}"#).as_bytes());
    assert_eq!(f.found(r"C:\a.jpg", b"x"), Match::Exact(EditRecipe::default()));

    f.save(r"C:\a.jpg", b"x", exposure(3));

    let value: serde_json::Value = serde_json::from_str(&f.text()).expect("json");
    let kept: serde_json::Value = serde_json::from_str(rectangle).expect("json");
    assert_eq!(value["edits"][0]["crop"], kept);
    assert_eq!(value["edits"][0]["exposure"], 3);
}

#[test]
fn unknown_fields_are_kept_and_other_entries_are_not_rewritten() {
    let f = Fixture::new();
    let mine = entry(r"C:\a.jpg", b"x", r#","note":1,"crop":{"size":500,"angle":2}"#);
    let other = entry(r"C:\b.jpg", b"y", r#","exposure":9999"#);
    f.put(format!(r#"{{"version":1,"extra":7,"edits":[{mine},{other}]}}"#).as_bytes());

    let cropped = EditRecipe {
        crop: Some(CropRecipe {
            size: 5,
            ..CropRecipe::default()
        }),
        ..exposure(3)
    };
    f.save(r"C:\a.jpg", b"x", cropped);

    let value: serde_json::Value = serde_json::from_str(&f.text()).expect("json");
    assert_eq!(value["extra"], 7);
    assert_eq!(value["edits"][0]["note"], 1);
    assert_eq!(value["edits"][0]["crop"]["angle"], 2);
    assert_eq!(value["edits"][0]["exposure"], 3);
    let untouched: serde_json::Value = serde_json::from_str(&other).expect("json");
    assert_eq!(value["edits"][1], untouched);
}

#[test]
fn adopting_twice_or_from_a_missing_entry_writes_nothing() {
    let f = Fixture::new();
    f.save(r"C:\a.jpg", b"x", exposure(5));
    f.store().adopt(r"C:\b.jpg", print(b"x"), r"C:\a.jpg").expect("adopt");
    let before = f.text();
    f.store().adopt(r"C:\b.jpg", print(b"x"), r"C:\a.jpg").expect("twice");
    f.store()
        .adopt(r"C:\c.jpg", print(b"x"), r"C:\no.jpg")
        .expect("no source");
    f.store()
        .adopt(r"C:\c.jpg", print(b"yy"), r"C:\a.jpg")
        .expect("other picture");
    assert_eq!(f.text(), before);
}

#[test]
fn two_instances_writing_in_turn_lose_nothing() {
    let f = Fixture::new();
    let (first, second) = (f.store(), f.store());
    first.save(r"C:\a.jpg", print(b"a"), &exposure(1)).expect("save");
    second.save(r"C:\b.jpg", print(b"bb"), &exposure(2)).expect("save");
    first.save(r"C:\a.jpg", print(b"a"), &exposure(3)).expect("save");

    let book = second.load().expect("load");
    assert_eq!(book.entry(r"C:\a.jpg").expect("a").recipe, exposure(3));
    assert_eq!(book.entry(r"C:\b.jpg").expect("b").recipe, exposure(2));
}

#[test]
fn instances_writing_at_once_lose_nothing() {
    let f = Fixture::new();
    thread::scope(|scope| {
        for window in 0..4 {
            let store = f.store().with_lock_wait(Duration::from_secs(60));
            scope.spawn(move || {
                for photo in 0..10 {
                    let path = format!(r"C:\{window}\{photo}.jpg");
                    store.save(&path, print(path.as_bytes()), &exposure(1)).expect("save");
                }
            });
        }
    });
    let value: serde_json::Value = serde_json::from_str(&f.text()).expect("json");
    assert_eq!(value["edits"].as_array().expect("edits").len(), 40);
}

#[test]
fn a_damaged_file_is_never_overwritten() {
    let good = entry(r"C:\a.jpg", b"x", "");
    let with = |from: &str, to: &str| format!(r#"{{"version":1,"edits":[{}]}}"#, good.replace(from, to));
    for content in [
        "not json".to_owned(),
        "[]".to_owned(),
        "{}".to_owned(),
        r#"{"version":1,"edits":{}}"#.to_owned(),
        r#"{"version":1,"edits":[1]}"#.to_owned(),
        r#"{"version":1,"edits":[{"path":"a","hash":"12","length":1}]}"#.to_owned(),
        with(r#""length""#, r#""size""#),
        with(r#""path""#, r#""name""#),
        with("}", r#","exposure":1.5}"#),
        with("}", r#","crop":[]}"#),
        with("}", r#","crop":{"size":"big"}}"#),
        with("}", r#","crop":{"width":1.5}}"#),
        with("}", r#","gone":1}"#),
    ] {
        let f = Fixture::new();
        f.put(content.as_bytes());
        let store = f.store();
        assert!(matches!(store.load(), Err(StoreError::Damaged)), "{content}");
        assert!(matches!(
            store.save(r"C:\a.jpg", print(b"x"), &exposure(1)),
            Err(StoreError::Damaged)
        ));
        assert!(matches!(
            store.adopt(r"C:\b.jpg", print(b"x"), r"C:\a.jpg"),
            Err(StoreError::Damaged)
        ));
        assert_eq!(f.text(), content);
    }
}

#[test]
fn a_file_of_a_newer_version_is_read_only() {
    let f = Fixture::new();
    let content = r#"{"version":2,"edits":[]}"#;
    f.put(content.as_bytes());
    assert!(matches!(f.store().load(), Err(StoreError::Newer)));
    assert!(matches!(
        f.store().save(r"C:\a.jpg", print(b"x"), &exposure(1)),
        Err(StoreError::Newer)
    ));
    assert_eq!(f.text(), content);
}

#[test]
fn a_write_past_the_size_limit_is_refused_and_the_file_stays() {
    let f = Fixture::new();
    f.save(r"C:\a.jpg", b"x", exposure(5));
    let before = f.text();
    let long = "a".repeat(16 * 1024 * 1024);
    let result = f.store().save(&long, print(b"y"), &exposure(1));
    assert!(matches!(result, Err(StoreError::TooLarge)), "{result:?}");
    assert_eq!(f.text(), before);
}

#[test]
fn a_held_lock_is_reported_as_busy() {
    use std::os::windows::fs::OpenOptionsExt;

    let f = Fixture::new();
    f.save(r"C:\a.jpg", b"x", exposure(5));
    let before = f.text();
    let mut lock = f.file.clone().into_os_string();
    lock.push(".lock");
    let held = fs::OpenOptions::new()
        .write(true)
        .share_mode(0)
        .open(&lock)
        .expect("lock");

    let store = f.store().with_lock_wait(Duration::ZERO);
    assert!(matches!(store.load(), Err(StoreError::Busy)));
    assert!(matches!(
        store.save(r"C:\a.jpg", print(b"x"), &exposure(1)),
        Err(StoreError::Busy)
    ));
    drop(held);
    assert_eq!(f.text(), before);
}

#[test]
fn an_edit_saved_after_a_rename_wins_when_the_photo_is_renamed_back() {
    let f = Fixture::new();
    let bytes = jpeg(b"", b"picture");
    let a = f.photo("a.jpg", &bytes);
    f.save(&a, &bytes, exposure(50));
    let b = f.path("b.jpg");
    fs::rename(&a, &b).expect("rename");
    // No lookup of the new name in between: the recipe is saved straight away.
    f.save(&b, &bytes, exposure(80));
    fs::rename(&b, &a).expect("rename back");

    assert_eq!(f.open(&a, &bytes), cloned(80, &b));
    assert_eq!(f.found(&a, &bytes), Match::Exact(exposure(80)));
}

// ---- the values in `develop` and the older build that shares the file -------------------------------------------------

impl Fixture {
    fn json(&self) -> Value {
        serde_json::from_str(&self.text()).expect("json")
    }

    /// The store of the build without the `develop` values, over the same file.
    fn old(&self) -> OldStore {
        OldStore::new(Arc::new(PhysicalFileSystem), self.file.clone())
    }

    fn old_save(&self, path: &str, bytes: &[u8], recipe: OldRecipe) {
        let print = old_identify(&mut Cursor::new(bytes)).expect("identify").fingerprint;
        self.old().save(path, print, &recipe).expect("old save");
    }

    /// What the older build does when it shows a photo: looks up and adopts a clone.
    fn old_open(&self, path: &str, bytes: &[u8]) {
        let book = self.old().load().expect("old load");
        let lookup = book
            .match_photo(path, &mut Cursor::new(bytes), &|other| Path::new(other).exists())
            .expect("old match");
        let OldMatch::Cloned { from, .. } = &lookup.found else {
            panic!("{:?}", lookup.found);
        };
        let identity = lookup.identity.expect("identity");
        self.old().adopt(path, identity.fingerprint, from).expect("old adopt");
    }
}

fn old_exposure(value: i32) -> OldRecipe {
    OldRecipe {
        exposure: value,
        ..OldRecipe::default()
    }
}

/// `exposure` with a highlights value, one of the new ones.
fn developed(exposure_value: i32, highlights: i32) -> EditRecipe {
    EditRecipe {
        develop: DevelopTone {
            highlights,
            ..DevelopTone::default()
        },
        ..exposure(exposure_value)
    }
}

#[test]
fn an_older_save_and_crop_removal_keep_the_new_values() {
    let f = Fixture::new();
    let a = f.photo("a.jpg", b"x");
    let crop = CropRecipe {
        size: 500,
        ..CropRecipe::default()
    };
    f.save(
        &a,
        b"x",
        EditRecipe {
            crop: Some(crop),
            ..developed(50, -40)
        },
    );

    let old_crop = OldCrop {
        size: 500,
        ..OldCrop::default()
    };
    f.old_save(
        &a,
        b"x",
        OldRecipe {
            crop: Some(old_crop),
            ..old_exposure(10)
        },
    );
    let kept = EditRecipe {
        crop: Some(crop),
        ..developed(10, -40)
    };
    assert_eq!(f.found(&a, b"x"), Match::Exact(kept));

    f.old_save(&a, b"x", old_exposure(10));
    assert_eq!(f.found(&a, b"x"), Match::Exact(developed(10, -40)));
}

#[test]
fn an_older_reset_does_not_reset_the_new_values_and_healing_alone_writes_nothing() {
    let f = Fixture::new();
    let a = f.photo("a.jpg", b"x");
    f.save(&a, b"x", developed(50, -40));

    f.old_save(&a, b"x", OldRecipe::default());
    assert_eq!(f.json()["edits"], json!([]));
    let before = f.text();

    assert_eq!(f.found(&a, b"x"), Match::Exact(developed(0, -40)));
    f.save(&a, b"x", developed(0, -40));
    assert_eq!(f.text(), before);

    f.save(&f.path("other.jpg"), b"yy", exposure(1));
    assert_eq!(f.json()["edits"][0]["develop"], json!({"highlights": -40}));
}

#[test]
fn a_rename_by_the_older_build_keeps_the_new_values() {
    let f = Fixture::new();
    let bytes = jpeg(b"", b"picture");
    let a = f.photo("a.jpg", &bytes);
    f.save(&a, &bytes, developed(50, -40));
    let b = f.path("b.jpg");
    fs::rename(&a, &b).expect("rename");

    f.old_open(&b, &bytes);

    assert_eq!(f.found(&b, &bytes), Match::Exact(developed(50, -40)));
}

#[test]
fn new_values_an_older_reset_dropped_follow_a_rename() {
    let f = Fixture::new();
    let bytes = jpeg(b"", b"picture");
    let a = f.photo("a.jpg", &bytes);
    f.save(&a, &bytes, developed(0, 30));
    f.old_save(&a, &bytes, OldRecipe::default());
    let b = f.path("b.jpg");
    fs::rename(&a, &b).expect("rename");

    let expected = Match::Cloned {
        recipe: developed(0, 30),
        from: a,
    };
    assert_eq!(f.open(&b, &bytes), expected);
    assert_eq!(f.found(&b, &bytes), Match::Exact(developed(0, 30)));
}

#[test]
fn an_older_adopt_over_a_gone_entry_is_given_nothing_back() {
    let f = Fixture::new();
    let (b, away) = (f.photo("b.jpg", b"x"), f.path("away.jpg"));
    f.save(&b, b"x", developed(0, 20));
    // Another picture at the path: the first entry is now gone, and so is its backup.
    f.save(&b, b"yy", exposure(1));
    f.save(&away, b"x", exposure(5));
    assert_eq!(f.json()["develop_backup"][0]["gone"], true);

    f.old()
        .adopt(
            &b,
            old_identify(&mut Cursor::new(b"x")).expect("identify").fingerprint,
            &away,
        )
        .expect("adopt");

    assert_eq!(f.found(&b, b"x"), Match::Exact(exposure(5)));
}

#[test]
fn an_older_reset_of_a_live_and_a_gone_entry_gives_each_its_own_values_back() {
    let f = Fixture::new();
    let a = f.path("a.jpg");
    let gone = entry(&a, b"x", r#","gone":true,"develop":{"highlights":10}"#);
    let live = entry(&a, b"x", r#","develop":{"highlights":20}"#);
    f.put(format!(r#"{{"version":1,"edits":[{gone},{live}]}}"#).as_bytes());
    f.save(&f.path("other.jpg"), b"yy", exposure(1));

    f.old_save(&a, b"x", OldRecipe::default());
    assert_eq!(f.json()["edits"].as_array().map(Vec::len), Some(1));

    assert_eq!(f.found(&a, b"x"), Match::Exact(developed(0, 20)));
    f.save(&f.path("other.jpg"), b"yy", exposure(2));
    let value = f.json();
    assert_eq!(value["edits"][0]["gone"], true);
    assert_eq!(value["edits"][0]["develop"]["highlights"], 10);
    assert_eq!(value["edits"][1]["develop"]["highlights"], 20);
    assert_eq!(value["edits"][1].get("gone"), None);
}

#[test]
fn an_adopt_writes_a_develop_object_even_without_new_values() {
    let f = Fixture::new();
    let (a, b) = (f.photo("a.jpg", b"x"), f.photo("b.jpg", b"x"));
    f.save(&a, b"x", exposure(5));

    f.store().adopt(&b, print(b"x"), &a).expect("adopt");

    let value = f.json();
    assert_eq!(value["edits"][1]["develop"], json!({}));
    assert_eq!(value.get("develop_backup"), None);
}

#[test]
fn a_copy_with_only_old_values_never_gets_the_new_ones_of_another() {
    let f = Fixture::new();
    let bytes = jpeg(b"", b"picture");
    let (a, b) = (f.photo("a.jpg", &bytes), f.photo("b.jpg", &bytes));
    f.save(&a, &bytes, developed(5, 30));
    f.save(&b, &bytes, exposure(5));

    assert_eq!(f.found(&b, &bytes), Match::Exact(exposure(5)));
    // The two differ only in the new values.
    assert_eq!(f.found(&f.path("c.jpg"), &bytes), Match::Ambiguous);
}

#[test]
fn new_values_alone_are_written_and_found_by_path_rename_and_copy() {
    let f = Fixture::new();
    let bytes = jpeg(b"", b"picture");
    let a = f.photo("a.jpg", &bytes);
    let turned = EditRecipe {
        geometry: Geometry {
            turns: 1,
            straighten: 120,
            ..Geometry::default()
        },
        ..developed(0, 10)
    };
    f.save(&a, &bytes, developed(0, 10));
    f.save(&a, &bytes, turned.clone());
    assert_eq!(f.found(&a, &bytes), Match::Exact(turned.clone()));

    let copy = f.photo("copy.jpg", &bytes);
    let expected = Match::Cloned {
        recipe: turned.clone(),
        from: a.clone(),
    };
    assert_eq!(f.found(&copy, &bytes), expected);
    let b = f.path("b.jpg");
    fs::rename(&a, &b).expect("rename");
    assert_eq!(f.open(&b, &bytes), expected);
    assert_eq!(f.found(&b, &bytes), Match::Exact(turned));
}

#[test]
fn a_rating_written_into_a_jpeg_keeps_the_new_values() {
    let f = Fixture::new();
    let plain = jpeg(b"exif", b"picture");
    let rated = jpeg(&vec![b'x'; 3000], b"picture");
    let a = f.photo("a.jpg", &plain);
    f.save(&a, &plain, developed(0, 30));

    assert_eq!(f.found(&a, &rated), Match::Exact(developed(0, 30)));
}

#[test]
fn a_reset_leaves_nothing_to_come_back() {
    let f = Fixture::new();
    let bytes = jpeg(b"", b"picture");
    let a = f.photo("a.jpg", &bytes);
    f.save(&a, &bytes, developed(5, 30));
    f.save(&a, &bytes, EditRecipe::default());
    assert!(!f.text().contains("develop"), "{}", f.text());

    // A copy that stays as a reset entry keeps an empty object, which has no backup.
    let b = f.photo("b.jpg", &bytes);
    f.save(&a, &bytes, developed(0, 30));
    f.save(&b, &bytes, developed(0, 40));
    f.save(&b, &bytes, EditRecipe::default());
    let value = f.json();
    assert_eq!(value["edits"][1]["develop"], json!({}));
    assert_eq!(value["develop_backup"].as_array().map(Vec::len), Some(1));
    assert_eq!(f.found(&b, &bytes), Match::Exact(EditRecipe::default()));
}

#[test]
fn a_photo_without_new_values_gets_no_new_key() {
    let f = Fixture::new();
    let crop = CropRecipe {
        size: 500,
        ..CropRecipe::default()
    };
    f.save(
        r"C:\a.jpg",
        b"x",
        EditRecipe {
            crop: Some(crop),
            ..exposure(5)
        },
    );
    f.save(r"C:\a.jpg", b"x", exposure(6));

    assert!(!f.text().contains("develop"), "{}", f.text());
}

#[test]
fn unknown_develop_keys_survive_a_reset() {
    let f = Fixture::new();
    let mine = entry(
        r"C:\a.jpg",
        b"x",
        r#","exposure":5,"develop":{"future_value":7,"highlights":5}"#,
    );
    f.put(format!(r#"{{"version":1,"edits":[{mine}]}}"#).as_bytes());

    f.save(r"C:\a.jpg", b"x", EditRecipe::default());

    let value = f.json();
    assert_eq!(value["edits"][0]["develop"], json!({"future_value": 7}));
    assert_eq!(value["edits"][0]["exposure"], 0);
    assert_eq!(value["develop_backup"][0]["develop"], json!({"future_value": 7}));
    assert_eq!(f.found(r"C:\a.jpg", b"x"), Match::Exact(EditRecipe::default()));
}

#[test]
fn an_adopt_does_not_replace_a_gone_entry_with_unknown_keys() {
    let f = Fixture::new();
    let (b, away) = (f.photo("b.jpg", b"x"), f.path("away.jpg"));
    let gone = entry(&b, b"x", r#","gone":true,"exposure":9,"develop":{"future_value":7}"#);
    let source = entry(&away, b"x", r#","exposure":5"#);
    f.put(format!(r#"{{"version":1,"edits":[{gone},{source}]}}"#).as_bytes());

    f.store().adopt(&b, print(b"x"), &away).expect("adopt");

    let value = f.json();
    assert_eq!(value["edits"].as_array().map(Vec::len), Some(3));
    assert_eq!(value["edits"][0]["develop"], json!({"future_value": 7}));
    assert_eq!(value["edits"][2]["develop"], json!({}));
    assert_eq!(f.found(&b, b"x"), Match::Exact(exposure(5)));

    // The reset stays as a live entry, so the gone one does not answer.
    f.save(&b, b"x", EditRecipe::default());
    assert_eq!(f.found(&b, b"x"), Match::Exact(EditRecipe::default()));
    assert_eq!(f.json()["edits"][0]["develop"], json!({"future_value": 7}));
}

#[test]
fn an_unreadable_edit_affects_that_photo_only_and_is_not_overwritten() {
    for develop in [r#"{"process":11}"#, r#"{"highlights":"5"}"#, r#"{"curve":[1,2]}"#, "7"] {
        let f = Fixture::new();
        let bad = entry(r"C:\a.jpg", b"x", &format!(r#","exposure":3,"develop":{develop}"#));
        let good = entry(r"C:\b.jpg", b"yy", r#","exposure":5"#);
        f.put(format!(r#"{{"version":1,"edits":[{bad},{good}]}}"#).as_bytes());
        let before = f.text();

        assert_eq!(f.found(r"C:\a.jpg", b"x"), Match::Unreadable, "{develop}");
        assert_eq!(f.found(r"C:\copy.jpg", b"x"), Match::Unreadable, "{develop}");
        assert_eq!(f.found(r"C:\b.jpg", b"yy"), Match::Exact(exposure(5)), "{develop}");
        for recipe in [exposure(1), EditRecipe::default()] {
            let saved = f.store().save(r"C:\a.jpg", print(b"x"), &recipe);
            assert!(matches!(saved, Err(StoreError::Newer)), "{develop}: {saved:?}");
        }
        assert_eq!(f.text(), before);

        f.save(r"C:\b.jpg", b"yy", exposure(6));
        let kept: Value = serde_json::from_str(&bad).expect("json");
        assert_eq!(f.json()["edits"][0], kept, "{develop}");
    }
}

#[test]
fn values_an_older_reset_dropped_come_back_to_the_entry_it_makes_next() {
    let f = Fixture::new();
    let a = f.photo("a.jpg", b"x");
    f.save(&a, b"x", developed(50, -40));

    f.old_save(&a, b"x", OldRecipe::default());
    f.old_save(&a, b"x", old_exposure(10));

    assert_eq!(f.found(&a, b"x"), Match::Exact(developed(10, -40)));
    f.save(&f.path("other.jpg"), b"yy", exposure(1));
    assert_eq!(f.json()["edits"][0]["develop"], json!({"highlights": -40}));
}

/// The accepted limit of giving a record back without comparing its stamp.
#[test]
fn a_live_record_goes_to_the_copy_an_older_adopt_put_in_place_of_its_gone_entry() {
    let f = Fixture::new();
    let (b, c) = (f.photo("b.jpg", b"x"), f.photo("c.jpg", b"x"));
    f.save(&b, b"x", developed(0, 20));
    f.save(&c, b"x", exposure(5));
    // Another picture at the path: the entry is now gone, its backup still says live.
    f.old_save(&b, b"yy", old_exposure(1));
    f.photo("b.jpg", b"x");
    fs::remove_file(&c).expect("moved back");

    f.old_open(&b, b"x");

    assert_eq!(f.found(&b, b"x"), Match::Exact(developed(5, 20)));
}

#[test]
fn an_unreadable_edit_is_reported_for_a_rewritten_file_and_a_gone_entry() {
    let f = Fixture::new();
    let rewritten = entry(r"C:\a.tif", b"x", r#","develop":{"process":11}"#);
    let gone = entry(r"C:\b.jpg", b"zzz", r#","gone":true,"develop":{"process":11}"#);
    f.put(format!(r#"{{"version":1,"edits":[{rewritten},{gone}]}}"#).as_bytes());

    assert_eq!(f.found(r"C:\a.tif", b"yy"), Match::Unreadable);
    assert_eq!(f.found(r"C:\b.jpg", b"zzz"), Match::Unreadable);
}

#[test]
fn a_reset_of_a_copy_stays_reset_beside_an_unreadable_edit() {
    let f = Fixture::new();
    let bad = entry(r"C:\a.jpg", b"x", r#","develop":{"process":11}"#);
    let mine = entry(r"C:\b.jpg", b"x", r#","exposure":5"#);
    f.put(format!(r#"{{"version":1,"edits":[{bad},{mine}]}}"#).as_bytes());

    f.save(r"C:\b.jpg", b"x", EditRecipe::default());

    assert_eq!(f.found(r"C:\b.jpg", b"x"), Match::Exact(EditRecipe::default()));
}

#[test]
fn a_save_writes_the_live_entry_although_a_gone_one_of_the_same_key_follows() {
    let f = Fixture::new();
    let live = entry(r"C:\a.jpg", b"x", r#","exposure":1"#);
    let gone = entry(r"C:\a.jpg", b"x", r#","gone":true,"exposure":2"#);
    f.put(format!(r#"{{"version":1,"edits":[{live},{gone}]}}"#).as_bytes());

    f.save(r"C:\a.jpg", b"x", exposure(7));

    let value = f.json();
    assert_eq!(value["edits"][0]["exposure"], 7);
    let kept: Value = serde_json::from_str(&gone).expect("json");
    assert_eq!(value["edits"][1], kept);
}

// ---- many photos in one write ----------------------------------------------------------------------------------------

fn target(path: &str, bytes: &[u8]) -> EditTarget {
    EditTarget {
        path: path.to_owned(),
        identity: identify(&mut Cursor::new(bytes)).expect("identify"),
    }
}

/// Raises the exposure of every photo by one.
fn brighter(_: &EditTarget, before: &EditRecipe) -> Option<EditRecipe> {
    Some(exposure(before.exposure.saturating_add(1)))
}

#[test]
fn many_photos_are_written_at_once_and_reported_with_both_recipes() {
    let folder = TempRoot::new("edits-many");
    let file = folder.path().join("edits.json");
    let disk = Arc::new(FakeFileSystem::new());
    let fs_hooked = Arc::new(HookFileSystem::new(Arc::clone(&disk)));
    let writes = Arc::new(AtomicUsize::new(0));
    let counted = Arc::clone(&writes);
    let hook: PathHook = Arc::new(move |_| {
        counted.fetch_add(1, Ordering::SeqCst);
        None
    });
    fs_hooked.set_write_hook(Some(hook));
    let store = EditStore::new(fs_hooked, file);
    let paths: Vec<String> = ["a", "b", "c", "d"]
        .iter()
        .map(|name| folder.path().join(name).to_string_lossy().into_owned())
        .collect();
    for path in &paths {
        disk.add_file(path, path.as_bytes());
    }
    let targets: Vec<EditTarget> = paths.iter().map(|path| target(path, path.as_bytes())).collect();

    let batch = store
        .update_many(&targets, &|photo, before| {
            assert_eq!(*before, EditRecipe::default());
            // Left alone, and given the values it has.
            match photo.path.chars().last() {
                Some('c') => None,
                Some('d') => Some(before.clone()),
                _ => Some(exposure(250)),
            }
        })
        .expect("update");

    assert_eq!(writes.load(Ordering::SeqCst), 1);
    assert!(batch.failed.is_empty());
    assert_eq!(batch.updates.len(), 2);
    for (update, wanted) in batch.updates.iter().zip(&targets) {
        assert_eq!(update.target, *wanted);
        assert_eq!(update.before, EditRecipe::default());
        assert_eq!(update.after, exposure(200));
    }
    let book = store.load().expect("load");
    assert_eq!(book.entry(&paths[0]).expect("a").recipe, exposure(200));
    assert_eq!(book.entry(&paths[1]).expect("b").recipe, exposure(200));
    assert!(book.entry(&paths[2]).is_none() && book.entry(&paths[3]).is_none());
}

#[test]
fn nothing_to_change_creates_no_file_and_no_folder() {
    let f = Fixture::new();
    let a = f.photo("a.jpg", b"x");
    let targets = [target(&a, b"x")];
    for change in [None, Some(EditRecipe::default())] {
        let batch = f.store().update_many(&targets, &|_, _| change.clone()).expect("update");
        assert!(batch.updates.is_empty() && batch.failed.is_empty());
    }
    f.store().update_many(&[], &brighter).expect("no photos");
    assert!(!f.file.parent().expect("folder").exists());
}

/// Moved, copied, renamed and reset photos: one photo in a batch leaves the file as a lookup, `adopt` and `save` do.
#[test]
fn a_photo_in_a_batch_is_written_as_a_lookup_and_a_save_write_it() {
    type Setup = fn(&Fixture) -> (String, Vec<u8>);
    let renamed: Setup = |f| {
        let a = f.photo("a.jpg", b"x");
        f.save(&a, b"x", developed(50, -40));
        let b = f.path("b.jpg");
        fs::rename(&a, &b).expect("rename");
        (b, b"x".to_vec())
    };
    let copied: Setup = |f| {
        let a = f.photo("a.jpg", b"x");
        f.save(&a, b"x", developed(50, -40));
        (f.photo("b.jpg", b"x"), b"x".to_vec())
    };
    let moved_back: Setup = |f| {
        let a = f.photo("a.jpg", b"x");
        f.save(&a, b"x", exposure(50));
        let b = f.path("b.jpg");
        fs::rename(&a, &b).expect("rename");
        f.save(&b, b"x", exposure(80));
        fs::rename(&b, &a).expect("rename back");
        (a, b"x".to_vec())
    };
    let twin_deleted: Setup = |f| {
        let (a, b) = (f.photo("a.jpg", b"x"), f.photo("b.jpg", b"x"));
        f.save(&b, b"x", exposure(5));
        f.save(&a, b"x", exposure(5));
        fs::remove_file(&a).expect("delete");
        (b, b"x".to_vec())
    };
    let unknown_keys: Setup = |f| {
        let (a, b) = (f.path("a.jpg"), f.photo("b.jpg", b"x"));
        let source = entry(&a, b"x", r#","exposure":5,"develop":{"future_value":7}"#);
        f.put(format!(r#"{{"version":1,"edits":[{source}]}}"#).as_bytes());
        (b, b"x".to_vec())
    };
    let rewritten: Setup = |f| {
        let a = f.photo("a.tif", b"new");
        f.save(&a, b"old", exposure(5));
        (a, b"new".to_vec())
    };
    for setup in [renamed, copied, moved_back, twin_deleted, unknown_keys, rewritten] {
        for recipe in [exposure(7), EditRecipe::default()] {
            let f = Fixture::new();
            let (path, bytes) = setup(&f);
            let before = f.text();

            f.open(&path, &bytes);
            f.save(&path, &bytes, recipe.clone());
            let one_by_one = f.text();

            f.put(before.as_bytes());
            let batch = f
                .store()
                .update_many(&[target(&path, &bytes)], &|_, _| Some(recipe.clone()))
                .expect("update");

            assert_eq!(batch.updates.len(), 1, "{path}");
            assert_eq!(f.text(), one_by_one, "{path} {recipe:?}");
        }
    }
}

#[test]
fn every_photo_is_matched_against_the_file_as_it_was() {
    let f = Fixture::new();
    let a = f.photo("a.jpg", b"x");
    f.save(&a, b"x", exposure(5));
    fs::remove_file(&a).expect("moved away");
    let (b, c) = (f.photo("b.jpg", b"x"), f.photo("c.jpg", b"x"));

    let batch = f
        .store()
        .update_many(&[target(&b, b"x"), target(&c, b"x")], &brighter)
        .expect("update");

    let befores: Vec<EditRecipe> = batch.updates.iter().map(|update| update.before.clone()).collect();
    assert_eq!(befores, [exposure(5), exposure(5)]);
    assert_eq!(f.found(&b, b"x"), Match::Exact(exposure(6)));
    assert_eq!(f.found(&c, b"x"), Match::Exact(exposure(6)));
    assert!(f.store().load().expect("load").entry(&a).expect("a").gone);
}

/// The copy made for one photo marks the source `gone`; the other, with a `gone` entry of its own, still gets it.
#[test]
fn an_earlier_copy_of_a_batch_does_not_change_what_a_later_one_takes() {
    // The old entry of `b.jpg`: unreadable, and with a key this build does not know.
    for develop in [r#"{"process":11}"#, r#"{"halo":1}"#] {
        for b_first in [false, true] {
            let f = Fixture::new();
            let c = f.path("c.jpg");
            let (a, b) = (f.photo("a.jpg", b"x"), f.photo("b.jpg", b"x"));
            let source = entry(&c, b"x", r#","exposure":5,"develop":{"future_value":7}"#);
            let stale = entry(&b, b"x", &format!(r#","exposure":2,"develop":{develop},"gone":true"#));
            f.put(format!(r#"{{"version":1,"edits":[{source},{stale}]}}"#).as_bytes());
            let mut targets = [target(&a, b"x"), target(&b, b"x")];
            if b_first {
                targets.reverse();
            }

            let batch = f.store().update_many(&targets, &brighter).expect("update");

            assert!(batch.failed.is_empty(), "{develop} {b_first}: {:?}", batch.failed);
            assert_eq!(batch.updates.len(), 2);
            let json = f.json();
            assert_eq!(json["edits"][1], serde_json::from_str::<Value>(&stale).expect("json"));
            for path in [&a, &b] {
                assert_eq!(f.found(path, b"x"), Match::Exact(exposure(6)));
                let copy = json["edits"]
                    .as_array()
                    .expect("edits")
                    .iter()
                    .find(|item| item["path"] == path.as_str() && item.get("gone").is_none())
                    .expect("copy");
                assert_eq!(copy["develop"], json!({"future_value": 7}), "{develop} {b_first}");
            }
        }
    }
}

#[test]
fn a_copy_left_alone_is_not_adopted() {
    let f = Fixture::new();
    let a = f.photo("a.jpg", b"x");
    f.save(&a, b"x", exposure(5));
    let b = f.photo("b.jpg", b"x");
    let before = f.text();

    for change in [None, Some(exposure(5))] {
        let batch = f
            .store()
            .update_many(&[target(&b, b"x")], &|_, _| change.clone())
            .expect("update");
        assert!(batch.updates.is_empty());
        assert_eq!(f.text(), before);
    }
}

#[test]
fn an_ambiguous_and_an_unreadable_photo_are_reported_and_the_others_written() {
    let f = Fixture::new();
    let (a, b) = (f.photo("a.jpg", b"x"), f.photo("b.jpg", b"x"));
    let (copy, bad, fine) = (
        f.photo("copy.jpg", b"x"),
        f.photo("bad.jpg", b"yy"),
        f.photo("fine.jpg", b"zzz"),
    );
    let entries = [
        entry(&a, b"x", r#","exposure":1"#),
        entry(&b, b"x", r#","exposure":2"#),
        entry(&bad, b"yy", r#","develop":{"process":11}"#),
    ];
    f.put(format!(r#"{{"version":1,"edits":[{}]}}"#, entries.join(",")).as_bytes());

    let targets = [target(&copy, b"x"), target(&bad, b"yy"), target(&fine, b"zzz")];
    let batch = f
        .store()
        .update_many(&targets, &|photo, before| {
            assert_eq!(photo.path, fine);
            brighter(photo, before)
        })
        .expect("update");

    assert_eq!(
        batch.failed,
        [(copy.clone(), EditFailure::Ambiguous), (bad, EditFailure::Unreadable)]
    );
    assert_eq!(batch.updates.len(), 1);
    assert_eq!(f.found(&fine, b"zzz"), Match::Exact(exposure(1)));
    assert_eq!(f.found(&copy, b"x"), Match::Ambiguous);
    let kept: Value = serde_json::from_str(&entries[2]).expect("json");
    assert_eq!(f.json()["edits"][2], kept);
}

#[test]
fn a_photo_named_twice_is_changed_once() {
    let f = Fixture::new();
    let a = f.photo("a.jpg", b"x");

    let batch = f
        .store()
        .update_many(&[target(&a, b"x"), target(&a.to_uppercase(), b"x")], &brighter)
        .expect("update");

    assert_eq!(batch.updates.len(), 1);
    assert_eq!(f.found(&a, b"x"), Match::Exact(exposure(1)));
}

/// Entries of several pictures mixed in the file: each lookup sees only those of its picture, in file order.
#[test]
fn a_lookup_among_mixed_pictures_takes_only_its_own_in_file_order() {
    let f = Fixture::new();
    let (a, b, c) = (r"C:\a.jpg", r"C:\b.jpg", r"C:\c.jpg");
    let (other, bad, e, gone) = (r"C:\other.jpg", r"C:\bad.jpg", r"C:\e.jpg", r"C:\gone.jpg");
    let entries = [
        entry(a, b"x", r#","exposure":1,"gone":true"#),
        entry(other, b"yy", r#","exposure":9"#),
        entry(b, b"x", r#","exposure":2"#),
        entry(c, b"x", r#","exposure":2"#),
        entry(bad, b"zzz", r#","develop":{"process":11}"#),
        entry(e, b"yy", r#","exposure":8"#),
        entry(gone, b"qq", r#","exposure":3,"gone":true"#),
    ];
    f.put(format!(r#"{{"version":1,"edits":[{}]}}"#, entries.join(",")).as_bytes());
    let book = f.store().load().expect("load");
    let new = r"C:\new.jpg";
    let find = |path: &str, bytes: &[u8], missing: &[&str]| {
        let identity = identify(&mut Cursor::new(bytes)).expect("identify");
        book.find(path, &identity, &|other| !missing.contains(&other))
    };

    assert_eq!(find(b, b"x", &[]), Match::Exact(exposure(2)));
    assert_eq!(find(new, b"x", &[]), cloned(2, c));
    // Back at a path it had left: its own entry, unless a live one has lost its file.
    assert_eq!(find(a, b"x", &[]), Match::Exact(exposure(1)));
    assert_eq!(find(a, b"x", &[b]), cloned(2, b));
    assert_eq!(find(a, b"x", &[b, c]), cloned(2, c));
    assert_eq!(find(new, b"yy", &[]), Match::Ambiguous);
    assert_eq!(find(new, b"yy", &[other]), cloned(9, other));
    assert_eq!(find(new, b"yy", &[e]), cloned(8, e));
    assert_eq!(find(new, b"yy", &[other, e]), Match::Ambiguous);
    assert_eq!(find(bad, b"zzz", &[]), Match::Unreadable);
    assert_eq!(find(new, b"zzz", &[]), Match::Unreadable);
    assert_eq!(find(new, b"qq", &[]), cloned(3, gone));
    assert_eq!(find(new, b"w", &[]), Match::None);
    assert_eq!(find(b, b"w", &[]), Match::Changed(exposure(2)));
    assert_eq!(find(a, b"w", &[]), Match::None);
}

/// Renamed, deleted-twin, copied and edited photos of different pictures in one batch.
#[test]
fn a_mixed_batch_writes_what_one_by_one_updates_write() {
    for recipe in [exposure(7), EditRecipe::default()] {
        let f = Fixture::new();
        let a = f.photo("a.jpg", b"x");
        f.save(&a, b"x", developed(50, -40));
        let b = f.path("b.jpg");
        fs::rename(&a, &b).expect("rename");
        let (c, d) = (f.photo("c.jpg", b"yy"), f.photo("d.jpg", b"yy"));
        f.save(&d, b"yy", exposure(5));
        f.save(&c, b"yy", exposure(5));
        fs::remove_file(&c).expect("delete");
        let e = f.photo("e.jpg", b"zzz");
        f.save(&e, b"zzz", exposure(3));
        let copy = f.photo("f.jpg", b"zzz");
        let g = f.photo("g.jpg", b"w");
        f.save(&g, b"w", exposure(2));
        let photos: [(&str, &[u8]); 4] = [(&b, b"x"), (&d, b"yy"), (&copy, b"zzz"), (&g, b"w")];
        let before = f.text();

        for (path, bytes) in photos {
            f.open(path, bytes);
            f.save(path, bytes, recipe.clone());
        }
        let one_by_one = f.text();

        f.put(before.as_bytes());
        let targets = photos.map(|(path, bytes)| target(path, bytes));
        let batch = f
            .store()
            .update_many(&targets, &|_, _| Some(recipe.clone()))
            .expect("update");

        assert!(batch.failed.is_empty(), "{:?}", batch.failed);
        assert_eq!(batch.updates.len(), 4);
        assert_eq!(f.text(), one_by_one, "{recipe:?}");
    }
}

#[test]
fn a_damaged_file_takes_no_batch() {
    let f = Fixture::new();
    let a = f.photo("a.jpg", b"x");
    f.put(b"not json");

    let result = f.store().update_many(&[target(&a, b"x")], &brighter);

    assert!(matches!(result, Err(StoreError::Damaged)), "{result:?}");
    assert_eq!(f.text(), "not json");
}

// ---- the injected SHA-256 --------------------------------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq)]
enum Step {
    Start,
    Update,
    Finish,
}

/// Fails at one step of a computation.
struct FailingSha256(Step);

struct FailingStream(Step);

impl Sha256Provider for FailingSha256 {
    fn start(&self) -> io::Result<Box<dyn Sha256Stream>> {
        if self.0 == Step::Start {
            return Err(io::Error::other("start"));
        }
        Ok(Box::new(FailingStream(self.0)))
    }
}

impl Sha256Stream for FailingStream {
    fn update(&mut self, _data: &[u8]) -> io::Result<()> {
        if self.0 == Step::Update {
            return Err(io::Error::other("update"));
        }
        Ok(())
    }

    fn finish(self: Box<Self>) -> io::Result<[u8; 32]> {
        if self.0 == Step::Finish {
            return Err(io::Error::other("finish"));
        }
        Ok([0; 32])
    }
}

/// The portable implementation, counting its computations.
#[derive(Default)]
struct CountingSha256(AtomicUsize);

impl Sha256Provider for CountingSha256 {
    fn start(&self) -> io::Result<Box<dyn Sha256Stream>> {
        self.0.fetch_add(1, Ordering::SeqCst);
        PortableSha256Provider.start()
    }
}

#[test]
fn identify_with_the_portable_provider_gives_the_identity_of_identify() {
    let picture: Vec<u8> = (0..300_000u32).map(|i| (i % 251) as u8).collect();
    let jpeg_file = jpeg(b"meta", &picture);
    // SOI, then the APP1 marker, its length and four bytes of metadata.
    let jpeg_start = 10;
    let head = usize::try_from(pr_core::edit::store::HASHED_BYTES).expect("size");
    let tagged = |magic: &[u8]| [magic, picture.as_slice()].concat();
    let (ii, mm, bm) = (tagged(b"II*\0"), tagged(b"MM\0*"), tagged(b"BM"));
    let cr3 = tagged(b"\0\0\0\x18ftypcrx ");
    let cases: [(&[u8], &[u8]); 6] = [
        (&jpeg_file, &jpeg_file[jpeg_start..jpeg_start + head]),
        (&ii, &ii),
        (&mm, &mm),
        (&bm, &bm),
        (&cr3, &cr3[..head]),
        (&[], &[]),
    ];

    for (file, hashed) in cases {
        let identity = identify_with(&mut Cursor::new(file), &PortableSha256Provider).expect("identify");

        assert_eq!(identity, identify(&mut Cursor::new(file)).expect("identify"));
        assert_eq!(identity.fingerprint.hash, sha256(hashed), "{} bytes", file.len());
    }
}

#[test]
fn a_provider_error_at_any_step_gives_no_identity() {
    for (step, message) in [
        (Step::Start, "start"),
        (Step::Update, "update"),
        (Step::Finish, "finish"),
    ] {
        let error = identify_with(&mut Cursor::new(b"II picture"), &FailingSha256(step)).expect_err("refused");

        assert_eq!(error.to_string(), message);
    }
}

#[test]
fn match_photo_with_hashes_only_when_the_path_or_the_length_matches() {
    let f = Fixture::new();
    let bytes = jpeg(b"", &[1; 10_000]);
    let other = jpeg(b"", b"short");
    assert_ne!(image_length(&other), image_length(&bytes));
    f.save(&f.path("other.jpg"), &other, exposure(1));
    let book = f.store().load().expect("load");
    let counting = CountingSha256::default();
    let look = |path: &str, bytes: &[u8]| {
        book.match_photo_with(path, &mut Cursor::new(bytes), &|_| true, &counting)
            .expect("match")
    };

    assert_eq!(look("x.jpg", &bytes).identity, None);
    assert_eq!(counting.0.load(Ordering::SeqCst), 0);

    assert_eq!(look("x.jpg", &other).found, cloned(1, &f.path("other.jpg")));
    assert_eq!(counting.0.load(Ordering::SeqCst), 1);

    let failing = FailingSha256(Step::Finish);
    assert!(
        book.match_photo_with("x.jpg", &mut Cursor::new(&other[..]), &|_| true, &failing)
            .is_err()
    );
}

/// Every colour mix, sharpening, noise and vignette value set.
fn pixel_values() -> DevelopTone {
    DevelopTone {
        mix: ColorMix {
            hue: [1, 2, 3, 4, 5, 6, 7, 8],
            saturation: [-1, -2, -3, -4, -5, -6, -7, -8],
            luminance: [9, 10, 11, 12, 13, 14, 15, 16],
        },
        detail: Detail {
            sharpen: 40,
            radius: 5,
            threshold: 10,
            noise_luminance: 20,
            noise_color: 30,
        },
        vignette: Vignette {
            amount: -30,
            midpoint: 15,
            feather: -5,
        },
        ..DevelopTone::default()
    }
}

#[test]
fn an_older_change_and_reset_keep_the_pixel_values() {
    let f = Fixture::new();
    let a = f.photo("a.jpg", b"x");
    let saved = EditRecipe {
        develop: pixel_values(),
        ..exposure(50)
    };
    f.save(&a, b"x", saved.clone());

    f.old_save(&a, b"x", old_exposure(10));
    assert_eq!(
        f.found(&a, b"x"),
        Match::Exact(EditRecipe {
            exposure: 10,
            ..saved.clone()
        })
    );

    f.old_save(&a, b"x", OldRecipe::default());
    assert_eq!(f.found(&a, b"x"), Match::Exact(EditRecipe { exposure: 0, ..saved }));
}

#[test]
fn a_batch_paste_carries_the_pixel_values_and_leaves_crop_and_geometry() {
    let f = Fixture::new();
    let (a, b) = (f.photo("a.jpg", b"x"), f.photo("b.jpg", b"yy"));
    let own = EditRecipe {
        crop: Some(CropRecipe {
            size: 500,
            ..CropRecipe::default()
        }),
        geometry: Geometry {
            turns: 1,
            straighten: 120,
            ..Geometry::default()
        },
        ..exposure(1)
    };
    f.save(&a, b"x", own.clone());
    let mut clipboard = EditClipboard::default();
    clipboard.copy(&EditRecipe {
        develop: pixel_values(),
        geometry: Geometry {
            turns: 2,
            straighten: -300,
            ..Geometry::default()
        },
        ..exposure(7)
    });

    let targets = [target(&a, b"x"), target(&b, b"yy")];
    let batch = f
        .store()
        .update_many(&targets, &|_, before| clipboard.paste(before))
        .expect("update");

    assert!(batch.failed.is_empty());
    let pasted = EditRecipe {
        develop: pixel_values(),
        ..exposure(7)
    };
    assert_eq!(
        f.found(&a, b"x"),
        Match::Exact(EditRecipe {
            crop: own.crop,
            geometry: own.geometry,
            ..pasted.clone()
        })
    );
    assert_eq!(f.found(&b, b"yy"), Match::Exact(pasted));
}

#[test]
fn a_photo_with_only_lens_values_is_saved_and_reloaded_and_a_paste_keeps_them() {
    let f = Fixture::new();
    let a = f.photo("a.jpg", b"x");
    let lens = LensRecipe {
        falloff: 60,
        falloff_mid: -10,
        ..LensRecipe::default()
    };
    let saved = EditRecipe {
        lens,
        ..EditRecipe::default()
    };
    assert!(!saved.is_neutral());

    f.save(&a, b"x", saved.clone());

    assert_eq!(f.found(&a, b"x"), Match::Exact(saved));

    let mut clipboard = EditClipboard::default();
    clipboard.copy(&exposure(7));
    f.store()
        .update_many(&[target(&a, b"x")], &|_, before| clipboard.paste(before))
        .expect("update");

    assert_eq!(f.found(&a, b"x"), Match::Exact(EditRecipe { lens, ..exposure(7) }));
}

// ---- many copies in one write ----------------------------------------------------------------------------------------

fn copy_of(path: &str, bytes: &[u8], from: &str) -> EditCopy {
    EditCopy {
        path: path.to_owned(),
        fingerprint: print(bytes),
        from: from.to_owned(),
    }
}

fn copies_of_a_present_source(f: &Fixture) -> Vec<EditCopy> {
    let [a, b, c] = ["a.jpg", "b.jpg", "c.jpg"].map(|name| f.photo(name, b"x"));
    f.save(&a, b"x", exposure(5));
    vec![copy_of(&b, b"x", &a), copy_of(&c, b"x", &a), copy_of(&b, b"x", &a)]
}

fn copies_of_a_missing_source(f: &Fixture) -> Vec<EditCopy> {
    let a = f.path("a.jpg");
    f.save(&a, b"x", developed(5, 30));
    let [b, c] = ["b.jpg", "c.jpg"].map(|name| f.photo(name, b"x"));
    vec![copy_of(&b, b"x", &a), copy_of(&c, b"x", &a)]
}

/// The second target has its own `gone` entry; the copy before it marks the source `gone`.
fn a_gone_target_after_another(f: &Fixture) -> Vec<EditCopy> {
    let a = f.path("a.jpg");
    let [b, c] = ["b.jpg", "c.jpg"].map(|name| f.photo(name, b"x"));
    let gone = entry(&c, b"x", r#","gone":true,"exposure":9"#);
    let source = entry(&a, b"x", r#","exposure":5"#);
    f.put(format!(r#"{{"version":1,"edits":[{gone},{source}]}}"#).as_bytes());
    vec![copy_of(&b, b"x", &a), copy_of(&c, b"x", &a)]
}

/// The first target is not there, and is the source of the second.
fn a_copy_of_a_missing_copy(f: &Fixture) -> Vec<EditCopy> {
    let (a, b) = (f.path("a.jpg"), f.path("b.jpg"));
    f.save(&a, b"x", exposure(5));
    let c = f.photo("c.jpg", b"x");
    vec![copy_of(&b, b"x", &a), copy_of(&c, b"x", &b)]
}

fn unknown_keys_and_local_adjustments(f: &Fixture) -> Vec<EditCopy> {
    let (a, d) = (f.path("a.jpg"), f.path("d.jpg"));
    let [b, c] = ["b.jpg", "c.jpg"].map(|name| f.photo(name, b"x"));
    let e = f.photo("e.jpg", b"yy");
    let source = entry(&a, b"x", r#","note":1,"develop":{"future_value":7,"highlights":5}"#);
    let gone = entry(&c, b"x", r#","gone":true,"develop":{"future_value":8}"#);
    f.put(format!(r#"{{"version":1,"extra":2,"edits":[{gone},{source}]}}"#).as_bytes());
    let masks = LocalsChange::Set(LocalsKey::of(b"masks"));
    f.store()
        .save_with(&d, print(b"yy"), &exposure(1), masks)
        .expect("save");
    vec![copy_of(&c, b"x", &a), copy_of(&b, b"x", &a), copy_of(&e, b"yy", &d)]
}

/// One target has its own live entry, one copy names no entry, and one is of another picture.
fn some_copies_with_nothing_to_do(f: &Fixture) -> Vec<EditCopy> {
    let [a, b, c, d] = ["a.jpg", "b.jpg", "c.jpg", "d.jpg"].map(|name| f.photo(name, b"x"));
    f.save(&a, b"x", exposure(5));
    f.save(&b, b"x", exposure(6));
    vec![
        copy_of(&b, b"x", &a),
        copy_of(&d, b"x", &f.path("no.jpg")),
        copy_of(&d, b"yy", &a),
        copy_of(&c, b"x", &a),
    ]
}

#[test]
fn many_copies_at_once_leave_the_file_that_one_by_one_leaves() {
    let cases: [fn(&Fixture) -> Vec<EditCopy>; 6] = [
        copies_of_a_present_source,
        copies_of_a_missing_source,
        a_gone_target_after_another,
        a_copy_of_a_missing_copy,
        unknown_keys_and_local_adjustments,
        some_copies_with_nothing_to_do,
    ];
    for (case, setup) in cases.iter().enumerate() {
        let f = Fixture::new();
        let copies = setup(&f);
        let before = fs::read(&f.file).expect("edits.json");
        for copy in &copies {
            f.store()
                .adopt(&copy.path, copy.fingerprint, &copy.from)
                .expect("adopt");
        }
        let one_by_one = f.text();
        assert_ne!(one_by_one.as_bytes(), before, "case {case}");

        f.put(&before);
        f.store().adopt_many(&copies).expect("adopt many");

        assert_eq!(f.text(), one_by_one, "case {case}");
    }
}

#[test]
fn a_gone_target_stays_when_an_earlier_copy_of_the_batch_marked_its_source() {
    let f = Fixture::new();
    let copies = a_gone_target_after_another(&f);

    f.store().adopt_many(&copies).expect("adopt many");

    let value = f.json();
    assert_eq!(value["edits"].as_array().map(Vec::len), Some(3));
    assert_eq!(value["edits"][0]["exposure"], 9);
    assert_eq!(value["edits"][0]["gone"], true);
}

#[test]
fn many_copies_are_one_write_and_copies_already_made_are_none() {
    let folder = TempRoot::new("edits-copies");
    let disk = Arc::new(FakeFileSystem::new());
    let hooked = Arc::new(HookFileSystem::new(Arc::clone(&disk)));
    let writes = Arc::new(AtomicUsize::new(0));
    let counted = Arc::clone(&writes);
    let hook: PathHook = Arc::new(move |_| {
        counted.fetch_add(1, Ordering::SeqCst);
        None
    });
    hooked.set_write_hook(Some(hook));
    let store = EditStore::new(hooked, folder.path().join("edits.json"));
    let [a, b, c, d] = ["a", "b", "c", "d"].map(|name| folder.path().join(name).to_string_lossy().into_owned());
    for path in [&a, &b, &c, &d] {
        disk.add_file(path, b"x");
    }
    store.save(&a, print(b"x"), &exposure(5)).expect("save");
    writes.store(0, Ordering::SeqCst);
    let copies = [copy_of(&b, b"x", &a), copy_of(&c, b"x", &a), copy_of(&d, b"x", &a)];

    store.adopt_many(&copies).expect("adopt many");
    assert_eq!(writes.load(Ordering::SeqCst), 1);
    let book = store.load().expect("load");
    for path in [&b, &c, &d] {
        assert_eq!(book.entry(path).map(|entry| entry.recipe.clone()), Some(exposure(5)));
    }

    store.adopt_many(&copies).expect("again");
    store.adopt_many(&[]).expect("none");
    assert_eq!(writes.load(Ordering::SeqCst), 1);
}

#[test]
fn many_copies_without_a_file_create_neither_folder_nor_lock() {
    let f = Fixture::new();
    f.store()
        .adopt_many(&[copy_of(r"C:\b.jpg", b"x", r"C:\a.jpg")])
        .expect("adopt many");
    assert!(!f.file.parent().expect("folder").exists());
}
