//! The stored versions of the edits on `MainViewModel` and their panel: apply, the automatic keep, following moved and
//! copied files. A fake edit source and renderer, the real version store under a `TempRoot`. Rust-only, no C#
//! counterpart.

use crate::support;

use std::collections::HashMap;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use pr_app::coordinators::develop::{EditAnswer, EditHandle, EditLook, EditSource, NOISE_PICTURE_GONE, ToneRenderer};
use pr_app::coordinators::export::{
    ExportFailure, ExportNote, ExportRequest, ExportStage, ExportVersion, Exported, JpegExporter,
};
use pr_app::input::primitives::{PointD, RectD};
use pr_app::input::review_command::ReviewCommand;
use pr_app::localization::feature_texts::{ExportText, FeatureText, text_for};
use pr_app::localization::workspace_texts::{self, WorkspaceText};
use pr_app::localization::{batch_export_texts, export_texts};
use pr_app::menus::export::ExportMenuAction;
use pr_app::viewmodels::main::{MaskDrag, MaskKind, SelectKind, SpotFinder, VersionCommand, WorkspaceStore};
use pr_app::workspace::builder::PanelBuilder;
use pr_app::workspace::interact::Outcome;
use pr_app::workspace::layout::WorkspaceView;
use pr_app::workspace::panels::{self, PanelAction, PanelKind, ShellSnapshot};
use pr_app::workspace::scene::{ItemKind, SceneItem};
use pr_core::edit::blob_store::BlobKey;
use pr_core::edit::export_format::ExportFormat;
use pr_core::edit::export_settings::{ExportChanges, ExportDialogResult, ExportOptions, ExportStore};
use pr_core::edit::local::{Locals, Mask, MaskTone, Point, Shape};
use pr_core::edit::local_store::{LocalStore, LocalsKey};
use pr_core::edit::recipe::{AiNoise, CropRecipe, EditRecipe};
use pr_core::edit::store::{EditStore, Fingerprint, LocalsChange};
use pr_core::edit::versions::{MAX_VERSIONS, Version};
use pr_core::io::physical::PhysicalFileSystem;
use pr_core::library::collections::CollectionStore;
use pr_core::library::json_store::StoreError;
use pr_core::model::RawPairMode;
use pr_core::settings::workspace_settings::{LayoutChoice, WorkspaceSettings};
use pr_core::sync::CancelToken;
use pr_imaging::decode_types::PlatformImage;
use pr_imaging::develop::RenderScale;
use pr_imaging::develop::render::LookError;
use support::main_env::{EnvOptions, MainEnv};
use support::preview_fakes::lock;

/// The picture of a file: it stays with the file name, so a moved or copied file is the same picture.
fn picture(photo: &str) -> Fingerprint {
    Fingerprint {
        hash: [MainEnv::leaf(photo).bytes().next().unwrap_or(0); 32],
        length: 1,
    }
}

/// The current edits in memory, by file name; the files of masks are real ones.
#[derive(Default)]
struct FakeEdits {
    recipes: Mutex<HashMap<String, EditRecipe>>,
    files: Option<LocalStore>,
    load_panics: AtomicBool,
    /// No denoised picture is there.
    noise_lost: AtomicBool,
}

impl FakeEdits {
    fn files(&self) -> &LocalStore {
        self.files.as_ref().expect("a folder of masks")
    }
}

impl EditSource for FakeEdits {
    fn lookup(&self, _photo: &str) -> EditAnswer {
        EditAnswer::Unchanged
    }

    fn reset(&self) {}

    fn open(&self, photo: &str) -> Result<EditHandle, String> {
        let recipe = lock(&self.recipes).get(&MainEnv::leaf(photo)).cloned();
        Ok(EditHandle {
            recipe: recipe.unwrap_or_default(),
            fingerprint: picture(photo),
        })
    }

    fn save(&self, photo: &str, handle: &EditHandle) -> Result<(), StoreError> {
        lock(&self.recipes).insert(MainEnv::leaf(photo), handle.recipe.clone());
        Ok(())
    }

    fn store_locals(&self, locals: &Arc<Locals>) -> Result<LocalsKey, StoreError> {
        let stored = self.files().put(locals);
        stored.map_err(|error| StoreError::Io(io::Error::other(error)))
    }

    fn restore_locals(&self, key: LocalsKey, locals: &Locals) -> io::Result<()> {
        self.files().restore(key, locals)
    }

    fn check_noise_picture(&self, _base: BlobKey) -> io::Result<()> {
        if self.noise_lost.load(Ordering::SeqCst) {
            return Err(io::Error::new(io::ErrorKind::NotFound, NOISE_PICTURE_GONE));
        }
        Ok(())
    }

    fn load_locals(&self, key: LocalsKey) -> Result<Arc<Locals>, String> {
        assert!(!self.load_panics.load(Ordering::SeqCst), "reading the masks panics");
        let read = self.files().get(key);
        read.map(Arc::new).map_err(|error| error.to_string())
    }
}

struct NoWorkspaceFile;

impl WorkspaceStore for NoWorkspaceFile {
    fn save(&self, _value: &WorkspaceSettings) -> io::Result<()> {
        Ok(())
    }
}

fn use_workspace(env: &mut MainEnv) {
    env.vm.set_workspace_store(
        Arc::new(NoWorkspaceFile),
        WorkspaceSettings {
            layout: LayoutChoice::Workspace,
            ..WorkspaceSettings::default()
        },
    );
}

/// A version with these `values` stored for the picture at `path`.
fn seed(file: &Path, path: &str, name: &str, values: &EditRecipe) -> u64 {
    store_at(file)
        .add_version(path, picture(path), name, values)
        .expect("add")
}

fn warm(temperature: i32) -> EditRecipe {
    EditRecipe {
        temperature,
        ..EditRecipe::default()
    }
}

struct Rig {
    env: MainEnv,
    edits: Arc<FakeEdits>,
    file: PathBuf,
    paths: Vec<String>,
}

fn settle(env: &mut MainEnv) {
    env.settle();
    env.settle_until("the edit renders", |env| {
        !env.vm.presenter().is_developing() && env.vm.is_idle()
    });
}

fn store_at(file: &std::path::Path) -> EditStore {
    EditStore::new(Arc::new(PhysicalFileSystem), file.to_path_buf())
}

impl Rig {
    /// Edit mode on the first of two photos, its versions not listed yet.
    fn new() -> Self {
        Self::in_layout(false)
    }

