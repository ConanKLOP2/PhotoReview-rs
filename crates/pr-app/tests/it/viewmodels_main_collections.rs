//! Collections and the Quick Collection of `MainViewModel` (`docs/LIGHTROOM-PLAN.md`, L8) on files under a `TempRoot`.
//! Rust-only, no C# counterpart. A held "FileAction" job is a file operation still on its way.

use crate::support;

use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use pr_app::coordinators::metadata_index::{MetadataSource, PreloadGate};
use pr_app::localization::feature_texts::{self, FeatureText};
use pr_app::menus::collections::CollectionAction;
use pr_core::io::physical::PhysicalFileSystem;
use pr_core::library::collections::{CollectionStore, QUICK_COLLECTION};
use pr_core::library::json_store::StoreError;
use pr_core::library::meta::{ExifMeta, XmpMeta};
use pr_core::metadata::LabelNames;
use pr_core::model::RawPairMode;
use support::main_env::{EnvOptions, MainEnv};
use support::preview_fakes::lock;

struct Rig {
    env: MainEnv,
    store: Arc<CollectionStore>,
    folder: String,
}

impl Rig {
    fn with(files: &[&str], options: EnvOptions) -> Self {
        let mut env = MainEnv::with_options(options);
        let file = env.root.join("data").join("collections.json");
        let store = Arc::new(CollectionStore::new(Arc::new(PhysicalFileSystem), file));
        env.vm.set_collection_store(Arc::clone(&store));
        let (folder, _) = env.images("album", files);
        env.open(&folder);
        Self { env, store, folder }
    }

    fn new() -> Self {
        Self::with(&["1.jpg", "2.jpg"], EnvOptions::default())
    }

    fn damage(&self) {
        let data = self.env.root.join("data");
        std::fs::create_dir_all(&data).expect("data folder");
        std::fs::write(data.join("collections.json"), "{").expect("write");
    }

    fn exists(&self, relative: &str) -> bool {
        Path::new(&self.folder).join(relative).exists()
    }

    /// `name: member file names`, in file order.
    fn contents(&self) -> Vec<String> {
        self.store
            .load()
            .expect("load")
            .into_iter()
            .map(|collection| {
                let members: Vec<String> = collection.members.iter().map(|member| MainEnv::leaf(member)).collect();
                format!("{}: {}", collection.name, members.join(","))
            })
            .collect()
    }

    /// `member` of the photo on screen and `in_folder`, for each collection of the menu.
    fn menu_counts(&self) -> Vec<(bool, usize)> {
        let state = self.env.vm.collection_menu_state().expect("menu");
        state.items.iter().map(|item| (item.member, item.in_folder)).collect()
    }

    fn badge(&self) -> String {
        self.env.vm.overlay_model().metadata_badge_text
    }

    fn choose(&mut self, action: &CollectionAction) {
        let state = self.env.vm.collection_menu_state().expect("menu");
        self.env
            .vm
            .apply_collection_action(&state.photo, state.folder_epoch, action);
        self.env.settle();
    }

    fn answer(&self, name: Option<&str>) {
        *lock(&self.env.dialog.text_answer) = name.map(str::to_owned);
    }
}

fn not_saved() -> String {
    feature_texts::english(FeatureText::CollectionsNotSaved {
        detail: &pr_app::localization::store_texts::detail("en", &StoreError::Damaged.to_string(), "collections.json"),
    })
}

#[test]
fn the_key_puts_the_photo_into_the_quick_collection_and_takes_it_out_again() {
    let mut rig = Rig::new();

    rig.env.vm.toggle_quick_collection();
    rig.env.settle();
    assert_eq!(rig.contents(), ["Quick Collection: 1.jpg"]);
    assert_eq!(rig.badge(), "◆ Quick Collection", "rating is off");
    assert_eq!(
        rig.env.vm.status_text(),
        feature_texts::english(FeatureText::CollectionAdded {
            name: "Quick Collection",
            file: "1.jpg"
        })
    );

    rig.env.vm.toggle_quick_collection();
    rig.env.settle();
    assert_eq!(rig.contents(), ["Quick Collection: "]);
    assert_eq!(rig.badge(), "");
}

