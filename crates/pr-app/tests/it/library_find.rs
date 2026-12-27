//! Rust-only: "Find folder again" and the probe of library folders (`pr_app::coordinators::library_scan`). No C# twin.
//! Folders and library files are under a `TempRoot`.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use pr_app::coordinators::library_scan::{FindOutcome, FindStores, RootState, find_again, probe_root};
use pr_core::abstractions::{Clock, FileStat};
use pr_core::io::physical::PhysicalFileSystem;
use pr_core::library::collections::CollectionStore;
use pr_core::library::index::{
    LibraryStore, PhotoRecord, PhotoStamps, SettingsMarks, Shard, Staleness, moved_path, shard_file_name,
};
use pr_core::library::query::{MatchMode, Query, Rule};
use pr_core::library::searches::{SavedSearch, Scope, SearchEntry, SearchStore};
use pr_core::library::stacks::StackStore;
use pr_test_support::{FakeClock, FakeFileSystem, RecordingLog, TempRoot};

/// Photos of the folder, as many as a search samples.
const PHOTOS: usize = 20;

struct Rig {
    temp: TempRoot,
    library: LibraryStore,
    collections: CollectionStore,
    searches: SearchStore,
    old: String,
    new: String,
}

fn text(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

fn joined(folder: &str, name: &str) -> String {
    text(&Path::new(folder).join(name))
}

impl Rig {
    /// An indexed library folder of [`PHOTOS`] photos, each of its own size, with one collection and one filter that
    /// name it; then the folder is renamed.
    fn new(label: &str) -> Self {
        let temp = TempRoot::new(label);
        let data = temp.join("data");
        std::fs::create_dir_all(&data).expect("data folder");
        let library = LibraryStore::new(
            Arc::new(PhysicalFileSystem),
            Arc::new(RecordingLog::new()),
            data.join("library.json"),
            data.join("library-index"),
        );
        let collections = CollectionStore::new(Arc::new(PhysicalFileSystem), data.join("collections.json"));
        let searches = SearchStore::new(Arc::new(PhysicalFileSystem), data.join("searches.json"));
        let old = text(&temp.join("old"));
        let new = text(&temp.join("new"));
        std::fs::create_dir_all(&old).expect("folder");
        let at = FakeClock::new().utc_now();
        let mut photos = Vec::new();
        for place in 0..PHOTOS {
            let name = format!("p{place:02}.jpg");
            std::fs::write(joined(&old, &name), vec![0_u8; place + 1]).expect("photo");
            let stamps = PhotoStamps {
                file: FileStat {
                    length: u64::try_from(place + 1).expect("small"),
                    last_write_utc: at,
                },
                sidecar: None,
            };
            photos.push(PhotoRecord::unread(name, Some(stamps)));
        }
        library.add_root(&old).expect("root");
        library
            .write_shard(&Shard {
                folder: old.clone(),
                marks: SettingsMarks::default(),
                stale: Staleness::default(),
                changes: 0,
                photos,
            })
            .expect("shard");
        collections.add("Trip", &[joined(&old, "p00.jpg")]).expect("collection");
        let search = SavedSearch {
            name: "Here".to_owned(),
            scope: Scope::Folders(vec![old.clone()]),
            query: Query {
                match_mode: MatchMode::All,
                rules: vec![Rule::FolderUnder(old.clone())],
            },
            sort: None,
        };
        searches.save_as(&search, None).expect("search");
        std::fs::rename(&old, &new).expect("rename");
        Self {
            temp,
            library,
            collections,
            searches,
            old,
            new,
        }
    }

    fn find(&self) -> Result<FindOutcome, pr_core::library::json_store::StoreError> {
        let stores = FindStores {
            file_system: &PhysicalFileSystem,
            library: &self.library,
            collections: &self.collections,
            stacks: None,
            searches: &self.searches,
        };
        find_again(stores, &self.old, &self.new)
    }

    fn data(&self, name: &str) -> PathBuf {
        self.temp.join("data").join(name)
    }

    fn remove_photos(&self, count: usize) {
        for place in 0..count {
            std::fs::remove_file(joined(&self.new, &format!("p{place:02}.jpg"))).expect("remove");
        }
    }

    /// Nothing of the library points anywhere else than before.
    fn assert_old_library(&self) {
        assert_eq!(self.library.roots().expect("roots"), std::slice::from_ref(&self.old));
        assert!(self.library.read_shard(&self.old).expect("shard").is_some());
    }

    fn assert_moved(&self) {
        assert_eq!(self.library.roots().expect("roots"), std::slice::from_ref(&self.new));
        let shard = self.library.read_shard(&self.new).expect("shard").expect("moved");
        assert_eq!(shard.photos.len(), PHOTOS);
        assert!(self.library.read_shard(&self.old).expect("shard").is_none());
        let collections = self.collections.load().expect("collections");
        assert_eq!(collections[0].members, [joined(&self.new, "p00.jpg")]);
        let searches = self.searches.load().expect("searches");
        let [SearchEntry::Ready(search)] = searches.as_slice() else {
            panic!("one filter: {searches:?}");
        };
        assert_eq!(search.scope, Scope::Folders(vec![self.new.clone()]));
        assert_eq!(search.query.rules, [Rule::FolderUnder(self.new.clone())]);
    }
}

#[test]
fn fifteen_of_twenty_photos_are_refused() {
    let rig = Rig::new("find-refused");
    rig.remove_photos(5);

    let outcome = rig.find().expect("find");

    assert_eq!(outcome, FindOutcome::Refused { found: 15, sampled: 20 });
    rig.assert_old_library();
}

#[test]
fn sixteen_of_twenty_photos_move_the_folder_and_what_names_it() {
    let rig = Rig::new("find-accepted");
    rig.remove_photos(4);

    assert_eq!(rig.find().expect("find"), FindOutcome::Moved);

    rig.assert_moved();
}

/// Each write of the job fails once; after every failure the library still lists the old folder, and the next run ends
/// the job.
#[test]
fn an_interrupted_move_keeps_the_old_library_and_can_be_run_again() {
    let rig = Rig::new("find-interrupted");

    let blocked = rig.data("library-index").join(shard_file_name(&rig.new));
    std::fs::create_dir_all(&blocked).expect("block the new index");
    assert!(rig.find().is_err(), "the new index cannot be written");
    rig.assert_old_library();
    std::fs::remove_dir(&blocked).expect("unblock");

    for file in ["collections.json", "searches.json", "library.json"] {
        let path = rig.data(file);
        let stored = std::fs::read(&path).expect("stored");
        std::fs::write(&path, b"x").expect("damage");
        assert!(rig.find().is_err(), "{file} cannot be changed");
        std::fs::write(&path, stored).expect("repair");
        rig.assert_old_library();
    }

    assert_eq!(rig.find().expect("find"), FindOutcome::Moved);
    rig.assert_moved();
}

#[test]
fn a_folder_that_is_there_or_a_wrong_target_changes_nothing() {
    let rig = Rig::new("find-wrong");
    let stores = FindStores {
        file_system: &PhysicalFileSystem,
        library: &rig.library,
        collections: &rig.collections,
        stacks: None,
        searches: &rig.searches,
    };

    let still = find_again(stores, &rig.new, &rig.new).expect("find");
    assert_eq!(still, FindOutcome::StillThere);
    let missing = find_again(stores, &rig.old, &joined(&rig.new, "nowhere")).expect("find");
    assert_eq!(missing, FindOutcome::NotAFolder);
    let root = text(&rig.temp.join(""));
    assert_eq!(
        find_again(stores, &rig.old, &root).expect("find"),
        FindOutcome::Overlaps
    );
    let unknown = text(&rig.temp.join("unknown"));
    let nothing = find_again(stores, &unknown, &rig.new).expect("find");
    assert_eq!(nothing, FindOutcome::NothingToCompare);
    rig.assert_old_library();
}

#[test]
fn the_stacks_of_a_found_folder_move_with_it_and_a_damaged_stack_file_holds_nothing_back() {
    for damaged in [false, true] {
        let rig = Rig::new("find-stacks");
        let file = rig.data("stacks.json");
        let stacks = StackStore::new(Arc::new(PhysicalFileSystem), file.clone());
        let members = [joined(&rig.old, "p00.jpg"), joined(&rig.old, "p01.jpg")];
        assert!(stacks.group(&members, true).expect("group"));
        if damaged {
            std::fs::write(&file, b"x").expect("damage");
        }
        let stores = FindStores {
            file_system: &PhysicalFileSystem,
            library: &rig.library,
            collections: &rig.collections,
            stacks: Some(&stacks),
            searches: &rig.searches,
        };

        assert_eq!(
            find_again(stores, &rig.old, &rig.new).expect("find"),
            FindOutcome::Moved
        );

        rig.assert_moved();
        if damaged {
            assert_eq!(std::fs::read(&file).expect("stacks.json"), b"x");
        } else {
            let moved = [joined(&rig.new, "p00.jpg"), joined(&rig.new, "p01.jpg")];
            assert_eq!(stacks.load().expect("load")[0].members, moved);
        }
    }
}

#[test]
fn a_root_is_online_gone_or_offline() {
    let disk = FakeFileSystem::new();
    disk.add_dir(r"D:\Lib");

    assert_eq!(probe_root(&disk, r"D:\Lib"), RootState::Online);
    assert_eq!(probe_root(&disk, r"D:\Missing"), RootState::Gone);
    assert_eq!(probe_root(&disk, r"Q:\Lib"), RootState::Offline);
}

#[test]
fn a_moved_path_keeps_what_lies_below_the_folder() {
    assert_eq!(
        moved_path(r"D:\a\b\c.jpg", r"d:\A", r"E:\x"),
        Some(r"E:\x\b\c.jpg".to_owned())
    );
    assert_eq!(moved_path(r"D:\a", r"D:\a\", r"E:\"), Some(r"E:\".to_owned()));
    assert_eq!(moved_path(r"E:\p\q", r"E:\", r"F:\r"), Some(r"F:\r\p\q".to_owned()));
    assert_eq!(moved_path(r"D:\ab", r"D:\a", r"E:\x"), None);
}
