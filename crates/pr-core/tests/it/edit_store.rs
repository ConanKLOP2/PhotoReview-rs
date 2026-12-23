//! The recipe store (`docs/LIGHTROOM-PLAN.md`, E1) on real files under a `TempRoot`, with synthetic picture bytes.
//! Rust-only, no C# counterpart.

use std::fmt::Write as _;
use std::fs;
use std::io::{self, Cursor, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::thread;
use std::time::Duration;

use pr_core::edit::recipe::{CropRecipe, EditRecipe};
use pr_core::edit::store::{EditStore, Fingerprint, Lookup, Match, identify};
use pr_core::io::physical::PhysicalFileSystem;
use pr_core::library::json_store::StoreError;
use pr_test_support::TempRoot;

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
    f.save(&a, b"x", cropped);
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
