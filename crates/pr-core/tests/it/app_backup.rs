//! The backup of the app's own data (roadmap B1) on real files under a `TempRoot`: export, plan and merge between two
//! synthetic profiles. Rust-only, no C# counterpart.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use pr_core::abstractions::{AppendStream, FileStat, FileSystem, ReadSeek};
use pr_core::app_paths::AppPaths;
use pr_core::edit::blob_store::{Blob, BlobKind, BlobShape, BlobStore};
use pr_core::edit::export_settings::{ExportOptions, ExportStore};
use pr_core::edit::local::{Locals, Point, Removal, RemovalMade, Stroke};
use pr_core::edit::local_store::{LocalStore, LocalsKey};
use pr_core::edit::preset::{PresetStore, PresetValues};
use pr_core::edit::recipe::{DevelopTone, EditRecipe, RawRecipe};
use pr_core::edit::store::{EditStore, Fingerprint, LocalsChange};
use pr_core::io::physical::PhysicalFileSystem;
use pr_core::library::collections::CollectionStore;
use pr_core::library::query::{MatchMode, Query, Rule};
use pr_core::library::searches::{SavedSearch, Scope, SearchEntry, SearchStore};
use pr_core::library::stacks::StackStore;
use pr_core::output::app_backup::{
    BackupError, MergeReport, Part, PartFailure, PartReport, PrefixChange, apply, apply_cancellable, export,
    export_cancellable, plan,
};
use pr_core::sync::CancelToken;
use pr_core::time::DateTimeUtc;
use pr_test_support::TempRoot;
use serde_json::{Value, json};

const ONE: &str = r"D:\Ảnh cưới\Đà Lạt\1.jpg";
const TWO: &str = r"D:\Ảnh cưới\Đà Lạt\2.jpg";
const FOLDER: &str = r"D:\Ảnh cưới";

fn print(number: u8) -> Fingerprint {
    Fingerprint {
        hash: [number; 32],
        length: u64::from(number),
    }
}

fn recipe(exposure: i32) -> EditRecipe {
    EditRecipe {
        exposure,
        ..EditRecipe::default()
    }
}

fn paths(list: &[&str]) -> Vec<String> {
    list.iter().map(|path| (*path).to_owned()).collect()
}

fn disk() -> Arc<dyn FileSystem> {
    Arc::new(PhysicalFileSystem)
}

fn now() -> DateTimeUtc {
    DateTimeUtc::parse_json("2026-12-28T10:00:00Z").expect("time").0
}

/// One user profile.
struct Profile {
    paths: AppPaths,
}

impl Profile {
    fn new(root: &TempRoot, name: &str) -> Self {
        Self {
            paths: AppPaths::new(&root.path().join(name), None, false),
        }
    }

    fn edits(&self) -> EditStore {
        EditStore::new(disk(), self.paths.edits_file())
    }

    fn collections(&self) -> CollectionStore {
        CollectionStore::new(disk(), self.paths.collections_file())
    }

    fn searches(&self) -> SearchStore {
        SearchStore::new(disk(), self.paths.searches_file())
    }

    fn stacks(&self) -> StackStore {
        StackStore::new(disk(), self.paths.stacks_file())
    }

    fn presets(&self) -> PresetStore {
        PresetStore::new(disk(), self.paths.presets_file())
    }

    fn exports(&self) -> ExportStore {
        ExportStore::new(disk(), self.paths.export_file())
    }

    fn locals(&self) -> LocalStore {
        LocalStore::new(disk(), self.paths.edit_locals_dir())
    }

    fn blobs(&self) -> BlobStore {
        BlobStore::new(disk(), self.paths.edit_blobs_dir())
    }

    /// The contents of the JSON stores, `None` for one that is not there.
    fn files(&self) -> Vec<Option<Vec<u8>>> {
        [
            self.paths.edits_file(),
            self.paths.collections_file(),
            self.paths.searches_file(),
            self.paths.stacks_file(),
            self.paths.presets_file(),
            self.paths.export_file(),
        ]
        .iter()
        .map(|path| fs::read(path).ok())
        .collect()
    }

