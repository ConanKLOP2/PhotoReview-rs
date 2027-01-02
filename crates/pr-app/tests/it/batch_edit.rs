//! Paste and presets on the selected photos, and their Undo (ADR-D-2026-12-24, multi-select). Rust-only, no C#
//! counterpart. Temporary photos, a fake store of edits and a fake exporter; a held "PhotoReviewRs.BatchEdit" job is a
//! batch not written yet.

use crate::support;
use crate::video_refusals::show_videos;

use std::collections::HashMap;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, Weak};

use pr_app::coordinators::develop::{
    EditAnswer, EditHandle, EditLook, EditSource, StoreEditSource, render_platform_image,
};
use pr_app::coordinators::export::{ExportFailure, ExportRequest, ExportStage, Exported, JpegExporter};
use pr_app::input::review_command::ReviewCommand;
use pr_app::localization::{batch_edit_texts, batch_texts, cull_action_texts, video_texts};
use pr_app::menus::edit::EditAction;
use pr_app::viewmodels::main::{AppBackupHost, SelectKind, WorkspaceStore};
use pr_app::workspace::layout::WorkspaceView;
use pr_core::edit::local::Locals;
use pr_core::edit::preset::PresetValues;
use pr_core::edit::recipe::{CropRecipe, DevelopTone, EditRecipe, Geometry, Grain, LensRecipe, Perspective, RawRecipe};
use pr_core::edit::store::{EditBatch, EditFailure, EditTarget, EditUpdate, Fingerprint, PhotoIdentity};
use pr_core::io::physical::PhysicalFileSystem;
use pr_core::library::collections::CollectionStore;
use pr_core::library::json_store::StoreError;
use pr_core::output::app_backup::{BackupError, ExportReport, MergeReport, Plan, PrefixChange};
use pr_core::settings::workspace_settings::{LayoutChoice, WorkspaceSettings};
use pr_core::sync::CancelToken;
use pr_test_support::TempRoot;
use support::main_env::MainEnv;
use support::preview_fakes::lock;

const WORKER: &str = "PhotoReviewRs.BatchEdit";
const NAMES: [&str; 4] = ["0.jpg", "1.jpg", "2.jpg", "3.jpg"];

struct NoStore;

impl WorkspaceStore for NoStore {
    fn save(&self, _value: &WorkspaceSettings) -> io::Result<()> {
        Ok(())
    }
}

/// The edits in memory, by file name.
#[derive(Default)]
struct Edits {
    recipes: Mutex<HashMap<String, EditRecipe>>,
    writes: AtomicUsize,
    /// File names whose identity cannot be read.
    unreadable: Mutex<Vec<&'static str>>,
    /// Every write of many fails.
    fail_writes: AtomicBool,
    /// The recipes a write of many answers with carry local adjustments of their own, watched in `attached`.
    attach_locals: AtomicBool,
    attached: Mutex<Vec<Weak<Locals>>>,
    /// Every [`EditSource::set_low_resource`].
    low_resource: Mutex<Vec<bool>>,
}

impl Edits {
    fn recipe(&self, name: &str) -> EditRecipe {
        lock(&self.recipes).get(name).cloned().unwrap_or_default()
    }

    fn set(&self, name: &str, recipe: EditRecipe) {
        lock(&self.recipes).insert(name.to_owned(), recipe);
    }

    fn writes(&self) -> usize {
        self.writes.load(Ordering::SeqCst)
    }
}

const FINGERPRINT: Fingerprint = Fingerprint {
    hash: [0; 32],
    length: 1,
};

impl EditSource for Edits {
    fn lookup(&self, photo: &str) -> EditAnswer {
        let look = EditLook::of(&self.recipe(&MainEnv::leaf(photo)));
        if look.is_neutral() {
            EditAnswer::Unchanged
        } else {
            EditAnswer::Edit(look)
        }
    }

    fn reset(&self) {}

    fn set_low_resource(&self, on: bool) {
        lock(&self.low_resource).push(on);
    }

    fn open(&self, photo: &str) -> Result<EditHandle, String> {
        Ok(EditHandle {
            recipe: self.recipe(&MainEnv::leaf(photo)),
            fingerprint: FINGERPRINT,
        })
    }

    fn save(&self, photo: &str, handle: &EditHandle) -> Result<(), StoreError> {
        self.set(&MainEnv::leaf(photo), handle.recipe.clone());
        Ok(())
    }

    fn identity(&self, photo: &str) -> io::Result<PhotoIdentity> {
        if lock(&self.unreadable).contains(&MainEnv::leaf(photo).as_str()) {
            return Err(io::Error::other("fake"));
        }
        // Each file has a picture of its own.
        let mut fingerprint = FINGERPRINT;
        fingerprint.hash[0] = MainEnv::leaf(photo).bytes().next().unwrap_or(0);
        Ok(PhotoIdentity {
            fingerprint,
            jpeg: true,
        })
    }

