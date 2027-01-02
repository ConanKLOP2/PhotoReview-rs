//! `B` and the collections of the panel on the selected photos, their Undo, and which Undo Ctrl+Z takes
//! (ADR-D-2026-12-24, multi-select, D17). Rust-only, no C# counterpart. Temporary photos and fakes only; a held
//! "collections" job is a write still on its way.

use crate::support;

use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use pr_app::coordinators::develop::{EditAnswer, EditHandle, EditSource, render_platform_image};
use pr_app::coordinators::file_action_gate::GateTurn;
use pr_app::coordinators::metadata::{MetadataFailure, MetadataWriter};
use pr_app::input::review_command::ReviewCommand;
use pr_app::localization::batch_collection_texts as texts;
use pr_app::localization::batch_texts;
use pr_app::localization::feature_texts::{self, FeatureText};
use pr_app::menus::collections::CollectionAction;
use pr_app::viewmodels::main::WorkspaceStore;
use pr_app::workspace::layout::{WorkspaceModule, WorkspaceView};
use pr_core::edit::recipe::EditRecipe;
use pr_core::edit::store::Fingerprint;
use pr_core::io::physical::PhysicalFileSystem;
use pr_core::library::collections::{CollectionStore, QUICK_COLLECTION};
use pr_core::library::json_store::StoreError;
use pr_core::metadata::{Rating, Replaced, XmpChange};
use pr_core::model::RawPairMode;
use pr_core::settings::workspace_settings::{LayoutChoice, WorkspaceSettings};
use pr_core::sync::CancelToken;
use support::main_env::{EnvOptions, MainEnv};
use support::preview_fakes::lock;

const NAMES: [&str; 3] = ["a.jpg", "b.jpg", "c.jpg"];
const QUICK: &str = "Quick Collection";

struct NoStore;

impl WorkspaceStore for NoStore {
    fn save(&self, _value: &WorkspaceSettings) -> io::Result<()> {
        Ok(())
    }
}

/// Writes nothing and counts the writes.
#[derive(Default)]
struct Writer(Mutex<usize>);

impl MetadataWriter for Writer {
    fn write(
        &self,
        _photo: &str,
        change: &XmpChange,
        _expected: Option<&XmpChange>,
    ) -> Result<Replaced, MetadataFailure> {
        *lock(&self.0) += 1;
        Ok(Replaced::Value {
            previous: stars(1),
            written: change.clone(),
        })
    }
}

struct Edits;

impl EditSource for Edits {
    fn lookup(&self, _photo: &str) -> EditAnswer {
        EditAnswer::Unchanged
    }

    fn reset(&self) {}

    fn open(&self, _photo: &str) -> Result<EditHandle, String> {
        Ok(EditHandle {
            recipe: EditRecipe::default(),
            fingerprint: Fingerprint {
                hash: [0; 32],
                length: 1,
            },
        })
    }

    fn save(&self, _photo: &str, _handle: &EditHandle) -> Result<(), StoreError> {
        Ok(())
    }
}

fn stars(value: u8) -> XmpChange {
    XmpChange::Rating(Rating::new(value).expect("stars"))
}

struct Rig {
    env: MainEnv,
    store: Arc<CollectionStore>,
    file: PathBuf,
    writer: Arc<Writer>,
    folder: String,
}

impl Rig {
    /// `files` opened in the grid of the workspace, a capture pair shown as its JPEG.
    fn with(files: &[&str]) -> Self {
        let mut env = MainEnv::with_options(EnvOptions {
            settings: Box::new(|settings| {
                settings.raw_support_enabled = true;
                settings.raw_pair_mode = RawPairMode::PreferJpeg;
            }),
            ..EnvOptions::default()
        });
        env.vm.set_workspace_store(
            Arc::new(NoStore),
            WorkspaceSettings {
                layout: LayoutChoice::Workspace,
                ..WorkspaceSettings::default()
            },
        );
        let file = env.root.join("data").join("collections.json");
        let store = Arc::new(CollectionStore::new(Arc::new(PhysicalFileSystem), file.clone()));
        env.vm.set_collection_store(Arc::clone(&store));
        let writer = Arc::new(Writer::default());
        env.vm.set_metadata_writer(writer.clone(), true);
        env.vm.set_develop(Arc::new(Edits), Arc::new(render_platform_image));
        let (folder, _) = env.images("album", files);
        env.open(&folder);
        env.vm.show_view(WorkspaceView::Grid);
        env.settle();
        Self {
            env,
            store,
            file,
            writer,
            folder,
        }
    }

    fn new() -> Self {
        Self::with(&NAMES)
    }