    /// Everything a backup takes, with a removal picture on the first photo.
    fn fill(&self) -> LocalsKey {
        let locals = removal_locals(&self.blobs());
        let key = self.locals().put_with(&self.blobs(), &locals).expect("locals");
        let edits = self.edits();
        edits
            .save_with(ONE, print(1), &recipe(50), LocalsChange::Set(key))
            .expect("first");
        edits.save(TWO, print(2), &recipe(-20)).expect("second");
        edits.add_version(ONE, print(1), "Warm", &recipe(10)).expect("version");
        self.collections().add("Trip", &paths(&[ONE, TWO])).expect("collection");
        self.stacks().group(&paths(&[ONE, TWO]), true).expect("stack");
        self.searches().save_as(&search(FOLDER), None).expect("search");
        self.presets().save("Soft", preset(30), None).expect("preset");
        self.exports()
            .save_preset("Web", ExportOptions::default(), None)
            .expect("export preset");
        key
    }

    fn backup(&self, root: &TempRoot) -> PathBuf {
        export(&disk(), &self.paths, &root.path().join("chosen"), now())
            .expect("export")
            .folder
    }

    fn merge(&self, folder: &Path, prefix: Option<PrefixChange>) -> MergeReport {
        let plan = plan(&disk(), &self.paths, folder, prefix).expect("plan");
        apply(&disk(), &self.paths, &plan).expect("apply")
    }
}

fn search(folder: &str) -> SavedSearch {
    SavedSearch {
        name: "Keepers".to_owned(),
        scope: Scope::Folders(vec![folder.to_owned()]),
        query: Query {
            match_mode: MatchMode::All,
            rules: vec![Rule::FolderUnder(folder.to_owned())],
        },
        sort: None,
    }
}

fn preset(exposure: i32) -> PresetValues {
    PresetValues {
        perspective: None,
        exposure,
        temperature: 0,
        tint: 0,
        contrast: 0,
        develop: DevelopTone::default(),
    }
}

fn removal_locals(blobs: &BlobStore) -> Locals {
    let patch = Blob {
        kind: BlobKind::Patch,
        shape: BlobShape {
            width: 2,
            height: 2,
            source_width: 200,
            source_height: 100,
        },
        pixels: vec![7; 16],
    };
    let key = blobs.put(&patch).expect("patch");
    let at = |x, y| Point { x, y };
    Locals {
        removals: vec![Arc::new(Removal {
            on: true,
            strokes: vec![Arc::new(Stroke {
                radius: 1_000,
                hardness: 50,
                flow: 100,
                erase: false,
                points: vec![at(10, 20), at(15, 18)],
            })],
            patch: key,
            pixels: Some(Arc::new(patch)),
            area: (at(0, 0), at(100, 200)),
            opacity: 90,
            feather: 5,
            raw: RawRecipe::default(),
            made: RemovalMade::default(),
        })],
        ..Locals::default()
    }
}

fn part(report: &MergeReport, part: Part) -> &PartReport {
    report.parts.iter().find(|found| found.part == part).expect("part")
}

#[test]
fn a_round_trip_into_an_empty_profile_gives_everything_back_and_a_second_merge_changes_nothing() {
    let root = TempRoot::new("backup");
    let (a, b) = (Profile::new(&root, "a"), Profile::new(&root, "b"));
    let key = a.fill();
    let folder = a.backup(&root);
    assert_eq!(
        folder.file_name().and_then(|n| n.to_str()),
        Some("PhotoReview-backup-2026-12-28")
    );

    let planned = plan(&disk(), &b.paths, &folder, None).expect("plan");
    assert!(!b.paths.edits_file().parent().expect("folder").exists());
    assert_eq!((planned.counts.edits, planned.counts.versions), (2, 1));
    assert_eq!((planned.counts.locals, planned.counts.blobs), (1, 1));

    let report = apply(&disk(), &b.paths, &planned).expect("apply");

    assert_eq!(report, planned.merge);
    assert!(report.parts.iter().all(|part| part.failed.is_none()), "{report:?}");
    assert_eq!(report.missing_files, 0);
    assert_eq!(part(&report, Part::Edits).added, 2);
    assert_eq!(part(&report, Part::Edits).versions, 1);
    // The collection and its two members.
    assert_eq!(part(&report, Part::Collections).added, 3);
    assert_eq!(
        b.collections().load().expect("collections"),
        a.collections().load().expect("a")
    );
    assert_eq!(b.stacks().load().expect("stacks"), a.stacks().load().expect("a"));
    assert_eq!(b.searches().load().expect("searches"), a.searches().load().expect("a"));
    assert_eq!(b.presets().load().expect("presets"), a.presets().load().expect("a"));
    assert_eq!(
        b.exports().load().expect("exports").presets,
        a.exports().load().expect("a").presets
    );
    let book = b.edits().load().expect("edits");
    assert_eq!(
        book.entry(ONE).map(|entry| (entry.recipe.exposure, entry.locals)),
        Some((50, Some(key)))
    );
    assert_eq!(book.entry(TWO).map(|entry| entry.recipe.exposure), Some(-20));
    let versions = b.edits().versions(ONE, print(1)).expect("versions");
    assert_eq!(versions.len(), 1);
    let locals = b.locals().get_with(&b.blobs(), key).expect("locals with pictures");
    assert_eq!(locals.removals.len(), 1);

    let before = b.files();
    let again = b.merge(&folder, None);
    assert!(
        again
            .parts
            .iter()
            .all(|part| part.added == 0 && part.versions == 0 && part.conflicts.is_empty())
    );
    assert_eq!(b.files(), before);
}

