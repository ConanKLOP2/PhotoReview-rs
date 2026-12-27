//! Rust-only (Develop D11): while a slider is held a large photo is rendered from a reduced copy, and in full when it is
//! let go. The preview here is a real buffer above the limit; the renderer is a fake that notes the size it was given.

use crate::support;

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, Weak};
use std::time::Duration;

use pr_app::coordinators::develop::{
    EditAnswer, EditHandle, EditLook, EditSource, ToneRenderer, render_platform_image,
};
use pr_app::coordinators::presenter::state::PresentRequest;
use pr_app::viewmodels::edit::EditParam;
use pr_core::edit::local::{Locals, Point, Spot, SpotMode};
use pr_core::edit::recipe::EditRecipe;
use pr_core::edit::store::Fingerprint;
use pr_core::library::json_store::StoreError;
use pr_core::model::enums::DecoderBackend;
use pr_core::sync::CancelToken;
use pr_imaging::decode_types::{
    DecodeRequest, DecodedImage, DecodedImageOptions, DecodedImageView, ImageInfo, PlatformImage,
};
use pr_imaging::decoder_traits::{DecodeError, ImageDecoder};
use pr_imaging::develop::proxy::{LIVE_PIXELS, shrink};
use pr_imaging::develop::render::{LookError, healed_base, render_look};
use pr_imaging::develop::{RenderScale, ToneRecipe};
use pr_imaging::pixels::{PixelBuffer, PixelBufferError, PixelLayout};
use support::main_env::{EnvOptions, MainEnv};
use support::present_helpers::{present_request, start};
use support::presenter_fakes::{ImageCall, PresenterFixture};
use support::preview_fakes::{Gate, lock, sized_image};

const A: &str = "a.jpg";
const B: &str = "b.jpg";
/// The preview: 4.25 megapixels.
const FULL: (i32, i32) = (2500, 1700);
/// Its reduced copy, by a factor of 2.
const SMALL: (i32, i32) = (1250, 850);
const DELAY: &str = "PhotoReviewRs.EditDelay";

/// A preview below the limit: rendered as it is also while a slider is held.
const BELOW: (i32, i32) = (1000, 700);
/// The original: no pixel buffer, the fake renderer only notes its size.
const ORIGINAL: (i32, i32) = (6000, 4000);

/// A 6000 x 4000 photo whose preview is a pixel buffer of `preview` size.
#[derive(Debug)]
struct LargeDecoder {
    preview: (i32, i32),
    /// Holds the decode of the original.
    original: Option<Arc<Gate>>,
    /// The preview differs from column to column; else it is black.
    patterned: bool,
}

impl Default for LargeDecoder {
    fn default() -> Self {
        Self {
            preview: FULL,
            original: None,
            patterned: false,
        }
    }
}

/// The pixels of a preview of `size`.
fn preview_pixels((width, height): (i32, i32), patterned: bool) -> PixelBuffer {
    let mut pixels = PixelBuffer::allocate(width, height, PixelLayout::Bgr32).expect("allocate");
    let columns = usize::try_from(width).expect("a width");
    for (at, pixel) in pixels.bytes_mut().expect("bytes").chunks_exact_mut(4).enumerate() {
        let shade = if patterned { (at % columns) / 10 % 251 } else { 0 };
        pixel.fill(u8::try_from(shade).expect("a byte"));
    }
    pixels
}

impl ImageDecoder for LargeDecoder {
    fn decode(&self, request: &DecodeRequest) -> Result<Arc<dyn DecodedImageView>, DecodeError> {
        if request.decode_box().is_unbounded() {
            if let Some(gate) = &self.original {
                assert!(gate.wait(), "the original gate was never opened");
            }
            return Ok(sized_image(6000, 4000, 6000, 4000, false));
        }
        let (width, height) = self.preview;
        let pixels = preview_pixels(self.preview, self.patterned);
        let bytes = pixels.byte_count();
        let image = DecodedImage::new(
            PlatformImage::Pixels(Arc::new(pixels)),
            width,
            height,
            bytes,
            DecodedImageOptions {
                downscaled: true,
                orientation: 1,
                actual_backend: DecoderBackend::Wpf,
                original_width: 6000,
                original_height: 4000,
                exif: None,
                is_degraded_fallback: false,
            },
        )
        .unwrap_or_else(|error| panic!("test image: {error}"));
        Ok(Arc::new(image))
    }