    fn in_layout(workspace: bool) -> Self {
        let mut env = MainEnv::new();
        let renderer: ToneRenderer = Arc::new(|_: &PlatformImage, look: &EditLook, _: RenderScale, _: &CancelToken| {
            Ok::<_, LookError>(Some(PlatformImage::Opaque(Arc::new(look.tone))))
        });
        let folder = env.root.join("data").join("edit-locals");
        let edits = Arc::new(FakeEdits {
            files: Some(LocalStore::new(Arc::new(PhysicalFileSystem), folder)),
            ..FakeEdits::default()
        });
        env.vm.set_develop(Arc::clone(&edits) as Arc<dyn EditSource>, renderer);
        env.vm
            .set_edit_delay(Arc::new(|_: Duration, cancel: &CancelToken| !cancel.is_canceled()));
        let file = env.root.join("data").join("edits.json");
        env.vm.set_version_store(Arc::new(store_at(&file)));
        if workspace {
            use_workspace(&mut env);
        }
        let (folder, paths) = env.images("album", &["a.jpg", "b.jpg"]);
        env.open(&folder);
        env.vm.toggle_edit_mode();
        settle(&mut env);
        Self {
            env,
            edits,
            file,
            paths,
        }
    }

    fn list(&mut self) {
        self.env.vm.want_versions(false);
        self.env.vm.want_versions(true);
        settle(&mut self.env);
    }

    fn listed(&self) -> Vec<Version> {
        self.env.vm.versions_view().expect("view").versions
    }

    fn names(&self) -> Vec<String> {
        self.listed().into_iter().map(|version| version.name).collect()
    }

    fn command(&mut self, command: VersionCommand) {
        let view = self.env.vm.versions_view().expect("view");
        self.env
            .vm
            .apply_version_command(&view.photo, view.folder_epoch, command);
        settle(&mut self.env);
    }

    fn recipe(&self) -> EditRecipe {
        self.env.vm.edit_recipe().expect("recipe")
    }

    fn brighten(&mut self) -> EditRecipe {
        self.env.vm.edit_adjust(1, false);
        settle(&mut self.env);
        self.recipe()
    }

    fn has_versions(&self, path: &str) -> bool {
        store_at(&self.file).load().expect("load").has_versions(path)
    }

    fn panel(&self) -> Vec<SceneItem> {
        let area = RectD {
            x: 0.0,
            y: 0.0,
            width: 250.0,
            height: 600.0,
        };
        let mut builder = PanelBuilder::new(PanelKind::Versions.owner(), area, "en");
        panels::build(
            &panels::read(PanelKind::Versions, &self.env.vm, &ShellSnapshot::default()),
            &mut builder,
        );
        builder.finish(false).items
    }

    /// The buttons labelled `text`, from the top.
    fn buttons(&self, text: &str) -> Vec<SceneItem> {
        self.panel()
            .into_iter()
            .filter(|item| matches!(&item.kind, ItemKind::Button { text: label, .. } if label == text))
            .collect()
    }

    fn press(&mut self, text: &str) {
        let item = self.buttons(text).into_iter().next();
        self.click(&item.unwrap_or_else(|| panic!("no button {text:?}")));
        settle(&mut self.env);
    }

    /// A click on `item`; the work it starts is not run yet.
    fn click(&mut self, item: &SceneItem) {
        let click = Outcome::Click {
            id: item.id,
            at: PointD::default(),
            ctrl: false,
            shift: false,
        };
        let snapshot = panels::read(PanelKind::Versions, &self.env.vm, &ShellSnapshot::default());
        let action: PanelAction = panels::action(&click, None, &snapshot).expect("action");
        panels::apply(&mut self.env.vm, &action);
    }
}

#[test]
fn applying_keeps_the_current_edit_first_and_ctrl_z_returns_to_it() {
    let mut rig = Rig::new();
    let photo = std::fs::read(&rig.paths[0]).expect("photo");
    rig.list();
    let first = rig.brighten();
    rig.press("Save as version");
    assert_eq!(rig.names(), ["Version 2"]);
    let second = rig.brighten();

    rig.press("Version 2");

    assert_eq!(rig.recipe(), first);
    let before = workspace_texts::before_applying("en", "Version 2");
    assert_eq!(rig.names(), ["Version 2".to_owned(), before]);
    assert_eq!(rig.listed()[1].recipe, second);
    rig.env.vm.edit_undo();
    settle(&mut rig.env);
    assert_eq!(rig.recipe(), second);
    assert_eq!(
        std::fs::read(&rig.paths[0]).expect("photo"),
        photo,
        "the file is not written"
    );
}

/// Edit mode on a photo whose edit names a denoised picture; `stored`: `edits.json` names it too.
fn noisy_rig(stored: bool) -> (Rig, EditRecipe) {
    let mut rig = Rig::new();
    let noisy = EditRecipe {
        ai_noise: Some(Arc::new(AiNoise {
            base: BlobKey::parse(&"ab".repeat(32)).expect("a key"),
            model: "m".to_owned(),
            version: "1".to_owned(),
            strength: 60,
        })),
        ..EditRecipe::default()
    };
    let path = rig.paths[0].clone();
    if stored {
        store_at(&rig.file).save(&path, picture(&path), &noisy).expect("save");
    }
    lock(&rig.edits.recipes).insert(MainEnv::leaf(&path), noisy.clone());
    rig.env.vm.toggle_edit_mode();
    settle(&mut rig.env);
    rig.env.vm.toggle_edit_mode();
    settle(&mut rig.env);
    assert_eq!(rig.recipe(), noisy);
    rig.edits.noise_lost.store(true, Ordering::SeqCst);
    (rig, noisy)
}

#[test]
fn a_version_is_applied_over_an_edit_whose_noise_picture_is_gone() {
    let (mut rig, noisy) = noisy_rig(true);
    let id = seed(&rig.file, &rig.paths[0], "warm", &warm(20));
    rig.list();

    rig.command(VersionCommand::Apply(id));

    assert_eq!(rig.recipe(), warm(20));
    assert!(rig.listed().iter().any(|version| version.recipe == noisy));
}

#[test]
fn a_version_does_not_newly_name_a_noise_picture_that_is_gone() {
    let (mut rig, _) = noisy_rig(false);
    rig.list();

    rig.command(VersionCommand::Save);

    assert!(rig.names().is_empty());
    let said = rig.env.vm.status_text();
    assert!(said.contains(&workspace_texts::noise_picture_gone("en")), "{said}");
    assert_ne!(
        workspace_texts::noise_picture_gone("en"),
        workspace_texts::noise_picture_gone("vi")
    );
}

#[test]
fn a_neutral_or_stored_edit_is_replaced_without_another_version() {
    let mut rig = Rig::new();
    rig.list();
    let first = rig.brighten();
    rig.command(VersionCommand::Save);

    rig.command(VersionCommand::Apply(2));
    rig.env.vm.edit_reset(true);
    settle(&mut rig.env);
    rig.command(VersionCommand::Apply(2));

    assert_eq!(rig.recipe(), first);
    assert_eq!(rig.names(), ["Version 2"]);
}

