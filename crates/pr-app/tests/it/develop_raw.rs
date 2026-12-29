//! Rust-only: a RAW developed from its sensor data, on `MainViewModel` with a fake edit store, a fake linear decoder and
//! the real renderer. The preview of the fake decoder is never 4 x 2, so a 4 x 2 picture on screen is the developed one.

use crate::support;

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use pr_app::coordinators::develop::{
    EditAnswer, EditHandle, EditLook, EditSource, ToneRenderer, render_platform_image,
};
use pr_app::coordinators::export::{ExportFailure, ExportRequest, ExportStage, Exported, JpegExporter};
use pr_app::coordinators::merge::{MergeFailure, MergeRequest, MergeStage, Merged, Merger};
use pr_app::coordinators::raw_sensor::{NOISE_BASE_LOST, RawSensorBackend, RawState};
use pr_app::input::primitives::PointD;
use pr_app::localization::workspace_texts::{self, WorkspaceText};
use pr_app::viewmodels::edit::{EditParam, RawField};
use pr_app::viewmodels::main::{MaskKind, WorkspaceStore};
use pr_app::viewport::fit::ZoomDetailRefreshResult;
use pr_app::workspace::layout::WorkspaceView;
use pr_app::workspace::panels::{self, PanelKind, PanelSnapshot, ShellSnapshot, raw};
use pr_core::edit::blob_store::BlobKey;
use pr_core::edit::local::{Locals, Mask, MaskTone, Point, Range, RangeKind, Shape, Spot, SpotMode};
use pr_core::edit::recipe::{AiNoise, EditRecipe, LensRecipe, RawRecipe};
use pr_core::edit::store::Fingerprint;
use pr_core::library::json_store::StoreError;
use pr_core::model::LoadingMode;
use pr_core::model::enums::DecoderBackend;
use pr_core::settings::workspace_settings::{LayoutChoice, WorkspaceSettings};
use pr_core::sync::CancelToken;
use pr_imaging::decode_types::{
    DecodeRequest, DecodedImage, DecodedImageOptions, DecodedImageView, ImageInfo, PlatformImage,
};
use pr_imaging::decoder_traits::{DecodeError, ImageDecoder};
use pr_imaging::develop::neutral::pick_white_balance;
use pr_imaging::develop::range::{RangeMap, range_weight};
use pr_imaging::develop::raw_base::make_base;
use pr_imaging::develop::render::{LookError, render_look};
use pr_imaging::develop::{LensProfile, ProfileRefusal, ProfileState, RenderScale};
use pr_imaging::memory_headroom::MemoryInfo;
use pr_imaging::pixels::{PixelBuffer, PixelBufferError, PixelLayout};
use pr_imaging::raw_linear::{HighlightMode, LinearImage, LinearRawDecoder};
use support::main_env::{EnvOptions, MainEnv};
use support::present_helpers::start;
use support::presenter_fakes::PresenterFixture;
use support::preview_fakes::{GIB, Gate, lock};

/// The store in memory, by file name.
#[derive(Default)]
struct Store {
    recipes: Mutex<HashMap<String, EditRecipe>>,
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
}

#[derive(Default)]
struct Linear {
    decodes: AtomicUsize,
    fail: AtomicBool,
    /// Decoded instead of the 4 x 2 grey.
    picture: Mutex<Option<LinearImage>>,
    /// Decodes wait here: the jobs run on real threads.
    gate: Mutex<Option<Arc<Gate>>>,
    /// What the file says about its lens profile.
    profile: Mutex<ProfileState>,
    /// The camera match of the file, and how often it was measured.
    camera_match: AtomicI32,
    matches: AtomicUsize,
}

impl Linear {
    fn hold(&self) -> Arc<Gate> {
        let gate = Gate::new();
        *lock(&self.gate) = Some(Arc::clone(&gate));
        gate
    }
}

impl LinearRawDecoder for Linear {
    fn decode_linear(
        &self,
        _request: &DecodeRequest,
        _highlight: HighlightMode,
        _cancel: &CancelToken,
    ) -> Result<LinearImage, DecodeError> {
        self.decodes.fetch_add(1, Ordering::SeqCst);
        let gate = lock(&self.gate).clone();
        if let Some(gate) = gate {
            gate.wait();
        }
        if self.fail.load(Ordering::SeqCst) {
            return Err(DecodeError::InvalidData {
                message: "broken".to_owned(),
            });
        }
        if let Some(picture) = lock(&self.picture).clone() {
            return Ok(picture);
        }
        Ok(LinearImage {
            width: 4,
            height: 2,
            rgb: vec![32_768; 4 * 2 * 3],
            scale: 1.0,
        })
    }

    fn lens_profile(&self, _request: &DecodeRequest, _width: i32, _height: i32) -> ProfileState {
        lock(&self.profile).clone()
    }

    fn camera_exposure(&self, _request: &DecodeRequest, _image: &LinearImage) -> Option<i32> {
        self.matches.fetch_add(1, Ordering::SeqCst);
        Some(self.camera_match.load(Ordering::SeqCst))
    }
}

/// Every decode is a grey 60 x 30 picture of a 640 x 320 photo, as an embedded JPEG smaller than the sensor.
#[derive(Debug)]
struct SmallPreview;

const SMALL: (i32, i32) = (60, 30);

impl ImageDecoder for SmallPreview {
    fn decode(&self, _request: &DecodeRequest) -> Result<Arc<dyn DecodedImageView>, DecodeError> {
        let mut pixels = PixelBuffer::allocate(SMALL.0, SMALL.1, PixelLayout::Bgr32).expect("allocate");
        pixels.bytes_mut().expect("bytes").fill(90);
        let bytes = pixels.byte_count();
        let image = DecodedImage::new(
            PlatformImage::Pixels(Arc::new(pixels)),
            SMALL.0,
            SMALL.1,
            bytes,
            DecodedImageOptions {
                downscaled: true,
                orientation: 1,
                actual_backend: DecoderBackend::Wpf,
                original_width: 640,
                original_height: 320,
                exif: None,
                is_degraded_fallback: false,
            },
        )
        .unwrap_or_else(|error| panic!("test image: {error}"));
        Ok(Arc::new(image))
    }

