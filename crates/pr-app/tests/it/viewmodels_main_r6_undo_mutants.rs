//! Rust-only: mutation killers for the Undo of rating changes in `viewmodels::main::rating` (plan PR R6). A fake writer
//! that reports the replaced value (so an undo record exists) and a fake metadata source stand in for the sidecars; the
//! filtered view shows which value the index holds for a photo.

use crate::support;

use std::collections::HashMap;
use std::io;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use pr_app::coordinators::metadata::{MetadataFailure, MetadataWriter};
use pr_app::coordinators::metadata_index::{MetadataSource, PreloadGate};
use pr_core::library::meta::{ExifMeta, FlagValue, Stars, XmpMeta};
use pr_core::library::view::Filter;
use pr_core::metadata::{LabelNames, Rating, Replaced, XmpChange};
use support::main_env::MainEnv;
use support::preview_fakes::lock;

const WRITE: &str = "metadata-write";

/// Stars by file name (0 when not listed): what "the sidecar on disk" says.
#[derive(Default)]
struct Source {
    stars: Mutex<HashMap<String, u8>>,
}

impl MetadataSource for Source {
    fn exif(&self, _photo: &str) -> Option<ExifMeta> {
        None
    }

    fn label_names(&self) -> LabelNames {
        LabelNames::default()
    }

    fn xmp(&self, photo: &str, _names: &LabelNames) -> XmpMeta {
        let stars = lock(&self.stars).get(&MainEnv::leaf(photo)).copied().unwrap_or(0);
        XmpMeta {
            rating: Stars::from_value(i64::from(stars)),
            flag: FlagValue::Unflagged,
            label: None,
            ..Default::default()
        }
    }
}

struct IdleGate;

impl PreloadGate for IdleGate {
    fn wait_idle(&self, _timeout: Duration) -> bool {
        true
    }
}

/// Every key writes (the old value was no stars); an undo fails while `fail_undo` is set, and any write while `fail_all`.
#[derive(Default)]
struct Writer {
    fail_undo: AtomicBool,
    fail_all: AtomicBool,
}

impl MetadataWriter for Writer {
    fn write(
        &self,
        _photo: &str,
        change: &XmpChange,
        expected: Option<&XmpChange>,
    ) -> Result<Replaced, MetadataFailure> {
        let fails =
            self.fail_all.load(Ordering::SeqCst) || (expected.is_some() && self.fail_undo.load(Ordering::SeqCst));
        if fails {
            return Err(MetadataFailure::Folder(io::Error::other("scripted failure")));
        }
        Ok(Replaced::Value {
            previous: rating(0),
            written: change.clone(),
        })
    }
}

struct Rig {
    env: MainEnv,
    source: Arc<Source>,
    writer: Arc<Writer>,
    folder: String,
}

impl Rig {
    /// 1.jpg one star, 2.jpg two stars, 3.jpg and 4.jpg unrated on disk; opened, rating on, 1.jpg on screen.
    fn new() -> Self {
        let mut env = MainEnv::new();
        let source = Arc::new(Source::default());
        lock(&source.stars).insert("1.jpg".to_owned(), 1);
        lock(&source.stars).insert("2.jpg".to_owned(), 2);
        let writer = Arc::new(Writer::default());
        env.vm.set_metadata_index(source.clone(), Arc::new(IdleGate));
        env.vm.set_metadata_writer(writer.clone(), true);
        let (folder, _) = env.images("album", &["1.jpg", "2.jpg", "3.jpg", "4.jpg"]);
        env.open(&folder);
        Self {
            env,
            source,
            writer,
            folder,
        }
    }

    fn rate(&mut self, stars: u8) {
        self.env.vm.apply_metadata(rating(stars), false);
    }

    fn listed(&self) -> Vec<String> {
        let catalog = self.env.vm.catalog();
        (0..catalog.count())
            .map(|at| MainEnv::leaf(catalog.path_at(at)))
            .collect()
    }

    /// Applies the view "exactly `stars` stars" and returns the photos left in it (all four when nothing matched).
    fn view_of(&mut self, stars: u8) -> Vec<String> {
        let filter = Filter {
            ratings: vec![Stars::from_value(i64::from(stars))],
            ..Filter::default()
        };
        self.env.vm.apply_library_view(filter, None);
        self.env.settle();
        self.listed()
    }

    fn reload(&mut self) {
        let folder = self.folder.clone();
        self.env.open(&folder);
    }
}

fn rating(stars: u8) -> XmpChange {
    XmpChange::Rating(Rating::new(stars).expect("stars"))
}

#[test]
fn undo_of_a_rating_tells_the_window_that_the_metadata_changed() {
    let mut rig = Rig::new();
    rig.rate(5);
    rig.env.settle();

    let changes = rig.env.vm.undo();

    assert!(changes.metadata, "the badge and the star display must refresh");
}

#[test]
fn a_value_restored_by_an_undo_is_read_again_after_a_reload() {
    let mut rig = Rig::new();
    rig.rate(5);
    rig.env.settle();
    rig.env.vm.undo();
    rig.env.settle();
    // Another program sets the sidecar after the undo wrote it.
    lock(&rig.source.stars).insert("1.jpg".to_owned(), 3);

    rig.reload();

    assert_eq!(
        rig.view_of(3),
        ["1.jpg"],
        "the restored value does not outlive the reload"
    );
}

#[test]
fn a_rating_written_without_a_newer_key_is_read_again_after_a_reload() {
    let mut rig = Rig::new();
    rig.rate(5);
    rig.env.settle();
    lock(&rig.source.stars).insert("1.jpg".to_owned(), 4);

    rig.reload();

    assert_eq!(rig.view_of(4), ["1.jpg"]);
}

#[test]
fn a_failed_write_without_a_newer_key_forgets_the_value_it_noted() {
    let mut rig = Rig::new();
    rig.writer.fail_all.store(true, Ordering::SeqCst);
    rig.rate(5);
    rig.env.settle();

    assert_eq!(rig.view_of(1), ["1.jpg"], "the disk still says one star");
}

#[test]
fn a_failed_undo_keeps_what_a_newer_key_of_the_same_value_noted() {
    let mut rig = Rig::new();
    rig.rate(5);
    rig.env.settle();
    rig.writer.fail_undo.store(true, Ordering::SeqCst);
    rig.env.vm.undo();
    // The undo write has run and failed, but its report has not reached the window yet.
    assert!(rig.env.runner.run_tagged(WRITE), "the undo write job");
    rig.rate(3);
    rig.env.settle();

    assert_eq!(rig.view_of(3), ["1.jpg"], "the newer key's value stays shown");
}