#[test]
fn a_toggle_updates_the_member_and_the_count_of_the_folder() {
    let mut rig = Rig::new();
    rig.answer(Some("Trip"));
    rig.choose(&CollectionAction::New);
    assert_eq!(
        rig.menu_counts(),
        [(false, 0), (false, 0)],
        "no collection has a member"
    );

    rig.env.vm.toggle_quick_collection();
    rig.env.settle();
    assert_eq!(rig.menu_counts(), [(true, 1), (false, 0)]);

    rig.env.vm.toggle_quick_collection();
    rig.env.settle();
    assert_eq!(rig.menu_counts(), [(false, 0), (false, 0)]);
}

#[test]
fn fast_keys_are_written_in_their_order() {
    let mut rig = Rig::new();

    rig.env.vm.toggle_quick_collection();
    rig.env.vm.toggle_quick_collection();
    rig.env.vm.toggle_quick_collection();
    rig.env.settle();

    assert_eq!(rig.contents(), ["Quick Collection: 1.jpg"]);
}

#[test]
fn both_files_of_a_capture_pair_are_members() {
    let options = EnvOptions {
        settings: Box::new(|settings| {
            settings.raw_support_enabled = true;
            settings.raw_pair_mode = RawPairMode::PreferJpeg;
        }),
        ..EnvOptions::default()
    };
    let mut rig = Rig::with(&["1.jpg", "1.cr3"], options);

    rig.env.vm.toggle_quick_collection();
    rig.env.settle();

    assert_eq!(rig.contents(), ["Quick Collection: 1.jpg,1.cr3"]);
    assert_eq!(rig.menu_counts(), [(true, 1)], "a capture counts once");
}

#[test]
fn a_change_another_window_made_shows_when_the_folder_is_opened_again() {
    let mut rig = Rig::new();
    let first = Path::new(&rig.folder).join("1.jpg").to_string_lossy().into_owned();
    rig.store.add(QUICK_COLLECTION, &[first]).expect("add");

    rig.env.open(&rig.folder.clone());

    assert_eq!(rig.badge(), "◆ Quick Collection");
}

#[test]
fn a_toggle_that_cannot_be_written_is_told() {
    let mut rig = Rig::new();
    rig.damage();

    rig.env.vm.toggle_quick_collection();
    rig.env.settle();

    assert_eq!(rig.env.vm.status_text(), not_saved());
}

#[test]
fn a_member_that_cannot_follow_a_move_is_told_and_the_move_stands() {
    let mut rig = Rig::new();
    rig.damage();

    rig.env.vm.run_action(0); // move 1.jpg to Sorted
    rig.env.settle();

    assert!(rig.exists("Sorted/1.jpg"));
    assert_eq!(rig.env.vm.status_text(), not_saved());
}

#[test]
fn a_key_during_a_rename_adds_the_new_name() {
    let mut rig = Rig::new();
    rig.env.vm.rename_current("9");
    rig.env
        .settle_holding("everything but the file operation", &["FileAction"], |_| false);

    rig.env.vm.toggle_quick_collection();
    rig.env.settle();

    assert_eq!(rig.contents(), ["Quick Collection: 9.jpg"]);
}

#[test]
fn a_key_before_a_waiting_move_adds_the_photo_where_it_went() {
    let mut rig = Rig::new();
    rig.env.vm.run_action(1); // copy 1.jpg: holds the gate, so the toggle and the move wait
    rig.env.vm.toggle_quick_collection();
    rig.env.vm.run_action(0); // move 1.jpg
    rig.env.settle();

    assert!(rig.exists("Sorted/1.jpg"));
    let members = rig.store.load().expect("load").remove(0).members;
    assert_eq!(members.len(), 1);
    assert!(members[0].contains("Sorted"), "{members:?}");
}

#[test]
fn a_window_close_waits_for_the_write_and_shows_what_failed() {
    let mut rig = Rig::new();
    rig.damage();
    rig.env.vm.toggle_quick_collection();

    assert!(rig.env.vm.defer_close_for_file_action());
    let ran = Arc::new(AtomicBool::new(false));
    let flag = Arc::clone(&ran);
    assert!(
        !rig.env
            .vm
            .when_file_action_idle(Box::new(move || flag.store(true, Ordering::SeqCst)))
    );
    assert!(!ran.load(Ordering::SeqCst));
    rig.env.settle();

    assert!(ran.load(Ordering::SeqCst));
    let errors = lock(&rig.env.dialog.errors).clone();
    assert_eq!(errors.len(), 1);
    assert_eq!(errors[0].1, not_saved());
}