#[test]
fn an_edit_that_cannot_be_kept_is_replaced_only_after_a_yes() {
    let mut rig = Rig::new();
    let store = store_at(&rig.file);
    for warmth in (1_i32..).take(MAX_VERSIONS) {
        let recipe = EditRecipe {
            temperature: warmth,
            ..EditRecipe::default()
        };
        store
            .add_version(&rig.paths[0], picture(&rig.paths[0]), "full", &recipe)
            .expect("add");
    }
    rig.list();
    let current = rig.brighten();

    rig.env.dialog.confirm_answer.store(false, Ordering::SeqCst);
    rig.command(VersionCommand::Apply(2));
    assert_eq!(rig.recipe(), current);
    assert_eq!(lock(&rig.env.dialog.confirmations).len(), 1);

    rig.env.dialog.confirm_answer.store(true, Ordering::SeqCst);
    rig.command(VersionCommand::Apply(2));
    assert_eq!(rig.recipe().temperature, 1);
    assert_eq!(rig.listed().len(), MAX_VERSIONS);
}

#[test]
fn rename_replace_delete_and_its_undo() {
    let mut rig = Rig::new();
    rig.list();
    rig.brighten();
    rig.command(VersionCommand::Save);

    *lock(&rig.env.dialog.text_answer) = Some("  Warm ".to_owned());
    rig.command(VersionCommand::Rename(2));
    assert_eq!(rig.names(), ["Warm"]);

    let second = rig.brighten();
    rig.command(VersionCommand::Replace(2));
    assert_eq!(rig.listed()[0].recipe, second);

    rig.command(VersionCommand::Delete(2));
    assert!(rig.listed().is_empty());
    let undo = workspace_texts::undo_delete_version("en", "Warm");
    rig.press(&undo);
    assert_eq!(rig.names(), ["Warm"]);
    assert_eq!(rig.env.vm.versions_view().expect("view").restorable, None);
}

#[test]
fn versions_follow_a_move_and_its_undo() {
    let mut rig = Rig::new();
    rig.list();
    rig.brighten();
    rig.command(VersionCommand::Save);
    let source = rig.paths[0].clone();
    let moved = PathBuf::from(&source)
        .with_file_name("Sorted")
        .join("a.jpg")
        .to_string_lossy()
        .into_owned();

    rig.env.vm.run_action(0);
    settle(&mut rig.env);
    assert!(rig.has_versions(&moved));
    assert!(!rig.has_versions(&source));

    rig.env.vm.undo();
    settle(&mut rig.env);
    assert!(rig.has_versions(&source));
    assert!(!rig.has_versions(&moved));
}

#[test]
fn a_move_waits_for_the_version_being_written() {
    let mut rig = Rig::new();
    rig.list();
    rig.brighten();
    rig.command(VersionCommand::Save);
    let source = rig.paths[0].clone();
    let moved = PathBuf::from(&source)
        .with_file_name("Sorted")
        .join("a.jpg")
        .to_string_lossy()
        .into_owned();
    let view = rig.env.vm.versions_view().expect("view");

    rig.env
        .vm
        .apply_version_command(&view.photo, view.folder_epoch, VersionCommand::Save);
    rig.env.vm.run_action(0);
    // Everything but the write of the version runs.
    rig.env
        .settle_holding("the move", &["PhotoReviewRs.Versions"], |_| false);
    settle(&mut rig.env);

    assert_eq!(listed_at(&rig.file, &moved).len(), 2);
    assert!(!rig.has_versions(&source));
}

#[test]
fn an_undo_waits_for_the_version_being_written() {
    let mut rig = Rig::new();
    let source = rig.paths[0].clone();
    let next = rig.paths[1].clone();
    let moved = PathBuf::from(&source)
        .with_file_name("Sorted")
        .join("a.jpg")
        .to_string_lossy()
        .into_owned();
    rig.env.vm.run_action(0);
    settle(&mut rig.env);
    rig.list();
    let view = rig.env.vm.versions_view().expect("view");

    rig.env
        .vm
        .apply_version_command(&view.photo, view.folder_epoch, VersionCommand::Save);
    rig.env.vm.undo();
    rig.env
        .settle_holding("everything but the version", &["PhotoReviewRs.Versions"], |_| false);
    assert!(Path::new(&moved).exists(), "the undo waits");
    settle(&mut rig.env);

    assert!(Path::new(&source).exists());
    assert!(!Path::new(&moved).exists());
    assert_eq!(listed_at(&rig.file, &next).len(), 1);
}

#[test]
fn a_move_that_neither_store_can_follow_says_both() {
    let mut rig = Rig::new();
    let file = rig.env.root.join("data").join("collections.json");
    let collections = Arc::new(CollectionStore::new(Arc::new(PhysicalFileSystem), file.clone()));
    rig.env.vm.set_collection_store(Arc::clone(&collections));
    rig.list();
    rig.brighten();
    rig.command(VersionCommand::Save);
    collections
        .add("Trip", std::slice::from_ref(&rig.paths[0]))
        .expect("collection");
    // A folder where the lock file goes: both stores are there and neither can be read or written.
    for store in [&file, &rig.file] {
        let mut lock = store.clone().into_os_string();
        lock.push(".lock");
        let lock = PathBuf::from(lock);
        if lock.exists() {
            std::fs::remove_file(&lock).expect("lock file");
        }
        std::fs::create_dir(&lock).expect("block the lock");
    }

    rig.env.vm.run_action(0);
    settle(&mut rig.env);

    assert!(!Path::new(&rig.paths[0]).exists(), "moved");
    let status = rig.env.vm.status_text();
    assert!(status.contains("Collections were not saved"), "{status}");
    assert!(status.contains("The versions did not follow the file"), "{status}");
}

#[test]
fn a_copy_gives_both_files_their_versions_and_its_undo_leaves_the_source_its_own() {
    let mut rig = Rig::new();
    rig.list();
    rig.brighten();
    rig.command(VersionCommand::Save);
    let source = rig.paths[0].clone();
    let copy = PathBuf::from(&source)
        .with_file_name("Backup")
        .join("a.jpg")
        .to_string_lossy()
        .into_owned();

    rig.env.vm.run_action(1);
    settle(&mut rig.env);
    assert!(rig.has_versions(&source));
    assert!(rig.has_versions(&copy));

    rig.env.vm.undo();
    settle(&mut rig.env);
    assert!(rig.has_versions(&source));
}

#[test]
fn the_duplicate_cleanup_says_when_a_file_it_removes_has_versions() {
    let mut env = MainEnv::new();
    let file = env.root.join("data").join("edits.json");
    env.vm.set_version_store(Arc::new(store_at(&file)));
    let (folder, paths) = env.images("duplicates", &["photo.png", "photo (1).png"]);
    env.open(&folder);
    store_at(&file)
        .add_version(&paths[1], picture(&paths[1]), "kept", &EditRecipe::default())
        .expect("add");

    env.dialog.confirm_answer.store(false, Ordering::SeqCst);
    env.vm.remove_duplicates(true);
    env.settle();

    assert!(env.bin.recycled().is_empty());
    let asked = (
        workspace_texts::text_for("en", WorkspaceText::PanelVersions),
        workspace_texts::removes_versions("en", 1),
    );
    assert_eq!(*lock(&env.dialog.confirmations), [asked]);
}