    fn read_info(&self, _path: &str) -> Result<ImageInfo, DecodeError> {
        Ok(ImageInfo::new(640, 320))
    }
}

fn backend(linear: &Arc<Linear>, unavailable: Option<&str>) -> RawSensorBackend {
    RawSensorBackend {
        decoder: Arc::clone(linear) as Arc<dyn LinearRawDecoder>,
        memory: Arc::new(|| MemoryInfo {
            total_available: 8 * GIB,
            load: 0,
        }),
        denoised: None,
        unavailable: unavailable.map(str::to_owned),
    }
}

#[derive(Default)]
struct Exporter(Mutex<Vec<RawRecipe>>);

impl JpegExporter for Exporter {
    fn export(
        &self,
        request: &ExportRequest,
        _cancel: &CancelToken,
        _stage: &dyn Fn(ExportStage),
    ) -> Result<Exported, ExportFailure> {
        lock(&self.0).push(request.edit.raw);
        Err(ExportFailure::Canceled)
    }
}

struct Rig {
    env: MainEnv,
    store: Arc<Store>,
    linear: Arc<Linear>,
}

impl Rig {
    fn new(names: &[&str], unavailable: Option<&str>, stored: &[(&str, EditRecipe)]) -> Self {
        Self::rendering(Arc::new(render_platform_image), names, unavailable, stored)
    }

    fn rendering(
        renderer: ToneRenderer,
        names: &[&str],
        unavailable: Option<&str>,
        stored: &[(&str, EditRecipe)],
    ) -> Self {
        let linear = Arc::new(Linear::default());
        Self::in_env(MainEnv::new(), linear, renderer, names, unavailable, stored)
    }

    /// One RAW photo with the small preview in edit mode; its sensor picture is that of [`columns`].
    fn small(loading_mode: LoadingMode, recipe: &EditRecipe) -> Self {
        let env = MainEnv::with_options(EnvOptions {
            decoder: Arc::new(SmallPreview),
            settings: Box::new(move |settings| settings.loading_mode = Some(loading_mode)),
            ..EnvOptions::default()
        });
        env.viewer.borrow_mut().set_dpi_scale(1.0);
        let linear = Arc::new(Linear::default());
        *lock(&linear.picture) = Some(columns());
        let mut rig = Self::in_env(
            env,
            linear,
            Arc::new(render_platform_image),
            &["a.cr3"],
            None,
            &[("a.cr3", recipe.clone())],
        );
        rig.env.vm.toggle_edit_mode();
        rig.settle();
        rig
    }

    fn in_env(
        mut env: MainEnv,
        linear: Arc<Linear>,
        renderer: ToneRenderer,
        names: &[&str],
        unavailable: Option<&str>,
        stored: &[(&str, EditRecipe)],
    ) -> Self {
        let store = Arc::new(Store::default());
        for (name, recipe) in stored {
            lock(&store.recipes).insert((*name).to_owned(), recipe.clone());
        }
        env.vm.set_develop(Arc::clone(&store) as Arc<dyn EditSource>, renderer);
        env.vm.set_raw_sensor(backend(&linear, unavailable));
        env.vm
            .set_edit_delay(Arc::new(|_: Duration, cancel: &CancelToken| !cancel.is_canceled()));
        let (folder, _) = env.images("album", names);
        env.open(&folder);
        let mut rig = Self { env, store, linear };
        rig.settle();
        rig
    }

