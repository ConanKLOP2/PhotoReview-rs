//! Rust-only: a camera profile (DCP) on `MainViewModel`, with a fake edit store, a fake decoder of camera colours and a
//! synthetic profile. No file of the user is read and no real camera or profile is used.

use crate::support;

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use pr_app::coordinators::develop::{EditAnswer, EditHandle, EditLook, EditSource, render_platform_image};
use pr_app::coordinators::raw_sensor::{RawSensorBackend, RawState};
use pr_app::localization::proof_texts;
use pr_core::edit::blob_store::BlobKey;
use pr_core::edit::recipe::{AiNoise, EditRecipe, RawRecipe};
use pr_core::edit::store::Fingerprint;
use pr_core::library::json_store::StoreError;
use pr_core::sync::CancelToken;
use pr_imaging::decode_types::{DecodeRequest, PlatformImage};
use pr_imaging::decoder_traits::DecodeError;
use pr_imaging::develop::camera_profile::read_profile;
use pr_imaging::develop::raw_base::{make_base, make_profiled_base};
use pr_imaging::memory_headroom::MemoryInfo;
use pr_imaging::raw_linear::{
    CAMERA_PROFILE_LOST, CameraTag, Denoise, DenoisedError, DenoisedSource, HighlightMode, LinearImage,
    LinearRawDecoder,
};
use support::main_env::MainEnv;
use support::preview_fakes::{GIB, lock};

fn profile_key() -> BlobKey {
    BlobKey::parse(&"ab".repeat(32)).expect("key")
}

/// A little-endian `.dcp` of the camera "Maker Model 1" named "Test", whose colour matrix is XYZ to linear sRGB.
pub fn profile_file() -> Vec<u8> {
    profile_with(None)
}

/// [`profile_file`] with an exposure offset of one stop down, so that its pictures differ from those without it.
pub fn darker_profile_file() -> Vec<u8> {
    profile_with(Some(-1))
}

fn profile_with(exposure_offset: Option<i32>) -> Vec<u8> {
    const MATRIX: [f64; 9] = [
        3.240_454_2,
        -1.537_138_5,
        -0.498_531_4,
        -0.969_266_0,
        1.876_010_8,
        0.041_556_0,
        0.055_643_4,
        -0.204_025_9,
        1.057_225_2,
    ];
    let matrix: Vec<u8> = MATRIX
        .iter()
        .flat_map(|&value| {
            let top = (value * 10_000_000.0).round() as i32;
            [top.to_le_bytes(), 10_000_000_i32.to_le_bytes()].concat()
        })
        .collect();
    let mut entries: Vec<(u16, u16, u32, Vec<u8>)> = vec![
        (50708, 2, 14, b"Maker Model 1\0".to_vec()),
        (50721, 10, 9, matrix),
        (50778, 3, 1, 21_u32.to_le_bytes().to_vec()),
        (50936, 2, 5, b"Test\0".to_vec()),
    ];
    if let Some(stops) = exposure_offset {
        entries.push((51109, 10, 1, [stops.to_le_bytes(), 1_i32.to_le_bytes()].concat()));
    }
    let count = u16::try_from(entries.len()).expect("few entries");
    let mut file = b"IIRC".to_vec();
    file.extend(8_u32.to_le_bytes());
    file.extend(count.to_le_bytes());
    let mut data_at = 8 + 2 + 12 * u32::from(count) + 4;
    let mut data = Vec::new();
    for (tag, field_type, count, value) in entries {
        file.extend(tag.to_le_bytes());
        file.extend(field_type.to_le_bytes());
        file.extend(count.to_le_bytes());
        if value.len() <= 4 {
            file.extend(value);
        } else {
            file.extend(data_at.to_le_bytes());
            data_at += u32::try_from(value.len()).expect("length");
            data.extend(value);
        }
    }
    file.extend([0; 4]);
    file.extend(data);
    file
}

/// The stored files: the profile, or nothing.
struct Stored(Arc<Mutex<Option<Vec<u8>>>>);

impl DenoisedSource for Stored {
    fn mix(
        &self,
        _noise: Denoise,
        _image: &mut LinearImage,
        _highlight: HighlightMode,
        _cancel: &CancelToken,
    ) -> Result<(), DenoisedError> {
        Ok(())
    }

    fn profile_bytes(&self, _key: BlobKey) -> Result<Vec<u8>, String> {
        lock(&self.0).clone().ok_or_else(|| "gone".to_owned())
    }
}

#[derive(Default)]
struct Sensor {
    plain: AtomicUsize,
    camera: AtomicUsize,
}