#[test]
fn the_store_and_not_the_listed_panel_says_whether_the_edit_is_kept() {
    let mut rig = Rig::new();
    let photo = rig.paths[0].clone();
    seed(&rig.file, &photo, "Other", &warm(1));
    rig.list();
    let current = rig.brighten();
    rig.command(VersionCommand::Save);
    assert_eq!(rig.names(), ["Other", "Version 3"]);
    // Another window writes over the version that holds the current edit.
    store_at(&rig.file)
        .replace_version(&photo, picture(&photo), 3, &warm(7))
        .expect("replace");

    rig.command(VersionCommand::Apply(2));

    assert_eq!(rig.recipe(), warm(1));
    let before = workspace_texts::before_applying("en", "Other");
    assert_eq!(rig.names(), ["Other".to_owned(), "Version 3".to_owned(), before]);
    assert_eq!(rig.listed()[2].recipe, current);
}

#[test]
fn a_version_applied_over_the_open_crop_frame_survives_escape() {
    let mut rig = Rig::in_layout(true);
    let version = EditRecipe {
        temperature: 3,
        crop: Some(CropRecipe {
            size: 500,
            ..CropRecipe::default()
        }),
        ..EditRecipe::default()
    };
    seed(&rig.file, &rig.paths[0], "Cropped", &version);
    rig.list();
    rig.env.vm.apply_workspace_command(ReviewCommand::TOGGLE_CROP);
    settle(&mut rig.env);
    assert!(rig.env.vm.is_cropping());

    rig.command(VersionCommand::Apply(2));
    assert!(!rig.env.vm.is_cropping());
    rig.env.vm.apply_workspace_command(ReviewCommand::WORKSPACE_ESCAPE);
    settle(&mut rig.env);

    assert_eq!(lock(&rig.edits.recipes).get("a.jpg"), Some(&version));
}

#[test]
fn save_waits_for_the_list_that_numbers_the_name() {
    let mut rig = Rig::new();
    seed(&rig.file, &rig.paths[0], "Version 2", &warm(1));
    rig.brighten();
    rig.env.vm.want_versions(true);

    rig.command(VersionCommand::Save);

    assert_eq!(rig.names(), ["Version 2"]);
    rig.command(VersionCommand::Save);
    assert_eq!(rig.names(), ["Version 2", "Version 3"]);
}

#[test]
fn a_list_waits_for_the_pending_save_of_its_photo() {
    const SAVE: &str = "PhotoReviewRs.EditSave";
    let mut rig = Rig::new();
    seed(&rig.file, &rig.paths[0], "kept", &warm(1));
    rig.env.vm.edit_adjust(1, false);
    rig.env.settle_holding("everything but the save", &[SAVE], |_| false);
    assert_eq!(rig.env.runner.count_of(SAVE), 1);

    rig.env.vm.want_versions(true);

    assert_eq!(rig.env.runner.count_of("PhotoReviewRs.Versions"), 0);
    settle(&mut rig.env);
    assert_eq!(rig.names(), ["kept"]);
}

#[test]
fn versions_follow_a_rename_and_its_undo() {
    let mut rig = Rig::new();
    rig.list();
    rig.brighten();
    rig.command(VersionCommand::Save);
    rig.command(VersionCommand::Save);
    rig.command(VersionCommand::Delete(3));
    let source = rig.paths[0].clone();
    // The fake picture is known by the first letter of its file name.
    let renamed = PathBuf::from(&source)
        .with_file_name("a9.jpg")
        .to_string_lossy()
        .into_owned();

    rig.env.vm.rename_current("a9");
    settle(&mut rig.env);
    assert!(rig.has_versions(&renamed));
    assert!(!rig.has_versions(&source));
    let view = rig.env.vm.versions_view().expect("view");
    assert_eq!(view.photo, renamed);
    assert_eq!(view.restorable.as_deref(), Some("Version 3"));

    rig.env.vm.undo();
    settle(&mut rig.env);
    assert!(rig.has_versions(&source));
    assert!(!rig.has_versions(&renamed));
    let view = rig.env.vm.versions_view().expect("view");
    assert_eq!(view.restorable.as_deref(), Some("Version 3"));
}

#[test]
fn deleted_versions_follow_a_move_too() {
    let mut rig = Rig::new();
    rig.list();
    rig.brighten();
    rig.command(VersionCommand::Save);
    rig.command(VersionCommand::Delete(2));
    let moved = PathBuf::from(&rig.paths[0])
        .with_file_name("Sorted")
        .join("a.jpg")
        .to_string_lossy()
        .into_owned();

    rig.env.vm.run_action(0);
    settle(&mut rig.env);

    assert!(store_at(&rig.file).has_version_records(&moved).expect("read"));
}

#[test]
fn a_damaged_file_of_edits_is_not_reported_after_a_move() {
    let mut rig = Rig::new();
    std::fs::create_dir_all(rig.file.parent().expect("folder")).expect("folder");
    std::fs::write(&rig.file, b"{").expect("damaged file");

    rig.env.vm.run_action(0);
    settle(&mut rig.env);

    assert!(!Path::new(&rig.paths[0]).exists(), "moved");
    let status = rig.env.vm.status_text();
    assert!(!status.contains("versions did not follow"), "{status}");
    assert_eq!(std::fs::read(&rig.file).expect("file"), b"{");
}

/// Three photos in the grid of the workspace with the first two selected, each of those with one version.
fn two_selected_with_versions() -> (MainEnv, PathBuf, String) {
    let mut env = MainEnv::new();
    let file = env.root.join("data").join("edits.json");
    env.vm.set_version_store(Arc::new(store_at(&file)));
    use_workspace(&mut env);
    let (folder, paths) = env.images("album", &["0.jpg", "1.jpg", "2.jpg"]);
    env.open(&folder);
    env.vm.show_view(WorkspaceView::Grid);
    env.settle();
    for path in &paths[..2] {
        seed(&file, path, "kept", &warm(1));
    }
    let epoch = env.vm.folder_load_epoch();
    env.vm.select_photo(&paths[1], epoch, SelectKind::Range);
    env.settle();
    (env, file, folder)
}

fn listed_at(file: &Path, path: &str) -> Vec<(u64, String)> {
    let versions = store_at(file).versions(path, picture(path)).expect("versions");
    versions.into_iter().map(|version| (version.id, version.name)).collect()
}

fn inside(folder: &str, sub: &str, name: &str) -> String {
    let path = if sub.is_empty() {
        Path::new(folder).join(name)
    } else {
        Path::new(folder).join(sub).join(name)
    };
    path.to_string_lossy().into_owned()
}

fn holds(file: &Path, path: &str) -> bool {
    store_at(file).load().expect("load").has_versions(path)
}

