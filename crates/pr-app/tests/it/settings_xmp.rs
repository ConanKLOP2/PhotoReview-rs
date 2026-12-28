//! "Save settings to XMP" on `MainViewModel`, over the real writer on files under a `TempRoot` and an edit source in
//! memory. Rust-only, no C# counterpart.

use crate::support;

use std::collections::HashMap;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use pr_app::coordinators::develop::{EditAnswer, EditHandle, EditLook, EditSource, ToneRenderer};
use pr_app::coordinators::metadata::{MetadataFailure, MetadataWriter, SettingsMetadataWriter, SettingsRequest};
use pr_app::menus::edit::{EditAction, SettingsXmpMenu};
use pr_app::viewmodels::edit::EditParam;
use pr_core::abstractions::{FileReplacer, SystemClock};
use pr_core::edit::recipe::{EditRecipe, Geometry};
use pr_core::edit::store::Fingerprint;
use pr_core::io::physical::PhysicalFileSystem;
use pr_core::library::json_store::StoreError;
use pr_core::metadata::{
    LabelNames, Rating, RawFrame, SettingsBlock, SettingsExpected, SettingsState, ToneSettings, WriteOutcome,
    XmpChange, patch_jpeg, read, settings_state,
};
use pr_core::sync::CancelToken;
use pr_imaging::decode_types::PlatformImage;
use pr_imaging::develop::RenderScale;
use pr_imaging::develop::render::LookError;
use pr_test_support::TempRoot;
use support::main_env::MainEnv;
use support::preview_fakes::lock;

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

/// The recipes in memory, by file name.
#[derive(Default)]
struct Recipes(Mutex<HashMap<String, EditRecipe>>, Mutex<Option<RawFrame>>);

impl EditSource for Recipes {
    fn lookup(&self, _photo: &str) -> EditAnswer {
        EditAnswer::Unchanged
    }

    fn reset(&self) {}

    fn raw_frame(&self, _photo: &str) -> Option<RawFrame> {
        *lock(&self.1)
    }

    fn open(&self, photo: &str) -> Result<EditHandle, String> {
        Ok(EditHandle {
            recipe: lock(&self.0).get(&MainEnv::leaf(photo)).cloned().unwrap_or_default(),
            fingerprint: Fingerprint {
                hash: [0; 32],
                length: 1,
            },
        })
    }

    fn save(&self, photo: &str, handle: &EditHandle) -> Result<(), StoreError> {
        lock(&self.0).insert(MainEnv::leaf(photo), handle.recipe.clone());
        Ok(())
    }
}

struct Rig {
    env: MainEnv,
    folder: String,
    settings: PathBuf,
    recipes: Arc<Recipes>,
}

