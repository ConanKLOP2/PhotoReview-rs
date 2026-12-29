//! The index follows what the app does to the photos: moves, renames, their undo and written values. Rust-only, no C#
//! counterpart. Only the index files under a `TempRoot` are touched; the photo folders are paths and nothing more.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use pr_core::abstractions::FileStat;
use pr_core::file_actions::rename::PathKeyMap;
use pr_core::io::physical::PhysicalFileSystem;
use pr_core::library::index::{
    LibraryFollow, LibraryStore, MAX_DEPTH, PhotoRecord, PhotoStamps, SettingsMarks, Shard, Staleness,
};
use pr_core::library::meta::{FlagValue, SearchTexts, Stars, Texts, XmpMeta};
use pr_core::metadata::{Flag, KeywordEdit, Label, Rating, TextEdit, TextField, XmpChange};
use pr_core::time::DateTimeUtc;
use pr_test_support::{FakeFileSystem, RecordingLog, TempRoot};

const FIVE: [&str; 5] = ["0.jpg", "1.jpg", "2.jpg", "3.jpg", "4.jpg"];

struct Fixture {
    temp: TempRoot,
    store: Arc<LibraryStore>,
}

impl Fixture {
    /// The root `photos` with `a` (five photos) and `b` (one) scanned.
    fn new(label: &str) -> Self {
        let temp = TempRoot::new(label);
        let store = Arc::new(LibraryStore::new(
            Arc::new(PhysicalFileSystem),
            Arc::new(RecordingLog::new()),
            temp.join("library.json"),
            temp.join("library-index"),
        ));
        let fixture = Self { temp, store };
        fixture.store.add_root(&fixture.folder("photos")).expect("root");
        fixture.index("photos/a", &FIVE);
        fixture.index("photos/b", &["z.jpg"]);
        fixture
    }

    fn folder(&self, relative: &str) -> String {
        let mut path: PathBuf = self.temp.path().to_path_buf();
        path.extend(relative.split('/'));
        path.to_string_lossy().into_owned()
    }

    fn path(&self, relative: &str, name: &str) -> String {
        Path::new(&self.folder(relative))
            .join(name)
            .to_string_lossy()
            .into_owned()
    }

    fn index(&self, relative: &str, names: &[&str]) {
        let photos = names
            .iter()
            .map(|name| {
                let mut record = PhotoRecord::unread((*name).to_owned(), None);
                record.set_read(None, &XmpMeta::default());
                record
            })
            .collect();
        let shard = Shard {
            folder: self.folder(relative),
            marks: SettingsMarks::default(),
            stale: Staleness::default(),
            changes: 0,
            photos,
        };
        self.store.write_shard(&shard).expect("shard");
    }

    fn shard(&self, relative: &str) -> Option<Shard> {
        self.store.read_shard(&self.folder(relative)).expect("read")
    }

    fn names(&self, relative: &str) -> Vec<String> {
        let shard = self.shard(relative).expect("indexed");
        shard.photos.iter().map(|record| record.name().to_owned()).collect()
    }

    fn counts(&self) -> (usize, usize) {
        (self.names("photos/a").len(), self.names("photos/b").len())
    }

    fn stale(&self, relative: &str) -> Staleness {
        self.shard(relative).expect("indexed").stale
    }

    fn values(&self, relative: &str, name: &str) -> XmpMeta {
        let shard = self.shard(relative).expect("indexed");
        let record = shard
            .photos
            .iter()
            .find(|record| record.name() == name)
            .expect("record");
        record.meta().xmp.ready().expect("read").clone()
    }

    /// The photos `names` went from `from` to `to`.
    fn moves(&self, names: &[&str], from: &str, to: &str) -> PathKeyMap {
        names
            .iter()
            .map(|name| (self.path(from, name), self.path(to, name)))
            .collect()
    }

    fn follow(&self) -> LibraryFollow {
        LibraryFollow::new(Arc::clone(&self.store))
    }
}

fn pending(count: u32) -> Staleness {
    Staleness {
        pending: count,
        reread: false,
    }
}

fn stars(value: u8) -> XmpChange {
    XmpChange::Rating(Rating::new(value).expect("stars"))
}