    fn update_many(
        &self,
        targets: &[EditTarget],
        change: &dyn Fn(&EditTarget, &EditRecipe) -> Option<EditRecipe>,
    ) -> Result<EditBatch, StoreError> {
        self.writes.fetch_add(1, Ordering::SeqCst);
        if self.fail_writes.load(Ordering::SeqCst) {
            return Err(StoreError::Io(io::Error::other("fake")));
        }
        let mut batch = EditBatch::default();
        for target in targets {
            let name = MainEnv::leaf(&target.path);
            if lock(&self.unreadable).contains(&name.as_str()) {
                batch.failed.push((target.path.clone(), EditFailure::Unreadable));
                continue;
            }
            let before = self.recipe(&name);
            if let Some(after) = change(target, &before)
                && after != before
            {
                self.set(&name, after.clone());
                let mut update = EditUpdate {
                    target: target.clone(),
                    before,
                    after,
                };
                if self.attach_locals.load(Ordering::SeqCst) {
                    // Nothing in them, so no look holds them: only whoever keeps the update does.
                    let locals = Arc::new(Locals::default());
                    lock(&self.attached).push(Arc::downgrade(&locals));
                    update.before.locals = Some(Arc::clone(&locals));
                    update.after.locals = Some(locals);
                }
                batch.updates.push(update);
            }
        }
        Ok(batch)
    }
}

#[derive(Default)]
struct Exporter {
    requests: Mutex<Vec<ExportRequest>>,
}

impl JpegExporter for Exporter {
    fn export(
        &self,
        request: &ExportRequest,
        _cancel: &CancelToken,
        _stage: &dyn Fn(ExportStage),
    ) -> Result<Exported, ExportFailure> {
        lock(&self.requests).push(request.clone());
        Ok(Exported {
            path: PathBuf::from("Export").join(MainEnv::leaf(&request.source)),
            width: 60,
            height: 40,
            bytes: 12,
            preview_only: false,
            levels16: None,
            notes: Vec::new(),
        })
    }
}

/// The values copied from 0.jpg.
fn copied() -> EditRecipe {
    EditRecipe {
        exposure: 50,
        geometry: Geometry {
            turns: 1,
            straighten: 0,
            ..Geometry::default()
        },
        ..EditRecipe::default()
    }
}

/// 1.jpg before anything: its own contrast and turn.
fn second() -> EditRecipe {
    EditRecipe {
        contrast: 10,
        geometry: Geometry {
            turns: 2,
            straighten: 150,
            ..Geometry::default()
        },
        ..EditRecipe::default()
    }
}

/// `recipe` with the tone of [`copied`] and its own turn and angle.
fn pasted(recipe: EditRecipe) -> EditRecipe {
    PresetValues::of(&copied()).apply_to(&recipe)
}

struct Rig {
    env: MainEnv,
    edits: Arc<Edits>,
    exporter: Arc<Exporter>,
    store: Arc<CollectionStore>,
    paths: Vec<String>,
}

impl Rig {
    /// Four photos in the grid of the workspace, the edit of 0.jpg copied, the first three selected.
    fn new() -> Self {
        let mut rig = Self::uncopied();
        rig.env.vm.toggle_edit_mode();
        rig.env.settle();
        rig.apply(&EditAction::Copy);
        rig.env.vm.show_view(WorkspaceView::Grid);
        rig.env.settle();
        rig.select_three();
        rig
    }

    /// Opened on 0.jpg, nothing copied and nothing selected.
    fn uncopied() -> Self {
        let mut env = MainEnv::new();
        env.vm.set_workspace_store(
            Arc::new(NoStore),
            WorkspaceSettings {
                layout: LayoutChoice::Workspace,
                ..WorkspaceSettings::default()
            },
        );
        let edits = Arc::new(Edits::default());
        edits.set("0.jpg", copied());
        edits.set("1.jpg", second());
        env.vm.set_develop(
            Arc::clone(&edits) as Arc<dyn EditSource>,
            Arc::new(render_platform_image),
        );
        let exporter = Arc::new(Exporter::default());
        env.vm.set_exporter(exporter.clone());
        let file = env.root.join("data").join("collections.json");
        let store = Arc::new(CollectionStore::new(Arc::new(PhysicalFileSystem), file));
        env.vm.set_collection_store(Arc::clone(&store));
        let (folder, _) = env.images("album", &NAMES);
        env.open(&folder);
        env.vm.show_view(WorkspaceView::Grid);
        env.settle();
        let paths = env.vm.catalog().paths().to_vec();
        Self {
            env,
            edits,
            exporter,
            store,
            paths,
        }
    }

    fn select_three(&mut self) {
        let epoch = self.env.vm.folder_load_epoch();
        let third = self.paths[2].clone();
        self.env.vm.select_photo(&third, epoch, SelectKind::Range);
        self.env.settle();
    }

    /// An entry of the menu, chosen on the photo on screen; no job runs.
    fn choose(&mut self, action: &EditAction) {
        let state = self.env.vm.edit_menu_state().expect("a quick edit menu");
        self.env.vm.apply_edit_action(&state.photo, state.folder_epoch, action);
    }

    fn apply(&mut self, action: &EditAction) {
        self.choose(action);
        self.env.settle();
    }

    fn undo(&mut self) {
        self.env.vm.undo();
        self.env.settle();
    }

    fn selected(&self) -> Vec<String> {
        self.env
            .vm
            .selected_photos()
            .iter()
            .map(|path| MainEnv::leaf(path))
            .collect()
    }

    fn questions(&self) -> Vec<(String, String)> {
        lock(&self.env.dialog.confirmations).clone()
    }

    fn shown_look(&self, index: usize) -> Option<EditLook> {
        self.env.vm.presenter().edit_of(&self.paths[index])
    }

    /// The looks an export of the selection is asked for.
    fn exported_looks(&mut self) -> Vec<EditLook> {
        lock(&self.exporter.requests).clear();
        self.env.vm.export_current();
        self.env.settle();
        lock(&self.exporter.requests)
            .iter()
            .map(|request| request.edit.clone())
            .collect()
    }
}