#[test]
fn collections_are_made_renamed_and_deleted_from_the_menu() {
    let mut rig = Rig::new();
    let taken = |name| feature_texts::english(FeatureText::CollectionExists { name });

    rig.answer(None);
    rig.choose(&CollectionAction::New);
    assert!(rig.contents().is_empty(), "cancelled");

    rig.answer(Some("  Trip\u{7} "));
    rig.choose(&CollectionAction::New);
    rig.choose(&CollectionAction::Toggle("Trip".to_owned()));
    assert_eq!(rig.contents(), ["Trip: 1.jpg"]);

    rig.answer(Some("trip"));
    rig.choose(&CollectionAction::New);
    assert_eq!(rig.env.vm.status_text(), taken("trip"));

    rig.answer(Some("quick collection"));
    rig.choose(&CollectionAction::Rename("Trip".to_owned()));
    assert_eq!(rig.env.vm.status_text(), taken("quick collection"));

    rig.answer(Some("Holiday"));
    rig.choose(&CollectionAction::Rename("Trip".to_owned()));
    assert_eq!(rig.contents(), ["Holiday: 1.jpg"]);
    assert_eq!(lock(&rig.env.dialog.text_prompts).last().expect("prompt").1, "Trip");

    rig.env.dialog.confirm_answer.store(false, Ordering::SeqCst);
    rig.choose(&CollectionAction::Delete("Holiday".to_owned()));
    assert_eq!(rig.contents(), ["Holiday: 1.jpg"]);

    rig.env.dialog.confirm_answer.store(true, Ordering::SeqCst);
    rig.choose(&CollectionAction::Delete("Holiday".to_owned()));
    assert!(rig.contents().is_empty());
}

#[test]
fn a_choice_of_an_old_menu_changes_nothing() {
    let mut rig = Rig::new();
    let state = rig.env.vm.collection_menu_state().expect("menu");
    let toggle = CollectionAction::Toggle(QUICK_COLLECTION.to_owned());

    rig.env
        .vm
        .apply_collection_action(&state.photo, state.folder_epoch - 1, &toggle);
    rig.env.vm.next();
    rig.env.settle();
    rig.env
        .vm
        .apply_collection_action(&state.photo, state.folder_epoch, &toggle);
    rig.env.settle();

    assert!(rig.contents().is_empty());
}

/// Presses nothing: runs everything but the collection job, so a toggle stays "on its worker".
fn settle_with_the_toggle_running(rig: &mut Rig) {
    rig.env
        .settle_holding("everything but the collections job", &["collections"], |_| false);
}

#[test]
fn a_move_waits_for_a_running_toggle_and_the_member_follows() {
    let mut rig = Rig::new();
    rig.env.vm.toggle_quick_collection();
    rig.env.vm.run_action(0); // move 1.jpg
    settle_with_the_toggle_running(&mut rig);
    assert!(rig.exists("1.jpg"), "the move must not overtake the toggle");

    rig.env.settle();

    assert!(rig.exists("Sorted/1.jpg"));
    let members = rig.store.load().expect("load").remove(0).members;
    assert_eq!(members.len(), 1);
    assert!(members[0].contains("Sorted"), "{members:?}");
}

#[test]
fn a_move_waits_for_a_running_removal_and_the_old_path_is_not_added_back() {
    let mut rig = Rig::new();
    rig.env.vm.toggle_quick_collection();
    rig.env.settle();

    rig.env.vm.toggle_quick_collection();
    rig.env.vm.run_action(0); // move 1.jpg
    settle_with_the_toggle_running(&mut rig);
    assert!(rig.exists("1.jpg"));
    rig.env.settle();

    assert!(rig.exists("Sorted/1.jpg"));
    assert_eq!(rig.contents(), ["Quick Collection: "]);
}

#[test]
fn an_undo_waits_for_a_running_toggle() {
    let mut rig = Rig::new();
    rig.env.vm.run_action(0); // move 1.jpg
    rig.env.settle();

    rig.env.vm.toggle_quick_collection();
    rig.env.vm.undo();
    settle_with_the_toggle_running(&mut rig);
    assert!(rig.exists("Sorted/1.jpg"), "the undo must not overtake the toggle");
    rig.env.settle();

    assert!(rig.exists("1.jpg"));
    assert_eq!(rig.contents(), ["Quick Collection: 2.jpg"]);
}