    fn read_info(&self, _path: &str) -> Result<ImageInfo, DecodeError> {
        Ok(ImageInfo::new(6000, 4000))
    }
}

/// What the fake renderer puts on screen.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Rendered {
    size: (i32, i32),
    exposure: i32,
}

#[derive(Default)]
struct Renders {
    /// The size of every image the renderer was given.
    sizes: Mutex<Vec<(i32, i32)>>,
    /// The scale of every render.
    scales: Mutex<Vec<RenderScale>>,
    bases: Mutex<Vec<Weak<PixelBuffer>>>,
    gate: Mutex<Option<Arc<Gate>>>,
    /// The token of every render.
    tokens: Mutex<Vec<CancelToken>>,
    /// The size the renderer fails for.
    refused: Mutex<Option<(i32, i32)>>,
}

impl Renders {
    fn sizes(&self) -> Vec<(i32, i32)> {
        lock(&self.sizes).clone()
    }

    fn base(&self, index: usize) -> Weak<PixelBuffer> {
        lock(&self.bases)[index].clone()
    }
}

fn renderer(renders: &Arc<Renders>) -> ToneRenderer {
    let renders = Arc::clone(renders);
    Arc::new(
        move |base: &PlatformImage, look: &EditLook, scale: RenderScale, cancel: &CancelToken| {
            lock(&renders.scales).push(scale);
            let pixels = base.as_pixels();
            let size = pixels.map_or(ORIGINAL, |pixels| (pixels.width(), pixels.height()));
            lock(&renders.bases).push(pixels.map_or_else(Weak::new, Arc::downgrade));
            lock(&renders.tokens).push(cancel.clone());
            lock(&renders.sizes).push(size);
            let gate = lock(&renders.gate).clone();
            if let Some(gate) = gate {
                assert!(gate.wait(), "the render gate was never opened");
            }
            if cancel.is_canceled() {
                return Err(LookError::Canceled);
            }
            if *lock(&renders.refused) == Some(size) {
                return Err(PixelBufferError::OutOfMemory { byte_count: 1 }.into());
            }
            let rendered = Rendered {
                size,
                exposure: look.tone.exposure,
            };
            Ok(Some(PlatformImage::Opaque(Arc::new(rendered))))
        },
    )
}

/// No photo has a stored edit.
struct NoEdits;

impl EditSource for NoEdits {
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

fn look(exposure: i32) -> EditLook {
    EditLook {
        tone: ToneRecipe {
            exposure,
            ..ToneRecipe::default()
        },
        ..EditLook::default()
    }
}

fn rendered(image: Option<&PlatformImage>) -> Option<Rendered> {
    match image? {
        PlatformImage::Opaque(any) => any.downcast_ref::<Rendered>().copied(),
        PlatformImage::Pixels(_) => None,
    }
}

fn full(exposure: i32) -> Option<Rendered> {
    Some(Rendered { size: FULL, exposure })
}

fn small(exposure: i32) -> Option<Rendered> {
    Some(Rendered { size: SMALL, exposure })
}

// ---- on the presenter ------------------------------------------------------------------------------------------------

struct Rig {
    f: PresenterFixture,
    renders: Arc<Renders>,
}

impl Rig {
    /// The first photo on screen, nothing rendered yet.
    fn new() -> Self {
        let mut f = PresenterFixture::new(Arc::new(LargeDecoder::default()), &[A, B]);
        let renders = Arc::new(Renders::default());
        f.presenter.set_develop(Arc::new(NoEdits), renderer(&renders));
        let mut rig = Self { f, renders };
        rig.show(0);
        rig
    }

    fn settle(&mut self) {
        self.f
            .pump_until(|f| f.presenter.is_idle() && !f.presenter.is_developing());
    }

    fn show(&mut self, index: i32) {
        start(&mut self.f, index);
        self.settle();
    }

    fn drag(&mut self, exposure: i32) {
        self.f.presenter.set_edit_dragging(true);
        let path = self.f.path(A);
        self.f.presenter.edit_preview(&path, look(exposure));
    }

    fn drag_end(&mut self) {
        self.f.presenter.set_edit_dragging(false);
    }