#[test]
fn paste_asks_once_writes_once_and_keeps_the_turns_and_angles() {
    let mut rig = Rig::new();

    rig.apply(&EditAction::Paste);

    assert_eq!(
        rig.questions(),
        [(
            batch_edit_texts::paste_title("en"),
            batch_edit_texts::confirm_paste("en", 3, false)
        )]
    );
    assert_eq!(rig.edits.writes(), 1);
    assert_eq!(rig.edits.recipe("1.jpg"), pasted(second()));
    assert_eq!(rig.edits.recipe("2.jpg"), pasted(EditRecipe::default()));
    assert_eq!(rig.edits.recipe("3.jpg"), EditRecipe::default(), "not selected");
    assert_eq!(rig.env.vm.status_text(), batch_edit_texts::summary("en", 2, 1, 0));
    assert_eq!(rig.selected(), ["0.jpg", "1.jpg", "2.jpg"]);
    assert_eq!(rig.shown_look(2), Some(EditLook::of(&pasted(EditRecipe::default()))));
}

#[test]
fn the_pasted_look_is_exported_and_the_old_one_after_undo() {
    let mut rig = Rig::new();
    let before = [copied(), second(), EditRecipe::default()];

    rig.apply(&EditAction::Paste);
    assert_eq!(
        rig.exported_looks(),
        before.clone().map(|recipe| EditLook::of(&pasted(recipe)))
    );

    // The export has its own place in the order of Ctrl+Z.
    rig.undo();
    assert_eq!(rig.env.vm.status_text(), batch_texts::nothing_to_undo("en"));
    rig.undo();
    assert_eq!(rig.edits.writes(), 2);
    assert_eq!(rig.edits.recipe("1.jpg"), second());
    assert_eq!(rig.edits.recipe("2.jpg"), EditRecipe::default());
    assert_eq!(rig.env.vm.status_text(), batch_edit_texts::undo_summary("en", 2, 0, 0));
    assert_eq!(rig.shown_look(2), None);
    assert_eq!(rig.exported_looks(), before.map(|recipe| EditLook::of(&recipe)));

    rig.undo();
    rig.undo();
    assert_eq!(rig.edits.writes(), 2, "one level");
}

#[test]
fn a_camera_match_measured_after_a_paste_is_kept_by_its_undo() {
    let mut rig = Rig::new();
    let mut waiting = second();
    waiting.raw = RawRecipe::switched_on();
    rig.edits.set("1.jpg", waiting.clone());
    rig.apply(&EditAction::Paste);
    let mut measured = rig.edits.recipe("1.jpg");
    measured.raw.base_exposure = Some(120);
    rig.edits.set("1.jpg", measured);

    rig.undo();

    waiting.raw.base_exposure = Some(120);
    assert_eq!(rig.edits.recipe("1.jpg"), waiting);
    assert_eq!(rig.env.vm.status_text(), batch_edit_texts::undo_summary("en", 2, 0, 0));
}

#[test]
fn undo_leaves_a_photo_edited_since() {
    let mut rig = Rig::new();
    rig.apply(&EditAction::Paste);
    let later = EditRecipe {
        tint: 7,
        ..EditRecipe::default()
    };
    rig.edits.set("2.jpg", later.clone());

    rig.undo();

    assert_eq!(rig.edits.recipe("1.jpg"), second());
    assert_eq!(rig.edits.recipe("2.jpg"), later);
    assert_eq!(rig.env.vm.status_text(), batch_edit_texts::undo_summary("en", 1, 1, 0));
}

#[test]
fn a_paste_that_changed_nothing_is_said_before_ctrl_z_takes_the_older_one() {
    let mut rig = Rig::new();
    rig.apply(&EditAction::Paste);
    rig.apply(&EditAction::Paste);
    let writes = rig.edits.writes();

    rig.undo();

    assert_eq!(rig.env.vm.status_text(), batch_texts::nothing_to_undo("en"));
    assert_eq!(rig.edits.writes(), writes);
    assert!(!rig.env.vm.is_file_action_in_progress());

    rig.undo();

    assert_eq!(rig.edits.recipe("1.jpg"), second());
}

#[test]
fn a_preset_needs_nothing_copied() {
    let mut rig = Rig::uncopied();
    rig.select_three();
    let values = PresetValues {
        temperature: 25,
        ..PresetValues::default()
    };

    rig.apply(&EditAction::ApplyPreset(values.clone()));

    assert_eq!(
        rig.questions(),
        [(
            batch_edit_texts::preset_title("en"),
            batch_edit_texts::confirm_preset("en", 3, false)
        )]
    );
    assert_eq!(rig.edits.recipe("0.jpg"), values.apply_to(&copied()));
    assert_eq!(rig.edits.recipe("1.jpg"), values.apply_to(&second()));
}