#[test]
fn three_of_five_moved_and_undone_move_their_records() {
    let fixture = Fixture::new("follow-move");
    let follow = fixture.follow();
    follow.changed(&fixture.path("photos/a", "1.jpg"), &stars(4), true);
    follow.moved(&fixture.moves(&FIVE[..3], "photos/a", "photos/b"));
    follow.mark();
    follow.mark();
    assert_eq!(fixture.counts(), (5, 1), "nothing moves before the flush");
    assert_eq!(fixture.stale("photos/a"), pending(1), "counted once");
    assert_eq!(fixture.stale("photos/b"), pending(1));

    follow.flush();
    assert_eq!(fixture.counts(), (2, 4));
    assert_eq!(fixture.names("photos/b"), ["0.jpg", "1.jpg", "2.jpg", "z.jpg"]);
    assert_eq!(fixture.values("photos/b", "1.jpg").rating.value(), 4);
    assert_eq!(fixture.stale("photos/a"), Staleness::default());
    assert_eq!(fixture.stale("photos/b"), Staleness::default());
    assert!(!follow.is_outstanding());

    follow.moved(&fixture.moves(&FIVE[..3], "photos/b", "photos/a"));
    follow.mark();
    follow.flush();
    assert_eq!(fixture.counts(), (5, 1));
    assert_eq!(fixture.values("photos/a", "1.jpg").rating.value(), 4);
    assert_eq!(fixture.stale("photos/a"), Staleness::default());
}

#[test]
fn an_end_before_the_write_leaves_the_folders_marked() {
    let fixture = Fixture::new("follow-crash");
    let follow = fixture.follow();
    follow.moved(&fixture.moves(&FIVE[..3], "photos/a", "photos/b"));
    follow.mark();
    drop(follow);
    assert_eq!(fixture.counts(), (5, 1));
    assert!(fixture.shard("photos/a").expect("indexed").needs_update());
    assert!(fixture.shard("photos/b").expect("indexed").needs_update());
}

#[test]
fn an_undo_before_the_write_leaves_the_records_where_they_are() {
    let fixture = Fixture::new("follow-compose");
    let follow = fixture.follow();
    follow.moved(&fixture.moves(&FIVE[..3], "photos/a", "photos/b"));
    follow.mark();
    follow.moved(&fixture.moves(&FIVE[..3], "photos/b", "photos/a"));
    follow.mark();
    assert!(follow.is_outstanding(), "the marks are still to be taken back");
    follow.flush();
    assert_eq!(fixture.counts(), (5, 1));
    assert_eq!(fixture.stale("photos/a"), Staleness::default());
    assert_eq!(fixture.stale("photos/b"), Staleness::default());
}

#[test]
fn a_record_that_leaves_every_root_is_dropped_and_its_return_asks_for_a_read() {
    let fixture = Fixture::new("follow-outside");
    let follow = fixture.follow();
    follow.moved(&fixture.moves(&FIVE[..1], "photos/a", "elsewhere"));
    follow.mark();
    follow.flush();
    assert_eq!(fixture.names("photos/a"), ["1.jpg", "2.jpg", "3.jpg", "4.jpg"]);
    assert_eq!(fixture.shard("elsewhere"), None);
    assert_eq!(fixture.stale("photos/a"), Staleness::default());

    follow.moved(&fixture.moves(&FIVE[..1], "elsewhere", "photos/a"));
    follow.mark();
    follow.flush();
    assert_eq!(fixture.names("photos/a").len(), 4);
    assert_eq!(
        fixture.stale("photos/a"),
        Staleness {
            pending: 0,
            reread: true,
        }
    );
}

#[test]
fn a_new_folder_under_a_root_gets_an_index_and_an_output_folder_none() {
    let fixture = Fixture::new("follow-new-folder");
    let follow = fixture.follow();
    follow.moved(&fixture.moves(&FIVE[..1], "photos/a", "photos/a/Selected"));
    follow.moved(&fixture.moves(&FIVE[1..2], "photos/a", "photos/a/Export"));
    follow.mark();
    follow.flush();
    assert_eq!(fixture.names("photos/a"), ["2.jpg", "3.jpg", "4.jpg"]);
    assert_eq!(fixture.names("photos/a/Selected"), ["0.jpg"]);
    assert!(fixture.stale("photos/a/Selected").reread);
    assert_eq!(fixture.shard("photos/a/Export"), None);
}

#[test]
fn two_names_swapped_keep_their_values() {
    let fixture = Fixture::new("follow-swap");
    let follow = fixture.follow();
    follow.changed(&fixture.path("photos/a", "0.jpg"), &stars(5), false);
    let swap: PathKeyMap = [("0.jpg", "1.jpg"), ("1.jpg", "0.jpg")]
        .into_iter()
        .map(|(from, to)| (fixture.path("photos/a", from), fixture.path("photos/a", to)))
        .collect();
    follow.moved(&swap);
    follow.mark();
    follow.flush();
    assert_eq!(fixture.values("photos/a", "0.jpg").rating.value(), 0);
    assert_eq!(fixture.values("photos/a", "1.jpg").rating.value(), 5);
}

