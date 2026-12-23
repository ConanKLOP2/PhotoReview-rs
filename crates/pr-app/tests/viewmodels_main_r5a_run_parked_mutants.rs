//! Mutation tests for the R5a code paths of `MainViewModel` that the rating, commands and rename suites left open:
//! the keys held behind a queued rename (kept after a rename that ran, dropped after one that did not). The undo tests pin
//! the present-or-keep behaviour of an undone rename end to end. Rust-only, no C# counterpart.

mod file_action_fakes;
mod support {
    pub mod main_env;
    pub mod presenter_fakes;
    pub mod preview_fakes;
}

use std::io;
use std::path::Path;
use std::sync::{Arc, Mutex};

use pr_app::coordinators::metadata::{MetadataFailure, MetadataWriter, SidecarMetadataWriter};
use pr_app::localization::feature_texts::{self, FeatureText};
use pr_core::abstractions::{FileReplacer, FileSystem, SystemClock};
use pr_core::io::physical::PhysicalFileSystem;
use pr_core::metadata::{BackupStore, LabelNames, Rating, SidecarWriter, XmpChange, read};
use pr_core::model::RawPairMode;
use support::main_env::{EnvOptions, MainEnv};
use support::preview_fakes::lock;

// ---- fixture ----------------------------------------------------------------------------------------------------------------

/// `ReplaceFileW` in miniature (two renames), on files of the test root only.
struct RenameReplacer;

impl FileReplacer for RenameReplacer {
    fn is_read_only(&self, path: &Path) -> io::Result<bool> {
        Ok(std::fs::metadata(path)?.permissions().readonly())
    }

    fn replace(&self, target: &Path, replacement: &Path, displaced: &Path) -> io::Result<()> {
        std::fs::rename(target, displaced)?;
        std::fs::rename(replacement, target)
    }
}

/// The production sidecar writer with a record of the calls.
struct Recorder {
    real: SidecarMetadataWriter,
    calls: Mutex<Vec<String>>,
}

impl MetadataWriter for Recorder {
    fn write(&self, photo: &str, change: &XmpChange) -> Result<(), MetadataFailure> {
        lock(&self.calls).push(MainEnv::leaf(photo));
        self.real.write(photo, change)
    }
}

struct Rig {
    env: MainEnv,
    folder: String,
}

impl Rig {
    /// Four JPEGs that each have a same-name RAW (grouped, so a JPEG can be rated and renamed with its RAW), opened at
    /// `1.jpg` with the Explorer query held back: navigation and keys wait for the order.
    fn pending_order() -> Self {
        let mut env = MainEnv::with_options(EnvOptions {
            settings: Box::new(|settings| {
                settings.raw_support_enabled = true;
                settings.raw_pair_mode = RawPairMode::PreferJpeg;
            }),
            ..EnvOptions::default()
        });
        let file_system: Arc<dyn FileSystem> = Arc::new(PhysicalFileSystem);
        let store = BackupStore::new(Arc::clone(&file_system), env.root.join("xmp-backup"), 16 * 1024 * 1024);
        let writer = SidecarWriter::new(
            Arc::clone(&file_system),
            Arc::new(RenameReplacer),
            Arc::new(SystemClock),
            store,
        );
        let recorder = Arc::new(Recorder {
            real: SidecarMetadataWriter::new(file_system, writer, Box::new(LabelNames::default)),
            calls: Mutex::new(Vec::new()),
        });
        env.vm.set_metadata_writer(recorder, true);
        let (folder, files) = env.images("album", &["1.jpg", "2.jpg", "3.jpg", "4.jpg"]);
        for raw in ["1.cr3", "2.cr3", "3.cr3", "4.cr3"] {
            env.add_image(&folder, raw);
        }
        env.explorer.set_order(files.clone());
        env.vm.open_folder(&folder, Some(&files[0])).unwrap();
        env.settle_holding("the opened file to be presented", &["Explorer"], |_| false);
        assert_eq!(env.runner.count_of("Explorer"), 1);
        Self { env, folder }
    }