fn grey() -> LinearImage {
    LinearImage {
        width: 4,
        height: 2,
        rgb: vec![32_768; 4 * 2 * 3],
        scale: 1.0,
    }
}

impl LinearRawDecoder for Sensor {
    fn decode_linear(
        &self,
        _request: &DecodeRequest,
        _highlight: HighlightMode,
        _cancel: &CancelToken,
    ) -> Result<LinearImage, DecodeError> {
        self.plain.fetch_add(1, Ordering::SeqCst);
        Ok(grey())
    }

    fn decode_camera(
        &self,
        _request: &DecodeRequest,
        _highlight: HighlightMode,
        _cancel: &CancelToken,
    ) -> Result<(LinearImage, CameraTag), DecodeError> {
        self.camera.fetch_add(1, Ordering::SeqCst);
        let camera = CameraTag {
            multipliers: [1.0; 3],
            make: "Maker".to_owned(),
            model: "Model 1".to_owned(),
        };
        Ok((grey(), camera))
    }
}

/// The edits in memory, by file name.
#[derive(Default)]
struct Store {
    recipes: Mutex<HashMap<String, EditRecipe>>,
    /// The files that were given to be stored.
    chosen: Mutex<Vec<PathBuf>>,
}

impl EditSource for Store {
    fn lookup(&self, photo: &str) -> EditAnswer {
        match lock(&self.recipes).get(&MainEnv::leaf(photo)) {
            Some(recipe) if !recipe.is_neutral() => EditAnswer::Edit(EditLook::of(recipe)),
            _ => EditAnswer::Unchanged,
        }
    }

    fn reset(&self) {}

    fn open(&self, photo: &str) -> Result<EditHandle, String> {
        Ok(EditHandle {
            recipe: lock(&self.recipes)
                .get(&MainEnv::leaf(photo))
                .cloned()
                .unwrap_or_default(),
            fingerprint: Fingerprint {
                hash: [0; 32],
                length: 1,
            },
        })
    }

    fn save(&self, photo: &str, handle: &EditHandle) -> Result<(), StoreError> {
        lock(&self.recipes).insert(MainEnv::leaf(photo), handle.recipe.clone());
        Ok(())
    }

    fn store_camera_profile(&self, file: &Path) -> Result<BlobKey, String> {
        lock(&self.chosen).push(file.to_path_buf());
        Ok(profile_key())
    }
}

struct Rig {
    env: MainEnv,
    sensor: Arc<Sensor>,
    /// What the blob store holds of the profile.
    stored: Arc<Mutex<Option<Vec<u8>>>>,
}

impl Rig {
    /// One RAW in edit mode with `recipe` stored; `stored` is what the blob store holds of the profile.
    fn new(recipe: EditRecipe, stored: Option<Vec<u8>>) -> Self {
        let mut env = MainEnv::new();
        let store = Arc::new(Store::default());
        lock(&store.recipes).insert("a.cr3".to_owned(), recipe);
        let sensor = Arc::new(Sensor::default());
        let stored = Arc::new(Mutex::new(stored));
        env.vm
            .set_develop(store as Arc<dyn EditSource>, Arc::new(render_platform_image));
        env.vm.set_raw_sensor(RawSensorBackend {
            decoder: Arc::clone(&sensor) as Arc<dyn LinearRawDecoder>,
            memory: Arc::new(|| MemoryInfo {
                total_available: 8 * GIB,
                load: 0,
            }),
            denoised: Some(Arc::new(Stored(Arc::clone(&stored)))),
            unavailable: None,
        });
        env.vm
            .set_edit_delay(Arc::new(|_: Duration, cancel: &CancelToken| !cancel.is_canceled()));
        let (folder, _) = env.images("album", &["a.cr3"]);
        env.open(&folder);
        let mut rig = Self { env, sensor, stored };
        rig.settle();
        rig.env.vm.toggle_edit_mode();
        rig.settle();
        rig
    }

    fn settle(&mut self) {
        self.env.settle();
        self.env.settle_until("the edit renders", |env| {
            !env.vm.presenter().is_developing() && env.vm.is_idle()
        });
    }

    fn target(&self) -> (String, i64) {
        let photo = self.env.vm.edit_photo().expect("edit mode").to_owned();
        (photo, self.env.vm.workspace_revisions().folder)
    }

    fn recipe(&self) -> EditRecipe {
        self.env.vm.edit_recipe().expect("a recipe")
    }

    fn choose(&mut self) {
        *lock(&self.env.dialog.picked_file) = Some(PathBuf::from("chosen.dcp"));
        let (photo, folder) = self.target();
        self.env.vm.camera_profile_choose(&photo, folder);
        self.settle();
    }
}