#[test]
fn a_perspective_of_a_preset_reaches_every_selected_photo_behind_its_turns_and_undo_takes_it_back() {
    let mut rig = Rig::uncopied();
    let mut turned = second();
    turned.geometry.turns = 1;
    rig.edits.set("1.jpg", turned.clone());
    rig.select_three();
    let seen = Perspective {
        vertical: 500,
        ..Perspective::default()
    };
    let values = PresetValues {
        perspective: Some(seen),
        ..PresetValues::default()
    };

    rig.apply(&EditAction::ApplyPreset(values));

    assert_eq!(
        rig.questions(),
        [(
            batch_edit_texts::preset_title("en"),
            batch_edit_texts::confirm_preset("en", 3, true)
        )]
    );
    for name in ["0.jpg", "1.jpg", "2.jpg"] {
        let geometry = rig.edits.recipe(name).geometry;
        assert_eq!(geometry.perspective.turned(geometry.turns), seen, "{name}");
    }
    // Behind a quarter turn a vertical correction is a horizontal one.
    assert_eq!(rig.edits.recipe("1.jpg").geometry.perspective.vertical, 0);

    rig.undo();

    assert_eq!(rig.edits.recipe("1.jpg"), turned);
    assert!(rig.edits.recipe("2.jpg").geometry.is_neutral());
}

#[test]
fn every_photo_gets_grain_of_its_own_and_undo_takes_it_away() {
    let mut rig = Rig::uncopied();
    rig.select_three();
    let values = PresetValues {
        develop: DevelopTone {
            grain: Grain {
                amount: 30,
                ..Grain::default()
            },
            ..DevelopTone::default()
        },
        ..PresetValues::default()
    };

    rig.apply(&EditAction::ApplyPreset(values));

    // The fake hashes start with the first byte of the file name.
    for (name, seed) in [("0.jpg", 48), ("1.jpg", 49), ("2.jpg", 50)] {
        assert_eq!(rig.edits.recipe(name).develop.grain.seed, seed, "{name}");
        assert_eq!(rig.edits.recipe(name).develop.grain.amount, 30, "{name}");
    }

    rig.undo();

    assert_eq!(rig.edits.recipe("0.jpg").develop.grain, Grain::default());
    assert_eq!(rig.edits.recipe("1.jpg"), second());
}

#[test]
fn paste_without_a_copy_asks_nothing() {
    let mut rig = Rig::uncopied();
    rig.select_three();

    rig.apply(&EditAction::Paste);

    assert_eq!(rig.questions(), Vec::new());
    assert_eq!(rig.edits.writes(), 0);
    assert_eq!(rig.env.vm.status_text(), batch_edit_texts::nothing_copied("en"));
}

#[test]
fn a_no_writes_nothing() {
    let mut rig = Rig::new();
    rig.env.dialog.confirm_answer.store(false, Ordering::SeqCst);

    rig.apply(&EditAction::Paste);

    assert_eq!(rig.questions().len(), 1);
    assert_eq!(rig.edits.writes(), 0);
    assert_eq!(rig.selected(), ["0.jpg", "1.jpg", "2.jpg"]);
}

#[test]
fn another_folder_while_the_question_is_open_writes_nothing() {
    let mut rig = Rig::new();
    let clock = Arc::clone(&rig.env.clock);
    *lock(&rig.env.dialog.on_confirm) = Some(Box::new(move || {
        clock.next_folder();
    }));

    rig.apply(&EditAction::Paste);

    assert_eq!(rig.edits.writes(), 0);
    assert_eq!(rig.env.vm.status_text(), batch_edit_texts::list_changed("en"));
}

#[test]
fn esc_before_the_write_changes_nothing() {
    let mut rig = Rig::new();
    rig.choose(&EditAction::Paste);
    assert_eq!(rig.env.runner.count_of(WORKER), 1);

    assert!(rig.env.vm.cancel_batch());
    rig.env.settle();

    assert_eq!(rig.edits.writes(), 0);
    assert_eq!(rig.env.vm.status_text(), batch_edit_texts::stopped("en"));
    assert!(!rig.env.vm.cancel_batch(), "nothing runs");
}

#[test]
fn a_second_paste_is_refused_while_one_is_written() {
    let mut rig = Rig::new();
    rig.choose(&EditAction::Paste);

    rig.choose(&EditAction::Paste);

    assert_eq!(rig.questions().len(), 1);
    assert_eq!(rig.env.runner.count_of(WORKER), 1);
    assert!(rig.env.vm.is_file_action_in_progress(), "a close waits");
    rig.env.settle();
    assert!(!rig.env.vm.is_file_action_in_progress());
    assert_eq!(rig.edits.writes(), 1);
}

#[test]
fn unreadable_photos_are_reported_and_selected_again() {
    let mut rig = Rig::new();
    lock(&rig.edits.unreadable).extend(["1.jpg", "2.jpg"]);

    rig.apply(&EditAction::Paste);

    assert_eq!(rig.env.vm.status_text(), batch_edit_texts::summary("en", 0, 1, 2));
    assert_eq!(rig.selected(), ["1.jpg", "2.jpg"]);
    assert_eq!(lock(&rig.env.dialog.errors).len(), 1, "one dialog");
    assert_eq!(rig.edits.recipe("1.jpg"), second());
}

#[test]
fn ctrl_z_takes_a_later_delete_first_and_then_the_paste() {
    let mut rig = Rig::new();
    rig.apply(&EditAction::Paste);
    rig.env.vm.apply_workspace_command(ReviewCommand::WORKSPACE_ESCAPE);
    assert_eq!(rig.env.vm.selected_count(), 0);
    rig.env.vm.recycle();
    rig.env.settle();
    assert_eq!(rig.env.names(), ["1.jpg", "2.jpg", "3.jpg"]);

    rig.undo();
    assert_eq!(rig.env.names(), NAMES, "the delete");
    assert_eq!(rig.edits.writes(), 1);

    rig.undo();
    assert_eq!(rig.edits.writes(), 2, "the paste");
    assert_eq!(rig.edits.recipe("2.jpg"), EditRecipe::default());
}

