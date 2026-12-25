//! Mutation killers for the fix "fresh values after a reload, undo into a sorted view, keep the filter after a
//! failed action" (#916): the shown collection that is renamed, and the view that comes back after a failed action.

use crate::support;

use std::collections::HashMap;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use pr_app::coordinators::metadata_index::{MetadataSource, PreloadGate};
use pr_app::menus::collections::CollectionAction;
use pr_core::io::physical::PhysicalFileSystem;
use pr_core::library::collections::CollectionStore;
use pr_core::library::meta::{ExifMeta, FlagValue, Stars, XmpMeta};
use pr_core::metadata::LabelNames;
use support::main_env::MainEnv;
use support::preview_fakes::lock;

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

struct Rig {
    env: MainEnv,
    folder: String,
}

impl Rig {
    /// 1.jpg..4.jpg with the given stars, opened.
    fn new(stars: [u8; 4]) -> Self {
        let mut env = MainEnv::with_options(support::main_env::EnvOptions::default());
        let source = Arc::new(Source {
            stars: Mutex::new(
                stars
                    .iter()
                    .enumerate()
                    .map(|(at, value)| (format!("{}.jpg", at + 1), *value))
                    .collect(),
            ),
        });
        env.vm.set_metadata_index(source, Arc::new(IdleGate));
        let (folder, _) = env.images("album", &["1.jpg", "2.jpg", "3.jpg", "4.jpg"]);
        env.open(&folder);
        Self { env, folder }
    }

    fn listed(&self) -> Vec<String> {
        let catalog = self.env.vm.catalog();
        (0..catalog.count())
            .map(|at| MainEnv::leaf(catalog.path_at(at)))
            .collect()
    }

    fn path_of(&self, name: &str) -> String {
        Path::new(&self.folder).join(name).to_string_lossy().into_owned()
    }

    /// A collection `trip` of `names`, connected to the view model.
    fn collect(&mut self, names: &[&str]) -> Arc<CollectionStore> {
        let file = Path::new(&self.folder).join("..").join("data").join("collections.json");
        let store = Arc::new(CollectionStore::new(Arc::new(PhysicalFileSystem), file));
        let members: Vec<String> = names.iter().map(|name| self.path_of(name)).collect();
        store.add("trip", &members).expect("add");
        self.env.vm.set_collection_store(Arc::clone(&store));
        self.env.open(&self.folder.clone());
        store
    }

    fn rename_collection_unsettled(&mut self, from: &str, to: &str) {
        *lock(&self.env.dialog.text_answer) = Some(to.to_owned());
        let state = self.env.vm.collection_menu_state().expect("menu");
        self.env.vm.apply_collection_action(
            &state.photo,
            state.folder_epoch,
            &CollectionAction::Rename(from.to_owned()),
        );
    }

    fn rename_collection(&mut self, from: &str, to: &str) {
        self.rename_collection_unsettled(from, to);
        self.env.settle();
    }
}

#[test]
fn renaming_the_shown_collection_keeps_the_view_on_it() {
    let mut rig = Rig::new([0; 4]);
    rig.collect(&["2.jpg"]);
    rig.env.vm.show_collection(Some("trip".to_owned()));
    rig.env.settle();
    assert_eq!(rig.listed(), ["2.jpg"]);

    rig.rename_collection("trip", "holiday");

    assert_eq!(rig.env.vm.library_collection(), Some("holiday"));
    assert_eq!(rig.listed(), ["2.jpg"]);
}

#[test]
fn renaming_another_collection_leaves_the_shown_one() {
    let mut rig = Rig::new([0; 4]);
    let store = rig.collect(&["2.jpg"]);
    rig.env.vm.show_collection(Some("trip".to_owned()));
    rig.env.settle();
    store.create("other").expect("create");

    rig.rename_collection("other", "elsewhere");

    assert_eq!(rig.env.vm.library_collection(), Some("trip"));
}

#[test]
fn a_collection_view_that_waits_for_a_failed_action_follows_a_rename() {
    let mut rig = Rig::new([0; 4]);
    rig.collect(&["2.jpg"]);
    rig.env.vm.show_collection(Some("trip".to_owned()));
    rig.env.settle();
    rig.env.bin.fail_for(&rig.path_of("2.jpg"));

    rig.env.vm.recycle();
    rig.env
        .settle_holding("everything but the file operation", &["FileAction"], |_| false);
    rig.rename_collection_unsettled("trip", "holiday");
    rig.env.settle();

    assert_eq!(rig.env.vm.library_collection(), Some("holiday"));
    assert_eq!(rig.listed(), ["2.jpg"]);
}

const INDEX: &str = "metadata-index";