#[test]
fn a_collection_another_window_deleted_is_not_made_again() {
    let mut rig = Rig::new();
    rig.answer(Some("Trip"));
    rig.choose(&CollectionAction::New);
    assert!(rig.store.delete("Trip").expect("delete"));

    rig.choose(&CollectionAction::Toggle("Trip".to_owned()));

    assert!(rig.contents().is_empty());
    assert_eq!(
        rig.env.vm.status_text(),
        feature_texts::english(FeatureText::CollectionGone { name: "Trip" })
    );
    let state = rig.env.vm.collection_menu_state().expect("menu");
    assert_eq!(state.items.len(), 1, "the list was read again");
}

#[test]
fn a_rename_of_a_collection_another_window_deleted_says_so() {
    let mut rig = Rig::new();
    rig.answer(Some("Trip"));
    rig.choose(&CollectionAction::New);
    assert!(rig.store.delete("Trip").expect("delete"));

    rig.answer(Some("Holiday"));
    rig.choose(&CollectionAction::Rename("Trip".to_owned()));

    assert!(rig.contents().is_empty());
    assert_eq!(
        rig.env.vm.status_text(),
        feature_texts::english(FeatureText::CollectionGone { name: "Trip" })
    );
}

#[test]
fn the_name_box_of_a_new_collection_has_no_menu_ellipsis() {
    let mut rig = Rig::new();
    rig.answer(None);

    rig.choose(&CollectionAction::New);

    let title = lock(&rig.env.dialog.text_prompts).last().expect("prompt").0.clone();
    assert_eq!(title, feature_texts::english(FeatureText::NewCollectionTitle));
    assert!(!title.ends_with('…'), "{title}");
}

/// An index that knows nothing: a collection view needs no value.
struct NoValues;

impl MetadataSource for NoValues {
    fn exif(&self, _photo: &str) -> Option<ExifMeta> {
        None
    }

    fn label_names(&self) -> LabelNames {
        LabelNames::default()
    }

    fn xmp(&self, _photo: &str, _names: &LabelNames) -> XmpMeta {
        XmpMeta::default()
    }
}

impl PreloadGate for NoValues {
    fn wait_idle(&self, _timeout: Duration) -> bool {
        true
    }
}

#[test]
fn a_photo_counts_once_for_its_collection_shown_or_hidden() {
    let options = EnvOptions {
        settings: Box::new(|settings| {
            settings.raw_support_enabled = true;
            settings.raw_pair_mode = RawPairMode::PreferJpeg;
        }),
        ..EnvOptions::default()
    };
    let mut rig = Rig::with(&["1.jpg", "1.cr3", "2.jpg", "3.jpg"], options);
    let path = |name: &str| Path::new(&rig.folder).join(name).to_string_lossy().into_owned();
    rig.store.add("pair", &[path("1.jpg"), path("1.cr3")]).expect("add");
    rig.store
        .add("trip", &[path("1.cr3"), path("3.jpg"), path("..\\other\\9.jpg")])
        .expect("add");
    rig.env.vm.set_metadata_index(Arc::new(NoValues), Arc::new(NoValues));
    rig.env.open(&rig.folder.clone());

    let counts = |rig: &Rig| -> Vec<(String, usize)> {
        let list = rig.env.vm.collection_list().expect("a list");
        list.items.into_iter().map(|item| (item.name, item.in_folder)).collect()
    };
    let expected = |pair: usize, trip: usize| {
        vec![
            (QUICK_COLLECTION.to_owned(), 0),
            ("pair".to_owned(), pair),
            ("trip".to_owned(), trip),
        ]
    };
    assert_eq!(counts(&rig), expected(1, 2));

    rig.env.vm.show_collection(Some("trip".to_owned()));
    rig.env.settle();
    assert_eq!(rig.env.vm.catalog().hidden_count(), 1, "2.jpg");
    assert_eq!(counts(&rig), expected(1, 2));

    rig.env.vm.show_collection(Some("pair".to_owned()));
    rig.env.settle();
    assert_eq!(
        rig.env.vm.catalog().hidden_count(),
        2,
        "3.jpg is a hidden member of trip"
    );
    assert_eq!(counts(&rig), expected(1, 2));

    rig.env.vm.clear_library_view();
    rig.env.settle();
    rig.env.vm.last();
    rig.env.settle();
    rig.env.vm.recycle(); // 3.jpg
    rig.env.settle();
    assert!(!rig.exists("3.jpg"));
    assert_eq!(counts(&rig), expected(1, 1));
}