#[test]
fn the_undo_of_a_paste_follows_a_renamed_photo() {
    let mut rig = Rig::new();
    rig.apply(&EditAction::Paste);
    rig.env.vm.apply_workspace_command(ReviewCommand::WORKSPACE_ESCAPE);
    rig.env.vm.next();
    rig.env.settle();
    rig.env.vm.rename_current("renamed");
    rig.env.settle();
    let renamed = rig.env.vm.catalog().paths()[1].clone();
    assert_eq!(MainEnv::leaf(&renamed), "renamed.jpg");
    // The real store gives the new path its own entry at the first lookup.
    rig.edits.set("renamed.jpg", pasted(second()));
    // A later delete takes the file Undo from the rename.
    rig.env.vm.next();
    rig.env.settle();
    rig.env.vm.recycle();
    rig.env.settle();
    rig.undo();

    rig.undo();

    assert_eq!(rig.edits.recipe("renamed.jpg"), second());
    assert_eq!(rig.env.vm.presenter().edit_of(&renamed), Some(EditLook::of(&second())));
}

/// Everything but the file operation.
fn settle_holding_action(rig: &mut Rig) {
    rig.env
        .settle_holding("everything but the file operation", &["FileAction"], |_| false);
}

#[test]
fn the_undo_of_a_paste_follows_a_rename_whose_folder_was_left() {
    let mut rig = Rig::new();
    let (other, _) = rig.env.images("other", &["x.jpg", "y.jpg"]);
    rig.apply(&EditAction::Paste);
    rig.env.vm.apply_workspace_command(ReviewCommand::WORKSPACE_ESCAPE);
    rig.env.vm.next();
    rig.env.settle();
    rig.env.vm.rename_current("renamed");
    settle_holding_action(&mut rig);
    rig.env.vm.open_folder(&other, None).expect("open");
    settle_holding_action(&mut rig);
    rig.env.settle();
    assert!(PathBuf::from(&rig.paths[1]).with_file_name("renamed.jpg").exists());
    rig.edits.set("renamed.jpg", pasted(second()));
    // A later delete takes the file Undo from the rename.
    rig.env.vm.recycle();
    rig.env.settle();
    rig.undo();

    rig.undo();

    assert_eq!(rig.edits.recipe("renamed.jpg"), second());
}

#[test]
fn the_undo_of_a_paste_follows_a_rename_undone_after_its_folder_was_left() {
    let mut rig = Rig::new();
    let (other, _) = rig.env.images("other", &["x.jpg"]);
    rig.apply(&EditAction::Paste);
    rig.env.vm.apply_workspace_command(ReviewCommand::WORKSPACE_ESCAPE);
    rig.env.vm.next();
    rig.env.settle();
    rig.env.vm.rename_current("renamed");
    rig.env.settle();
    rig.env.vm.undo();
    settle_holding_action(&mut rig);
    rig.env.vm.open_folder(&other, None).expect("open");
    settle_holding_action(&mut rig);
    rig.env.settle();
    assert!(PathBuf::from(&rig.paths[1]).exists(), "the rename is undone");

    rig.undo();

    assert_eq!(rig.edits.recipe("1.jpg"), second());
}

#[test]
fn ctrl_z_takes_a_paste_newer_than_a_delete() {
    let mut rig = Rig::new();
    rig.env.vm.apply_workspace_command(ReviewCommand::WORKSPACE_ESCAPE);
    rig.env.vm.recycle();
    rig.env.settle();
    rig.select_three();
    assert_eq!(rig.selected(), ["1.jpg", "2.jpg"]);
    rig.apply(&EditAction::Paste);

    rig.undo();

    assert_eq!(rig.edits.writes(), 2, "the paste");
    assert_eq!(rig.edits.recipe("1.jpg"), second());
    assert_eq!(rig.env.names(), ["1.jpg", "2.jpg", "3.jpg"], "still deleted");
}

fn members(store: &CollectionStore) -> usize {
    store
        .load()
        .expect("load")
        .iter()
        .map(|collection| collection.members.len())
        .sum()
}

#[test]
fn ctrl_z_takes_a_paste_and_a_collection_batch_newest_first() {
    for paste_last in [true, false] {
        let mut rig = Rig::new();
        for paste in [!paste_last, paste_last] {
            if paste {
                rig.apply(&EditAction::Paste);
            } else {
                rig.env.vm.toggle_quick_collection();
                rig.env.settle();
            }
        }
        assert_eq!((rig.edits.writes(), members(&rig.store)), (1, 3), "{paste_last}");

        rig.undo();
        let first = if paste_last { (2, 3) } else { (1, 0) };
        assert_eq!((rig.edits.writes(), members(&rig.store)), first, "{paste_last}");

        rig.undo();
        assert_eq!((rig.edits.writes(), members(&rig.store)), (2, 0), "{paste_last}");
        assert_eq!(rig.edits.recipe("1.jpg"), second());
    }
}

#[test]
fn a_later_single_toggle_ends_the_undo_of_a_paste() {
    let mut rig = Rig::new();
    rig.apply(&EditAction::Paste);
    rig.env.vm.apply_workspace_command(ReviewCommand::WORKSPACE_ESCAPE);
    rig.env.vm.toggle_quick_collection();
    rig.env.settle();
    assert_eq!(members(&rig.store), 1);

    rig.undo();

    assert_eq!(rig.edits.writes(), 1, "no second write of many");
    assert_eq!(rig.edits.recipe("1.jpg"), pasted(second()));
}