#[test]
fn a_second_export_takes_a_new_folder() {
    let root = TempRoot::new("backup");
    let a = Profile::new(&root, "a");
    a.fill();
    let first = a.backup(&root);
    let manifest = fs::read(first.join("manifest.json")).expect("manifest");

    let second = a.backup(&root);

    assert_eq!(
        second.file_name().and_then(|n| n.to_str()),
        Some("PhotoReview-backup-2026-12-28 (2)")
    );
    assert_eq!(fs::read(first.join("manifest.json")).expect("manifest"), manifest);
}

#[test]
fn a_conflict_keeps_the_local_item_and_lists_it() {
    let root = TempRoot::new("backup");
    let (a, b) = (Profile::new(&root, "a"), Profile::new(&root, "b"));
    a.fill();
    b.edits().save(ONE, print(1), &recipe(-90)).expect("edit");
    b.presets().save("soft", preset(-5), None).expect("preset");
    b.searches().save_as(&search(r"C:\other"), None).expect("search");
    let folder = a.backup(&root);

    let report = b.merge(&folder, None);

    assert_eq!(part(&report, Part::Edits).conflicts, [ONE]);
    assert_eq!(part(&report, Part::Edits).added, 1);
    assert_eq!(part(&report, Part::EditPresets).conflicts, ["Soft"]);
    assert_eq!(part(&report, Part::Searches).conflicts, ["Keepers"]);
    let book = b.edits().load().expect("edits");
    assert_eq!(book.entry(ONE).map(|entry| entry.recipe.exposure), Some(-90));
    assert_eq!(b.presets().load().expect("presets")[0].values.exposure, -5);
    assert_eq!(
        b.searches().load().expect("searches"),
        [SearchEntry::Ready(search(r"C:\other"))]
    );
}

#[test]
fn a_clashing_version_id_gets_a_new_one_and_an_entry_gone_here_stays_gone() {
    let root = TempRoot::new("backup");
    let (a, b) = (Profile::new(&root, "a"), Profile::new(&root, "b"));
    a.edits().save(ONE, print(1), &recipe(50)).expect("edit");
    a.edits()
        .add_version(ONE, print(1), "From A", &recipe(10))
        .expect("version");
    b.edits().save(ONE, print(1), &recipe(50)).expect("edit");
    // Another picture at the path: the first entry is gone here.
    b.edits().save(ONE, print(2), &recipe(5)).expect("edit");
    b.edits()
        .add_version(ONE, print(1), "From B", &recipe(20))
        .expect("version");
    let folder = a.backup(&root);

    let report = b.merge(&folder, None);

    assert_eq!(part(&report, Part::Edits).added, 0);
    assert_eq!(part(&report, Part::Edits).versions, 1);
    let versions = b.edits().versions(ONE, print(1)).expect("versions");
    let listed: Vec<(u64, &str)> = versions.iter().map(|v| (v.id, v.name.as_str())).collect();
    assert_eq!(listed, [(2, "From B"), (3, "From A")]);
    let text = fs::read(b.paths.edits_file()).expect("edits");
    let file: Value = serde_json::from_slice(&text).expect("json");
    let gone: Vec<(u64, bool)> = file["edits"]
        .as_array()
        .expect("list")
        .iter()
        .map(|entry| (entry["length"].as_u64().expect("length"), entry["gone"] == json!(true)))
        .collect();
    assert_eq!(gone, [(1, true), (2, false)]);
}