    fn hold_renders(&self) -> Arc<Gate> {
        let gate = Gate::new();
        *lock(&self.renders.gate) = Some(Arc::clone(&gate));
        gate
    }

    /// Until the renderer was entered `count` times.
    fn wait_renders(&mut self, count: usize) {
        let renders = Arc::clone(&self.renders);
        self.f.pump_until(|_| renders.sizes().len() >= count);
    }

    fn images(&self) -> Vec<ImageCall> {
        lock(&self.f.sink_log).images.clone()
    }

    /// The renders put on screen after the first `before` image calls.
    fn shown_since(&self, before: usize) -> Vec<Option<Rendered>> {
        self.images()[before..]
            .iter()
            .map(|call| rendered(call.image.as_ref()))
            .collect()
    }

    fn shown(&self) -> Option<Rendered> {
        let call = self.images().pop().expect("an image call");
        assert_eq!(
            (call.original_width, call.original_height),
            (6000, 4000),
            "the size of the photo, whatever was rendered"
        );
        rendered(call.image.as_ref())
    }
}

#[test]
fn a_drag_renders_the_reduced_copy_and_its_end_renders_in_full() {
    let mut rig = Rig::new();

    rig.drag(10);
    rig.settle();
    assert_eq!(rig.shown(), small(10));
    rig.drag(20);
    rig.settle();
    assert_eq!(rig.shown(), small(20));
    rig.drag_end();
    rig.settle();

    assert_eq!(rig.shown(), full(20));
    assert_eq!(rig.renders.sizes(), [SMALL, SMALL, FULL]);
}

/// Only `photo.jpg` has a stored edit.
struct EditedShot;

impl EditSource for EditedShot {
    fn lookup(&self, photo: &str) -> EditAnswer {
        if photo.ends_with("photo.jpg") {
            EditAnswer::Edit(look(10))
        } else {
            EditAnswer::Unchanged
        }
    }

    fn reset(&self) {}

    fn open(&self, photo: &str) -> Result<EditHandle, String> {
        NoEdits.open(photo)
    }

    fn save(&self, photo: &str, handle: &EditHandle) -> Result<(), StoreError> {
        NoEdits.save(photo, handle)
    }
}

/// Only the second photo has a stored edit.
struct EditedSecond;

impl EditSource for EditedSecond {
    fn lookup(&self, photo: &str) -> EditAnswer {
        if photo.ends_with(B) {
            EditAnswer::Edit(look(10))
        } else {
            EditAnswer::Unchanged
        }
    }

    fn reset(&self) {}

    fn open(&self, photo: &str) -> Result<EditHandle, String> {
        NoEdits.open(photo)
    }