#[test]
fn written_values_are_laid_over_every_file_that_shows_them() {
    let fixture = Fixture::new("follow-values");
    fixture.index("photos/pair", &["p.cr2", "p.jpg", "q.jpg"]);
    let follow = fixture.follow();
    let photo = fixture.path("photos/pair", "p.cr2");
    follow.changed(&photo, &stars(3), true);
    follow.changed(&photo, &XmpChange::Flag(Flag::Picked), true);
    follow.changed(&photo, &XmpChange::Label(Some(Label::Custom("Keep".to_owned()))), true);
    follow.changed(
        &photo,
        &XmpChange::Keywords(KeywordEdit::adding(vec!["Sea".to_owned()])),
        true,
    );
    follow.changed(&fixture.path("photos/pair", "q.jpg"), &stars(1), false);
    follow.mark();
    follow.flush();

    for name in ["p.cr2", "p.jpg"] {
        let values = fixture.values("photos/pair", name);
        assert_eq!(values.rating.value(), 3, "{name}");
        assert_eq!(values.flag, FlagValue::Pick, "{name}");
        assert_eq!(values.label.as_deref(), Some("Keep"), "{name}");
        assert_eq!(values.keywords.to_vec(), ["Sea"], "{name}");
    }
    assert_eq!(fixture.values("photos/pair", "q.jpg").rating.value(), 1);
    assert_eq!(fixture.stale("photos/pair"), Staleness::default());
}

#[test]
fn without_a_root_nothing_is_kept() {
    let temp = TempRoot::new("follow-empty");
    let store = Arc::new(LibraryStore::new(
        Arc::new(PhysicalFileSystem),
        Arc::new(RecordingLog::new()),
        temp.join("library.json"),
        temp.join("library-index"),
    ));
    let follow = LibraryFollow::new(store);
    let moves: PathKeyMap = [(
        temp.join("a.jpg").to_string_lossy().into_owned(),
        temp.join("b.jpg").to_string_lossy().into_owned(),
    )]
    .into_iter()
    .collect();
    follow.moved(&moves);
    follow.mark();
    assert!(!follow.is_outstanding());

    // The folder is known to be outside from here on: a close has nothing to wait for.
    let photo = temp.join("b.jpg").to_string_lossy().into_owned();
    follow.changed(&photo, &stars(3), true);
    follow.doubted(&photo);
    follow.recycled(&[temp.join("b.cr3").to_string_lossy().into_owned()]);
    follow.moved(&moves);
    assert!(!follow.is_outstanding());
    assert!(!follow.claim_mark());

    follow.forget_outside();
    follow.changed(&photo, &stars(3), true);
    assert!(follow.claim_mark(), "the roots are asked again");
    follow.mark();
    assert!(!follow.is_outstanding());
    assert!(!temp.join("library-index").exists());
}

/// Records as a scan makes them of a folder in which the `.xmp` of five stars is shown by `names`.
fn index_sharing(fixture: &Fixture, relative: &str, names: &[&str]) {
    let stat = FileStat {
        length: 1,
        last_write_utc: DateTimeUtc::MAX,
    };
    let stamps = PhotoStamps {
        file: stat,
        sidecar: Some(stat),
    };
    let xmp = XmpMeta {
        rating: Stars::from_value(5),
        ..XmpMeta::default()
    };
    let photos = names
        .iter()
        .map(|name| {
            let mut record = PhotoRecord::unread((*name).to_owned(), Some(stamps));
            record.set_read(None, &xmp);
            record
        })
        .collect();
    let shard = Shard {
        folder: fixture.folder(relative),
        marks: SettingsMarks::default(),
        stale: Staleness::default(),
        changes: 0,
        photos,
    };
    fixture.store.write_shard(&shard).expect("shard");
}

fn unread(fixture: &Fixture, relative: &str) -> Vec<(String, bool)> {
    let shard = fixture.shard(relative).expect("indexed");
    shard
        .photos
        .iter()
        .map(|record| (record.name().to_owned(), record.is_unread()))
        .collect()
}

fn named(name: &str, unread: bool) -> (String, bool) {
    (name.to_owned(), unread)
}