#[test]
fn a_prefix_change_moves_vietnamese_paths() {
    let root = TempRoot::new("backup");
    let (a, b) = (Profile::new(&root, "a"), Profile::new(&root, "b"));
    a.fill();
    let folder = a.backup(&root);
    let change = PrefixChange {
        from: FOLDER.to_owned(),
        to: r"E:\Photos".to_owned(),
    };

    let report = b.merge(&folder, Some(change));

    assert!(report.parts.iter().all(|part| part.failed.is_none()), "{report:?}");
    let moved = paths(&[r"E:\Photos\Đà Lạt\1.jpg", r"E:\Photos\Đà Lạt\2.jpg"]);
    assert_eq!(b.collections().load().expect("collections")[0].members, moved);
    assert_eq!(b.stacks().load().expect("stacks")[0].members, moved);
    assert_eq!(
        b.searches().load().expect("searches"),
        [SearchEntry::Ready(search(r"E:\Photos"))]
    );
    let book = b.edits().load().expect("edits");
    assert_eq!(book.entry(&moved[0]).map(|entry| entry.recipe.exposure), Some(50));
    assert!(book.entry(ONE).is_none());
}

#[test]
fn stacks_that_share_one_photo_join_and_those_that_share_two_stacks_are_a_conflict() {
    let root = TempRoot::new("backup");
    let (a, b) = (Profile::new(&root, "a"), Profile::new(&root, "b"));
    let [p, q, r, s, t] = [
        r"C:\p\1.jpg",
        r"C:\p\2.jpg",
        r"C:\p\3.jpg",
        r"C:\p\4.jpg",
        r"C:\p\5.jpg",
    ];
    a.stacks().group(&paths(&[p, q]), true).expect("a");
    let folder = a.backup(&root);
    b.stacks().group(&paths(&[q, r]), false).expect("b");

    let report = b.merge(&folder, None);

    assert_eq!(part(&report, Part::Stacks).added, 1);
    assert_eq!(b.stacks().load().expect("stacks")[0].members, paths(&[q, r, p]));

    b.stacks().group(&paths(&[p, s]), false).expect("b");
    b.stacks().group(&paths(&[q, t]), false).expect("b");
    let before = b.stacks().load().expect("stacks");
    let report = b.merge(&folder, None);
    assert_eq!(part(&report, Part::Stacks).conflicts, [p]);
    assert_eq!(b.stacks().load().expect("stacks"), before);
}

#[test]
fn a_cut_or_newer_backup_is_refused_before_any_change() {
    let root = TempRoot::new("backup");
    let (a, b) = (Profile::new(&root, "a"), Profile::new(&root, "b"));
    a.fill();
    let folder = a.backup(&root);
    let planned = plan(&disk(), &b.paths, &folder, None).expect("plan");
    let manifest = folder.join("manifest.json");
    let good = fs::read(&manifest).expect("manifest");
    let edits = fs::read(folder.join("edits.json")).expect("edits");

    fs::write(folder.join("edits.json"), &edits[..edits.len() / 2]).expect("cut");
    let damaged = apply(&disk(), &b.paths, &planned);
    assert!(
        matches!(&damaged, Err(BackupError::Damaged(name)) if name == "edits.json"),
        "{damaged:?}"
    );
    fs::write(folder.join("edits.json"), &edits).expect("restore");

    let mut newer: Value = serde_json::from_slice(&good).expect("json");
    newer["format"] = json!(2);
    fs::write(&manifest, newer.to_string()).expect("newer");
    assert!(matches!(apply(&disk(), &b.paths, &planned), Err(BackupError::Newer)));

    fs::remove_file(&manifest).expect("no manifest");
    assert!(matches!(
        apply(&disk(), &b.paths, &planned),
        Err(BackupError::NotABackup)
    ));

    assert!(!b.paths.edits_file().parent().expect("folder").exists());
}