    fn save(&self, photo: &str, handle: &EditHandle) -> Result<(), StoreError> {
        NoEdits.save(photo, handle)
    }
}

#[test]
fn the_scale_is_that_of_the_buffer_really_rendered() {
    let mut f = PresenterFixture::new(Arc::new(LargeDecoder::default()), &[A, B]);
    let renders = Arc::new(Renders::default());
    f.presenter.set_develop(Arc::new(EditedSecond), renderer(&renders));
    let mut rig = Rig { f, renders };
    // The next photo is prefetched: its preview is fetched and measured by the job itself.
    rig.show(0);

    rig.drag(20);
    rig.settle();
    rig.drag_end();
    rig.settle();

    let preview = RenderScale::of(FULL, (6000, 4000));
    let reduced = RenderScale::of(SMALL, (6000, 4000));
    assert_eq!(rig.renders.sizes(), [FULL, SMALL, FULL]);
    assert_eq!(*lock(&rig.renders.scales), [preview, reduced, preview]);
}

#[test]
fn a_render_restarted_by_a_save_keeps_the_scale_after_its_photo_left_the_screen() {
    // Two files of one picture: they make a Compare pair.
    let (shot, copy) = ("photo.jpg", "photo (1).jpg");
    let mut f = PresenterFixture::new(Arc::new(LargeDecoder::default()), &[shot, copy]);
    let renders = Arc::new(Renders::default());
    f.presenter.set_develop(Arc::new(EditedShot), renderer(&renders));
    let mut rig = Rig { f, renders };
    let gate = rig.hold_renders();
    let single = PresentRequest {
        allow_compare: false,
        ..PresentRequest::new(0)
    };
    present_request(&mut rig.f, single).expect("present");
    rig.wait_renders(1);
    // Compare takes the photo off the screen as a single image; its render goes on.
    start(&mut rig.f, 0);
    rig.f
        .pump_until(|f| f.presenter.is_idle() && f.presenter.is_compare_visible());

    let saved = rig.f.path(copy);
    rig.f.presenter.edit_saved(&saved, true);
    rig.wait_renders(2);
    gate.open();
    rig.settle();

    let preview = RenderScale::of(FULL, (6000, 4000));
    assert_eq!(rig.renders.sizes(), [FULL, FULL]);
    assert_eq!(*lock(&rig.renders.scales), [preview, preview]);
}

#[test]
fn a_failed_full_render_after_a_drag_takes_the_reduced_image_down() {
    let mut rig = Rig::new();
    rig.drag(10);
    rig.settle();
    assert_eq!(rig.shown(), small(10));
    *lock(&rig.renders.refused) = Some(FULL);

    rig.drag_end();
    rig.settle();

    assert_eq!(rig.renders.sizes(), [SMALL, FULL]);
    let last = rig.images().pop().and_then(|call| call.image).expect("an image");
    let size = last.as_pixels().map(|pixels| (pixels.width(), pixels.height()));
    assert_eq!(size, Some(FULL), "the photo without the edit");
}

#[test]
fn one_reduced_copy_serves_the_drag_and_leaving_the_photo_frees_it() {
    let mut rig = Rig::new();

    rig.drag(10);
    rig.settle();
    rig.drag(20);
    rig.settle();
    let copy = rig.renders.base(0);
    assert!(copy.ptr_eq(&rig.renders.base(1)), "one copy");
    assert!(copy.upgrade().is_some(), "kept for the photo on screen");
    rig.drag_end();
    rig.settle();

    rig.show(1);

    assert!(copy.upgrade().is_none());
}

#[test]
fn one_reduced_render_runs_and_the_latest_look_follows() {
    let mut rig = Rig::new();
    let gate = rig.hold_renders();

    rig.drag(10);
    rig.drag(20);
    rig.drag(30);
    gate.open();
    rig.settle();

    assert_eq!(rig.renders.sizes(), [SMALL, SMALL]);
    assert_eq!(rig.shown(), small(30));
}

#[test]
fn the_end_of_a_drag_drops_the_running_reduced_render() {
    let mut rig = Rig::new();
    let gate = rig.hold_renders();
    rig.drag(10);
    rig.wait_renders(1);
    let before = rig.images().len();

    rig.drag_end();
    gate.open();
    rig.settle();

    assert_eq!(rig.renders.sizes(), [SMALL, FULL]);
    assert_eq!(rig.shown_since(before), [full(10)]);
}

#[test]
fn settling_while_a_reduced_render_runs_still_renders_in_full() {
    let mut rig = Rig::new();
    let gate = rig.hold_renders();
    rig.drag(10);
    rig.wait_renders(1);
    let before = rig.images().len();

    rig.f.presenter.edit_settled();
    gate.open();
    rig.settle();

    assert_eq!(rig.renders.sizes(), [SMALL, FULL]);
    assert_eq!(rig.shown_since(before), [full(10)]);
}

#[test]
fn a_stored_look_of_a_large_photo_is_rendered_in_full() {
    let mut rig = Rig::new();
    rig.f.presenter.set_edit_dragging(true);

    let path = rig.f.path(A);
    rig.f.presenter.edit_opened(&path, look(10));
    rig.settle();

    assert_eq!(rig.renders.sizes(), [FULL]);
    assert_eq!(rig.shown(), full(10));
}

#[test]
fn leaving_a_photo_during_a_render_cancels_it_and_shows_the_next() {
    let mut rig = Rig::new();
    let gate = rig.hold_renders();
    rig.drag(10);
    rig.wait_renders(1);

    start(&mut rig.f, 1);
    let token = lock(&rig.renders.tokens)[0].clone();
    assert!(token.is_canceled());
    gate.open();
    rig.settle();

    assert_eq!(rig.renders.sizes(), [SMALL]);
    let last = rig.images().pop().and_then(|call| call.image).expect("an image");
    let size = last.as_pixels().map(|pixels| (pixels.width(), pixels.height()));
    assert_eq!(size, Some(FULL), "the next photo, unedited");
}

#[test]
fn a_drag_with_a_display_look_shows_the_earlier_look_then_the_latest_and_ends_in_full() {
    // As with the crop frame open: the screen shows a display look, the recipe goes on behind it.
    let mut rig = Rig::new();
    rig.f.presenter.set_display_look(Some(look(10)));
    rig.settle();
    assert_eq!(rig.shown(), full(10));
    let gate = rig.hold_renders();
    let before = rig.images().len();

    rig.f.presenter.set_edit_dragging(true);
    rig.f.presenter.set_display_look(Some(look(20)));
    rig.drag(20);
    rig.f.presenter.set_display_look(Some(look(30)));
    rig.drag(30);
    gate.open();
    rig.settle();
    assert_eq!(rig.shown_since(before), [small(20), small(30)]);
    rig.drag_end();
    rig.settle();

    assert_eq!(rig.shown(), full(30));
    assert_eq!(rig.renders.sizes(), [FULL, SMALL, SMALL, FULL]);
}

// ---- on the view model -----------------------------------------------------------------------------------------------

/// Develop open on a large photo, its recipe read; the save delay is run by the test.
fn editing() -> (MainEnv, Arc<Renders>) {
    editing_with(LargeDecoder::default())
}

fn editing_with(decoder: LargeDecoder) -> (MainEnv, Arc<Renders>) {
    let mut env = MainEnv::with_options(EnvOptions {
        decoder: Arc::new(decoder),
        ..EnvOptions::default()
    });
    let renders = Arc::new(Renders::default());
    env.vm.set_develop(Arc::new(NoEdits), renderer(&renders));
    env.vm
        .set_edit_delay(Arc::new(|_: Duration, cancel: &CancelToken| !cancel.is_canceled()));
    let folder = env.folder("album");
    env.add_image(&folder, A);
    env.open(&folder);
    env.vm.toggle_edit_mode();
    settle_without_delay(&mut env);
    assert!(env.vm.edit_recipe().is_some());
    (env, renders)
}

/// Everything but the save delay, whose end renders in full by itself.
fn settle_without_delay(env: &mut MainEnv) {
    env.settle_holding("the renders", &[DELAY], |_| false);
}

fn drag(env: &mut MainEnv, value: i32) {
    let photo = env.vm.edit_photo().expect("edit mode").to_owned();
    let folder = env.vm.workspace_revisions().folder;
    env.vm.edit_drag(&photo, folder, EditParam::Exposure, value);
}

#[test]
fn a_slider_drag_of_the_view_model_is_reduced_until_it_ends() {
    let (mut env, renders) = editing();

    drag(&mut env, 40);
    settle_without_delay(&mut env);
    assert_eq!(rendered(env.vm.current_image()), small(40));
    env.vm.edit_drag_end();
    settle_without_delay(&mut env);

    assert_eq!(rendered(env.vm.current_image()), full(40));
    assert_eq!(renders.sizes(), [SMALL, FULL]);
}

#[test]
fn a_cancelled_drag_and_a_key_step_are_shown_in_full() {
    let (mut env, renders) = editing();
    env.vm.edit_adjust(1, false);
    settle_without_delay(&mut env);
    assert_eq!(rendered(env.vm.current_image()), full(10));

    drag(&mut env, 40);
    settle_without_delay(&mut env);
    env.vm.edit_drag_cancel();
    settle_without_delay(&mut env);
    assert_eq!(rendered(env.vm.current_image()), full(10));
    env.vm.edit_adjust(1, false);
    settle_without_delay(&mut env);

    assert_eq!(rendered(env.vm.current_image()), full(20));
    assert_eq!(renders.sizes(), [FULL, SMALL, FULL]);
}

#[test]
fn a_drag_over_the_zoomed_original_renders_a_reduced_copy_of_the_preview() {
    let (mut env, renders) = editing();
    env.viewer.borrow_mut().zoom_to_actual_size();
    env.vm.on_viewer_zoom_mode_changed();
    settle_without_delay(&mut env);
    assert!(env.vm.presenter().zoom_detail().is_showing_original());
    assert!(renders.sizes().is_empty());

    drag(&mut env, 40);
    settle_without_delay(&mut env);
    assert_eq!(rendered(env.vm.current_image()), small(40));
    env.vm.edit_drag_end();
    settle_without_delay(&mut env);

    assert_eq!(rendered(env.vm.current_image()), full(40));
    assert_eq!(renders.sizes(), [SMALL, FULL]);
}

// ---- the original arrives in mid-drag --------------------------------------------------------------------------------

/// Develop open, the original asked for and held back, then a drag to `value` whose render is on screen.
fn dragging_before_the_original(preview: (i32, i32), stepped: bool, value: i32) -> (MainEnv, Arc<Renders>, Arc<Gate>) {
    let gate = Gate::new();
    let (mut env, renders) = editing_with(LargeDecoder {
        preview,
        original: Some(Arc::clone(&gate)),
        ..LargeDecoder::default()
    });
    if stepped {
        env.vm.edit_adjust(1, false);
        settle_without_delay(&mut env);
    }
    env.viewer.borrow_mut().zoom_to_actual_size();
    env.vm.on_viewer_zoom_mode_changed();
    drag(&mut env, value);
    env.settle_holding("the drag render", &[DELAY], |env| {
        rendered(env.vm.current_image()).is_some_and(|shown| shown.exposure == value)
            && !env.vm.presenter().is_developing()
    });
    (env, renders, gate)
}

fn let_the_original_arrive(env: &mut MainEnv, gate: &Gate) {
    gate.open();
    env.settle_holding("the original", &[DELAY], |env| {
        env.vm.presenter().zoom_detail().is_showing_original()
            && env.vm.presenter().is_idle()
            && !env.vm.presenter().is_developing()
    });
}

fn original(exposure: i32) -> Option<Rendered> {
    Some(Rendered {
        size: ORIGINAL,
        exposure,
    })
}

#[test]
fn an_original_arriving_in_mid_drag_is_rendered_only_after_the_release() {
    for (preview, held) in [(FULL, SMALL), (BELOW, BELOW)] {
        let (mut env, renders, gate) = dragging_before_the_original(preview, false, 40);

        let_the_original_arrive(&mut env, &gate);
        assert_eq!(renders.sizes(), [held], "no full render while the slider is held");
        assert_eq!(
            rendered(env.vm.current_image()),
            Some(Rendered {
                size: held,
                exposure: 40
            })
        );
        env.vm.edit_drag_end();
        env.settle();

        assert_eq!(rendered(env.vm.current_image()), original(40), "preview {preview:?}");
        assert_eq!(renders.sizes().iter().filter(|size| **size == ORIGINAL).count(), 1);
    }
}

#[test]
fn esc_after_the_original_arrived_in_mid_drag_ends_in_full() {
    for preview in [FULL, BELOW] {
        let (mut env, renders, gate) = dragging_before_the_original(preview, true, 40);

        let_the_original_arrive(&mut env, &gate);
        assert!(!renders.sizes().contains(&ORIGINAL));
        env.vm.edit_drag_cancel();
        env.settle();

        assert_eq!(rendered(env.vm.current_image()), original(10), "preview {preview:?}");
    }
}

#[test]
fn a_drag_cut_short_by_a_flush_after_the_original_arrived_ends_in_full() {
    // A paste or a preset on a selection flushes the edit while the slider is still held.
    for preview in [FULL, BELOW] {
        let (mut env, renders, gate) = dragging_before_the_original(preview, false, 40);

        let_the_original_arrive(&mut env, &gate);
        env.vm.flush_edit();
        env.settle();

        assert_eq!(rendered(env.vm.current_image()), original(40), "preview {preview:?}");
        assert_eq!(renders.sizes().iter().filter(|size| **size == ORIGINAL).count(), 1);
    }
}

fn contrast_look() -> EditLook {
    let mut look = EditLook::default();
    look.develop.presence.clarity = 40;
    look
}

/// The first photo on screen, with the real renderer and a preview below the limit.
fn contrast_rig(source: Arc<dyn EditSource>, renderer: ToneRenderer) -> Rig {
    let decoder = LargeDecoder {
        preview: BELOW,
        ..LargeDecoder::default()
    };
    let mut f = PresenterFixture::new(Arc::new(decoder), &[A, B]);
    f.presenter.set_develop(source, renderer);
    let mut rig = Rig {
        f,
        renders: Arc::default(),
    };
    rig.show(0);
    rig
}

/// Local contrast on the photo on screen, its planes kept.
fn add_contrast(rig: &mut Rig) {
    let path = rig.f.path(A);
    rig.f.presenter.edit_preview(&path, contrast_look());
    rig.settle();
}

/// Only the second photo has a stored edit, of local contrast.
struct ContrastSecond;

impl EditSource for ContrastSecond {
    fn lookup(&self, photo: &str) -> EditAnswer {
        if photo.ends_with(B) {
            EditAnswer::Edit(contrast_look())
        } else {
            EditAnswer::Unchanged
        }
    }