    /// Edit mode on the first photo.
    fn editing(names: &[&str], unavailable: Option<&str>) -> Self {
        let mut rig = Self::new(names, unavailable, &[]);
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

    /// The renders only: while a slider is held, or the save delay is, the view model is not idle.
    fn settle_renders(&mut self) {
        self.env
            .settle_holding("the renders", &["PhotoReviewRs.EditDelay"], |_| false);
    }

    fn target(&self) -> (String, i64) {
        let photo = self.env.vm.edit_photo().expect("edit mode").to_owned();
        (photo, self.env.vm.workspace_revisions().folder)
    }

    fn toggle(&mut self) {
        let (photo, folder) = self.target();
        self.env.vm.raw_toggle(&photo, folder);
    }

    /// The bytes of the picture on screen when it is the developed one.
    fn developed(&self) -> Option<Vec<u8>> {
        let pixels = self.env.vm.presenter().current_image()?.as_pixels()?;
        (pixels.width() == 4 && pixels.height() == 2).then(|| pixels.bytes().expect("bytes").to_vec())
    }

    /// The pixel size of the picture on screen.
    fn size(&self) -> (i32, i32) {
        let image = self.env.vm.presenter().current_image().expect("an image");
        let pixels = image.as_pixels().expect("a picture with pixels");
        (pixels.width(), pixels.height())
    }

    fn set_contrast(&mut self, value: i32) {
        let (photo, folder) = self.target();
        self.env.vm.edit_set(&photo, folder, EditParam::Contrast, value);
        self.settle();
    }

    fn state(&self) -> Option<RawState> {
        self.env.vm.presenter().raw_state()
    }

    fn decodes(&self) -> usize {
        self.linear.decodes.load(Ordering::SeqCst)
    }

    fn source(&self) -> i32 {
        self.env.vm.edit_recipe().map_or(0, |recipe| recipe.raw.source)
    }

    fn panel(&self) -> raw::Snapshot {
        match panels::read(PanelKind::Raw, &self.env.vm, &ShellSnapshot::default()) {
            PanelSnapshot::Raw(snapshot) => snapshot,
            other => panic!("not the RAW panel: {other:?}"),
        }
    }
}

fn from_sensor() -> EditRecipe {
    EditRecipe {
        raw: RawRecipe {
            source: 1,
            ..RawRecipe::default()
        },
        ..EditRecipe::default()
    }
}

#[test]
fn the_preview_stays_with_a_mark_until_the_sensor_base_replaces_it() {
    let mut rig = Rig::editing(&["a.cr3"], None);
    let gate = rig.linear.hold();

    rig.toggle();

    assert_eq!(rig.developed(), None);
    assert_eq!(rig.state(), Some(RawState::Developing));
    assert!(rig.env.vm.workspace_frame_info().value_unnamed);

    gate.open();
    rig.settle();

    assert!(rig.developed().is_some());
    assert_eq!(rig.state(), None);
    assert!(!rig.env.vm.workspace_frame_info().value_unnamed);
    assert_eq!(rig.decodes(), 1);
}

#[test]
fn the_camera_match_is_measured_once_and_stored_with_the_edit() {
    let mut rig = Rig::editing(&["a.cr3"], None);
    rig.linear.camera_match.store(166, Ordering::SeqCst);

    rig.toggle();
    rig.settle();
    let (photo, folder) = rig.target();
    rig.env.vm.raw_set(&photo, folder, RawField::Exposure, 100);
    rig.settle();

    let raw = rig.env.vm.edit_recipe().expect("recipe").raw;
    assert_eq!((raw.rendering, raw.base_exposure), (1, Some(166)));
    assert_eq!(
        lock(&rig.store.recipes).get("a.cr3").map(|recipe| recipe.raw),
        Some(raw)
    );
    assert_eq!(rig.linear.matches.load(Ordering::SeqCst), 1);
    assert_eq!(rig.decodes(), 1);

    // A step back to the switch keeps the match.
    rig.env.vm.edit_undo();
    rig.settle();
    let raw = rig.env.vm.edit_recipe().expect("recipe").raw;
    assert_eq!((raw.exposure, raw.base_exposure), (0, Some(166)));
    assert_eq!(rig.linear.matches.load(Ordering::SeqCst), 1);
}

#[test]
fn a_stored_development_without_a_rendering_is_not_measured() {
    let mut rig = Rig::new(&["a.cr3"], None, &[("a.cr3", from_sensor())]);
    rig.linear.camera_match.store(166, Ordering::SeqCst);
    rig.env.vm.toggle_edit_mode();
    rig.settle();

    assert_eq!(rig.env.vm.edit_recipe().expect("recipe").raw, from_sensor().raw);
    assert_eq!(rig.linear.matches.load(Ordering::SeqCst), 0);
}

#[test]
fn a_changed_sensor_value_remakes_the_base_without_another_decode() {
    let mut rig = Rig::editing(&["a.cr3"], None);
    rig.toggle();
    rig.settle();
    let neutral = rig.developed().expect("developed");

    let (photo, folder) = rig.target();
    rig.env.vm.raw_set(&photo, folder, RawField::Exposure, 100);
    rig.settle();

    assert_ne!(rig.developed().expect("developed"), neutral);
    assert_eq!(rig.decodes(), 1);
}

#[test]
fn a_drag_of_a_developed_raw_is_rendered_again_when_it_ends_however_small_the_preview() {
    let renders = Arc::new(AtomicUsize::new(0));
    let counted = Arc::clone(&renders);
    let counting: ToneRenderer = Arc::new(
        move |image: &PlatformImage,
              look: &EditLook,
              scale: RenderScale,
              cancel: &CancelToken|
              -> Result<Option<PlatformImage>, LookError> {
            counted.fetch_add(1, Ordering::SeqCst);
            render_platform_image(image, look, scale, cancel)
        },
    );
    let mut rig = Rig::rendering(counting, &["a.cr3"], None, &[("a.cr3", from_sensor())]);
    rig.env.vm.toggle_edit_mode();
    rig.settle();
    let (photo, folder) = rig.target();

    rig.env.vm.edit_drag(&photo, folder, EditParam::Exposure, 40);
    rig.settle_renders();
    let dragged = renders.load(Ordering::SeqCst);
    rig.env.vm.edit_drag_end();
    rig.settle();

    assert!(renders.load(Ordering::SeqCst) > dragged);
    assert!(rig.developed().is_some());
}

#[test]
fn a_failed_decode_keeps_the_preview_and_says_why() {
    let mut rig = Rig::editing(&["a.cr3"], None);
    rig.linear.fail.store(true, Ordering::SeqCst);

    rig.toggle();
    rig.settle();

    assert_eq!(rig.developed(), None);
    assert_eq!(rig.state(), Some(RawState::Failed("broken".to_owned())));
    // The status line says why, not which value the keys change: the overlay has to.
    assert!(rig.env.vm.workspace_frame_info().value_unnamed);
}

#[test]
fn the_notice_of_a_failed_development_stays_when_edit_mode_is_left() {
    let mut rig = Rig::new(&["a.cr3"], Some("no dll"), &[("a.cr3", from_sensor())]);
    assert!(rig.env.vm.status_text().contains("no dll"));

    rig.env.vm.toggle_edit_mode();
    rig.settle();
    rig.env.vm.toggle_edit_mode();
    rig.settle();

    assert_eq!(rig.env.vm.edit_photo(), None);
    assert!(rig.env.vm.status_text().contains("no dll"));
}

#[test]
fn a_render_that_fails_on_the_sensor_base_keeps_the_preview_and_says_why() {
    let failing: ToneRenderer = Arc::new(
        |_: &PlatformImage,
         _: &EditLook,
         _: RenderScale,
         _: &CancelToken|
         -> Result<Option<PlatformImage>, LookError> {
            Err(LookError::Pixels(PixelBufferError::OutOfMemory { byte_count: 1 }))
        },
    );
    let rig = Rig::rendering(failing, &["a.cr3"], None, &[("a.cr3", from_sensor())]);

    assert_eq!(rig.developed(), None);
    assert!(matches!(rig.state(), Some(RawState::Failed(_))));
}

#[test]
fn without_libraw_the_switch_is_disabled_and_a_stored_development_shows_the_reason() {
    let mut rig = Rig::editing(&["a.cr3"], Some("no dll"));

    rig.toggle();
    rig.settle();

    assert_eq!(rig.source(), 0);
    let Some(raw::Content::Switch { enabled, reason, .. }) = rig.panel().content else {
        panic!("no switch");
    };
    assert!(!enabled);
    assert!(reason.expect("a reason").contains("no dll"));

    let stored = Rig::new(&["a.cr3"], Some("no dll"), &[("a.cr3", from_sensor())]);
    assert_eq!(stored.developed(), None);
    assert_eq!(stored.state(), Some(RawState::Failed("no dll".to_owned())));
    assert_eq!(stored.decodes(), 0);
}

#[test]
fn a_neighbour_is_not_decoded_ahead_and_is_developed_when_it_is_shown() {
    let mut rig = Rig::new(&["a.jpg", "b.cr3"], None, &[("b.cr3", from_sensor())]);
    assert_eq!(rig.decodes(), 0);

    rig.env.vm.next();
    rig.settle();

    assert_eq!(rig.decodes(), 1);
    assert!(rig.developed().is_some());
}

#[test]
fn a_photo_left_during_its_development_shows_nothing_of_it() {
    let mut rig = Rig::editing(&["a.cr3", "b.jpg"], None);
    let gate = rig.linear.hold();
    rig.toggle();

    rig.env.vm.next();
    gate.open();
    rig.settle();

    assert_eq!(rig.developed(), None);
    assert_eq!(rig.state(), None);
    assert_eq!(
        lock(&rig.store.recipes).get("a.cr3").map(|recipe| recipe.raw.source),
        Some(1)
    );
}

#[test]
fn an_export_during_the_development_asks_for_the_sensor_data() {
    let mut rig = Rig::editing(&["a.cr3"], None);
    let exporter = Arc::new(Exporter::default());
    rig.env.vm.set_exporter(exporter.clone());
    rig.toggle();

    rig.env.vm.export_current();
    rig.settle();

    let asked: Vec<i32> = lock(&exporter.0).iter().map(|raw| raw.source).collect();
    assert_eq!(asked, [1]);
}

#[test]
fn the_panel_shows_for_a_raw_only_and_its_switch_is_one_history_step() {
    let jpeg = Rig::editing(&["b.jpg"], None);
    assert_eq!(jpeg.panel().content, None);

    let mut rig = Rig::editing(&["a.cr3"], None);
    let Some(raw::Content::Switch {
        target,
        on,
        enabled,
        rows,
        ..
    }) = rig.panel().content
    else {
        panic!("no switch");
    };
    assert!(!on && enabled && rows.is_empty());

    raw::apply(
        &mut rig.env.vm,
        &raw::Action {
            target,
            command: raw::Command::Toggle,
        },
    );
    rig.settle();

    let Some(raw::Content::Switch { on, rows, .. }) = rig.panel().content else {
        panic!("no switch");
    };
    assert!(on);
    assert_eq!(rows.len(), RawField::ALL.len());
    let (states, at) = rig.env.vm.edit_history().expect("a step");
    assert_eq!((states.len(), at), (2, 1));
    let size = |rig: &Rig| rig.env.vm.presenter().uncropped_size();
    assert_eq!(size(&rig), Some((4, 2)), "that of the sensor picture");

    rig.toggle();
    rig.settle();

    assert_eq!(rig.source(), 0);
    assert_eq!(rig.developed(), None);
    assert_ne!(size(&rig), Some((4, 2)), "that of the preview again");
}

/// 640 x 320 columns of changing grey: other proportions than the preview.
fn columns() -> LinearImage {
    let row = || (0..640_u16).flat_map(|x| [5_000 + (x % 64) * 800; 3]);
    LinearImage {
        width: 640,
        height: 320,
        rgb: (0..320).flat_map(|_| row()).collect(),
        scale: 1.0,
    }
}

/// A sensor development with a spot, a mask and lens values.
fn with_local_edits() -> EditRecipe {
    let mask = Mask {
        on: true,
        invert: false,
        shape: Shape::Radial {
            center: Point { x: 60_000, y: 40_000 },
            rx: 20_000,
            ry: 10_000,
            angle: 0,
            feather: 50,
        },
        range: None,
        tone: MaskTone {
            exposure: 100,
            ..MaskTone::default()
        },
    };
    let spot = Spot {
        mode: SpotMode::Clone,
        target: Point { x: 25_000, y: 50_000 },
        source: Point { x: 72_000, y: 50_000 },
        radius: 3_000,
        feather: 25,
        opacity: 100,
    };
    EditRecipe {
        lens: LensRecipe {
            distortion: 40,
            falloff: 30,
            ..LensRecipe::default()
        },
        locals: Some(Arc::new(Locals {
            masks: vec![Arc::new(mask)],
            spots: vec![spot],
            removals: Vec::new(),
        })),
        ..from_sensor()
    }
}

/// What the renderer makes of the whole sensor picture of [`columns`].
fn drawn(recipe: &EditRecipe) -> Vec<u8> {
    let base = make_base(&columns(), &recipe.raw, i64::MAX).expect("base");
    let picture = render_look(&base, &EditLook::of(recipe))
        .expect("render")
        .expect("an edited picture");
    picture.bytes().expect("bytes").to_vec()
}

#[test]
fn spots_masks_and_lens_values_are_applied_to_the_sensor_base() {
    let recipe = with_local_edits();
    let mut rig = Rig::new(&["a.jpg", "b.cr3"], None, &[("b.cr3", recipe.clone())]);
    *lock(&rig.linear.picture) = Some(columns());
    let shown = |rig: &Rig| {
        let image = rig.env.vm.presenter().current_image().expect("an image");
        let pixels = image.as_pixels().expect("a developed picture");
        pixels.bytes().expect("bytes").to_vec()
    };

    rig.env.vm.next();
    rig.settle();

    assert!(shown(&rig) == drawn(&recipe), "the stored edit");
    let without_spot = EditRecipe {
        locals: recipe.locals.as_deref().map(|locals| {
            Arc::new(Locals {
                spots: Vec::new(),
                ..locals.clone()
            })
        }),
        ..recipe.clone()
    };
    assert!(drawn(&recipe) != drawn(&without_spot), "the spot changes the picture");
    // Handles on the photo count in the picture that was rendered, not in the preview.
    let presenter = rig.env.vm.presenter();
    assert_eq!(presenter.uncropped_size(), Some((640, 320)));
    assert_eq!(
        (presenter.current_original_width(), presenter.current_original_height()),
        (640, 320)
    );
    let planes = presenter.develop_planes();
    assert_eq!(planes.heals(), 1);

    rig.env.vm.toggle_edit_mode();
    rig.settle();
    let (photo, folder) = rig.target();
    rig.env.vm.edit_set(&photo, folder, EditParam::Contrast, 20);
    // Without the save delay, whose end starts another render beside this one.
    rig.settle_renders();

    let contrast = rig.env.vm.edit_recipe().expect("a recipe");
    assert_eq!(contrast.locals, recipe.locals);
    assert!(shown(&rig) == drawn(&contrast), "another value on the same base");
    assert_eq!((planes.heals(), rig.decodes()), (1, 1), "the healed base is kept");

    rig.env.vm.raw_set(&photo, folder, RawField::Exposure, 100);
    rig.settle_renders();

    let brighter = rig.env.vm.edit_recipe().expect("a recipe");
    assert!(shown(&rig) == drawn(&brighter), "nothing of the earlier base is left");
    assert_eq!((planes.heals(), rig.decodes()), (2, 1));
}

#[test]
fn a_drag_of_a_sensor_value_and_one_of_another_slider_are_two_steps() {
    let mut rig = Rig::new(&["a.cr3"], None, &[("a.cr3", from_sensor())]);
    rig.env.vm.toggle_edit_mode();
    rig.settle();
    let (photo, folder) = rig.target();

    rig.env.vm.raw_drag(&photo, folder, RawField::Exposure, 40);
    rig.env.vm.raw_drag(&photo, folder, RawField::Exposure, 50);
    rig.env.vm.edit_drag(&photo, folder, EditParam::Contrast, 10);
    rig.env.vm.edit_drag_end();
    rig.settle();

    let (states, at) = rig.env.vm.edit_history().expect("steps");
    let values: Vec<_> = states
        .iter()
        .map(|state| (state.raw.exposure, state.contrast))
        .collect();
    assert_eq!((values, at), (vec![(0, 0), (50, 0), (50, 10)], 2));
}

/// The sensor picture of [`columns`] reduced to at most four times the pixels of the small preview.
const LIMITED: (i32, i32) = (107, 54);
const WHOLE: (i32, i32) = (640, 320);

#[test]
fn at_100_percent_every_pixel_of_the_sensor_is_shown_however_small_the_preview() {
    for mode in [LoadingMode::Preview, LoadingMode::Original] {
        let mut rig = Rig::small(mode, &from_sensor());
        assert_eq!((rig.size(), rig.state()), (LIMITED, None), "{mode:?}, at Fit");

        rig.env.vm.zoom_actual_size();
        assert_eq!(rig.state(), Some(RawState::Reduced), "{mode:?}, until the render ends");
        rig.settle();

        assert_eq!((rig.size(), rig.state()), (WHOLE, None), "{mode:?}");
        assert_eq!(rig.env.vm.presenter().uncropped_size(), Some(WHOLE));
        rig.set_contrast(20);
        assert_eq!(rig.size(), WHOLE, "{mode:?}, another value");

        rig.env.vm.toggle_fit();
        rig.set_contrast(30);
        assert_eq!((rig.size(), rig.state()), (LIMITED, None), "{mode:?}, at Fit again");
        assert_eq!(rig.decodes(), 1);
    }
}

#[test]
fn a_refresh_at_fit_renders_the_whole_sensor_when_the_window_is_larger_than_the_preview() {
    let mut rig = Rig::small(LoadingMode::Preview, &from_sensor());
    rig.env.viewer.borrow_mut().update_viewport(400.0, 200.0, true);

    let (outcome, _) = rig.env.vm.refresh_view();
    let started = outcome.map(|outcome| outcome.resolution);
    rig.settle();

    assert_eq!(started, Some(ZoomDetailRefreshResult::LoadingOriginal));
    assert!(rig.env.viewer.borrow().is_fit());
    assert_eq!((rig.size(), rig.state()), (WHOLE, None));
}

#[test]
fn switching_the_development_off_does_not_wait_for_the_decode() {
    let shown = |rig: &Rig| {
        let image = rig.env.vm.presenter().current_image().expect("an image");
        let pixels = image.as_pixels().expect("a picture with pixels");
        (rig.size(), pixels.bytes().expect("bytes").to_vec())
    };
    for contrast in [0, 40] {
        let recipe = EditRecipe {
            contrast,
            ..EditRecipe::default()
        };
        let expected = shown(&Rig::small(LoadingMode::Preview, &recipe));
        let mut rig = Rig::small(LoadingMode::Preview, &EditRecipe::default());
        let gate = rig.linear.hold();
        let linear = Arc::clone(&rig.linear);
        rig.toggle();
        rig.env
            .settle_until("the decode starts", |_| linear.decodes.load(Ordering::SeqCst) == 1);
        assert_eq!(rig.state(), Some(RawState::Developing));
        if contrast != 0 {
            let (photo, folder) = rig.target();
            rig.env.vm.edit_set(&photo, folder, EditParam::Contrast, contrast);
        }

        rig.toggle();
        assert_eq!(rig.state(), None);
        // The decode is still held.
        rig.settle();
        assert_eq!(rig.state(), None);
        assert!(shown(&rig) == expected, "contrast {contrast}");

        gate.open();
        rig.settle();
        assert!(shown(&rig) == expected, "contrast {contrast}, after the decode");
    }
}

#[test]
fn a_display_look_without_the_development_does_not_wait_for_the_decode() {
    let mut f = PresenterFixture::new(Arc::new(SmallPreview), &["a.jpg"]);
    let linear = Arc::new(Linear::default());
    f.presenter
        .set_develop(Arc::new(Store::default()), Arc::new(render_platform_image));
    f.presenter.set_raw_sensor(backend(&linear, None));
    start(&mut f, 0);
    f.pump_until(|f| f.presenter.is_idle() && !f.presenter.is_developing());
    let gate = linear.hold();
    f.presenter.set_display_look(Some(EditLook::of(&from_sensor())));
    f.pump_until(|_| linear.decodes.load(Ordering::SeqCst) == 1);

    let look = EditLook::of(&EditRecipe {
        contrast: 40,
        ..EditRecipe::default()
    });
    f.presenter.set_display_look(Some(look));
    assert_eq!(f.presenter.raw_state(), None);
    let images = lock(&f.sink_log).images.len();
    // The decode is still held.
    f.pump_until(|f| !f.presenter.is_developing());

    let log = lock(&f.sink_log);
    assert_eq!(
        log.images.len(),
        images + 1,
        "the new look, and nothing of the earlier one"
    );
    let shown = log.images.last().and_then(|call| call.image.as_ref());
    let size = shown
        .and_then(PlatformImage::as_pixels)
        .map(|pixels| (pixels.width(), pixels.height()));
    assert_eq!(size, Some(SMALL));
    gate.open();
}

struct NoWorkspaceFile;

impl WorkspaceStore for NoWorkspaceFile {
    fn save(&self, _value: &WorkspaceSettings) -> std::io::Result<()> {
        Ok(())
    }
}

/// The workspace with `names`, one of them `stored`; every preview is the neutral grey of [`SmallPreview`].
fn workspace(names: &[&str], stored: (&str, &EditRecipe), linear: Linear) -> Rig {
    let mut env = MainEnv::with_options(EnvOptions {
        decoder: Arc::new(SmallPreview),
        ..EnvOptions::default()
    });
    env.vm.set_workspace_store(
        Arc::new(NoWorkspaceFile),
        WorkspaceSettings {
            layout: LayoutChoice::Workspace,
            ..WorkspaceSettings::default()
        },
    );
    Rig::in_env(
        env,
        Arc::new(linear),
        Arc::new(render_platform_image),
        names,
        None,
        &[(stored.0, stored.1.clone())],
    )
}

fn warm_from_sensor() -> EditRecipe {
    let mut recipe = from_sensor();
    recipe.raw.temperature = 50;
    recipe
}

/// Edit mode with the neutral point picker, clicked in the middle of the photo.
fn click_middle(rig: &mut Rig) {
    rig.env.vm.toggle_edit_mode();
    rig.settle();
    let (photo, folder) = rig.target();
    rig.env.vm.toggle_neutral_pick(&photo, folder);
    rig.settle();
    rig.env.vm.pick_neutral(&photo, folder, PointD { x: 0.5, y: 0.5 });
    rig.settle();
}

#[test]
fn a_mask_by_brightness_leaves_the_line_of_a_failed_development() {
    let linear = Linear::default();
    linear.fail.store(true, Ordering::SeqCst);
    let mut rig = workspace(&["a.cr3"], ("a.cr3", &from_sensor()), linear);
    rig.env.vm.toggle_edit_mode();
    rig.settle();
    assert_eq!(rig.state(), Some(RawState::Failed("broken".to_owned())));

    let (photo, folder) = rig.target();
    rig.env.vm.add_mask(&photo, folder, MaskKind::Luminance);
    rig.settle();

    assert_eq!(rig.env.vm.masks().len(), 1);
    assert!(
        rig.env.vm.status_text().contains("broken"),
        "{}",
        rig.env.vm.status_text()
    );
}

#[test]
fn a_colour_picked_on_a_developed_raw_is_in_the_reference_of_its_map() {
    let mut recipe = warm_from_sensor();
    recipe.raw.tint = 30;
    let mut rig = workspace(&["a.cr3"], ("a.cr3", &recipe), Linear::default());
    rig.env.vm.toggle_edit_mode();
    rig.settle();
    let (photo, folder) = rig.target();
    rig.env.vm.add_mask(&photo, folder, MaskKind::Color);
    rig.settle();

    rig.env
        .vm
        .pick_range_color(&photo, folder, 0, PointD { x: 0.5, y: 0.5 });
    rig.settle();

    // The grey of `Linear`, developed, and the map of it, which takes the white balance out again.
    let grey = LinearImage {
        width: 4,
        height: 2,
        rgb: vec![32_768; 4 * 2 * 3],
        scale: 1.0,
    };
    let base = make_base(&grey, &recipe.raw, i64::MAX).expect("base");
    let map = RangeMap::of(&base, &recipe.raw).expect("a map");
    let expected = map.range_color_at(1.5, 0.5, (4, 2));
    let developed = &base.bytes().expect("bytes")[..3];
    assert_ne!(expected, [developed[2], developed[1], developed[0]]);
    let mask = Arc::clone(&rig.env.vm.masks()[0]);
    let Some(Range {
        kind: kind @ RangeKind::Color { colors, .. },
        ..
    }) = &mask.range
    else {
        panic!("no colour range: {mask:?}");
    };
    assert_eq!(colors, &[expected]);
    let [red, green, blue] = expected;
    assert!(range_weight(kind, [blue, green, red]) * 255.0 >= 250.0);
}

#[test]
fn the_neutral_point_of_a_developed_raw_is_read_from_its_sensor_base() {
    let recipe = warm_from_sensor();
    let mut rig = workspace(&["a.cr3"], ("a.cr3", &recipe), Linear::default());

    click_middle(&mut rig);

    // The grey of `Linear`, developed as the screen shows it.
    let grey = LinearImage {
        width: 4,
        height: 2,
        rgb: vec![32_768; 4 * 2 * 3],
        scale: 1.0,
    };
    let base = make_base(&grey, &recipe.raw, i64::MAX).expect("base");
    let expected = pick_white_balance(&base, (1.5, 0.5), (4, 2)).expect("grey");
    assert!(expected.temperature < -40, "{expected:?}");
    let picked = rig.env.vm.edit_recipe().expect("recipe");
    assert_eq!((picked.temperature, picked.tint), (expected.temperature, expected.tint));
    assert!(!rig.env.vm.is_picking_neutral());
}

#[test]
fn the_neutral_point_of_a_raw_that_cannot_be_developed_changes_nothing() {
    let recipe = warm_from_sensor();
    let linear = Linear::default();
    linear.fail.store(true, Ordering::SeqCst);
    let mut rig = workspace(&["a.cr3"], ("a.cr3", &recipe), linear);

    click_middle(&mut rig);

    assert_eq!(rig.env.vm.edit_recipe(), Some(recipe));
    assert_eq!(
        rig.env.vm.status_text(),
        workspace_texts::text_for("en", WorkspaceText::NeutralUnreadable)
    );
    assert!(rig.env.vm.is_picking_neutral());
}

#[test]
fn a_neutral_point_read_with_sensor_values_changed_since_sets_nothing() {
    let recipe = warm_from_sensor();
    let mut rig = workspace(&["a.cr3"], ("a.cr3", &recipe), Linear::default());
    rig.env.vm.toggle_edit_mode();
    rig.settle();
    let (photo, folder) = rig.target();
    rig.env.vm.toggle_neutral_pick(&photo, folder);
    rig.settle();

    rig.env.vm.pick_neutral(&photo, folder, PointD { x: 0.5, y: 0.5 });
    // Before the read has run.
    rig.env.vm.raw_set(&photo, folder, RawField::Temperature, 0);
    rig.settle();

    assert_eq!(rig.env.vm.edit_recipe(), Some(from_sensor()));
    assert!(rig.env.vm.is_picking_neutral());
}

/// Counts the merges it is asked for.
#[derive(Default)]
struct Blender(AtomicUsize);

impl Merger for Blender {
    fn merge(
        &self,
        _request: &MergeRequest,
        _cancel: &CancelToken,
        _stage: &dyn Fn(MergeStage),
    ) -> Result<Merged, MergeFailure> {
        self.0.fetch_add(1, Ordering::SeqCst);
        Err(MergeFailure::Canceled)
    }
}

#[test]
fn a_merge_frees_the_sensor_data() {
    let mut rig = workspace(&["a.cr3", "b.jpg"], ("a.cr3", &from_sensor()), Linear::default());
    let blender = Arc::new(Blender::default());
    rig.env.vm.set_merger(blender.clone());
    rig.settle();
    assert_eq!(rig.decodes(), 1);
    // The RAW stays the current photo.
    rig.env.vm.show_view(WorkspaceView::Grid);
    rig.env.vm.select_all_shown();
    rig.settle();
    assert_eq!(rig.decodes(), 1);

    rig.env.vm.merge_selection();
    rig.settle();
    assert_eq!(blender.0.load(Ordering::SeqCst), 1);

    rig.env.vm.show_view(WorkspaceView::Loupe);
    rig.env.vm.toggle_edit_mode();
    rig.settle();
    let (photo, folder) = rig.target();
    rig.env.vm.raw_set(&photo, folder, RawField::Exposure, 100);
    rig.settle();

    assert_eq!(rig.decodes(), 2);
}

/// A RAW in edit mode, developed from [`columns`] of a file that says `profile` about its lens.
fn developed_with(profile: ProfileState) -> Rig {
    let mut rig = Rig::editing(&["a.cr3"], None);
    *lock(&rig.linear.profile) = profile;
    *lock(&rig.linear.picture) = Some(columns());
    rig.toggle();
    rig.settle();
    rig
}

fn screen(rig: &Rig) -> Vec<u8> {
    let image = rig.env.vm.presenter().current_image().expect("an image");
    let pixels = image.as_pixels().expect("a picture with pixels");
    pixels.bytes().expect("bytes").to_vec()
}

fn lens_switch(rig: &Rig) -> Option<pr_app::workspace::panels::lens::ProfileSwitch> {
    match panels::read(PanelKind::Lens, &rig.env.vm, &ShellSnapshot::default()) {
        PanelSnapshot::Lens(snapshot) => snapshot.profile,
        other => panic!("not the lens panel: {other:?}"),
    }
}

#[test]
fn a_file_without_a_lens_profile_has_no_switch() {
    let rig = developed_with(ProfileState::None);

    assert_eq!(lens_switch(&rig), None);
}

#[test]
fn the_lens_profile_is_off_until_its_switch_bends_the_picture_in_one_step() {
    let profile = LensProfile {
        warp: Some([[1.0, -0.2, 0.0, 0.0]; 3]),
        vignette: None,
        vignette_after_warp: false,
    };
    let mut rig = developed_with(ProfileState::Usable(Arc::new(profile)));
    let switch = lens_switch(&rig).expect("a switch");
    assert!(!switch.on && switch.refused.is_none());
    let plain = screen(&rig);
    let (photo, folder) = rig.target();

    rig.env.vm.lens_profile_toggle(&photo, folder);
    rig.settle();

    assert!(lens_switch(&rig).expect("a switch").on);
    assert_eq!(rig.env.vm.edit_recipe().map(|recipe| recipe.raw.profile), Some(1));
    assert_ne!(screen(&rig), plain);
    let (states, at) = rig.env.vm.edit_history().expect("steps");
    assert_eq!((states.len(), at), (3, 2));
    assert_eq!(rig.decodes(), 1);

    rig.env.vm.lens_profile_toggle(&photo, folder);
    rig.settle();

    assert_eq!(screen(&rig), plain);
}

#[test]
fn a_refused_lens_profile_says_why_and_takes_no_click() {
    let mut rig = developed_with(ProfileState::Refused(ProfileRefusal::Tangential));

    let switch = lens_switch(&rig).expect("a switch");
    assert!(!switch.on);
    assert_eq!(
        switch.refused.as_deref(),
        Some("Lens profile not used: it corrects a tilted lens.")
    );

    let (photo, folder) = rig.target();
    rig.env.vm.lens_profile_toggle(&photo, folder);
    rig.settle();

    assert_eq!(rig.env.vm.edit_recipe().map(|recipe| recipe.raw.profile), Some(0));
}

#[test]
fn the_lens_database_and_the_profile_of_the_file_switch_each_other_off() {
    let mut rig = developed_with(warping());
    let exif = Arc::new(crate::support::lens_fixture::Exif::default());
    let lens = crate::support::lens_fixture::backend(rig.env.root.path(), &exif);
    rig.env.vm.set_lens_database(lens);
    rig.env.vm.want_panels(&[PanelKind::Lens]);
    rig.settle();
    let (photo, folder) = rig.target();
    let switches = |rig: &Rig| {
        let recipe = rig.env.vm.edit_recipe().expect("a recipe");
        (recipe.lens.database, recipe.raw.profile)
    };

    rig.env.vm.lens_profile_toggle(&photo, folder);
    rig.settle();
    assert_eq!(switches(&rig), (0, 1));
    rig.env.vm.lens_database_toggle(&photo, folder);
    rig.settle();
    assert_eq!(switches(&rig), (1, 0));
    let steps = rig.env.vm.edit_history().expect("steps").0.len();
    rig.env.vm.lens_profile_toggle(&photo, folder);
    rig.settle();

    assert_eq!(switches(&rig), (0, 1));
    assert_eq!(rig.env.vm.edit_history().expect("steps").0.len(), steps + 1);
}

fn warping() -> ProfileState {
    ProfileState::Usable(Arc::new(LensProfile {
        warp: Some([[1.0, -0.2, 0.0, 0.0]; 3]),
        vignette: None,
        vignette_after_warp: false,
    }))
}

fn from_sensor_with_profile() -> EditRecipe {
    let mut recipe = from_sensor();
    recipe.raw.profile = 1;
    recipe
}

#[test]
fn a_photo_seen_again_without_a_decode_keeps_its_lens_profile() {
    let linear = Linear::default();
    *lock(&linear.profile) = warping();
    let mut rig = workspace(&["a.cr3", "b.jpg"], ("a.cr3", &from_sensor_with_profile()), linear);
    rig.env.vm.toggle_edit_mode();
    rig.settle();
    assert!(lens_switch(&rig).expect("a switch").on);

    rig.env.vm.next();
    rig.settle();
    rig.env.vm.previous();
    rig.settle();

    assert_eq!(rig.decodes(), 1);
    assert!(lens_switch(&rig).expect("a switch").on);
    let (photo, folder) = rig.target();
    rig.env.vm.toggle_neutral_pick(&photo, folder);
    rig.settle();
    let (look, _) = rig.env.vm.neutral_frame().expect("a frame");
    assert!(look.profile.is_some());
}

#[test]
fn a_lens_profile_that_is_on_can_be_switched_off_whatever_the_file_says() {
    for state in [ProfileState::Refused(ProfileRefusal::Unreadable), ProfileState::None] {
        let linear = Linear::default();
        *lock(&linear.profile) = state.clone();
        let mut rig = workspace(&["a.cr3"], ("a.cr3", &from_sensor_with_profile()), linear);
        rig.env.vm.toggle_edit_mode();
        rig.settle();
        assert!(lens_switch(&rig).expect("a switch").on, "{state:?}");
        let (photo, folder) = rig.target();

        rig.env.vm.lens_profile_toggle(&photo, folder);
        rig.settle();

        assert_eq!(
            rig.env.vm.edit_recipe().map(|recipe| recipe.raw.profile),
            Some(0),
            "{state:?}"
        );
    }
}

#[test]
fn a_photo_whose_denoised_picture_cannot_be_read_is_not_developed_without_it_and_says_so() {
    let recipe = EditRecipe {
        ai_noise: Some(Arc::new(AiNoise {
            base: BlobKey::parse(&"ab".repeat(32)).expect("key"),
            model: "rawnind".to_owned(),
            version: "1".to_owned(),
            strength: 60,
        })),
        ..from_sensor()
    };

    let rig = Rig::new(&["a.cr3"], None, &[("a.cr3", recipe)]);

    assert_eq!(rig.developed(), None);
    assert_eq!(rig.state(), Some(RawState::Failed(NOISE_BASE_LOST.to_owned())));
    assert!(rig.env.vm.status_text().contains(NOISE_BASE_LOST));
}

#[test]
fn the_workspace_says_in_one_short_line_how_to_make_a_lost_noise_picture_again() {
    let recipe = EditRecipe {
        ai_noise: Some(Arc::new(AiNoise {
            base: BlobKey::parse(&"ab".repeat(32)).expect("key"),
            model: "rawnind".to_owned(),
            version: "1".to_owned(),
            strength: 60,
        })),
        ..from_sensor()
    };

    let mut rig = workspace(&["a.cr3"], ("a.cr3", &recipe), Linear::default());
    rig.env.vm.toggle_edit_mode();
    rig.settle();

    assert_eq!(rig.state(), Some(RawState::Failed(NOISE_BASE_LOST.to_owned())));
    let status = rig.env.vm.status_text();
    assert!(
        status.contains("Noise reduction picture lost: use Make again"),
        "{status}"
    );
    assert!(!status.contains(NOISE_BASE_LOST), "{status}");
}