#[test]
fn the_undo_of_a_batch_copy_leaves_the_versions_of_the_sources_and_the_copies() {
    let (mut env, file, folder) = two_selected_with_versions();
    let kept = vec![(2, "kept".to_owned())];

    env.vm.run_action(1);
    env.settle();
    for name in ["0.jpg", "1.jpg"] {
        assert!(holds(&file, &inside(&folder, "Backup", name)), "{name}");
    }

    env.vm.undo();
    env.settle();

    for name in ["0.jpg", "1.jpg"] {
        assert_eq!(listed_at(&file, &inside(&folder, "", name)), kept, "{name}");
        assert!(holds(&file, &inside(&folder, "Backup", name)), "{name}");
    }
}

#[test]
fn versions_follow_a_batch_move_and_its_undo() {
    let (mut env, file, folder) = two_selected_with_versions();

    env.vm.run_action(0);
    env.settle();
    for name in ["0.jpg", "1.jpg"] {
        assert!(holds(&file, &inside(&folder, "Sorted", name)), "{name}");
        assert!(!holds(&file, &inside(&folder, "", name)), "{name}");
    }

    env.vm.undo();
    env.settle();
    for name in ["0.jpg", "1.jpg"] {
        assert!(holds(&file, &inside(&folder, "", name)), "{name}");
        assert!(!holds(&file, &inside(&folder, "Sorted", name)), "{name}");
    }
}

#[test]
fn a_copy_of_a_capture_group_gives_each_file_its_versions() {
    let mut env = MainEnv::with_options(EnvOptions {
        settings: Box::new(|settings| {
            settings.raw_support_enabled = true;
            settings.raw_pair_mode = RawPairMode::PreferJpeg;
        }),
        ..EnvOptions::default()
    });
    let file = env.root.join("data").join("edits.json");
    env.vm.set_version_store(Arc::new(store_at(&file)));
    let (folder, paths) = env.images("album", &["a.cr3", "a.jpg"]);
    env.open(&folder);
    assert_eq!(env.vm.catalog().count(), 1, "one capture");
    for path in &paths {
        seed(&file, path, "kept", &warm(1));
    }

    env.vm.run_action(1);
    env.settle();

    for name in ["a.cr3", "a.jpg"] {
        assert!(holds(&file, &inside(&folder, "Backup", name)), "{name}");
    }
}

/// Records what it is asked; the version `fails` belongs to another picture.
#[derive(Default)]
struct VersionExporter {
    requests: Mutex<Vec<ExportRequest>>,
    fails: Option<u64>,
}

impl JpegExporter for VersionExporter {
    fn export(
        &self,
        request: &ExportRequest,
        _cancel: &CancelToken,
        _stage: &dyn Fn(ExportStage),
    ) -> Result<Exported, ExportFailure> {
        lock(&self.requests).push(request.clone());
        if self.fails.is_some() && request.version.map(|version| version.id) == self.fails {
            return Err(ExportFailure::OtherPicture);
        }
        let dng = request.options.format == ExportFormat::Dng;
        let notes = match request.version {
            _ if !dng => Vec::new(),
            None => vec![ExportNote::Crop],
            Some(_) => vec![ExportNote::Tone, ExportNote::Crop],
        };
        Ok(Exported {
            path: PathBuf::from("Export").join(if dng { "a.dng" } else { "a.jpg" }),
            width: 60,
            height: 40,
            bytes: 12,
            preview_only: false,
            levels16: None,
            notes,
        })
    }
}

/// Two versions, and a current edit that is neither of them.
fn exporting(fails: Option<u64>) -> (Rig, Arc<VersionExporter>, EditRecipe) {
    let mut rig = Rig::new();
    seed(&rig.file, &rig.paths[0], "Warm", &warm(3));
    seed(&rig.file, &rig.paths[0], "Cold", &warm(-3));
    let current = rig.brighten();
    let exporter = Arc::new(VersionExporter {
        fails,
        ..VersionExporter::default()
    });
    rig.env.vm.set_exporter(exporter.clone());
    (rig, exporter, current)
}

fn version_of(rig: &Rig, id: u64) -> Option<ExportVersion> {
    Some(ExportVersion {
        id,
        picture: picture(&rig.paths[0]),
    })
}

#[test]
fn exporting_a_version_sends_its_recipe_not_the_edit_on_screen() {
    let (mut rig, exporter, current) = exporting(None);
    let view = rig.env.vm.versions_view().expect("view");
    assert_ne!(current, warm(-3));

    rig.env.vm.export_version(&view.photo, view.folder_epoch, 3);
    settle(&mut rig.env);

    let requests = lock(&exporter.requests).clone();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].edit, EditLook::of(&warm(-3)));
    assert_eq!(requests[0].version, version_of(&rig, 3));
}

#[test]
fn exporting_all_versions_takes_the_current_edit_and_reports_the_one_that_failed() {
    let (mut rig, exporter, current) = exporting(Some(2));
    let view = rig.env.vm.versions_view().expect("view");

    rig.env.vm.export_all_versions(&view.photo, view.folder_epoch);
    settle(&mut rig.env);

    let requests = lock(&exporter.requests).clone();
    let sent: Vec<_> = requests
        .iter()
        .map(|request| (request.edit.clone(), request.version))
        .collect();
    assert_eq!(
        sent,
        [
            (EditLook::of(&current), None),
            (EditLook::of(&warm(3)), version_of(&rig, 2)),
            (EditLook::of(&warm(-3)), version_of(&rig, 3)),
        ]
    );
    let summary = batch_export_texts::summary("en", 2, 1, 0);
    assert_eq!(rig.env.vm.status_text(), summary);
    let listed = format!("{summary}\n\nWarm: {}", batch_export_texts::other_picture("en"));
    assert_eq!(
        *lock(&rig.env.dialog.errors),
        [(batch_export_texts::title("en"), listed)]
    );
}

#[test]
fn a_dng_export_of_all_versions_names_once_what_the_files_leave_out() {
    let (mut rig, _exporter, _) = exporting(None);
    rig.env
        .vm
        .apply_export_action(ExportMenuAction::Format(ExportFormat::Dng));
    let view = rig.env.vm.versions_view().expect("view");

    rig.env.vm.export_all_versions(&view.photo, view.folder_epoch);
    settle(&mut rig.env);

    assert_eq!(
        rig.env.vm.status_text(),
        format!(
            "{} {}",
            batch_export_texts::summary("en", 3, 0, 0),
            export_texts::dng_done("en", &[ExportNote::Tone, ExportNote::Crop])
        )
    );
}