    fn reset(&self) {}

    fn open(&self, photo: &str) -> Result<EditHandle, String> {
        NoEdits.open(photo)
    }

    fn save(&self, photo: &str, handle: &EditHandle) -> Result<(), StoreError> {
        NoEdits.save(photo, handle)
    }
}

#[test]
fn a_prefetch_keeps_no_planes_of_local_contrast() {
    let calls = Arc::new(AtomicUsize::new(0));
    let counted = Arc::clone(&calls);
    let renderer: ToneRenderer = Arc::new(
        move |base: &PlatformImage, look: &EditLook, scale: RenderScale, cancel: &CancelToken| {
            counted.fetch_add(1, Ordering::SeqCst);
            render_platform_image(base, look, scale, cancel)
        },
    );
    let mut rig = contrast_rig(Arc::new(ContrastSecond), renderer);
    assert_eq!(calls.load(Ordering::SeqCst), 1, "the next photo was prefetched");

    add_contrast(&mut rig);

    let planes = rig.f.presenter.develop_planes();
    assert_eq!((planes.held(), planes.made()), (1, 1));
}

#[test]
fn leaving_the_photo_frees_the_planes_of_local_contrast() {
    let mut rig = contrast_rig(Arc::new(NoEdits), Arc::new(render_platform_image));
    add_contrast(&mut rig);
    let planes = rig.f.presenter.develop_planes();
    assert_eq!((planes.held(), planes.made()), (1, 1));

    rig.show(1);

    assert_eq!(planes.held(), 0);
}

#[test]
fn another_folder_frees_the_planes_of_local_contrast() {
    let mut rig = contrast_rig(Arc::new(NoEdits), Arc::new(render_platform_image));
    add_contrast(&mut rig);
    let planes = rig.f.presenter.develop_planes();
    assert_eq!(planes.held(), 1);

    rig.f.presenter.reset_file_identity();

    assert_eq!(planes.held(), 0);
}

fn spot_look(exposure: i32) -> EditLook {
    spot_look_at(exposure, Point { x: 25_000, y: 50_000 })
}

/// A clone, which unlike a heal keeps the shade of its source.
fn spot_look_at(exposure: i32, target: Point) -> EditLook {
    let spot = Spot {
        mode: SpotMode::Clone,
        target,
        source: Point { x: 75_000, y: 50_000 },
        radius: 1_000,
        feather: 25,
        opacity: 100,
    };
    EditLook {
        locals: Some(Arc::new(Locals {
            masks: Vec::new(),
            spots: vec![spot],
            removals: Vec::new(),
        })),
        ..look(exposure)
    }
}

/// The size of every image the real renderer was given, and the number of spots it was asked for.
type Drawn = Arc<Mutex<Vec<((i32, i32), usize)>>>;

fn spot_rig(drawn: &Drawn) -> Rig {
    let drawn = Arc::clone(drawn);
    let renderer: ToneRenderer = Arc::new(
        move |base: &PlatformImage, look: &EditLook, scale: RenderScale, cancel: &CancelToken| {
            let size = base
                .as_pixels()
                .map_or(ORIGINAL, |pixels| (pixels.width(), pixels.height()));
            lock(&drawn).push((size, look.spots().len()));
            render_platform_image(base, look, scale, cancel)
        },
    );
    let decoder = LargeDecoder {
        patterned: true,
        ..LargeDecoder::default()
    };
    let mut f = PresenterFixture::new(Arc::new(decoder), &[A, B]);
    f.presenter.set_develop(Arc::new(NoEdits), renderer);
    let mut rig = Rig {
        f,
        renders: Arc::default(),
    };
    rig.show(0);
    rig
}

fn set_look(rig: &mut Rig, look: EditLook) {
    let path = rig.f.path(A);
    rig.f.presenter.edit_preview(&path, look);
    rig.settle();
}

#[test]
fn a_drag_after_a_heal_copies_the_healed_picture_and_heals_no_more() {
    let drawn = Drawn::default();
    let mut rig = spot_rig(&drawn);
    set_look(&mut rig, spot_look(0));
    let planes = rig.f.presenter.develop_planes();
    assert_eq!(planes.heals(), 1);

    rig.f.presenter.set_edit_dragging(true);
    set_look(&mut rig, spot_look(10));
    set_look(&mut rig, spot_look(20));
    rig.drag_end();
    rig.settle();

    assert_eq!(planes.heals(), 1);
    assert_eq!(*lock(&drawn), [(FULL, 1), (SMALL, 0), (SMALL, 0), (FULL, 1)]);
    rig.show(1);
    assert_eq!(planes.healed_bytes(), 0);
}

/// The pixel bytes of the image on screen.
fn shown_bytes(rig: &Rig) -> Vec<u8> {
    let call = rig.images().pop().expect("an image call");
    let pixels = call.image.as_ref().and_then(PlatformImage::as_pixels).expect("pixels");
    pixels.bytes().expect("bytes").to_vec()
}

/// The reduced copy of the patterned preview, healed first as `look` asks.
fn reduced_preview(look: &EditLook) -> PixelBuffer {
    let preview = preview_pixels(FULL, true);
    let healed = healed_base(&preview, look, &CancelToken::none()).expect("heal");
    shrink(healed.as_deref().unwrap_or(&preview), LIVE_PIXELS)
        .expect("shrink")
        .expect("a reduced copy")
}

#[test]
fn a_look_with_only_spots_is_shown_as_the_kept_healed_picture() {
    let mut rig = spot_rig(&Drawn::default());
    set_look(&mut rig, spot_look(0));

    let planes = rig.f.presenter.develop_planes();
    let base = rig.f.presenter.unedited_image().expect("a photo on screen");
    let base = base.as_pixels().expect("pixels");
    let kept = planes
        .lease()
        .run(|| healed_base(base, &spot_look(0), &CancelToken::none()))
        .expect("heal")
        .expect("a healed picture");
    let call = rig.images().pop().expect("an image call");
    let shown = call.image.as_ref().and_then(PlatformImage::as_pixels).expect("pixels");

    assert_eq!(shown.id(), kept.id());
    assert_eq!(planes.heals(), 1);
    rig.show(1);
    assert_eq!(planes.healed_bytes(), 0);
}

#[test]
fn a_drag_of_a_look_with_only_spots_shows_the_healed_copy() {
    let drawn = Drawn::default();
    let mut rig = spot_rig(&drawn);

    rig.f.presenter.set_edit_dragging(true);
    set_look(&mut rig, spot_look(0));

    let healed = reduced_preview(&spot_look(0));
    let healed = healed.bytes().expect("bytes");
    let untouched = reduced_preview(&EditLook::default());
    assert!(healed != untouched.bytes().expect("bytes"), "the spot changes the copy");
    assert!(shown_bytes(&rig) == healed, "the healed copy is on screen");
    assert_eq!(*lock(&drawn), [(SMALL, 0)]);
}

#[test]
fn other_spots_in_mid_drag_make_the_reduced_copy_again() {
    let drawn = Drawn::default();
    let mut rig = spot_rig(&drawn);
    let planes = rig.f.presenter.develop_planes();
    rig.f.presenter.set_edit_dragging(true);
    set_look(&mut rig, spot_look(0));
    assert_eq!(planes.heals(), 1);

    let moved = spot_look_at(0, Point { x: 50_000, y: 25_000 });
    set_look(&mut rig, moved.clone());

    assert_eq!(planes.heals(), 2);
    let healed = reduced_preview(&moved);
    assert!(shown_bytes(&rig) == healed.bytes().expect("bytes"), "the moved spot");

    // No spot left: the copy is made of the preview as it is.
    set_look(&mut rig, look(10));

    let expected = render_look(&reduced_preview(&look(10)), &look(10))
        .expect("render")
        .expect("an edited picture");
    assert!(shown_bytes(&rig) == expected.bytes().expect("bytes"), "no spot");
    assert_eq!(planes.heals(), 2);
}