#[test]
fn a_later_single_edit_ends_the_undo_of_a_paste() {
    let mut rig = Rig::new();
    rig.apply(&EditAction::Paste);
    rig.env.vm.apply_workspace_command(ReviewCommand::WORKSPACE_ESCAPE);
    rig.env.vm.toggle_edit_mode();
    rig.env.settle();
    rig.env.vm.edit_adjust(1, false);
    rig.env.vm.toggle_edit_mode();
    rig.env.settle();

    rig.undo();

    assert_eq!(rig.edits.writes(), 1, "no second write of many");
    assert_eq!(rig.edits.recipe("1.jpg"), pasted(second()));
}

#[test]
fn an_edit_key_is_refused_while_a_paste_is_written() {
    let mut rig = Rig::new();
    rig.choose(&EditAction::Paste);
    rig.env.vm.toggle_edit_mode();
    rig.env.settle_holding("the recipe", &[WORKER], |_| false);
    let before = rig.env.vm.edit_recipe();
    assert_eq!(before, Some(copied()));

    rig.env.vm.edit_adjust(1, false);

    assert_eq!(rig.env.vm.edit_recipe(), before);
    assert_eq!(rig.env.runner.count_of(WORKER), 1, "still held");
}

#[test]
fn a_stopped_undo_stays_on_offer() {
    let mut rig = Rig::new();
    rig.apply(&EditAction::Paste);
    rig.env.vm.undo();
    assert!(rig.env.vm.cancel_batch());
    rig.env.settle();
    assert_eq!(rig.edits.writes(), 1);

    rig.undo();

    assert_eq!(rig.edits.recipe("1.jpg"), second());
}

#[test]
fn an_undo_that_failed_twice_is_no_longer_offered() {
    let mut rig = Rig::new();
    rig.apply(&EditAction::Paste);
    rig.edits.fail_writes.store(true, Ordering::SeqCst);

    rig.undo();
    rig.undo();

    assert!(
        rig.env
            .vm
            .status_text()
            .ends_with(&batch_edit_texts::undo_given_up("en")),
        "{}",
        rig.env.vm.status_text()
    );

    rig.undo();

    assert_eq!(rig.questions().len(), 3, "the paste and two tries");
}

#[test]
fn an_undo_whose_photo_fails_twice_is_no_longer_offered() {
    let mut rig = Rig::new();
    rig.apply(&EditAction::Paste);
    lock(&rig.edits.unreadable).push("1.jpg");
    rig.undo();
    rig.undo();

    assert_eq!(
        rig.env.vm.status_text(),
        format!(
            "{} {}",
            batch_edit_texts::undo_summary("en", 0, 0, 1),
            batch_edit_texts::undo_given_up("en")
        )
    );

    rig.undo();

    assert_eq!(rig.questions().len(), 3, "the paste and two tries");
}

#[test]
fn an_undo_answered_no_stays_on_offer() {
    let mut rig = Rig::new();
    rig.apply(&EditAction::Paste);
    rig.env.dialog.confirm_answer.store(false, Ordering::SeqCst);
    rig.undo();
    assert_eq!(rig.edits.writes(), 1);
    assert!(!rig.env.vm.is_file_action_in_progress());
    rig.env.dialog.confirm_answer.store(true, Ordering::SeqCst);

    rig.undo();

    assert_eq!(rig.edits.recipe("1.jpg"), second());
}

#[test]
fn undo_is_refused_during_an_export() {
    let mut rig = Rig::new();
    rig.apply(&EditAction::Paste);
    rig.env.vm.export_current();
    assert!(rig.env.vm.is_exporting());

    rig.env.vm.undo();

    assert_eq!(rig.questions().len(), 1, "only the paste");
    assert_eq!(rig.env.runner.count_of(WORKER), 0);
    assert!(!rig.env.vm.is_file_action_in_progress());
    rig.env.settle();
    rig.undo();
    assert_eq!(rig.env.vm.status_text(), batch_texts::nothing_to_undo("en"));
    rig.undo();
    assert_eq!(rig.edits.recipe("1.jpg"), second());
}

/// The dialogs up when the deferred close goes on.
fn close_during_paste(rig: &mut Rig) -> usize {
    rig.choose(&EditAction::Paste);
    assert!(rig.env.vm.defer_close_for_file_action());
    rig.env.vm.show_close_deferred_status();
    let dialog = Arc::clone(&rig.env.dialog);
    let seen = Arc::new(AtomicUsize::new(usize::MAX));
    let at_close = Arc::clone(&seen);
    assert!(!rig.env.vm.when_file_action_idle(Box::new(move || {
        at_close.store(lock(&dialog.errors).len(), Ordering::SeqCst);
    })));
    rig.env.settle();
    seen.load(Ordering::SeqCst)
}

#[test]
fn a_failed_write_is_shown_before_a_deferred_close() {
    let mut rig = Rig::new();
    rig.edits.fail_writes.store(true, Ordering::SeqCst);

    assert_eq!(close_during_paste(&mut rig), 1);
}

#[test]
fn photos_not_changed_are_shown_before_a_deferred_close() {
    let mut rig = Rig::new();
    lock(&rig.edits.unreadable).push("1.jpg");

    assert_eq!(close_during_paste(&mut rig), 1);

    let errors = lock(&rig.env.dialog.errors);
    assert_eq!(errors.len(), 1);
    assert!(errors[0].1.contains("1.jpg"));
}