fn developed() -> EditRecipe {
    EditRecipe {
        raw: RawRecipe {
            source: 1,
            ..RawRecipe::default()
        },
        ..EditRecipe::default()
    }
}

fn with_noise() -> EditRecipe {
    EditRecipe {
        ai_noise: Some(Arc::new(AiNoise {
            base: BlobKey::parse(&"cd".repeat(32)).expect("key"),
            model: "m".to_owned(),
            version: "1".to_owned(),
            strength: 50,
        })),
        ..developed()
    }
}

#[test]
fn a_chosen_profile_is_stored_and_the_photo_developed_in_camera_colours() {
    let mut rig = Rig::new(developed(), Some(profile_file()));
    assert_eq!(rig.sensor.camera.load(Ordering::SeqCst), 0);

    rig.choose();

    assert_eq!(rig.recipe().raw.camera_profile, Some(profile_key()));
    assert!(rig.sensor.camera.load(Ordering::SeqCst) > 0);
    assert_eq!(rig.env.vm.presenter().raw_state(), None);
    let info = rig.env.vm.raw_panel_info().expect("the panel");
    assert_eq!(info.camera_profile, Some(("Test".to_owned(), String::new())));

    let (photo, folder) = rig.target();
    rig.env.vm.camera_profile_clear(&photo, folder);
    rig.settle();
    assert_eq!(rig.recipe().raw, developed().raw);
}

#[test]
fn choosing_a_profile_with_noise_reduction_on_asks_first() {
    let mut rig = Rig::new(with_noise(), Some(profile_file()));
    rig.env.dialog.confirm_answer.store(false, Ordering::SeqCst);

    rig.choose();

    assert_eq!(rig.recipe(), with_noise());
    assert_eq!(lock(&rig.env.dialog.confirmations).len(), 1);

    rig.env.dialog.confirm_answer.store(true, Ordering::SeqCst);
    rig.choose();

    assert_eq!(rig.recipe().raw.camera_profile, Some(profile_key()));
    assert_eq!(rig.recipe().ai_noise, None);
}

#[test]
fn a_missing_profile_is_said_and_the_photo_is_not_developed_without_it() {
    let mut recipe = developed();
    recipe.raw.camera_profile = Some(profile_key());

    let rig = Rig::new(recipe, None);

    assert_eq!(
        rig.env.vm.presenter().raw_state(),
        Some(RawState::Failed(CAMERA_PROFILE_LOST.to_owned()))
    );
    assert_eq!(rig.sensor.plain.load(Ordering::SeqCst), 0);
    let english = proof_texts::camera_reason("en", CAMERA_PROFILE_LOST).expect("english");
    let vietnamese = proof_texts::camera_reason("vi", CAMERA_PROFILE_LOST).expect("vietnamese");
    assert_ne!(english, vietnamese);
}

#[test]
fn the_picture_on_screen_is_the_one_of_the_profile() {
    let mut rig = Rig::new(developed(), Some(darker_profile_file()));

    rig.choose();

    let shown = rig
        .env
        .vm
        .presenter()
        .current_image()
        .and_then(PlatformImage::as_pixels)
        .and_then(|pixels| pixels.bytes().ok().map(<[u8]>::to_vec))
        .expect("a picture");
    let camera = CameraTag {
        multipliers: [1.0; 3],
        make: "Maker".to_owned(),
        model: "Model 1".to_owned(),
    };
    let profile = read_profile(&darker_profile_file()).expect("profile");
    let raw = developed().raw;
    let with = make_profiled_base(&grey(), &camera, &raw, &profile, i64::MAX).expect("base");
    let without = make_base(&grey(), &raw, i64::MAX).expect("base");
    let with = with.bytes().expect("bytes");
    assert_ne!(with, without.bytes().expect("bytes"), "the two can be told apart");
    assert_eq!(shown.as_slice(), with);
}

#[test]
fn choosing_the_lost_file_again_develops_the_photo_without_a_step() {
    let mut recipe = developed();
    recipe.raw.camera_profile = Some(profile_key());
    let mut rig = Rig::new(recipe.clone(), None);
    assert!(matches!(rig.env.vm.presenter().raw_state(), Some(RawState::Failed(_))));

    *lock(&rig.stored) = Some(profile_file());
    rig.choose();

    assert_eq!(rig.env.vm.presenter().raw_state(), None);
    assert_eq!(rig.recipe(), recipe);
    assert!(rig.env.vm.edit_history().is_none(), "no step");
}