    fn path(&self, name: &str) -> String {
        Path::new(&self.folder).join(name).to_string_lossy().into_owned()
    }

    fn select_all(&mut self) {
        self.env.vm.select_all_shown();
        self.env.settle();
    }

    fn clear_selection(&mut self) {
        self.env.vm.apply_workspace_command(ReviewCommand::WORKSPACE_ESCAPE);
        assert_eq!(self.env.vm.selected_count(), 0);
    }

    /// The `B` key and everything it starts.
    fn b(&mut self) {
        self.env.vm.toggle_quick_collection();
        self.env.settle();
    }

    /// The panel or menu entry of the collection `name`.
    fn choose(&mut self, action: &CollectionAction) {
        let photo = self.env.vm.catalog().current().expect("a photo").path().to_owned();
        let epoch = self.env.vm.folder_load_epoch();
        self.env.vm.apply_collection_action(&photo, epoch, action);
        self.env.settle();
    }

    fn rate(&mut self, value: u8) {
        self.env
            .vm
            .apply_metadata_command(ReviewCommand::metadata(&stars(value), false).expect("a command"));
        self.env.settle();
    }

    fn undo(&mut self) {
        self.env.vm.undo();
        self.env.settle();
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

    fn confirmations(&self) -> Vec<String> {
        lock(&self.env.dialog.confirmations)
            .iter()
            .map(|(_, message)| message.clone())
            .collect()
    }

    fn writes(&self) -> usize {
        *lock(&self.writer.0)
    }
}

#[test]
fn b_adds_both_files_of_a_pair_and_the_undo_leaves_the_old_member() {
    let mut rig = Rig::with(&["a.jpg", "a.cr3", "b.jpg", "c.jpg"]);
    let old = rig.path("b.jpg");
    rig.store.add(QUICK_COLLECTION, &[old]).expect("add");
    rig.select_all();
    assert_eq!(rig.env.vm.selected_count(), 3);

    rig.b();

    assert_eq!(rig.confirmations(), [texts::confirm("en", QUICK, 3, 4)]);
    assert_eq!(rig.contents(), ["Quick Collection: b.jpg,a.jpg,a.cr3,c.jpg"]);
    assert_eq!(rig.env.vm.status_text(), texts::added("en", QUICK, 2, 3));
    assert_eq!(rig.env.vm.selected_count(), 3);

    rig.undo();

    assert_eq!(rig.confirmations()[1], texts::confirm_undo("en", QUICK, 2));
    assert_eq!(rig.contents(), ["Quick Collection: b.jpg"]);
    assert_eq!(rig.env.vm.status_text(), texts::removed("en", QUICK, 2));
    assert!(!rig.env.vm.is_file_action_in_progress());

    rig.undo();
    assert_eq!(rig.confirmations().len(), 2, "one level");
}

#[test]
fn b_only_adds_and_makes_the_quick_collection() {
    let mut rig = Rig::new();
    assert!(!rig.file.exists());
    rig.select_all();

    rig.b();
    rig.b();

    assert_eq!(rig.contents(), ["Quick Collection: a.jpg,b.jpg,c.jpg"]);
    assert_eq!(rig.env.vm.status_text(), texts::added("en", QUICK, 0, 3));

    // The batch that added nothing is said first and leaves the Undo of the one before.
    rig.undo();
    assert_eq!(rig.env.vm.status_text(), batch_texts::nothing_to_undo("en"));
    assert_eq!(rig.contents(), ["Quick Collection: a.jpg,b.jpg,c.jpg"]);
    rig.undo();
    assert_eq!(rig.contents(), ["Quick Collection: "]);
}

#[test]
fn a_no_writes_nothing() {
    let mut rig = Rig::new();
    rig.select_all();
    rig.env.dialog.confirm_answer.store(false, Ordering::SeqCst);

    rig.b();

    assert_eq!(rig.confirmations().len(), 1);
    assert!(!rig.file.exists());
}

#[test]
fn a_no_to_the_undo_keeps_it_on_offer() {
    let mut rig = Rig::new();
    rig.select_all();
    rig.b();
    rig.env.dialog.confirm_answer.store(false, Ordering::SeqCst);

    rig.undo();
    assert_eq!(rig.contents(), ["Quick Collection: a.jpg,b.jpg,c.jpg"]);
    assert!(!rig.env.vm.is_file_action_in_progress());

    rig.env.dialog.confirm_answer.store(true, Ordering::SeqCst);
    rig.undo();
    assert_eq!(rig.contents(), ["Quick Collection: "]);
}

#[test]
fn another_folder_while_the_question_is_open_adds_nothing() {
    let mut rig = Rig::new();
    rig.select_all();
    let clock = Arc::clone(&rig.env.clock);
    *lock(&rig.env.dialog.on_confirm) = Some(Box::new(move || {
        clock.next_folder();
    }));

    rig.b();

    assert!(!rig.file.exists());
    assert_eq!(rig.env.vm.status_text(), texts::list_changed("en"));
}

#[test]
fn a_busy_gate_changes_nothing() {
    let mut rig = Rig::new();
    rig.select_all();
    let held: Arc<Mutex<Option<GateTurn>>> = Arc::default();
    let slot = Arc::clone(&held);
    rig.env.gate.run_queued(move |turn| *lock(&slot) = Some(turn));

    rig.env.vm.toggle_quick_collection();

    assert_eq!(rig.env.vm.status_text(), rig.env.text("core.undo.busy"));
    assert_eq!(rig.confirmations(), Vec::<String>::new());
    lock(&held).take().expect("the held turn").finish();
    rig.env.settle();
    assert!(!rig.file.exists());
}

#[test]
fn a_collection_of_the_panel_only_gains_members_and_a_gone_one_is_not_made() {
    let mut rig = Rig::new();
    let member = rig.path("b.jpg");
    rig.store.add("Trip", &[member]).expect("add");
    rig.select_all();
    let trip = CollectionAction::Toggle("Trip".to_owned());

    rig.choose(&trip);
    rig.choose(&trip);
    assert_eq!(rig.contents(), ["Trip: b.jpg,a.jpg,c.jpg"]);

    rig.choose(&CollectionAction::Toggle("Nope".to_owned()));
    assert_eq!(rig.contents(), ["Trip: b.jpg,a.jpg,c.jpg"]);
    assert_eq!(
        rig.env.vm.status_text(),
        feature_texts::english(FeatureText::CollectionGone { name: "Nope" })
    );
}

#[test]
fn ctrl_z_and_a_window_close_wait_out_the_write() {
    let mut rig = Rig::new();
    rig.select_all();
    rig.env.vm.toggle_quick_collection();

    rig.env.vm.undo();
    assert_eq!(rig.env.vm.status_text(), rig.env.text("core.undo.busy"));
    assert!(rig.env.vm.defer_close_for_file_action());
    rig.env.settle();

    assert_eq!(rig.confirmations().len(), 1);
    assert_eq!(rig.contents(), ["Quick Collection: a.jpg,b.jpg,c.jpg"]);
}

#[test]
fn a_collection_batch_newer_than_a_rating_batch_is_taken_back_first() {
    let mut rig = Rig::new();
    rig.select_all();
    rig.rate(3);
    rig.b();

    rig.undo();
    assert_eq!(rig.contents(), ["Quick Collection: "]);
    assert_eq!(rig.writes(), 3, "the rating stays");

    rig.undo();
    assert_eq!(rig.writes(), 6);
}

#[test]
fn a_rating_batch_newer_than_a_collection_batch_is_taken_back_first() {
    let mut rig = Rig::new();
    rig.select_all();
    rig.b();
    rig.rate(3);

    rig.undo();
    assert_eq!(rig.writes(), 6);
    assert_eq!(rig.contents(), ["Quick Collection: a.jpg,b.jpg,c.jpg"]);

    rig.undo();
    assert_eq!(rig.contents(), ["Quick Collection: "]);
}

#[test]
fn a_single_rating_is_ordered_against_a_collection_batch_on_both_sides() {
    let mut rig = Rig::new();
    rig.rate(3);
    rig.select_all();
    rig.b();

    rig.undo();
    assert_eq!(rig.contents(), ["Quick Collection: "], "the batch came later");
    assert_eq!(rig.writes(), 1);

    rig.b();
    rig.clear_selection();
    rig.rate(4);
    rig.undo();
    assert_eq!(rig.writes(), 3, "two ratings and one Undo");
    assert_eq!(rig.contents(), ["Quick Collection: a.jpg,b.jpg,c.jpg"]);
}

#[test]
fn a_delete_and_a_collection_batch_are_taken_back_newest_first() {
    let mut rig = Rig::new();
    rig.env.vm.recycle();
    rig.env.settle();
    rig.select_all();
    rig.b();

    rig.undo();
    assert_eq!(rig.env.bin.restore_calls(), 0);
    assert_eq!(rig.contents(), ["Quick Collection: "]);
    rig.undo();
    assert_eq!(rig.env.bin.restore_calls(), 1);

    rig.select_all();
    rig.b();
    rig.clear_selection();
    rig.env.vm.recycle();
    rig.env.settle();
    let questions = rig.confirmations().len();
    rig.undo();
    assert_eq!(rig.env.bin.restore_calls(), 2);
    assert_eq!(rig.confirmations().len(), questions, "the collection batch stays");
}

#[test]
fn the_undo_follows_a_renamed_member() {
    let mut rig = Rig::new();
    rig.select_all();
    rig.b();
    rig.clear_selection();
    rig.env.vm.rename_current("z");
    rig.env.settle();
    // A newer file action takes the Undo slot of the rename, and is taken back first.
    rig.env.vm.recycle();
    rig.env.settle();
    rig.undo();

    rig.undo();

    assert_eq!(rig.contents(), ["Quick Collection: "]);
}

#[test]
fn a_later_single_toggle_drops_the_undo() {
    let mut rig = Rig::new();
    rig.select_all();
    rig.b();
    rig.clear_selection();
    rig.b();

    rig.undo();

    assert_eq!(rig.confirmations().len(), 1);
    assert_eq!(rig.contents(), ["Quick Collection: b.jpg,c.jpg"]);
}

#[test]
fn a_single_toggle_pressed_while_the_batch_is_written_drops_its_undo() {
    let mut rig = Rig::new();
    rig.select_all();
    rig.env.vm.toggle_quick_collection();
    rig.clear_selection();
    rig.b();

    rig.undo();

    assert_eq!(rig.confirmations().len(), 1);
    assert_eq!(rig.contents(), ["Quick Collection: b.jpg,c.jpg"]);
}

#[test]
fn a_later_edit_drops_the_undo() {
    let mut rig = Rig::new();
    rig.select_all();
    rig.b();
    rig.env
        .vm
        .set_edit_delay(Arc::new(|_: Duration, cancel: &CancelToken| !cancel.is_canceled()));
    rig.env.vm.show_module(WorkspaceModule::Develop);
    rig.env.settle();
    assert!(rig.env.vm.edit_recipe().is_some(), "the edit is open");
    rig.env.vm.edit_adjust(1, false);
    rig.env.settle();
    rig.env.vm.show_view(WorkspaceView::Grid);
    rig.env.settle();

    rig.undo();

    assert_eq!(rig.confirmations().len(), 1);
    assert_eq!(rig.contents(), ["Quick Collection: a.jpg,b.jpg,c.jpg"]);
}

#[test]
fn the_undo_follows_a_renamed_collection_and_a_deleted_one_has_none() {
    let mut rig = Rig::new();
    rig.store.create("Trip").expect("create");
    rig.select_all();
    rig.choose(&CollectionAction::Toggle("Trip".to_owned()));
    *lock(&rig.env.dialog.text_answer) = Some("Tour".to_owned());
    rig.choose(&CollectionAction::Rename("Trip".to_owned()));

    rig.undo();
    assert_eq!(rig.contents(), ["Tour: "]);

    rig.choose(&CollectionAction::Toggle("Tour".to_owned()));
    rig.choose(&CollectionAction::Delete("Tour".to_owned()));
    let questions = rig.confirmations().len();
    rig.undo();
    assert_eq!(rig.confirmations().len(), questions);
}

#[test]
fn an_undo_that_could_not_be_written_stays_on_offer() {
    let mut rig = Rig::new();
    rig.select_all();
    rig.b();
    let saved = std::fs::read(&rig.file).expect("read");
    std::fs::write(&rig.file, "{").expect("damage");

    rig.undo();
    assert_eq!(
        rig.env.vm.status_text(),
        feature_texts::english(FeatureText::CollectionsNotSaved {
            detail: &pr_app::localization::store_texts::detail(
                "en",
                &StoreError::Damaged.to_string(),
                "collections.json"
            ),
        })
    );

    std::fs::write(&rig.file, saved).expect("repair");
    rig.undo();
    assert_eq!(rig.contents(), ["Quick Collection: "]);
}

#[test]
fn an_undo_that_failed_twice_no_longer_hides_the_older_one() {
    let mut rig = Rig::new();
    rig.env.vm.recycle();
    rig.env.settle();
    rig.select_all();
    rig.b();
    let saved = std::fs::read(&rig.file).expect("read");
    std::fs::write(&rig.file, "{").expect("damage");

    rig.undo();
    rig.undo();
    assert_eq!(rig.confirmations().len(), 3);
    assert_eq!(rig.env.bin.restore_calls(), 0);

    std::fs::write(&rig.file, saved).expect("repair");
    rig.undo();

    assert_eq!(rig.env.bin.restore_calls(), 1);
    assert_eq!(rig.confirmations().len(), 3, "the batch is not asked about again");
    assert_eq!(rig.contents(), ["Quick Collection: b.jpg,c.jpg"]);
}