#[test]
fn the_real_source_identifies_and_writes_many_in_one_go() {
    let root = TempRoot::new("batch-edit-source");
    let photo = root.join("a.jpg");
    std::fs::write(&photo, [0xFF, 0xD8, 0xFF, 0xD9]).expect("photo");
    let photo = photo.to_string_lossy().into_owned();
    let source = StoreEditSource::new(
        Arc::new(PhysicalFileSystem),
        root.join("edits.json"),
        Box::new(|_: &str| None),
    );
    let target = EditTarget {
        identity: source.identity(&photo).expect("identity"),
        path: photo.clone(),
    };

    let batch = source
        .update_many(&[target], &|_, before| {
            Some(EditRecipe {
                exposure: 20,
                ..before.clone()
            })
        })
        .expect("write");

    assert_eq!(batch.updates.len(), 1);
    assert_eq!(source.open(&photo).expect("open").recipe.exposure, 20);
}

/// A lens value of each kind.
fn lens() -> LensRecipe {
    LensRecipe {
        distortion: 20,
        falloff: 30,
        falloff_mid: -10,
        defringe: 40,
        ..LensRecipe::default()
    }
}

/// The copy is taken from a photo with tone and lens values.
fn copied_with_lens(rig: &mut Rig) {
    rig.edits.set(
        "0.jpg",
        EditRecipe {
            lens: lens(),
            ..copied()
        },
    );
    rig.env.vm.toggle_edit_mode();
    rig.env.settle();
    rig.apply(&EditAction::Copy);
    rig.env.vm.show_view(WorkspaceView::Grid);
    rig.env.settle();
    rig.select_three();
}

#[test]
fn paste_lens_correction_changes_only_the_lens_part_and_is_taken_back() {
    let mut rig = Rig::uncopied();
    copied_with_lens(&mut rig);
    let writes = rig.edits.writes();

    rig.apply(&EditAction::PasteLens);

    assert_eq!(
        rig.questions().last(),
        Some(&(
            batch_edit_texts::paste_lens_title("en"),
            batch_edit_texts::confirm_paste_lens("en", 3)
        ))
    );
    assert_eq!(rig.edits.writes(), writes + 1);
    assert_eq!(
        rig.edits.recipe("1.jpg"),
        EditRecipe {
            lens: lens(),
            ..second()
        }
    );
    assert_eq!(
        rig.edits.recipe("2.jpg"),
        EditRecipe {
            lens: lens(),
            ..EditRecipe::default()
        }
    );
    assert_eq!(rig.edits.recipe("3.jpg"), EditRecipe::default(), "not selected");
    assert_eq!(rig.env.vm.status_text(), batch_edit_texts::summary("en", 2, 1, 0));

    rig.undo();

    assert_eq!(rig.edits.recipe("1.jpg"), second());
    assert_eq!(rig.edits.recipe("2.jpg"), EditRecipe::default());
}

#[test]
fn paste_crop_and_straighten_changes_only_those_and_is_taken_back() {
    let mut rig = Rig::uncopied();
    let mut source = copied();
    source.geometry.turns = 0;
    source.geometry.straighten = 250;
    source.crop = Some(CropRecipe {
        ratio_width: 1,
        ratio_height: 1,
        ..CropRecipe::default()
    });
    rig.edits.set("0.jpg", source.clone());
    rig.env.vm.toggle_edit_mode();
    rig.env.settle();
    rig.apply(&EditAction::Copy);
    rig.env.vm.show_view(WorkspaceView::Grid);
    rig.env.settle();
    rig.select_three();

    rig.apply(&EditAction::PasteGeometry);

    let mut expected = second();
    expected.geometry.straighten = 250;
    // 1.jpg is turned twice; a centred square is the same crop either way.
    expected.crop = source.crop;
    assert_eq!(rig.edits.recipe("1.jpg"), expected);

    rig.undo();

    assert_eq!(rig.edits.recipe("1.jpg"), second());
}

#[test]
fn a_pasted_database_switch_turns_the_file_profile_of_each_photo_off() {
    let mut rig = Rig::uncopied();
    let database = LensRecipe {
        database: 1,
        ..LensRecipe::default()
    };
    rig.edits.set(
        "0.jpg",
        EditRecipe {
            lens: database,
            ..copied()
        },
    );
    rig.env.vm.toggle_edit_mode();
    rig.env.settle();
    rig.apply(&EditAction::Copy);
    rig.env.vm.show_view(WorkspaceView::Grid);
    rig.env.settle();
    rig.select_three();
    let mut own = second();
    own.raw.source = 1;
    own.raw.profile = 1;
    rig.edits.set("1.jpg", own.clone());

    rig.apply(&EditAction::PasteLens);

    let mut expected = own;
    expected.lens = database;
    expected.raw.profile = 0;
    assert_eq!(rig.edits.recipe("1.jpg"), expected);
    let text = format!(
        "{} {}",
        batch_edit_texts::summary("en", 2, 1, 0),
        batch_edit_texts::lens_database_note("en")
    );
    assert_eq!(rig.env.vm.status_text(), text);
}