#[test]
fn exporting_all_versions_writes_no_file_for_an_unreadable_one_and_names_it() {
    let mut rig = Rig::new();
    let photo = rig.paths[0].clone();
    seed(&rig.file, &photo, "Warm", &warm(3));
    let broken = seed(&rig.file, &photo, "Broken", &warm(5));
    seed(&rig.file, &photo, "Cold", &warm(-3));
    // As a newer build would leave it.
    let mut stored: serde_json::Value = serde_json::from_slice(&std::fs::read(&rig.file).expect("read")).expect("json");
    let record = stored["versions"]
        .as_array_mut()
        .expect("versions")
        .iter_mut()
        .find(|record| record["id"] == broken)
        .expect("record");
    record["develop"] = serde_json::json!({"process": 10});
    std::fs::write(&rig.file, serde_json::to_vec(&stored).expect("json")).expect("write");
    let current = rig.brighten();
    let exporter = Arc::new(VersionExporter::default());
    rig.env.vm.set_exporter(exporter.clone());
    let view = rig.env.vm.versions_view().expect("view");

    rig.env.vm.export_all_versions(&view.photo, view.folder_epoch);
    settle(&mut rig.env);

    let sent: Vec<_> = lock(&exporter.requests)
        .iter()
        .map(|request| (request.edit.clone(), request.version))
        .collect();
    assert_eq!(
        sent,
        [
            (EditLook::of(&current), None),
            (EditLook::of(&warm(3)), version_of(&rig, 2)),
            (EditLook::of(&warm(-3)), version_of(&rig, 4)),
        ]
    );
    let summary = batch_export_texts::summary("en", 3, 1, 0);
    assert_eq!(rig.env.vm.status_text(), summary);
    let reason = text_for("en", FeatureText::Export(ExportText::EditUnreadable));
    assert_eq!(
        *lock(&rig.env.dialog.errors),
        [(
            batch_export_texts::title("en"),
            format!("{summary}\n\nBroken: {reason}")
        )]
    );
}

#[test]
fn a_version_export_for_another_folder_load_or_a_deleted_version_writes_nothing() {
    let (mut rig, exporter, _) = exporting(None);
    let view = rig.env.vm.versions_view().expect("view");

    rig.env.vm.export_version(&view.photo, view.folder_epoch - 1, 2);
    settle(&mut rig.env);
    assert!(!rig.env.vm.is_exporting());
    rig.env.vm.export_version(&view.photo, view.folder_epoch, 9);
    settle(&mut rig.env);

    assert!(lock(&exporter.requests).is_empty());
    assert!(
        rig.env
            .vm
            .status_text()
            .ends_with(&batch_export_texts::version_gone("en"))
    );
}

/// The export buttons of the panel: "Export all versions", then the one of each version.
fn export_enabled(rig: &Rig) -> Vec<bool> {
    let mut buttons = rig.buttons("Export all versions");
    buttons.extend(rig.buttons(EXPORT_GLYPH));
    buttons.into_iter().map(|item| item.enabled).collect()
}

const EXPORT_GLYPH: &str = "\u{2193}";

fn answer_export(rig: &Rig) {
    let result = ExportDialogResult {
        options: ExportOptions {
            quality: 75,
            ..ExportOptions::default()
        },
        run: true,
        preset_changes: Vec::new(),
    };
    *lock(&rig.env.dialog.export_answer) = Some(result);
}

#[test]
fn the_export_options_button_exports_all_versions_with_the_chosen_options() {
    let (mut rig, exporter, _) = exporting(None);
    rig.list();
    answer_export(&rig);

    rig.press("Export options…");

    let shown = lock(&rig.env.dialog.export_requests).clone();
    assert_eq!(shown.len(), 1);
    assert_eq!(shown[0].scope, "All versions of a.jpg");
    let requests = lock(&exporter.requests).clone();
    assert_eq!(requests.len(), 3);
    assert!(requests.iter().all(|request| request.options.quality == 75));
}

#[test]
fn a_photo_left_while_the_options_of_its_versions_are_open_is_not_exported() {
    let (mut rig, exporter, _) = exporting(None);
    rig.list();
    let view = rig.env.vm.versions_view().expect("view");
    let (_, asked) = rig.env.vm.begin_version_export_options(&view.photo, view.folder_epoch);
    let asked = asked.expect("a dialog");
    answer_export(&rig);
    let result = lock(&rig.env.dialog.export_answer).clone();

    rig.env.vm.next();
    settle(&mut rig.env);
    rig.env.vm.finish_export_options(asked, result);
    settle(&mut rig.env);

    assert!(lock(&exporter.requests).is_empty());
    assert_eq!(rig.env.vm.status_text(), text_for("en", FeatureText::ActionNotRun));
}

#[test]
fn the_panel_exports_the_version_of_the_row_that_is_clicked() {
    let (mut rig, exporter, _) = exporting(None);
    rig.list();
    assert_eq!(export_enabled(&rig), [true, true, true]);
    let second = rig.buttons(EXPORT_GLYPH).remove(1);

    rig.click(&second);
    settle(&mut rig.env);

    let requests = lock(&exporter.requests).clone();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].version, version_of(&rig, 3));
    assert_eq!(requests[0].edit, EditLook::of(&warm(-3)));
}

#[test]
fn the_panel_exports_all_versions_and_its_buttons_wait_for_that_export() {
    let (mut rig, exporter, _) = exporting(None);
    rig.list();
    let all = rig.buttons("Export all versions").remove(0);

    rig.click(&all);

    assert!(rig.env.vm.is_exporting());
    assert_eq!(export_enabled(&rig), [false, false, false]);
    settle(&mut rig.env);
    let sent: Vec<_> = lock(&exporter.requests).iter().map(|request| request.version).collect();
    assert_eq!(sent, [None, version_of(&rig, 2), version_of(&rig, 3)]);
    assert_eq!(export_enabled(&rig), [true, true, true]);
}

#[test]
fn the_export_buttons_wait_for_a_change_of_the_versions_and_for_a_file_action() {
    let (mut rig, _, _) = exporting(None);
    rig.list();
    let view = rig.env.vm.versions_view().expect("view");

    rig.env
        .vm
        .apply_version_command(&view.photo, view.folder_epoch, VersionCommand::Save);
    assert_eq!(export_enabled(&rig), [false, false, false]);
    settle(&mut rig.env);

    rig.env.vm.run_action(1);
    assert!(rig.env.vm.is_file_action_in_progress());
    assert!(export_enabled(&rig).iter().all(|enabled| !enabled));
    settle(&mut rig.env);
}

#[test]
fn the_panel_has_no_export_buttons_without_an_exporter() {
    let mut rig = Rig::new();
    seed(&rig.file, &rig.paths[0], "Warm", &warm(3));
    rig.list();

    assert!(export_enabled(&rig).is_empty());
    assert_eq!(rig.buttons("Warm").len(), 1);
}

fn masks(exposure: i32) -> Arc<Locals> {
    let mask = Mask {
        on: true,
        invert: false,
        shape: Shape::Linear {
            from: Point { x: 0, y: 0 },
            to: Point { x: 0, y: 50_000 },
        },
        range: None,
        tone: MaskTone {
            exposure,
            ..MaskTone::default()
        },
    };
    Arc::new(Locals {
        masks: vec![Arc::new(mask)],
        spots: Vec::new(),
        removals: Vec::new(),
    })
}