    fn path(&self, name: &str) -> String {
        Path::new(&self.folder).join(name).to_string_lossy().into_owned()
    }

    fn exists(&self, name: &str) -> bool {
        Path::new(&self.path(name)).exists()
    }

    fn stars(&self, name: &str) -> Option<u8> {
        let bytes = std::fs::read(self.path(name)).ok()?;
        read(&bytes, &LabelNames::default()).unwrap().rating.map(Rating::stars)
    }

    fn rate(&mut self, stars: u8) {
        let change = XmpChange::Rating(Rating::new(stars).unwrap());
        self.env.vm.apply_metadata(change, false);
    }

    fn not_run() -> String {
        feature_texts::english(FeatureText::ActionNotRun)
    }

    /// `Right, 5, rename to <name>, 3` while the order is pending, then everything runs.
    fn rate_rename_rate(name: &str) -> Self {
        let mut rig = Self::pending_order();
        rig.env.vm.next();
        rig.rate(5);
        rig.env.vm.rename_current(name);
        rig.rate(3);
        rig.env.settle();
        rig
    }
}

// ---- keys behind a queued rename ----------------------------------------------------------------------------------------------

#[test]
fn a_key_behind_a_rename_that_ran_is_kept() {
    let rig = Rig::rate_rename_rate("9");

    assert!(rig.exists("9.jpg") && !rig.exists("2.jpg"), "the photo was renamed");
    assert_eq!(
        rig.stars("9.xmp"),
        Some(3),
        "the held 3 rated the renamed photo after the 5"
    );
    assert_ne!(rig.env.vm.status_text(), Rig::not_run());
}

#[test]
fn a_key_behind_a_rename_to_the_same_name_is_kept() {
    let rig = Rig::rate_rename_rate("2");

    assert!(rig.exists("2.jpg"));
    assert_eq!(rig.stars("2.xmp"), Some(3), "nothing changed, so the held 3 ran");
    assert_ne!(rig.env.vm.status_text(), Rig::not_run());
}

#[test]
fn a_key_behind_a_rename_with_an_invalid_name_is_dropped() {
    let rig = Rig::rate_rename_rate("a:b");

    assert!(rig.exists("2.jpg"), "nothing was renamed");
    assert_eq!(rig.stars("2.xmp"), Some(5), "the held 3 was dropped");
    assert_eq!(rig.env.vm.status_text(), Rig::not_run());
}

// ---- the undo of a rename ------------------------------------------------------------------------------------------

fn presented_count(env: &MainEnv) -> usize {
    lock(&env.sink_seen).presented.len()
}

fn renamed_pair() -> (MainEnv, Vec<String>) {
    let mut env = MainEnv::new();
    let (folder, files) = env.images("undo_keep", &["a.jpg", "b.jpg"]);
    env.open_at(&folder, &files[0]);
    env.vm.rename_current("z");
    env.settle();
    assert!(Path::new(&folder).join("z.jpg").exists());
    (env, files)
}

#[test]
fn the_undo_of_a_rename_keeps_the_shown_photo_and_presents_nothing() {
    let (mut env, files) = renamed_pair();
    let presented = presented_count(&env);

    env.vm.undo();
    env.settle();

    assert!(Path::new(&files[0]).exists());
    assert_eq!(presented_count(&env), presented, "no present was run");
    assert_eq!(env.vm.presenter().current_presented_path(), Some(files[0].as_str()));
}

#[test]
fn the_undo_of_a_rename_with_compare_visible_presents_the_photo_again() {
    let (mut env, files) = renamed_pair();
    env.vm.compare_mut_for_tests().set_visible(true);
    let presented = presented_count(&env);

    env.vm.undo();
    env.settle();

    assert!(Path::new(&files[0]).exists());
    assert_eq!(presented_count(&env), presented + 1);
    assert_eq!(lock(&env.sink_seen).presented.last(), Some(&files[0]));
}