#[test]
fn paste_and_a_preset_keep_the_lens_correction_of_each_photo() {
    let mut rig = Rig::uncopied();
    copied_with_lens(&mut rig);
    let own = LensRecipe {
        ca_red: 15,
        ..LensRecipe::default()
    };
    rig.edits.set("1.jpg", EditRecipe { lens: own, ..second() });

    rig.apply(&EditAction::Paste);

    assert_eq!(rig.edits.recipe("1.jpg").lens, own);
    assert_eq!(rig.edits.recipe("1.jpg").exposure, 50);
    assert_eq!(rig.edits.recipe("2.jpg").lens, LensRecipe::default());

    rig.apply(&EditAction::ApplyPreset(PresetValues::default()));

    assert_eq!(rig.edits.recipe("1.jpg").lens, own);
    assert_eq!(rig.edits.recipe("2.jpg").lens, LensRecipe::default());
}

#[test]
fn paste_lens_correction_without_a_copy_says_so_and_writes_nothing() {
    let mut rig = Rig::uncopied();
    rig.select_three();

    rig.apply(&EditAction::PasteLens);

    assert_eq!(rig.edits.writes(), 0);
    assert_eq!(rig.env.vm.status_text(), batch_edit_texts::nothing_copied("en"));
}

#[test]
fn the_undo_of_a_paste_keeps_no_local_adjustments() {
    let mut rig = Rig::new();
    rig.edits.attach_locals.store(true, Ordering::SeqCst);

    rig.apply(&EditAction::Paste);

    {
        let attached = lock(&rig.edits.attached);
        assert_eq!(attached.len(), 2);
        assert!(attached.iter().all(|locals| locals.upgrade().is_none()));
    }
    rig.edits.attach_locals.store(false, Ordering::SeqCst);
    rig.undo();
    assert_eq!(rig.edits.recipe("1.jpg"), second());
    assert_eq!(rig.edits.recipe("2.jpg"), EditRecipe::default());
}

#[test]
fn save_cpu_and_ram_reaches_the_edit_source_connected_before_or_after_it() {
    let mut env = MainEnv::new();
    env.vm.set_workspace_store(
        Arc::new(NoStore),
        WorkspaceSettings {
            save_cpu_and_ram: true,
            ..WorkspaceSettings::default()
        },
    );
    let edits = Arc::new(Edits::default());

    env.vm.set_develop(
        Arc::clone(&edits) as Arc<dyn EditSource>,
        Arc::new(render_platform_image),
    );
    env.vm.toggle_low_resource();
    env.vm.toggle_low_resource();

    assert_eq!(*lock(&edits.low_resource), [true, false, true]);
}

#[test]
fn a_paste_on_a_selection_leaves_the_videos_alone_and_counts_them() {
    let mut rig = Rig::new();
    let folder = rig.env.folder("album");
    rig.env.add_image(&folder, "4.mp4");
    show_videos(&mut rig.env);
    rig.env.vm.select_all_shown();
    rig.env.settle();
    assert_eq!(rig.selected(), ["0.jpg", "1.jpg", "2.jpg", "3.jpg", "4.mp4"]);

    rig.apply(&EditAction::Paste);

    assert_eq!(rig.questions().len(), 1);
    assert_eq!(rig.edits.recipe("1.jpg"), pasted(second()));
    assert!(!lock(&rig.edits.recipes).contains_key("4.mp4"));
    let status = rig.env.vm.status_text();
    assert!(status.ends_with(&video_texts::videos_skipped("en", 1)), "{status}");
}

/// A backup that is never run: its job only holds the place of a heavy job.
struct IdleBackup;

impl AppBackupHost for IdleBackup {
    fn export(&self, _chosen: &Path, _cancel: &CancelToken) -> Result<ExportReport, BackupError> {
        Err(BackupError::Canceled)
    }

    fn plan(&self, _folder: &Path, _prefix: Option<PrefixChange>) -> Result<Plan, BackupError> {
        Err(BackupError::Canceled)
    }

    fn apply(&self, _plan: &Plan, _cancel: &CancelToken) -> Result<MergeReport, BackupError> {
        Err(BackupError::Canceled)
    }
}

#[test]
fn the_undo_of_a_paste_waits_for_another_heavy_job() {
    let mut rig = Rig::new();
    rig.apply(&EditAction::Paste);
    rig.env.vm.set_app_backup_host(Arc::new(IdleBackup));
    *lock(&rig.env.dialog.picked) = Some(rig.env.root.join("picked"));
    rig.env.vm.apply_feature("Feature.AppBackup.Export");
    assert!(rig.env.vm.other_heavy_job());
    let asked = rig.questions().len();

    rig.env.vm.undo();
    rig.env.settle_holding("the undo", &["app-backup"], |_| false);

    assert_eq!(rig.questions().len(), asked);
}

#[test]
fn level_counts_the_photos_it_leaves_alone_and_says_so_in_its_own_words() {
    let mut rig = Rig::uncopied();
    // Each was straightened before.
    for name in ["0.jpg", "1.jpg", "2.jpg"] {
        rig.edits.set(name, second());
    }
    rig.select_three();

    rig.env.vm.apply_feature("Feature.File.Cull.Level");
    rig.env.settle();

    assert_eq!(
        rig.questions(),
        [(
            cull_action_texts::level_selected("en"),
            cull_action_texts::confirm_level("en", 3)
        )]
    );
    assert_eq!(
        rig.env.vm.status_text(),
        cull_action_texts::level_summary("en", 0, 0, 3, 0)
    );
    assert_eq!(rig.edits.recipe("1.jpg"), second());
}