#[test]
fn a_store_that_would_pass_16_mib_stays_as_it_is_and_the_others_are_merged() {
    let root = TempRoot::new("backup");
    let (a, b) = (Profile::new(&root, "a"), Profile::new(&root, "b"));
    a.fill();
    let folder = a.backup(&root);
    let file = b.paths.edits_file();
    fs::create_dir_all(file.parent().expect("folder")).expect("folder");
    let pad = "x".repeat(16 * 1024 * 1024 - 100);
    let full = format!(r#"{{"version":1,"edits":[],"pad":"{pad}"}}"#);
    fs::write(&file, &full).expect("full");

    let report = b.merge(&folder, None);

    assert_eq!(part(&report, Part::Edits).failed, Some(PartFailure::TooLarge));
    assert_eq!(part(&report, Part::Edits).added, 0);
    assert!(fs::read_to_string(&file).expect("edits") == full);
    assert!(!b.paths.edit_blobs_dir().exists());
    assert_eq!(part(&report, Part::Collections).failed, None);
    assert_eq!(b.collections().load().expect("collections").len(), 1);
}

/// The real disk, where the files of local adjustments and pictures vanish when `edits.json` is read a second time:
/// after the copy, under the lock of the change, as a removal of unused files between the two would leave them.
struct Sweeping {
    edits: PathBuf,
    doomed: Vec<PathBuf>,
    reads: AtomicUsize,
    /// A file whose reads are counted.
    watched: PathBuf,
    watched_reads: AtomicUsize,
    /// Cancelled at the first write.
    cancel_on_write: Option<CancelToken>,
    /// A file whose reads fail, and one whose write fails.
    broken: PathBuf,
    /// Someone else's file: put there as the folder that holds it is made. `<folder>/<name>` of a backup.
    planted: PathBuf,
}

impl FileSystem for Sweeping {
    fn file_exists(&self, path: &Path) -> bool {
        PhysicalFileSystem.file_exists(path)
    }
    fn directory_exists(&self, path: &Path) -> bool {
        PhysicalFileSystem.directory_exists(path)
    }
    fn get_file_stat(&self, path: &Path) -> Option<FileStat> {
        PhysicalFileSystem.get_file_stat(path)
    }
    fn move_file(&self, source: &Path, destination: &Path) -> io::Result<()> {
        PhysicalFileSystem.move_file(source, destination)
    }
    fn copy_file(&self, source: &Path, destination: &Path) -> io::Result<()> {
        PhysicalFileSystem.copy_file(source, destination)
    }
    fn delete(&self, path: &Path) -> io::Result<()> {
        PhysicalFileSystem.delete(path)
    }
    fn open_read_shared(&self, path: &Path, buffer_size: usize) -> io::Result<Box<dyn ReadSeek>> {
        if path == self.broken {
            return Err(io::Error::other("broken"));
        }
        if path == self.watched {
            self.watched_reads.fetch_add(1, Ordering::SeqCst);
        }
        if path == self.edits && self.reads.fetch_add(1, Ordering::SeqCst) == 1 {
            for doomed in &self.doomed {
                fs::remove_file(doomed)?;
            }
        }
        PhysicalFileSystem.open_read_shared(path, buffer_size)
    }
    fn open_append(&self, path: &Path, durable: bool) -> io::Result<Box<dyn AppendStream>> {
        PhysicalFileSystem.open_append(path, durable)
    }
    fn write_all_text_atomic(&self, path: &Path, text: &str, durable: bool) -> io::Result<()> {
        if let Some(cancel) = &self.cancel_on_write {
            cancel.cancel();
        }
        if self.broken.file_name() == path.file_name() {
            return Err(io::Error::from(io::ErrorKind::StorageFull));
        }
        PhysicalFileSystem.write_all_text_atomic(path, text, durable)
    }
    fn read_all_text(&self, path: &Path) -> io::Result<String> {
        PhysicalFileSystem.read_all_text(path)
    }
    fn enumerate_files(&self, directory: &Path, pattern: &str) -> io::Result<Vec<PathBuf>> {
        PhysicalFileSystem.enumerate_files(directory, pattern)
    }
    fn enumerate_directories(&self, directory: &Path) -> io::Result<Vec<PathBuf>> {
        PhysicalFileSystem.enumerate_directories(directory)
    }
    fn create_directory(&self, path: &Path) -> io::Result<()> {
        PhysicalFileSystem.create_directory(path)?;
        if let (Some(folder), Some(name)) = (self.planted.parent(), self.planted.file_name())
            && !folder.as_os_str().is_empty()
            && path.ends_with(folder)
        {
            fs::write(path.join(name), b"theirs")?;
        }
        Ok(())
    }
}

#[test]
fn files_swept_between_their_copy_and_the_write_of_the_edits_are_put_back() {
    let root = TempRoot::new("backup");
    let (a, b) = (Profile::new(&root, "a"), Profile::new(&root, "b"));
    let key = a.fill();
    let folder = a.backup(&root);
    let patch = a.locals().get_with(&a.blobs(), key).expect("locals").removals[0].patch;
    let sweeping = Arc::new(Sweeping {
        edits: b.paths.edits_file(),
        doomed: vec![b.locals().path(key), b.blobs().path(patch)],
        reads: AtomicUsize::new(0),
        watched: PathBuf::new(),
        watched_reads: AtomicUsize::new(0),
        cancel_on_write: None,
        broken: PathBuf::new(),
        planted: PathBuf::new(),
    });
    let file_system: Arc<dyn FileSystem> = sweeping.clone();
    // With a file here, the dry run reads it once and the change a second time.
    b.edits().save(r"C:\p\other.jpg", print(9), &recipe(1)).expect("edit");

    let planned = plan(&disk(), &b.paths, &folder, None).expect("plan");
    let report = apply(&file_system, &b.paths, &planned).expect("apply");

    assert_eq!(part(&report, Part::Edits).failed, None);
    assert!(sweeping.reads.load(Ordering::SeqCst) >= 2);
    let locals = b.locals().get_with(&b.blobs(), key).expect("put back");
    assert_eq!(locals.removals.len(), 1);
}

#[test]
fn the_backup_is_not_read_again_under_the_lock_for_files_that_are_there() {
    let root = TempRoot::new("backup");
    let (a, b) = (Profile::new(&root, "a"), Profile::new(&root, "b"));
    let key = a.fill();
    let folder = a.backup(&root);
    let counting = Arc::new(Sweeping {
        edits: b.paths.edits_file(),
        doomed: Vec::new(),
        reads: AtomicUsize::new(0),
        watched: folder.join("edit-locals").join(format!("{}.json", key.to_hex())),
        watched_reads: AtomicUsize::new(0),
        cancel_on_write: None,
        broken: PathBuf::new(),
        planted: PathBuf::new(),
    });
    let file_system: Arc<dyn FileSystem> = counting.clone();
    let planned = plan(&disk(), &b.paths, &folder, None).expect("plan");

    apply(&file_system, &b.paths, &planned).expect("apply");

    // Once to check the backup and once for the copy.
    assert_eq!(counting.watched_reads.load(Ordering::SeqCst), 2);
}

#[test]
fn a_picture_that_only_gone_entries_know_keeps_its_edit() {
    let root = TempRoot::new("backup");
    let (a, b) = (Profile::new(&root, "a"), Profile::new(&root, "b"));
    b.edits().save(ONE, print(1), &recipe(50)).expect("edit");
    // Another picture at the path: the first entry is gone here.
    b.edits().save(ONE, print(2), &recipe(5)).expect("edit");
    a.edits().save(TWO, print(1), &recipe(10)).expect("edit");
    let folder = a.backup(&root);

    let report = b.merge(&folder, None);

    assert_eq!(part(&report, Part::Edits).added, 0);
    assert_eq!(part(&report, Part::Edits).conflicts, [TWO]);
}

#[test]
fn local_versions_stay_the_ones_a_moved_photo_takes_along() {
    let root = TempRoot::new("backup");
    let (a, b) = (Profile::new(&root, "a"), Profile::new(&root, "b"));
    b.edits()
        .add_version(ONE, print(1), "Local", &recipe(20))
        .expect("version");
    a.edits()
        .add_version(TWO, print(1), "Backup", &recipe(10))
        .expect("version");
    let folder = a.backup(&root);
    assert_eq!(part(&b.merge(&folder, None), Part::Edits).versions, 1);

    let versions = b.edits().versions(r"D:\elsewhere\1.jpg", print(1)).expect("versions");

    let names: Vec<&str> = versions.iter().map(|version| version.name.as_str()).collect();
    assert_eq!(names, ["Local"]);
}

#[test]
fn a_copy_takes_the_local_versions_before_those_of_a_backup_at_a_missing_path() {
    let root = TempRoot::new("backup");
    let (a, b) = (Profile::new(&root, "a"), Profile::new(&root, "b"));
    let here = root.path().join("here.jpg");
    fs::write(&here, b"picture").expect("file");
    let here = here.to_str().expect("path");
    b.edits()
        .add_version(here, print(1), "Local", &recipe(20))
        .expect("version");
    a.edits()
        .add_version(TWO, print(1), "Backup", &recipe(10))
        .expect("version");
    let folder = a.backup(&root);
    assert_eq!(part(&b.merge(&folder, None), Part::Edits).versions, 1);
    let merged = b.files();
    assert_eq!(part(&b.merge(&folder, None), Part::Edits).versions, 0);
    assert_eq!(b.files(), merged);

    let copy = root.path().join("copy.jpg");
    let versions = b
        .edits()
        .versions(copy.to_str().expect("path"), print(1))
        .expect("versions");

    let names: Vec<&str> = versions.iter().map(|version| version.name.as_str()).collect();
    assert_eq!(names, ["Local"]);
}

#[test]
fn lost_and_damaged_files_of_edits_that_are_here_are_restored() {
    let root = TempRoot::new("backup");
    let (a, b) = (Profile::new(&root, "a"), Profile::new(&root, "b"));
    let key = a.fill();
    let folder = a.backup(&root);
    b.merge(&folder, None);
    let patch = a.locals().get_with(&a.blobs(), key).expect("locals").removals[0].patch;
    fs::remove_file(b.locals().path(key)).expect("lost");
    fs::write(b.blobs().path(patch), b"cut").expect("damaged");
    let before = b.files();

    let report = b.merge(&folder, None);

    assert_eq!(part(&report, Part::Edits).added, 0);
    assert_eq!(b.files(), before);
    let locals = b.locals().get_with(&b.blobs(), key).expect("restored");
    assert_eq!(locals.removals.len(), 1);
}

#[test]
fn a_picture_named_only_by_local_adjustments_is_counted_as_missing() {
    let root = TempRoot::new("backup");
    let (a, b) = (Profile::new(&root, "a"), Profile::new(&root, "b"));
    let key = a.fill();
    let patch = a.locals().get_with(&a.blobs(), key).expect("locals").removals[0].patch;
    fs::remove_file(a.blobs().path(patch)).expect("lost");
    let folder = a.backup(&root);

    let report = b.merge(&folder, None);

    assert_eq!(report.missing_files, 1);
}

#[test]
fn a_store_the_import_would_refuse_is_left_out_of_the_export() {
    let root = TempRoot::new("backup");
    let (a, b) = (Profile::new(&root, "a"), Profile::new(&root, "b"));
    a.fill();
    fs::write(
        a.paths.collections_file(),
        r#"{"version":1,"collections":[{"name":"Trip"}]}"#,
    )
    .expect("damaged");

    let exported = export(&disk(), &a.paths, &root.path().join("chosen"), now()).expect("export");

    assert_eq!(exported.unreadable, [Part::Collections]);
    assert!(!exported.folder.join("collections.json").exists());
    let report = b.merge(&exported.folder, None);
    assert_eq!(part(&report, Part::Edits).added, 2);
}

#[test]
fn versions_past_12_mib_are_restored_to_an_empty_profile_and_listed_beside_local_edits() {
    let root = TempRoot::new("backup");
    let [a, empty, used] = ["a", "empty", "used"].map(|name| Profile::new(&root, name));
    a.fill();
    let mut file: Value = serde_json::from_slice(&fs::read(a.paths.edits_file()).expect("edits")).expect("json");
    file["edits"][0]["pad"] = json!("x".repeat(13 * 1024 * 1024));
    fs::write(a.paths.edits_file(), file.to_string()).expect("large");
    let folder = a.backup(&root);

    let report = empty.merge(&folder, None);

    assert_eq!(part(&report, Part::Edits).failed, None);
    assert_eq!(
        (part(&report, Part::Edits).added, part(&report, Part::Edits).versions),
        (2, 1)
    );

    used.edits()
        .save(r"C:\p\other.jpg", print(9), &recipe(1))
        .expect("edit");

    let report = used.merge(&folder, None);

    let edits = part(&report, Part::Edits);
    assert_eq!(edits.failed, None);
    assert_eq!((edits.added, edits.versions), (2, 0));
    assert_eq!(edits.skipped, [ONE]);
}

#[test]
fn a_cancelled_export_leaves_no_folder_of_its_own() {
    let root = TempRoot::new("backup");
    let a = Profile::new(&root, "a");
    a.fill();
    let chosen = root.path().join("chosen");
    fs::create_dir_all(&chosen).expect("chosen");
    fs::write(chosen.join("theirs.txt"), b"kept").expect("theirs");
    let cancel = CancelToken::new();
    let cancelling: Arc<dyn FileSystem> = Arc::new(Sweeping {
        edits: PathBuf::new(),
        doomed: Vec::new(),
        reads: AtomicUsize::new(0),
        watched: PathBuf::new(),
        watched_reads: AtomicUsize::new(0),
        cancel_on_write: Some(cancel.clone()),
        broken: PathBuf::new(),
        planted: PathBuf::new(),
    });

    let result = export_cancellable(&cancelling, &a.paths, &chosen, now(), &cancel);

    assert!(matches!(result, Err(BackupError::Canceled)), "{result:?}");
    let left: Vec<_> = fs::read_dir(&chosen)
        .expect("chosen")
        .map(|entry| entry.expect("entry").file_name())
        .collect();
    assert_eq!(left, ["theirs.txt"]);
}

#[test]
fn an_export_never_changes_or_removes_a_file_it_did_not_make() {
    let root = TempRoot::new("backup");
    let a = Profile::new(&root, "a");
    let key = a.fill();
    let patch = a.locals().get_with(&a.blobs(), key).expect("locals").removals[0].patch;

    for (folder, name) in [
        ("edit-blobs", format!("{}.blob", patch.to_hex())),
        ("edit-locals", format!("{}.json", key.to_hex())),
    ] {
        let chosen = root.path().join(format!("to-{folder}"));
        let planted: Arc<dyn FileSystem> = Arc::new(Sweeping {
            edits: PathBuf::new(),
            doomed: Vec::new(),
            reads: AtomicUsize::new(0),
            watched: PathBuf::new(),
            watched_reads: AtomicUsize::new(0),
            cancel_on_write: None,
            broken: PathBuf::new(),
            planted: Path::new(folder).join(&name),
        });

        let result = export(&planted, &a.paths, &chosen, now());

        assert!(
            matches!(&result, Err(BackupError::Io(error)) if error.kind() == io::ErrorKind::AlreadyExists),
            "{folder}: {result:?}"
        );
        let backup = fs::read_dir(&chosen)
            .expect("chosen")
            .next()
            .expect("kept")
            .expect("entry");
        let theirs = fs::read(backup.path().join(folder).join(&name)).expect("theirs");
        assert_eq!(theirs, b"theirs", "{folder}");
    }
}

#[test]
fn an_export_that_fails_leaves_no_folder_of_its_own() {
    let root = TempRoot::new("backup");
    let a = Profile::new(&root, "a");
    let key = a.fill();
    let patch = a.locals().get_with(&a.blobs(), key).expect("locals").removals[0].patch;
    let chosen = root.path().join("chosen");
    fs::create_dir_all(&chosen).expect("chosen");
    fs::write(chosen.join("theirs.txt"), b"kept").expect("theirs");

    // The copy of a picture, after its new file was made; then the last write of all.
    for broken in [a.blobs().path(patch), PathBuf::from("manifest.json")] {
        let failing: Arc<dyn FileSystem> = Arc::new(Sweeping {
            edits: PathBuf::new(),
            doomed: Vec::new(),
            reads: AtomicUsize::new(0),
            watched: PathBuf::new(),
            watched_reads: AtomicUsize::new(0),
            cancel_on_write: None,
            broken: broken.clone(),
            planted: PathBuf::new(),
        });

        let result = export(&failing, &a.paths, &chosen, now());

        assert!(matches!(result, Err(BackupError::Io(_))), "{broken:?}: {result:?}");
        let left: Vec<_> = fs::read_dir(&chosen)
            .expect("chosen")
            .map(|entry| entry.expect("entry").file_name())
            .collect();
        assert_eq!(left, ["theirs.txt"], "{broken:?}");
    }
}

#[test]
fn a_cancelled_merge_writes_no_store() {
    let root = TempRoot::new("backup");
    let (a, b) = (Profile::new(&root, "a"), Profile::new(&root, "b"));
    a.fill();
    let folder = a.backup(&root);
    let planned = plan(&disk(), &b.paths, &folder, None).expect("plan");
    let cancel = CancelToken::new();
    cancel.cancel();

    let report = apply_cancellable(&disk(), &b.paths, &planned, &cancel).expect("apply");

    assert!(report.parts.is_empty());
    assert!(b.files().iter().all(Option::is_none));
}

#[test]
fn a_camera_profile_goes_with_its_edit() {
    let root = TempRoot::new("backup");
    let (a, b) = (Profile::new(&root, "a"), Profile::new(&root, "b"));
    let key = a.blobs().put_profile(b"profile bytes").expect("profile");
    let mut edit = recipe(10);
    edit.raw = RawRecipe {
        source: 1,
        camera_profile: Some(key),
        ..RawRecipe::default()
    };
    a.edits().save(ONE, print(1), &edit).expect("save");
    let folder = a.backup(&root);

    let report = b.merge(&folder, None);

    assert_eq!(report.missing_files, 0);
    assert_eq!(b.blobs().get_profile(key).expect("profile"), b"profile bytes");

    // Gone before the next backup: it is counted as not copied.
    fs::remove_file(a.blobs().path(key)).expect("remove");
    let again = export(&disk(), &a.paths, &root.path().join("chosen"), now()).expect("export");
    assert_eq!(again.missing_files, 1);
}