#[test]
fn an_image_that_loses_the_sidecar_of_a_raw_is_read_again() {
    for recycled in [false, true] {
        let fixture = Fixture::new("follow-raw-leaves");
        index_sharing(&fixture, "photos/pair", &["a.cr3", "a.jpg"]);
        let follow = fixture.follow();
        if recycled {
            follow.recycled(&[fixture.path("photos/pair", "a.cr3")]);
        } else {
            follow.moved(&fixture.moves(&["a.cr3"], "photos/pair", "photos/b"));
        }
        follow.mark();
        follow.flush();
        let shard = fixture.shard("photos/pair").expect("indexed");
        assert!(shard.stale.reread, "recycled: {recycled}");
        let jpeg = shard.photos.iter().find(|record| record.name() == "a.jpg");
        assert!(jpeg.expect("jpeg").is_unread(), "recycled: {recycled}");
        if !recycled {
            assert_eq!(fixture.values("photos/b", "a.cr3").rating.value(), 5);
        }
    }
}

#[test]
fn a_jpeg_that_leaves_its_raw_behind_arrives_unread() {
    let fixture = Fixture::new("follow-jpeg-leaves");
    index_sharing(&fixture, "photos/pair", &["a.cr3", "a.jpg"]);
    let follow = fixture.follow();
    follow.moved(&fixture.moves(&["a.jpg"], "photos/pair", "photos/b"));
    follow.flush();
    assert_eq!(unread(&fixture, "photos/pair"), [named("a.cr3", false)]);
    assert_eq!(
        unread(&fixture, "photos/b"),
        [named("a.jpg", true), named("z.jpg", false)]
    );
    assert!(fixture.stale("photos/b").reread);
}

#[test]
fn a_pair_that_moves_together_keeps_its_values() {
    let fixture = Fixture::new("follow-pair");
    index_sharing(&fixture, "photos/pair", &["a.cr3", "a.jpg"]);
    let follow = fixture.follow();
    follow.moved(&fixture.moves(&["a.cr3", "a.jpg"], "photos/pair", "photos/b"));
    follow.flush();
    for name in ["a.cr3", "a.jpg"] {
        assert_eq!(fixture.values("photos/b", name).rating.value(), 5, "{name}");
    }
    assert!(!fixture.stale("photos/b").reread);
}

#[test]
fn a_photo_that_takes_the_name_of_a_recycled_one_does_not_get_its_values() {
    let fixture = Fixture::new("follow-reused-name");
    let follow = fixture.follow();
    // 0.jpg is rated and recycled, which notes nothing; 1.jpg takes its name.
    follow.changed(&fixture.path("photos/a", "0.jpg"), &stars(5), true);
    let rename: PathKeyMap = [(fixture.path("photos/a", "1.jpg"), fixture.path("photos/a", "0.jpg"))]
        .into_iter()
        .collect();
    follow.moved(&rename);
    follow.flush();
    assert_eq!(fixture.values("photos/a", "0.jpg").rating.value(), 0);
}

#[test]
fn writes_through_two_paths_of_one_sidecar_keep_their_order() {
    let fixture = Fixture::new("follow-order");
    fixture.index("photos/pair", &["p.cr2", "p.jpg"]);
    let follow = fixture.follow();
    let (raw, jpeg) = (
        fixture.path("photos/pair", "p.cr2"),
        fixture.path("photos/pair", "p.jpg"),
    );
    for round in 0..4 {
        follow.changed(&raw, &stars(3), true);
        follow.changed(&jpeg, &stars(5), true);
        follow.flush();
        for name in ["p.cr2", "p.jpg"] {
            assert_eq!(fixture.values("photos/pair", name).rating.value(), 5, "{name} {round}");
        }
    }
}

#[test]
fn a_photo_of_unknown_values_that_takes_a_held_name_is_read_again() {
    let fixture = Fixture::new("follow-unknown-arrival");
    let follow = fixture.follow();
    // z.jpg of `b` was recycled and its record stayed; another z.jpg comes from outside every root.
    follow.moved(&fixture.moves(&["z.jpg"], "elsewhere", "photos/b"));
    follow.flush();
    let shard = fixture.shard("photos/b").expect("indexed");
    assert!(shard.photos.iter().all(PhotoRecord::is_unread));
    assert!(shard.stale.reread);
}

#[test]
fn a_doubted_write_makes_every_file_of_the_base_name_unread() {
    let fixture = Fixture::new("follow-doubted");
    fixture.index("photos/pair", &["p.cr2", "p.jpg", "q.jpg"]);
    let follow = fixture.follow();
    follow.doubted(&fixture.path("photos/pair", "p.cr2"));
    follow.flush();
    let shard = fixture.shard("photos/pair").expect("indexed");
    let unread: Vec<bool> = shard.photos.iter().map(PhotoRecord::is_unread).collect();
    assert_eq!(unread, [true, true, false]);
}