impl Rig {
    /// A RAW and an unrelated JPEG, edit mode open on the RAW, rating on; `recipe` is what the RAW holds.
    fn new(switch_on: bool, recipe: EditRecipe) -> Self {
        let mut env = MainEnv::new();
        let recipes = Arc::new(Recipes::default());
        lock(&recipes.0).insert("a.cr3".to_owned(), recipe);
        let renderer: ToneRenderer = Arc::new(|_: &PlatformImage, _: &EditLook, _: RenderScale, _: &CancelToken| {
            Ok::<Option<PlatformImage>, LookError>(None)
        });
        env.vm
            .set_develop(Arc::clone(&recipes) as Arc<dyn EditSource>, renderer);
        let settings = env.root.join("metadata-settings.json");
        std::fs::write(
            &settings,
            format!(r#"{{"ratingEnabled":true,"settingsXmp":{switch_on}}}"#),
        )
        .expect("settings");
        let writer = Arc::new(SettingsMetadataWriter::new(
            Arc::new(PhysicalFileSystem),
            Arc::new(RenameReplacer),
            Arc::new(SystemClock),
            settings.clone(),
            env.root.join("xmp-backup"),
        ));
        env.vm.set_metadata_writer(writer.clone(), true);
        env.vm.set_rating_store(writer);
        let (folder, _) = env.images("album", &["a.cr3", "b.jpg"]);
        env.open(&folder);
        env.vm.toggle_edit_mode();
        env.dialog.confirm_answer.store(true, Ordering::SeqCst);
        let mut rig = Self {
            env,
            folder,
            settings,
            recipes,
        };
        rig.settle();
        rig
    }

    fn settle(&mut self) {
        self.env.settle();
        self.env.settle_until("the edit renders", |env| {
            !env.vm.presenter().is_developing() && env.vm.is_idle()
        });
    }

    fn choose(&mut self, action: &EditAction) {
        let state = self.env.vm.edit_menu_state().expect("a quick edit menu");
        self.env.vm.apply_edit_action(&state.photo, state.folder_epoch, action);
    }

    fn menu(&self) -> SettingsXmpMenu {
        self.env
            .vm
            .edit_menu_state()
            .and_then(|state| state.settings_xmp)
            .expect("the entries")
    }

    fn sidecar(&self, name: &str) -> Option<Vec<u8>> {
        std::fs::read(Path::new(&self.folder).join(name)).ok()
    }

    fn exposure(&self) -> bool {
        self.sidecar("a.xmp")
            .is_some_and(|bytes| String::from_utf8_lossy(&bytes).contains("crs:Exposure2012=\"+0.10\""))
    }

    fn rating(&self) -> Option<Rating> {
        read(&self.sidecar("a.xmp")?, &LabelNames::default())
            .expect("readable")
            .rating
    }

    fn confirmations(&self) -> usize {
        lock(&self.env.dialog.confirmations).len()
    }
}

fn brighter() -> EditRecipe {
    EditRecipe {
        exposure: 10,
        temperature: 5,
        ..EditRecipe::default()
    }
}

#[test]
fn the_switch_is_off_until_chosen_and_then_kept() {
    let mut rig = Rig::new(false, brighter());
    assert!(!rig.menu().on);

    rig.choose(&EditAction::SaveSettingsXmp);
    rig.settle();
    assert_eq!((rig.confirmations(), rig.sidecar("a.xmp")), (0, None));

    rig.choose(&EditAction::ToggleSettingsXmp);
    rig.settle();

    assert!(rig.menu().on && rig.menu().can_save);
    let kept = std::fs::read_to_string(&rig.settings).expect("settings");
    assert!(kept.contains("\"settingsXmp\": true"), "{kept}");
}

#[test]
fn a_switch_that_cannot_be_kept_goes_off_again_and_is_named() {
    let mut rig = Rig::new(false, brighter());
    // A damaged settings file is never overwritten.
    std::fs::write(&rig.settings, "damaged").expect("settings");

    rig.choose(&EditAction::ToggleSettingsXmp);
    rig.settle();

    assert!(!rig.menu().on);
    let status = rig.env.vm.status_text();
    assert!(status.contains("The XMP settings switch was not saved"), "{status}");
}

#[test]
fn save_asks_names_what_is_left_out_and_writes_only_after_a_yes() {
    let mut rig = Rig::new(true, brighter());
    rig.env.dialog.confirm_answer.store(false, Ordering::SeqCst);
    rig.choose(&EditAction::SaveSettingsXmp);
    rig.settle();
    assert_eq!((rig.confirmations(), rig.sidecar("a.xmp")), (1, None));
    let question = lock(&rig.env.dialog.confirmations)[0].1.clone();
    assert!(question.contains("Not written: white balance."), "{question}");

    rig.env.dialog.confirm_answer.store(true, Ordering::SeqCst);
    rig.choose(&EditAction::SaveSettingsXmp);
    rig.settle();

    assert!(rig.exposure());
    assert_eq!(rig.env.vm.status_text(), "Settings saved to the XMP file of a.cr3.");
}

#[test]
fn a_recipe_with_nothing_to_write_asks_nothing_and_writes_nothing() {
    let mut rig = Rig::new(
        true,
        EditRecipe {
            temperature: 5,
            ..EditRecipe::default()
        },
    );

    rig.choose(&EditAction::SaveSettingsXmp);
    rig.settle();

    assert_eq!((rig.confirmations(), rig.sidecar("a.xmp")), (0, None));
}

#[test]
fn a_jpeg_is_refused() {
    let mut rig = Rig::new(true, brighter());
    // With nothing to write, a missing check would end as silently as the refusal.
    lock(&rig.recipes.0).insert("b.jpg".to_owned(), brighter());
    rig.env.vm.next();
    rig.settle();

    for action in [EditAction::SaveSettingsXmp, EditAction::RemoveSettingsXmp] {
        rig.env.vm.set_status_text("");
        rig.choose(&action);
        let status = rig.env.vm.status_text();
        assert!(status.contains("saved for a RAW only"), "{action:?}: {status}");
    }
    rig.settle();

    assert_eq!(rig.confirmations(), 0);
    assert_eq!((rig.sidecar("a.xmp"), rig.sidecar("b.xmp")), (None, None));
}

#[test]
fn a_rating_and_a_save_that_wait_together_both_reach_the_sidecar() {
    let mut rig = Rig::new(true, brighter());
    rig.env.vm.apply_metadata(XmpChange::Rating(Rating::MAX), false);
    rig.choose(&EditAction::SaveSettingsXmp);
    rig.env.settle_holding("everything but the writes", &[WRITE], |_| false);
    assert_eq!(rig.sidecar("a.xmp"), None);

    rig.settle();

    assert!(rig.exposure());
    assert_eq!(rig.rating(), Some(Rating::MAX));
}

#[test]
fn undo_takes_the_settings_back_first_and_then_the_older_rating() {
    let mut rig = Rig::new(true, brighter());
    rig.env.vm.apply_metadata(XmpChange::Rating(Rating::MAX), false);
    rig.settle();
    rig.choose(&EditAction::SaveSettingsXmp);
    rig.settle();

    rig.env.vm.undo();
    rig.settle();

    let bytes = rig.sidecar("a.xmp").expect("sidecar");
    assert_eq!(settings_state(&bytes), Ok(SettingsState::Absent));
    assert_eq!(rig.rating(), Some(Rating::MAX));

    rig.env.vm.undo();
    rig.settle();

    assert_eq!(rig.rating(), Some(Rating::UNRATED));
}

#[test]
fn undo_of_a_removal_brings_the_settings_back() {
    let mut rig = Rig::new(true, brighter());
    rig.choose(&EditAction::SaveSettingsXmp);
    rig.settle();
    rig.choose(&EditAction::RemoveSettingsXmp);
    rig.settle();
    assert!(!rig.exposure());

    rig.env.vm.undo();
    rig.settle();

    assert!(rig.exposure());
}

#[test]
fn settings_changed_by_another_program_are_neither_replaced_nor_undone() {
    let mut rig = Rig::new(true, brighter());
    rig.choose(&EditAction::SaveSettingsXmp);
    rig.settle();
    let theirs = String::from_utf8(rig.sidecar("a.xmp").expect("sidecar"))
        .expect("utf-8")
        .replace("+0.10", "+0.90");
    std::fs::write(Path::new(&rig.folder).join("a.xmp"), &theirs).expect("their save");

    rig.choose(&EditAction::SaveSettingsXmp);
    rig.settle();
    rig.choose(&EditAction::RemoveSettingsXmp);
    rig.settle();
    rig.env.vm.undo();
    rig.settle();

    assert_eq!(rig.sidecar("a.xmp"), Some(theirs.into_bytes()));
}

/// The real writer over `a.cr3` and its JPEG, which is rated, with the switch as `switch_on` says on disk.
fn pair_writer(switch_on: bool) -> (TempRoot, SettingsMetadataWriter, String, String) {
    let root = TempRoot::new("settings-xmp-writer");
    let segment = |code: u8, payload: &[u8]| {
        let length = u16::try_from(payload.len() + 2).expect("short segment");
        [&[0xFF, code][..], &length.to_be_bytes(), payload].concat()
    };
    let jpeg = [
        vec![0xFF, 0xD8],
        segment(0xC0, &[8, 0, 1, 0, 1, 1, 1, 0x11, 0]),
        segment(0xDA, &[1, 1, 0, 0, 63, 0]),
        vec![7, 0xFF, 0xD9],
    ]
    .concat();
    let rated = patch_jpeg(
        &jpeg,
        &XmpChange::Rating(Rating::MAX),
        &LabelNames::default(),
        "2026-01-02T03:04:05.0000000Z",
    )
    .expect("patch")
    .expect("a change");
    let raw = root.join("a.cr3");
    let pair = root.join("a.jpg");
    let settings = root.join("metadata-settings.json");
    std::fs::write(&raw, b"raw").expect("raw");
    std::fs::write(&pair, rated).expect("jpeg");
    std::fs::write(&settings, format!(r#"{{"settingsXmp":{switch_on}}}"#)).expect("settings");
    let writer = SettingsMetadataWriter::new(
        Arc::new(PhysicalFileSystem),
        Arc::new(RenameReplacer),
        Arc::new(SystemClock),
        settings,
        root.join("xmp-backup"),
    );
    let text = |path: PathBuf| path.to_str().expect("utf-8").to_owned();
    (root, writer, text(raw), text(pair))
}

fn save_request<'a>(photo: &'a str, block: &'a SettingsBlock, jpeg: &'a str) -> SettingsRequest<'a> {
    SettingsRequest {
        photo,
        block: Some(block),
        expected: SettingsExpected::Anything,
        jpeg: Some(jpeg),
    }
}

fn exposure_block() -> SettingsBlock {
    SettingsBlock::of(&ToneSettings {
        exposure: 10,
        ..ToneSettings::default()
    })
    .expect("something to write")
}

#[test]
fn a_new_sidecar_of_a_pair_starts_with_the_rating_of_the_jpeg() {
    let (root, writer, raw, jpeg) = pair_writer(true);
    let block = exposure_block();

    let written = writer
        .write_settings(&save_request(&raw, &block, &jpeg))
        .expect("written");

    assert_eq!(written.outcome, WriteOutcome::Created);
    let bytes = std::fs::read(root.join("a.xmp")).expect("sidecar");
    let values = read(&bytes, &LabelNames::default()).expect("readable");
    assert_eq!(values.rating, Some(Rating::MAX));
    assert_eq!(settings_state(&bytes), Ok(SettingsState::Ours(block)));
}

#[test]
fn a_switch_off_on_disk_that_this_window_did_not_make_refuses_the_write() {
    let (root, writer, raw, jpeg) = pair_writer(false);
    let block = exposure_block();

    let refused = writer.write_settings(&save_request(&raw, &block, &jpeg));

    assert!(
        matches!(refused, Err(MetadataFailure::SettingsSwitchedOff)),
        "{refused:?}"
    );
    assert!(!root.join("a.xmp").exists());
}

#[test]
fn saving_an_edit_without_tone_values_says_the_earlier_settings_stay() {
    let mut rig = Rig::new(true, brighter());
    rig.env
        .vm
        .set_edit_delay(Arc::new(|_: Duration, cancel: &CancelToken| !cancel.is_canceled()));
    rig.choose(&EditAction::SaveSettingsXmp);
    rig.settle();
    let saved = rig.sidecar("a.xmp").expect("a sidecar");

    // White balance alone is named as left out; with it gone too there is nothing to name.
    for (param, named) in [(EditParam::Exposure, true), (EditParam::Temperature, false)] {
        let state = rig.env.vm.edit_menu_state().expect("a quick edit menu");
        rig.env.vm.edit_set(&state.photo, state.folder_epoch, param, 0);
        rig.settle();
        rig.choose(&EditAction::SaveSettingsXmp);
        rig.settle();

        let status = rig.env.vm.status_text();
        assert_eq!(status.contains("cannot be written: white balance."), named, "{status}");
        assert!(status.contains("Remove saved settings"), "{status}");
        assert_eq!(rig.confirmations(), 1);
        assert_eq!(rig.sidecar("a.xmp"), Some(saved.clone()));
    }
}

#[test]
fn a_straighten_is_written_when_the_frame_of_the_file_is_known_and_named_when_it_is_not() {
    let recipe = EditRecipe {
        exposure: 10,
        geometry: Geometry {
            straighten: 100,
            ..Geometry::default()
        },
        ..EditRecipe::default()
    };
    let mut rig = Rig::new(true, recipe);
    rig.env.dialog.confirm_answer.store(false, Ordering::SeqCst);

    rig.choose(&EditAction::SaveSettingsXmp);
    rig.settle();

    let question = lock(&rig.env.dialog.confirmations)[0].1.clone();
    assert!(question.contains("Not written: straighten."), "{question}");
    let (width, height) = rig.env.vm.presenter().uncropped_size().expect("a picture");
    *lock(&rig.recipes.1) = Some(RawFrame {
        orientation: if height > width { 6 } else { 1 },
        width,
        height,
    });
    rig.env.dialog.confirm_answer.store(true, Ordering::SeqCst);

    rig.choose(&EditAction::SaveSettingsXmp);
    rig.settle();

    let question = lock(&rig.env.dialog.confirmations)[1].1.clone();
    assert!(!question.contains("Not written"), "{question}");
    assert!(question.contains("are placed by this app"), "{question}");
    let written = rig.sidecar("a.xmp").expect("a sidecar");
    assert!(String::from_utf8_lossy(&written).contains("crs:HasCrop=\"True\""));
}