/// A version of the first photo that says `locals` about its masks.
fn seed_saying(rig: &Rig, name: &str, values: &EditRecipe, locals: LocalsChange) {
    let photo = &rig.paths[0];
    store_at(&rig.file)
        .add_version_with(photo, picture(photo), name, values, locals, &|| Ok(()))
        .expect("add");
}

/// A version of the first photo with these masks, and the key of their file.
fn seed_masked(rig: &Rig, name: &str, values: &EditRecipe, locals: &Arc<Locals>) -> LocalsKey {
    let key = rig.edits.store_locals(locals).expect("masks");
    seed_saying(rig, name, values, LocalsChange::Set(key));
    key
}

fn with_masks(values: EditRecipe, locals: &Arc<Locals>) -> EditRecipe {
    EditRecipe {
        locals: Some(Arc::clone(locals)),
        ..values
    }
}

fn said(rig: &Rig) -> Vec<LocalsChange> {
    rig.listed().iter().map(|version| version.locals).collect()
}

#[test]
fn applying_a_version_applies_its_masks_and_the_version_kept_first_has_the_replaced_ones() {
    let mut rig = Rig::new();
    let key = seed_masked(&rig, "Masked", &warm(3), &masks(-50));
    seed_saying(&rig, "Plain", &warm(-3), LocalsChange::Clear);
    rig.list();

    rig.command(VersionCommand::Apply(2));

    assert_eq!(rig.recipe(), with_masks(warm(3), &masks(-50)));
    assert_eq!(rig.names(), ["Masked", "Plain"], "a neutral edit is not kept");
    let current = rig.brighten();

    rig.command(VersionCommand::Apply(3));

    assert_eq!(rig.recipe(), warm(-3));
    let before = workspace_texts::before_applying("en", "Plain");
    assert_eq!(rig.names(), ["Masked".to_owned(), "Plain".to_owned(), before]);
    assert_eq!(rig.listed()[2].recipe, current.without_locals());
    assert_eq!(said(&rig)[2], LocalsChange::Set(key));
    rig.env.vm.edit_undo();
    settle(&mut rig.env);
    assert_eq!(rig.recipe(), current);
    assert_eq!(lock(&rig.edits.recipes).get("a.jpg"), Some(&current));
}

#[test]
fn a_version_that_says_nothing_about_masks_leaves_those_of_the_photo() {
    let mut rig = Rig::new();
    seed_masked(&rig, "Masked", &warm(3), &masks(-50));
    seed(&rig.file, &rig.paths[0], "Old", &warm(-3));
    rig.list();
    rig.command(VersionCommand::Apply(2));

    rig.command(VersionCommand::Apply(3));

    assert_eq!(rig.recipe(), with_masks(warm(-3), &masks(-50)));
    assert_eq!(rig.names(), ["Masked", "Old"]);
}

#[test]
fn a_version_with_the_same_values_but_no_masks_does_not_hold_the_edit() {
    let mut rig = Rig::new();
    let key = seed_masked(&rig, "Masked", &warm(3), &masks(-50));
    seed_saying(&rig, "Plain", &warm(3), LocalsChange::Clear);
    rig.list();
    rig.command(VersionCommand::Apply(2));
    rig.command(VersionCommand::Delete(2));

    rig.command(VersionCommand::Apply(3));

    assert_eq!(rig.recipe(), warm(3));
    let before = workspace_texts::before_applying("en", "Plain");
    assert_eq!(rig.names(), ["Plain".to_owned(), before]);
    assert_eq!(said(&rig), [LocalsChange::Clear, LocalsChange::Set(key)]);
}

#[test]
fn saving_and_replacing_a_version_store_the_masks_of_the_edit() {
    let mut rig = Rig::new();
    let key = seed_masked(&rig, "Masked", &warm(3), &masks(-50));
    seed(&rig.file, &rig.paths[0], "Old", &warm(1));
    seed_saying(&rig, "Plain", &warm(-3), LocalsChange::Clear);
    rig.list();
    rig.command(VersionCommand::Apply(2));

    rig.command(VersionCommand::Save);
    rig.command(VersionCommand::Replace(3));

    let set = LocalsChange::Set(key);
    assert_eq!(said(&rig), [set, set, LocalsChange::Clear, set]);

    rig.command(VersionCommand::Apply(4));
    rig.command(VersionCommand::Replace(3));
    rig.command(VersionCommand::Save);

    assert_eq!(
        said(&rig),
        [set, LocalsChange::Clear, LocalsChange::Clear, set, LocalsChange::Clear]
    );
}

#[test]
fn a_version_whose_file_of_masks_is_lost_is_not_applied() {
    let mut rig = Rig::new();
    let key = seed_masked(&rig, "Masked", &warm(3), &masks(-50));
    std::fs::remove_file(rig.edits.files().path(key)).expect("remove");
    rig.list();
    let current = rig.brighten();

    rig.command(VersionCommand::Apply(2));

    assert_eq!(rig.recipe(), current);
    assert_eq!(rig.names(), ["Masked"]);
    let text = workspace_texts::text_for("en", WorkspaceText::VersionMasksUnreadable);
    let status = rig.env.vm.status_text();
    assert!(status.contains(&text), "{status}");
}

#[test]
fn a_version_with_masks_is_not_applied_when_the_worker_panics() {
    let mut rig = Rig::new();
    seed_masked(&rig, "Masked", &warm(3), &masks(-50));
    rig.list();
    let current = rig.brighten();
    rig.edits.load_panics.store(true, Ordering::SeqCst);

    rig.command(VersionCommand::Apply(2));

    assert_eq!(rig.recipe(), current);
    assert!(lock(&rig.env.dialog.confirmations).is_empty(), "nothing to ask");
    let text = workspace_texts::text_for("en", WorkspaceText::VersionMasksUnreadable);
    let status = rig.env.vm.status_text();
    assert!(status.contains(&text), "{status}");
    // The job that panicked brought no list: it is read again.
    rig.list();
    assert_eq!(rig.names(), ["Masked"]);
}

#[test]
fn a_version_that_says_nothing_about_masks_does_not_hold_an_edit_without_them() {
    let mut rig = Rig::new();
    seed(&rig.file, &rig.paths[0], "Old", &warm(3));
    seed_masked(&rig, "Masked", &warm(-3), &masks(-50));
    rig.list();
    rig.command(VersionCommand::Apply(2));

    rig.command(VersionCommand::Apply(3));

    let before = workspace_texts::before_applying("en", "Masked");
    assert_eq!(rig.names(), ["Old".to_owned(), "Masked".to_owned(), before]);
    assert_eq!(said(&rig)[2], LocalsChange::Clear);
    rig.command(VersionCommand::Apply(4));
    assert_eq!(rig.recipe(), warm(3));
}