fn stars_filter(stars: u8) -> pr_core::library::view::Filter {
    pr_core::library::view::Filter {
        ratings: vec![Stars::from_value(i64::from(stars))],
        ..Default::default()
    }
}

#[test]
fn a_view_chosen_during_a_file_action_waits_for_it() {
    let mut rig = Rig::new([5, 1, 5, 0]);
    rig.env.vm.recycle(); // 1.jpg is gone from the list before its file work
    rig.env
        .settle_holding("everything but the file operation", &["FileAction"], |_| false);
    assert_eq!(rig.listed(), ["2.jpg", "3.jpg", "4.jpg"]);

    rig.env.vm.apply_library_view(stars_filter(5), None);
    rig.env
        .settle_holding("everything but the file operation", &["FileAction"], |_| false);

    assert!(rig.env.vm.is_library_view_pending());
    assert_eq!(rig.listed(), ["2.jpg", "3.jpg", "4.jpg"]);
    rig.env.settle();
    assert_eq!(rig.listed(), ["3.jpg"]);
}

#[test]
fn a_delete_that_succeeds_does_not_bring_the_collection_view_back() {
    let mut rig = Rig::new([0; 4]);
    let store = rig.collect(&["2.jpg"]);
    rig.env.vm.show_collection(Some("trip".to_owned()));
    rig.env.settle();
    assert_eq!(rig.listed(), ["2.jpg"]);

    rig.env.vm.recycle();
    rig.env
        .settle_holding("everything but the file operation", &["FileAction"], |_| false);
    // Another window adds a photo to the collection while the delete runs.
    store.add("trip", &[rig.path_of("3.jpg")]).expect("add");
    rig.env.settle();

    assert_eq!(rig.env.vm.library_collection(), None);
    assert_eq!(rig.listed(), ["1.jpg", "3.jpg", "4.jpg"]);
}

#[test]
fn a_photo_an_undo_brought_back_is_not_placed_while_another_action_runs() {
    let mut rig = sorted_after_a_move(BY_RATING);
    rig.env.vm.undo();
    rig.env.settle_holding("everything but the index", &[INDEX], |_| false);
    assert_eq!(rig.listed(), ["2.jpg", "3.jpg", "1.jpg", "4.jpg"], "not read yet");
    rig.env.vm.next(); // 3.jpg
    rig.env.vm.run_action(0);

    rig.env
        .settle_holding("everything but the file operation", &["FileAction"], |_| false);
    assert_eq!(rig.listed(), ["2.jpg", "1.jpg", "4.jpg"]);

    rig.env.settle();
    assert_eq!(rig.listed(), ["1.jpg", "4.jpg", "2.jpg"]);
}

fn sorted_after_a_move(sort: pr_core::library::view::SortSpec) -> Rig {
    let mut rig = Rig::new([2, 5, 1, 3]);
    rig.env.vm.next(); // 2.jpg
    rig.env.settle();
    rig.env.vm.run_action(0);
    rig.env.settle();
    rig.env
        .vm
        .apply_library_view(pr_core::library::view::Filter::default(), Some(sort));
    rig.env.settle();
    rig
}

const BY_RATING: pr_core::library::view::SortSpec = pr_core::library::view::SortSpec {
    key: pr_core::library::view::SortKey::Rating,
    descending: false,
};

#[test]
fn an_undo_is_not_placed_while_the_survey_is_open() {
    let mut rig = sorted_after_a_move(BY_RATING);
    rig.env.vm.undo();
    rig.env.settle_holding("everything but the index", &[INDEX], |_| false);
    assert_eq!(rig.listed(), ["2.jpg", "3.jpg", "1.jpg", "4.jpg"], "not read yet");
    rig.env.vm.open_survey();
    rig.env.settle_holding("everything but the index", &[INDEX], |_| false);
    assert!(rig.env.vm.survey().is_open());
    rig.env.settle();
    assert!(rig.env.vm.survey().is_open());
    assert_eq!(rig.listed(), ["2.jpg", "3.jpg", "1.jpg", "4.jpg"]);
}

#[test]
fn a_placed_photo_reports_a_changed_list() {
    let mut rig = sorted_after_a_move(BY_RATING);
    rig.env.vm.undo();
    rig.env.settle_holding("everything but the index", &[INDEX], |_| false);
    let changes = rig.env.settle();
    assert_eq!(rig.listed(), ["3.jpg", "1.jpg", "4.jpg", "2.jpg"]);
    assert!(changes.catalog_changed, "the list is shown anew");
    assert_eq!(
        rig.env
            .vm
            .catalog()
            .current()
            .map(|entry| MainEnv::leaf(entry.path()))
            .as_deref(),
        Some("2.jpg")
    );
}