#[test]
fn a_mark_is_claimed_once_and_not_for_a_folder_outside_the_roots() {
    let fixture = Fixture::new("follow-claim");
    let follow = fixture.follow();
    assert!(!follow.claim_mark(), "nothing noted");
    follow.moved(&fixture.moves(&FIVE[..1], "photos/a", "elsewhere"));
    assert!(follow.claim_mark());
    assert!(!follow.claim_mark(), "one mark is on its way");
    follow.mark();
    assert!(!follow.claim_mark(), "both folders are dealt with");
    follow.moved(&fixture.moves(&FIVE[1..2], "photos/a", "elsewhere"));
    assert!(!follow.claim_mark());
    follow.moved(&fixture.moves(&FIVE[2..3], "photos/a", "photos/b"));
    assert!(follow.claim_mark(), "a folder that is not counted yet");
}

#[test]
fn a_scan_that_ran_past_a_change_still_asks_for_an_update() {
    let fixture = Fixture::new("follow-scan");
    let scanned = fixture.shard("photos/a").expect("indexed");
    let follow = fixture.follow();
    follow.moved(&fixture.moves(&FIVE[..1], "photos/a", "photos/b"));
    follow.mark();
    follow.flush();
    // The scan listed the folder before the move and writes after it.
    fixture.store.write_scan(&scanned, scanned.changes).expect("write");
    assert!(fixture.stale("photos/a").reread);

    let again = fixture.shard("photos/a").expect("indexed");
    let mut fresh = again.clone();
    fresh.stale = Staleness::default();
    fixture.store.write_scan(&fresh, again.changes).expect("write");
    assert_eq!(fixture.stale("photos/a"), Staleness::default());
}

#[test]
fn a_folder_that_no_scan_walks_gets_no_index() {
    let temp = TempRoot::new("follow-unwalked");
    // The index files are kept in memory; their lock files are real and need the folder.
    std::fs::create_dir_all(temp.join("library-index")).expect("folder");
    let files = Arc::new(FakeFileSystem::new());
    let store = Arc::new(LibraryStore::new(
        files.clone(),
        Arc::new(RecordingLog::new()),
        temp.join("library.json"),
        temp.join("library-index"),
    ));
    let root = temp.join("photos");
    let text = |path: &Path| path.to_string_lossy().into_owned();
    store.add_root(&text(&root)).expect("root");
    files.set_hidden(root.join("hidden"));
    let deep = |levels: usize| (0..levels).fold(root.clone(), |path, _| path.join("d"));
    let walked = [root.join("seen"), deep(MAX_DEPTH)];
    let unwalked = [
        root.join("hidden"),
        root.join("hidden").join("below"),
        deep(MAX_DEPTH + 1),
    ];
    store
        .write_shard(&Shard {
            folder: text(&root),
            photos: (0..5)
                .map(|number| {
                    let mut record = PhotoRecord::unread(format!("{number}.jpg"), None);
                    record.set_read(None, &XmpMeta::default());
                    record
                })
                .collect(),
            ..Shard::default()
        })
        .expect("shard");

    let follow = LibraryFollow::new(Arc::clone(&store));
    let moves: PathKeyMap = walked
        .iter()
        .chain(&unwalked)
        .enumerate()
        .map(|(number, folder)| {
            let name = format!("{number}.jpg");
            (text(&root.join(&name)), text(&folder.join(&name)))
        })
        .collect();
    follow.moved(&moves);
    follow.flush();

    for folder in &walked {
        let shard = store.read_shard(&text(folder)).expect("read");
        assert!(shard.is_some(), "{}", folder.display());
    }
    for folder in &unwalked {
        assert_eq!(
            store.read_shard(&text(folder)).expect("read"),
            None,
            "{}",
            folder.display()
        );
    }
}

#[test]
fn a_written_title_and_creator_reach_the_index() {
    let fixture = Fixture::new("follow-texts");
    let follow = fixture.follow();
    let edit = TextEdit {
        set: vec![
            (TextField::Title, vec!["Harbour".to_owned()]),
            (TextField::Creator, vec!["Ann".to_owned()]),
        ],
        only_if: Vec::new(),
    };
    follow.changed(&fixture.path("photos/a", "1.jpg"), &XmpChange::Text(edit), true);
    follow.flush();

    let mut expected = SearchTexts::default();
    expected.set(TextField::Title, &["Harbour".to_owned()]);
    expected.set(TextField::Creator, &["Ann".to_owned()]);
    assert_eq!(fixture.values("photos/a", "1.jpg").texts, Texts::from(expected));
    assert_eq!(fixture.values("photos/a", "2.jpg").texts, Texts::None);
}