#[test]
fn each_version_is_exported_with_its_own_masks_and_one_with_a_lost_file_is_named() {
    let mut rig = Rig::new();
    seed_masked(&rig, "Masked", &warm(3), &masks(-50));
    seed_saying(&rig, "Plain", &warm(-3), LocalsChange::Clear);
    let lost = seed_masked(&rig, "Lost", &warm(5), &masks(40));
    seed(&rig.file, &rig.paths[0], "Old", &warm(1));
    std::fs::remove_file(rig.edits.files().path(lost)).expect("remove");
    rig.list();
    rig.command(VersionCommand::Apply(2));
    let exporter = Arc::new(VersionExporter::default());
    rig.env.vm.set_exporter(exporter.clone());
    let view = rig.env.vm.versions_view().expect("view");

    rig.env.vm.export_all_versions(&view.photo, view.folder_epoch);
    settle(&mut rig.env);

    let sent: Vec<_> = lock(&exporter.requests)
        .iter()
        .map(|request| (request.edit.clone(), request.version))
        .collect();
    let masked = EditLook::of(&with_masks(warm(3), &masks(-50)));
    assert!(masked.locals.is_some());
    assert_eq!(
        sent,
        [
            (masked.clone(), None),
            (masked, version_of(&rig, 2)),
            (EditLook::of(&warm(-3)), version_of(&rig, 3)),
            (EditLook::of(&warm(1)), version_of(&rig, 5)),
        ]
    );
    let summary = batch_export_texts::summary("en", 4, 1, 0);
    assert_eq!(rig.env.vm.status_text(), summary);
    let reason = text_for("en", FeatureText::Export(ExportText::EditUnreadable));
    assert_eq!(
        *lock(&rig.env.dialog.errors),
        [(batch_export_texts::title("en"), format!("{summary}\n\nLost: {reason}"))]
    );
}

/// The open photo and folder load, as the mask panel names them.
fn shown(rig: &Rig) -> (String, i64) {
    let photo = rig.env.vm.edit_photo().expect("edit mode").to_owned();
    (photo, rig.env.vm.workspace_revisions().folder)
}

#[test]
fn a_mask_still_to_be_placed_does_not_redraw_the_mask_of_an_applied_version() {
    let mut rig = Rig::in_layout(true);
    seed_masked(&rig, "Masked", &warm(3), &masks(-50));
    rig.list();
    let (photo, epoch) = shown(&rig);
    rig.env.vm.add_mask(&photo, epoch, MaskKind::Linear);
    settle(&mut rig.env);
    assert!(rig.env.vm.mask_tool().is_some_and(|tool| tool.fresh));

    rig.command(VersionCommand::Apply(2));
    let version = with_masks(warm(3), &masks(-50));
    assert_eq!(rig.recipe(), version);

    assert!(rig.env.vm.mask_tool().is_some_and(|tool| !tool.fresh));
    let drag = MaskDrag::Place {
        from: PointD { x: 0.2, y: 0.2 },
        to: PointD { x: 0.8, y: 0.8 },
    };
    rig.env.vm.drag_mask(&photo, epoch, drag);
    rig.env.vm.mask_drag_end();
    settle(&mut rig.env);
    assert_eq!(rig.recipe(), version);
}

#[test]
fn a_spot_searched_when_a_version_is_applied_is_not_added_to_it() {
    let mut rig = Rig::in_layout(true);
    seed_saying(&rig, "Plain", &warm(3), LocalsChange::Clear);
    rig.list();
    let finder: SpotFinder = Arc::new(
        |_: &PlatformImage, _: &EditLook, target: Point, _: i32, _: &CancelToken| {
            Some(Point {
                x: target.x + 10_000,
                y: target.y,
            })
        },
    );
    rig.env.vm.set_spot_finder(finder);
    let (photo, epoch) = shown(&rig);
    rig.env.vm.toggle_spot_tool(&photo, epoch);
    settle(&mut rig.env);
    rig.env.vm.place_spot(&photo, epoch, PointD { x: 0.25, y: 0.5 });
    rig.env
        .settle_holding("the search held back", &["PhotoReviewRs.SpotSearch"], |_| false);
    assert_eq!(rig.env.vm.pending_spots().len(), 1);

    let view = rig.env.vm.versions_view().expect("view");
    rig.env
        .vm
        .apply_version_command(&view.photo, view.folder_epoch, VersionCommand::Apply(2));
    assert_eq!(rig.recipe(), warm(3));
    settle(&mut rig.env);

    assert!(rig.env.vm.pending_spots().is_empty());
    assert!(rig.env.vm.spots().is_empty());
    assert_eq!(rig.recipe(), warm(3));
}

#[test]
fn a_spot_searched_when_a_version_without_masks_is_applied_is_still_added() {
    let mut rig = Rig::in_layout(true);
    seed(&rig.file, &rig.paths[0], "Old", &warm(3));
    rig.list();
    // Not neutral: it is kept first, so the version is applied when the worker answers.
    rig.brighten();
    let finder: SpotFinder = Arc::new(
        |_: &PlatformImage, _: &EditLook, target: Point, _: i32, _: &CancelToken| {
            Some(Point {
                x: target.x + 10_000,
                y: target.y,
            })
        },
    );
    rig.env.vm.set_spot_finder(finder);
    let (photo, epoch) = shown(&rig);
    rig.env.vm.toggle_spot_tool(&photo, epoch);
    settle(&mut rig.env);
    rig.env.vm.place_spot(&photo, epoch, PointD { x: 0.25, y: 0.5 });

    let view = rig.env.vm.versions_view().expect("view");
    rig.env
        .vm
        .apply_version_command(&view.photo, view.folder_epoch, VersionCommand::Apply(2));
    rig.env
        .settle_holding("the search held back", &["PhotoReviewRs.SpotSearch"], |_| false);
    // The queued path: the replaced edit was kept first.
    assert_eq!(rig.names().len(), 2);
    assert_eq!(rig.recipe(), warm(3));
    assert_eq!(rig.env.vm.pending_spots().len(), 1);

    settle(&mut rig.env);

    assert!(rig.env.vm.pending_spots().is_empty());
    assert_eq!(rig.env.vm.spots().len(), 1);
    assert_eq!(rig.recipe().temperature, 3);
}

#[test]
fn a_version_export_before_the_options_were_read_uses_the_stored_ones() {
    let (mut rig, exporter, _) = exporting(None);
    let store = Arc::new(ExportStore::new(
        Arc::new(PhysicalFileSystem),
        rig.env.paths.export_file(),
    ));
    let changes = ExportChanges {
        format: Some(ExportFormat::Png16),
        ..ExportChanges::default()
    };
    store.remember(changes).expect("seed export.json");
    rig.env.vm.set_export_store(store);
    let view = rig.env.vm.versions_view().expect("view");

    rig.env.vm.export_version(&view.photo, view.folder_epoch, 3);
    settle(&mut rig.env);

    let requests = lock(&exporter.requests).clone();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].options.format, ExportFormat::Png16);
}
