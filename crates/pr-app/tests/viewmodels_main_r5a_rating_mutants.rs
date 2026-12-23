//! Rust-only: mutation killers for `viewmodels::main::rating` (plan PR R5a). A rating key pressed while a rename of a
//! single RAW runs (one file, no JPEG partner) must follow the file to its new name.

mod file_action_fakes;
mod support {
    pub mod main_env;
    pub mod presenter_fakes;
    pub mod preview_fakes;
}

use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use pr_app::coordinators::metadata::SidecarMetadataWriter;
use pr_core::abstractions::{FileReplacer, FileSystem, SystemClock};
use pr_core::io::physical::PhysicalFileSystem;
use pr_core::metadata::{BackupStore, LabelNames, Rating, SidecarWriter, XmpChange, XmpMetadata, read};
use pr_core::model::RawPairMode;
use support::main_env::{EnvOptions, MainEnv};

const WRITE: &str = "metadata-write";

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

struct Rig {
    env: MainEnv,
    folder: String,
}

impl Rig {
    fn raw_only(files: &[&str]) -> Self {
        let options = EnvOptions {
            settings: Box::new(|settings| {
                settings.raw_support_enabled = true;
                settings.raw_pair_mode = RawPairMode::PreferJpeg;
            }),
            ..EnvOptions::default()
        };
        let mut env = MainEnv::with_options(options);
        let backups: PathBuf = env.root.join("xmp-backup");
        let file_system: Arc<dyn FileSystem> = Arc::new(PhysicalFileSystem);
        let store = BackupStore::new(Arc::clone(&file_system), backups, 16 * 1024 * 1024);
        let writer = SidecarWriter::new(
            Arc::clone(&file_system),
            Arc::new(RenameReplacer),
            Arc::new(SystemClock),
            store,
        );
        let real = SidecarMetadataWriter::new(file_system, writer, Box::new(LabelNames::default));
        env.vm.set_metadata_writer(Arc::new(real), true);
        let (folder, _) = env.images("album", files);
        env.open(&folder);
        Self { env, folder }
    }

    fn path(&self, name: &str) -> String {
        Path::new(&self.folder).join(name).to_string_lossy().into_owned()
    }

    fn exists(&self, name: &str) -> bool {
        Path::new(&self.path(name)).exists()
    }

    fn sidecar(&self, name: &str) -> Option<XmpMetadata> {
        let bytes = std::fs::read(self.path(name)).ok()?;
        Some(read(&bytes, &LabelNames::default()).expect("a readable sidecar"))
    }

    fn stars(&self, name: &str) -> Option<u8> {
        self.sidecar(name)?.rating.map(Rating::stars)
    }

    fn rate(&mut self, stars: u8) {
        let change = XmpChange::Rating(Rating::new(stars).expect("stars"));
        self.env.vm.apply_metadata(change, false);
    }
}

#[test]
fn a_write_accepted_during_the_rename_of_a_single_raw_follows_the_new_name() {
    let mut rig = Rig::raw_only(&["1.cr3"]);
    rig.env.vm.rename_current("9");
    rig.env
        .settle_holding("everything but the file operation", &["FileAction"], |_| false);
    rig.rate(4);
    assert_eq!(rig.env.runner.count_of(WRITE), 0, "held while the rename runs");

    rig.env.settle();

    assert!(rig.exists("9.cr3") && !rig.exists("1.cr3"));
    assert_eq!(rig.stars("9.xmp"), Some(4));
    assert!(!rig.exists("1.xmp"));
    assert_eq!(
        rig.env.vm.metadata_value(&rig.path("9.cr3")).rating.map(Rating::stars),
        Some(4)
    );
}

#[test]
fn a_rename_to_the_same_name_leaves_the_waiting_write_on_its_photo() {
    let mut rig = Rig::raw_only(&["1.cr3"]);
    rig.env.vm.rename_current("1");
    rig.env
        .settle_holding("everything but the file operation", &["FileAction"], |_| false);
    rig.rate(3);

    rig.env.settle();

    assert!(rig.exists("1.cr3"));
    assert_eq!(rig.stars("1.xmp"), Some(3));
}
