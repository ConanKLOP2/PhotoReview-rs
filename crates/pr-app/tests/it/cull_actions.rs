//! The commands that finish a culling session: the rejected photos go as one batch, Skip tells its count. Rust-only, no
//! C# counterpart. Temporary photos and a fake Recycle Bin only.

use crate::support;

use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use pr_app::coordinators::metadata::{MetadataFailure, MetadataWriter};
use pr_app::coordinators::metadata_index::{MetadataSource, PreloadGate};
use pr_app::localization::cull_action_texts;
use pr_core::library::meta::{ExifMeta, FlagValue, XmpMeta};
use pr_core::library::view::Filter;
use pr_core::metadata::{LabelNames, Replaced, XmpChange};
use support::main_env::MainEnv;
use support::preview_fakes::lock;

const NAMES: [&str; 5] = ["0.jpg", "1.jpg", "2.jpg", "3.jpg", "4.jpg"];
const RECYCLE: &str = "Feature.File.Cull.RecycleRejected";

/// 1.jpg and 3.jpg are rejected.
struct TwoRejected;

impl MetadataSource for TwoRejected {
    fn exif(&self, _photo: &str) -> Option<ExifMeta> {
        None
    }

    fn label_names(&self) -> LabelNames {
        LabelNames::default()
    }

    fn xmp(&self, photo: &str, _names: &LabelNames) -> XmpMeta {
        let name = MainEnv::leaf(photo);
        let flag = if name == "1.jpg" || name == "3.jpg" {
            FlagValue::Reject
        } else {
            FlagValue::Unflagged
        };
        XmpMeta {
            flag,
            ..XmpMeta::default()
        }
    }
}

struct IdleGate;

impl PreloadGate for IdleGate {
    fn wait_idle(&self, _timeout: Duration) -> bool {
        true
    }
}

struct NoWrites;

impl MetadataWriter for NoWrites {
    fn write(
        &self,
        _photo: &str,
        change: &XmpChange,
        _expected: Option<&XmpChange>,
    ) -> Result<Replaced, MetadataFailure> {
        Ok(Replaced::Value {
            previous: change.clone(),
            written: change.clone(),
        })
    }
}

fn open() -> (MainEnv, String) {
    let mut env = MainEnv::new();
    env.vm.set_metadata_index(Arc::new(TwoRejected), Arc::new(IdleGate));
    env.vm.set_metadata_writer(Arc::new(NoWrites), true);
    let (folder, _) = env.images("album", &NAMES);
    env.open(&folder);
    (env, folder)
}

/// The first choice reads the flags, the second acts.
fn choose_twice(env: &mut MainEnv) {
    env.vm.apply_feature(RECYCLE);
    env.settle();
    env.vm.apply_feature(RECYCLE);
    env.settle();
}

fn recycled(env: &MainEnv) -> Vec<String> {
    env.bin.recycled().iter().map(|path| MainEnv::leaf(path)).collect()
}

#[test]
fn unread_flags_delete_nothing() {
    let (mut env, _) = open();

    env.vm.apply_feature(RECYCLE);

    assert_eq!(env.vm.status_text(), cull_action_texts::reading_flags("en"));
    env.settle();
    assert!(lock(&env.dialog.confirmations).is_empty());
    assert!(recycled(&env).is_empty());
    assert_eq!(env.names(), NAMES);
}

#[test]
fn the_rejected_photos_go_after_one_question_and_ctrl_z_brings_them_back() {
    let (mut env, folder) = open();

    choose_twice(&mut env);

    assert_eq!(lock(&env.dialog.confirmations).len(), 1);
    assert_eq!(recycled(&env), ["1.jpg", "3.jpg"]);
    assert_eq!(env.names(), ["0.jpg", "2.jpg", "4.jpg"]);

    env.vm.undo();
    env.settle();
    assert!(Path::new(&folder).join("1.jpg").exists());
    assert!(Path::new(&folder).join("3.jpg").exists());
    assert_eq!(env.names(), NAMES);
}

#[test]
fn a_no_keeps_every_rejected_photo() {
    let (mut env, _) = open();
    env.dialog.confirm_answer.store(false, Ordering::SeqCst);

    choose_twice(&mut env);

    assert!(recycled(&env).is_empty());
    assert_eq!(env.names(), NAMES);
}

#[test]
fn a_rejected_photo_hidden_by_a_filter_stays_and_the_question_says_so() {
    let (mut env, folder) = open();
    let filter = Filter {
        names: vec!["1".to_owned(), "2".to_owned()],
        ..Filter::default()
    };
    env.vm.apply_library_view(filter, None);
    env.settle();
    assert_eq!(env.names(), ["1.jpg", "2.jpg"]);

    choose_twice(&mut env);

    let asked = lock(&env.dialog.confirmations).clone();
    assert_eq!(asked.len(), 1);
    assert!(
        asked[0].1.contains(&cull_action_texts::hidden_stay("en", 1)),
        "{}",
        asked[0].1
    );
    assert_eq!(recycled(&env), ["1.jpg"]);
    assert!(Path::new(&folder).join("3.jpg").exists());
}

/// [`TwoRejected`] whose flag of 1.jpg another program can take back.
struct TakenBack(Arc<AtomicBool>);

impl MetadataSource for TakenBack {
    fn exif(&self, _photo: &str) -> Option<ExifMeta> {
        None
    }

    fn label_names(&self) -> LabelNames {
        LabelNames::default()
    }

    fn xmp(&self, photo: &str, names: &LabelNames) -> XmpMeta {
        if self.0.load(Ordering::SeqCst) && MainEnv::leaf(photo) == "1.jpg" {
            return XmpMeta::default();
        }
        TwoRejected.xmp(photo, names)
    }
}

#[test]
fn a_flag_taken_back_on_disk_since_it_was_read_keeps_the_photo() {
    let taken_back = Arc::new(AtomicBool::new(false));
    let (mut env, _) = open();
    env.vm
        .set_metadata_index(Arc::new(TakenBack(Arc::clone(&taken_back))), Arc::new(IdleGate));
    env.vm.apply_feature(RECYCLE);
    env.settle();
    taken_back.store(true, Ordering::SeqCst);

    env.vm.apply_feature(RECYCLE);
    env.settle();

    assert!(lock(&env.dialog.confirmations).is_empty());
    assert!(recycled(&env).is_empty());
    assert_eq!(env.vm.status_text(), cull_action_texts::flags_changed("en", 1));

    env.vm.apply_feature(RECYCLE);
    env.settle();

    assert_eq!(recycled(&env), ["3.jpg"]);
}

#[test]
fn skip_says_how_many_photos_were_skipped() {
    let (mut env, _) = open();

    env.vm.skip();
    env.settle();
    env.vm.skip();
    env.settle();

    let said = env.vm.status_text().to_string();
    assert!(said.contains(&cull_action_texts::skipped("en", 2)), "{said}");
}
