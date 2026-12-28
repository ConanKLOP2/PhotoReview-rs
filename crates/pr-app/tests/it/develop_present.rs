//! Rust-only (Lightroom E3): edited photos are shown with their edit, on the presenter with a fake edit source and a
//! fake renderer.

use crate::support;

use std::any::Any;
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, Weak};
use std::time::Duration;

use pr_app::coordinators::develop::{EditAnswer, EditHandle, EditLook, EditSource, ToneRenderer};
use pr_app::coordinators::presenter::state::{ImagePresenter, PresenterEnv};
use pr_app::coordinators::zoom_detail::same_platform_image;
use pr_core::edit::recipe::EditRecipe;
use pr_core::edit::store::Fingerprint;
use pr_core::file_actions::rename::PathKeyMap;
use pr_core::library::json_store::StoreError;
use pr_core::sync::CancelToken;
use pr_imaging::decode_types::PlatformImage;
use pr_imaging::develop::RenderScale;
use pr_imaging::develop::{CropRecipe, Geometry, ToneRecipe};
use pr_imaging::pixels::PixelBufferError;
use support::present_helpers::{GatedDecoder, start};
use support::presenter_fakes::{FixtureOptions, ImageCall, PresenterFixture, build_thumbnail_cache_with};
use support::preview_fakes::{EmbeddedRawDecoder, Gate, ServiceOptions, SizedDecoder, lock, sized_image};

const A: &str = "a.jpg";
const B: &str = "b.jpg";
const C: &str = "c.jpg";

fn tone() -> ToneRecipe {
    ToneRecipe {
        exposure: 50,
        ..ToneRecipe::default()
    }
}

fn look(tone: ToneRecipe) -> EditLook {
    EditLook {
        tone,
        ..EditLook::default()
    }
}

/// The middle square of the 6000 x 4000 photo.
fn square() -> EditLook {
    EditLook {
        tone: ToneRecipe::default(),
        crop: Some(CropRecipe {
            ratio_width: 1,
            ratio_height: 1,
            ..CropRecipe::default()
        }),
        ..EditLook::default()
    }
}

#[derive(Default)]
struct FakeSource {
    /// By file name; `Unchanged` when not listed.
    answers: Mutex<HashMap<String, EditAnswer>>,
    empty: AtomicBool,
    lookups: Mutex<Vec<String>>,
    resets: AtomicUsize,
    removals: AtomicUsize,
    gates: Mutex<HashMap<String, Arc<Gate>>>,
}

impl FakeSource {
    fn edit(&self, name: &str) {
        lock(&self.answers).insert(name.to_owned(), EditAnswer::Edit(look(tone())));
    }

    fn crop(&self, name: &str) {
        lock(&self.answers).insert(name.to_owned(), EditAnswer::Edit(square()));
    }

    fn gate(&self, name: &str) -> Arc<Gate> {
        let gate = Gate::new();
        lock(&self.gates).insert(name.to_owned(), Arc::clone(&gate));
        gate
    }

    fn lookups(&self, name: &str) -> usize {
        lock(&self.lookups).iter().filter(|seen| *seen == name).count()
    }

    fn total_lookups(&self) -> usize {
        lock(&self.lookups).len()
    }
}

impl EditSource for FakeSource {
    fn lookup(&self, photo: &str) -> EditAnswer {
        let name = std::path::Path::new(photo)
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default();
        lock(&self.lookups).push(name.clone());
        let gate = lock(&self.gates).get(&name).cloned();
        if let Some(gate) = gate {
            assert!(gate.wait(), "the lookup gate of {name} was never opened");
        }
        if self.empty.load(Ordering::SeqCst) {
            return EditAnswer::NoEditsAtAll;
        }
        lock(&self.answers).get(&name).cloned().unwrap_or(EditAnswer::Unchanged)
    }

    fn reset(&self) {
        self.resets.fetch_add(1, Ordering::SeqCst);
    }

    fn remove_unused_locals(&self) {
        self.removals.fetch_add(1, Ordering::SeqCst);
    }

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

/// What the fake renderer puts on screen: which image it was built from, and the tone.
#[derive(Debug)]
struct Edited {
    base: usize,
    tone: ToneRecipe,
    crop: Option<CropRecipe>,
}

#[derive(Default)]
struct Renders {
    count: AtomicUsize,
    fail: AtomicBool,
    gate: Mutex<Option<Arc<Gate>>>,
}

impl Renders {
    fn count(&self) -> usize {
        self.count.load(Ordering::SeqCst)
    }
}

fn address(image: &PlatformImage) -> usize {
    match image {
        PlatformImage::Opaque(any) => Arc::as_ptr(any).cast::<u8>() as usize,
        PlatformImage::Pixels(pixels) => Arc::as_ptr(pixels) as usize,
    }
}

fn renderer(renders: &Arc<Renders>) -> ToneRenderer {
    let renders = Arc::clone(renders);
    Arc::new(
        move |base: &PlatformImage, look: &EditLook, _: RenderScale, _: &CancelToken| {
            renders.count.fetch_add(1, Ordering::SeqCst);
            let gate = lock(&renders.gate).clone();
            if let Some(gate) = gate {
                assert!(gate.wait(), "the render gate was never opened");
            }
            if renders.fail.load(Ordering::SeqCst) {
                return Err(PixelBufferError::Disposed.into());
            }
            let edited = Edited {
                base: address(base),
                tone: look.tone,
                crop: look.crop,
            };
            Ok(Some(PlatformImage::Opaque(Arc::new(edited))))
        },
    )
}

fn edit_of(call: &ImageCall) -> Option<&Edited> {
    match call.image.as_ref()? {
        PlatformImage::Opaque(any) => any.downcast_ref::<Edited>(),
        PlatformImage::Pixels(_) => None,
    }
}

struct Rig {
    f: PresenterFixture,
    source: Arc<FakeSource>,
    renders: Arc<Renders>,
}

impl Rig {
    fn new(names: &[&str]) -> Self {
        Self::over(PresenterFixture::new(SizedDecoder::new(), names))
    }

    fn over(mut f: PresenterFixture) -> Self {
        let source = Arc::new(FakeSource::default());
        let renders = Arc::new(Renders::default());
        f.presenter
            .set_develop(Arc::clone(&source) as Arc<dyn EditSource>, renderer(&renders));
        Self { f, source, renders }
    }

    /// Until the present and every edit job are done.
    fn settle(&mut self) {
        self.f
            .pump_until(|f| f.presenter.is_idle() && !f.presenter.is_developing());
    }

    /// Until the present is done; an edit job may still wait at a gate.
    fn present_only(&mut self, index: i32) {
        start(&mut self.f, index);
        self.f.pump_until(|f| f.presenter.is_idle());
    }

    fn show(&mut self, index: i32) {
        start(&mut self.f, index);
        self.settle();
    }

    /// Renames the file and tells the presenter, without presenting again.
    fn rename(&mut self, from: &str, to: &str) {
        let (from, to) = (self.f.path(from), self.f.path(to));
        std::fs::rename(&from, &to).expect("rename");
        let mut renames = PathKeyMap::new();
        renames.insert(from, to);
        let (kept, _) = self.f.presenter.retarget_path(&renames, &self.f.format.ctx());
        assert!(kept);
    }

    fn images(&self) -> Vec<ImageCall> {
        lock(&self.f.sink_log).images.clone()
    }

    fn last(&self) -> ImageCall {
        self.images().pop().expect("an image call")
    }

    fn any_edited(&self) -> bool {
        self.images().iter().any(|call| edit_of(call).is_some())
    }

    fn cached_preview(&self, name: &str) -> PlatformImage {
        self.f
            .service
            .try_get_cached_preview_path(&self.f.path(name))
            .expect("a cached preview")
            .platform_image()
            .clone()
    }
}

#[test]
fn a_photo_without_an_edit_keeps_the_image_of_the_cache() {
    let mut rig = Rig::new(&[A]);
    rig.show(0);

    assert_eq!(rig.renders.count(), 0);
    let shown = rig.last().image.expect("an image");
    assert!(same_platform_image(&shown, &rig.cached_preview(A)));
}

#[test]
fn an_empty_edit_book_stops_the_lookups_until_the_folder_is_reset() {
    // One photo, so no prefetch: the number of lookups is exact.
    let mut rig = Rig::new(&[A]);
    rig.source.empty.store(true, Ordering::SeqCst);
    rig.show(0);
    rig.show(0);
    assert_eq!(rig.source.total_lookups(), 1);

    rig.f.presenter.reset_file_identity();
    rig.show(0);

    assert_eq!(rig.source.resets.load(Ordering::SeqCst), 1);
    assert_eq!(rig.source.total_lookups(), 2);
}

#[test]
fn the_preview_shows_first_and_the_edit_swaps_in_as_the_same_source() {
    let mut rig = Rig::new(&[A]);
    rig.source.edit(A);
    let gate = rig.source.gate(A);
    rig.present_only(0);
    assert!(!rig.any_edited());
    let preview = rig.last().image.expect("the preview");

    gate.open();
    rig.settle();

    let swap = rig.last();
    let edited = edit_of(&swap).expect("the edited image");
    assert_eq!(edited.base, address(&preview));
    assert_eq!(edited.tone, tone());
    assert!(!swap.is_file_change);
    assert!(swap.is_same_source_swap);
    assert_eq!((swap.original_width, swap.original_height), (6000, 4000));
}

#[test]
fn the_edit_job_asks_to_remove_unused_local_files() {
    let mut rig = Rig::new(&[A]);
    rig.source.edit(A);
    rig.show(0);

    // Behind the answer of the job, so it may come after the presenter is idle.
    let source = Arc::clone(&rig.source);
    rig.f.pump_until(|_| source.removals.load(Ordering::SeqCst) > 0);
}

#[test]
fn the_edit_of_a_photo_the_viewer_left_is_never_shown() {
    let mut rig = Rig::new(&[A, B]);
    rig.source.edit(A);
    let gate = rig.source.gate(A);
    rig.present_only(0);

    rig.show(1);
    gate.open();
    rig.settle();

    assert!(!rig.any_edited());
}

#[test]
fn the_edit_of_the_next_photo_is_prepared_ahead() {
    let mut rig = Rig::new(&[A, B]);
    rig.source.edit(B);
    rig.show(0);
    assert_eq!(rig.renders.count(), 1);
    let before = rig.images().len();

    rig.show(1);

    assert!(rig.f.presenter.last_present_started_from_ram());
    assert!(edit_of(&rig.images()[before]).is_some(), "edited at once");
    assert_eq!(rig.source.lookups(B), 1);
    assert_eq!(rig.renders.count(), 1);
}

#[test]
fn a_video_is_stepped_over_and_its_edit_is_not_looked_up() {
    let mut rig = Rig::new(&[A, "clip.mp4", B]);
    rig.source.edit(B);
    rig.show(0);

    assert_eq!(rig.source.lookups("clip.mp4"), 0);
    assert_eq!(rig.source.lookups(B), 1);
}

#[test]
fn going_back_prepares_the_previous_neighbour() {
    let mut rig = Rig::new(&[A, B, C]);
    rig.source.edit(A);
    rig.show(2);
    rig.show(1);
    assert_eq!(rig.source.lookups(A), 1);
    let before = rig.images().len();

    rig.show(0);

    assert!(edit_of(&rig.images()[before]).is_some(), "edited at once");
}

#[test]
fn a_prefetch_still_running_for_the_shown_photo_is_not_doubled_and_applies() {
    let mut rig = Rig::new(&[A, B]);
    rig.source.edit(B);
    let gate = rig.source.gate(B);
    rig.present_only(0);

    rig.present_only(1);
    assert!(!rig.any_edited());
    gate.open();
    rig.settle();

    assert!(edit_of(&rig.last()).is_some());
    assert_eq!(rig.source.lookups(B), 1);
}

#[test]
fn zoom_never_shows_the_unedited_original_and_held_edits_are_reused() {
    let mut rig = Rig::new(&[A]);
    rig.source.edit(A);
    rig.show(0);
    let preview_edit = edit_of(&rig.last()).expect("edited").base;
    let before = rig.images().len();

    rig.f.presenter.set_viewer_zoom(Some(1.0));
    rig.settle();

    let zoomed = rig.images()[before..].to_vec();
    assert_eq!(zoomed.len(), 1, "nothing until the edited original is ready");
    let original_edit = edit_of(&zoomed[0]).expect("edited original").base;
    assert_ne!(original_edit, preview_edit);
    assert_eq!(rig.renders.count(), 2);

    rig.f.presenter.set_viewer_zoom(None);
    assert_eq!(edit_of(&rig.last()).expect("edited preview").base, preview_edit);
    rig.f.presenter.set_viewer_zoom(Some(1.0));
    assert_eq!(edit_of(&rig.last()).expect("edited original").base, original_edit);
    assert_eq!(rig.renders.count(), 2);
}

#[test]
fn a_failed_render_leaves_the_photo_unedited_at_every_size() {
    let mut rig = Rig::new(&[A]);
    rig.source.edit(A);
    rig.renders.fail.store(true, Ordering::SeqCst);
    rig.show(0);
    assert!(!rig.any_edited());

    rig.f.presenter.set_viewer_zoom(Some(1.0));
    rig.settle();

    let original = rig.last().image.expect("the original");
    assert!(!rig.any_edited());
    assert!(!same_platform_image(&original, &rig.cached_preview(A)), "the original");
    assert_eq!(rig.renders.count(), 2);
}

#[test]
fn a_compare_pair_is_not_edited() {
    let (left, right) = ("photo.jpg", "photo (1).jpg");
    let mut rig = Rig::new(&[left, right]);
    rig.source.edit(left);
    rig.source.edit(right);

    rig.show(0);
    rig.show(0);

    assert!(rig.f.presenter.is_compare_visible());
    assert!(!rig.any_edited());
}

#[test]
fn a_thumbnail_placeholder_is_not_edited() {
    let decoder = GatedDecoder::new(sized_image(600, 400, 6000, 4000, true));
    let thumbnail = sized_image(160, 120, 6000, 4000, false);
    let scratch = pr_test_support::TempRoot::new("develop-thumbs");
    let cache = build_thumbnail_cache_with(
        &scratch.join("thumbs"),
        Arc::new(move |_path: &str, _cancel: &pr_core::sync::CancelToken| Ok(Some(Arc::clone(&thumbnail)))),
    );
    let mut rig = Rig::over(PresenterFixture::with_options(
        Arc::clone(&decoder) as _,
        &[A],
        FixtureOptions {
            thumbnails: Some(cache),
            ..FixtureOptions::default()
        },
    ));
    rig.source.edit(A);

    start(&mut rig.f, 0);
    rig.f
        .pump_until(|f| lock(&f.sink_log).images.iter().any(|call| call.image.is_some()));
    assert_eq!(rig.source.total_lookups(), 0);
    decoder.release();
    rig.settle();

    assert_eq!(rig.renders.count(), 1);
    assert!(edit_of(&rig.last()).is_some());
}

#[test]
fn a_renamed_photo_is_looked_up_again() {
    let mut rig = Rig::new(&[A]);
    rig.show(0);
    let mut renames = PathKeyMap::new();
    renames.insert(rig.f.path(A), rig.f.path(B));

    rig.f.presenter.retarget_path(&renames, &rig.f.format.ctx());
    rig.show(0);

    assert_eq!(rig.source.lookups(A), 2);
}

#[test]
fn a_file_that_changed_is_looked_up_again() {
    let mut rig = Rig::new(&[A]);
    rig.show(0);
    rig.show(0);
    assert_eq!(rig.source.lookups(A), 1, "the answer is remembered");

    std::fs::write(rig.f.path(A), [0xFF, 0xD8, 0xFF, 0xD9, 0x00]).expect("rewrite");
    rig.show(0);

    assert_eq!(rig.source.lookups(A), 2);
}

#[test]
fn an_edited_image_never_enters_the_preview_cache() {
    let mut rig = Rig::new(&[A]);
    rig.source.edit(A);
    rig.show(0);
    let edited = edit_of(&rig.last()).expect("edited").base;

    assert_eq!(address(&rig.cached_preview(A)), edited);
}

#[test]
fn a_renamed_edited_photo_never_shows_unedited_when_zoomed() {
    let mut rig = Rig::new(&[A]);
    rig.source.edit(A);
    rig.show(0);
    let before = rig.images().len();

    rig.rename(A, B);
    rig.f.presenter.set_viewer_zoom(Some(1.0));
    rig.settle();

    let after = rig.images()[before..].to_vec();
    assert_eq!(after.len(), 1);
    assert!(edit_of(&after[0]).is_some());
    assert_eq!(rig.source.total_lookups(), 1, "the tone moved with the name");
}

#[test]
fn a_rename_while_the_edited_original_renders_still_shows_it() {
    let mut rig = Rig::new(&[A]);
    rig.source.edit(A);
    rig.show(0);
    let preview_edit = edit_of(&rig.last()).expect("edited").base;
    let before = rig.images().len();
    let gate = Gate::new();
    *lock(&rig.renders.gate) = Some(Arc::clone(&gate));
    rig.f.presenter.set_viewer_zoom(Some(1.0));
    rig.f.pump_until(|f| f.presenter.is_idle());
    assert_eq!(rig.images().len(), before, "the edited preview is held");

    rig.rename(A, B);
    gate.open();
    rig.settle();

    let after = rig.images()[before..].to_vec();
    assert_eq!(after.len(), 1);
    assert_ne!(edit_of(&after[0]).expect("edited original").base, preview_edit);
}

#[test]
fn an_edit_that_could_not_be_read_is_asked_for_again() {
    let mut rig = Rig::new(&[A]);
    lock(&rig.source.answers).insert(A.to_owned(), EditAnswer::Unreadable);
    rig.show(0);
    assert!(!rig.any_edited());

    rig.source.edit(A);
    rig.show(0);

    assert!(edit_of(&rig.last()).is_some());
    assert_eq!(rig.source.lookups(A), 2);
}

// ---- edit mode (E4) ----

fn exposure(value: i32) -> ToneRecipe {
    ToneRecipe {
        exposure: value,
        ..ToneRecipe::default()
    }
}

impl Rig {
    /// Sets the tone like a key of edit mode does, on the photo `name`.
    fn adjust(&mut self, name: &str, tone: ToneRecipe) {
        let path = self.f.path(name);
        self.f.presenter.edit_preview(&path, look(tone));
    }

    fn shown_tone(&self) -> Option<ToneRecipe> {
        edit_of(&self.last()).map(|edited| edited.tone)
    }

    fn hold_renders(&self) -> Arc<Gate> {
        let gate = Gate::new();
        *lock(&self.renders.gate) = Some(Arc::clone(&gate));
        gate
    }
}

#[test]
fn the_first_edit_in_a_folder_without_edits_is_shown() {
    let mut rig = Rig::new(&[A]);
    rig.source.empty.store(true, Ordering::SeqCst);
    rig.show(0);

    rig.adjust(A, exposure(10));
    rig.settle();

    assert_eq!(rig.shown_tone(), Some(exposure(10)));
    assert!(rig.last().is_same_source_swap);
}

#[test]
fn one_live_render_runs_and_the_latest_tone_wins() {
    let mut rig = Rig::new(&[A]);
    rig.show(0);
    let gate = rig.hold_renders();

    rig.adjust(A, exposure(10));
    rig.adjust(A, exposure(20));
    rig.adjust(A, exposure(30));
    gate.open();
    rig.settle();

    assert_eq!(rig.shown_tone(), Some(exposure(30)));
    assert_eq!(rig.renders.count(), 2, "the first tone and the latest one");
}

#[test]
fn a_reset_shows_the_unedited_image_and_a_late_render_is_ignored() {
    let mut rig = Rig::new(&[A]);
    rig.show(0);
    let gate = rig.hold_renders();
    rig.adjust(A, exposure(10));

    rig.adjust(A, ToneRecipe::default());
    gate.open();
    rig.settle();

    let shown = rig.last().image.expect("an image");
    assert!(same_platform_image(&shown, &rig.cached_preview(A)));
}

#[test]
fn adjusting_while_zoomed_renders_the_preview_and_settling_renders_the_full_image() {
    let mut rig = Rig::new(&[A]);
    rig.show(0);
    rig.f.presenter.set_viewer_zoom(Some(1.0));
    rig.settle();

    rig.adjust(A, exposure(10));
    rig.settle();
    let preview = edit_of(&rig.last()).expect("edited preview").base;
    assert_eq!(preview, address(&rig.cached_preview(A)));

    rig.f.presenter.edit_settled();
    rig.settle();

    let full = edit_of(&rig.last()).expect("edited original").base;
    assert_ne!(full, preview);
    assert_eq!(rig.renders.count(), 2);
}

#[test]
fn the_live_result_of_a_photo_that_was_left_is_never_shown() {
    let mut rig = Rig::new(&[A, B]);
    rig.show(0);
    let gate = rig.hold_renders();
    rig.adjust(A, exposure(10));

    rig.present_only(1);
    gate.open();
    rig.settle();

    assert!(!rig.any_edited());
}

#[test]
fn a_saved_tone_outlives_no_folder_but_an_unsaved_one_does() {
    let mut rig = Rig::new(&[A]);
    rig.show(0);
    rig.adjust(A, exposure(10));
    rig.settle();

    rig.f.presenter.reset_file_identity();
    rig.show(0);
    assert_eq!(rig.shown_tone(), Some(exposure(10)), "not saved: still shown");

    let path = rig.f.path(A);
    rig.f.presenter.edit_saved(&path, true);
    rig.f.presenter.reset_file_identity();
    rig.show(0);
    assert_eq!(rig.shown_tone(), None, "saved: the source answers again");
}

#[test]
fn a_failed_save_gives_the_stored_edit_back() {
    let mut rig = Rig::new(&[A]);
    rig.source.edit(A);
    rig.show(0);
    rig.adjust(A, exposure(10));
    rig.settle();

    let path = rig.f.path(A);
    rig.f.presenter.edit_saved(&path, false);
    rig.show(0);

    assert_eq!(rig.shown_tone(), Some(tone()));
}

// ---- a saved recipe, the stored one, and leaving the photo ----

impl Rig {
    fn with_env(&mut self, run: impl FnOnce(&mut ImagePresenter, &mut PresenterEnv<'_>)) {
        let mut env = PresenterEnv {
            catalog: &mut self.f.catalog,
            settings: &self.f.settings,
            session: self.f.session.as_mut(),
            format: self.f.format.ctx(),
        };
        run(&mut self.f.presenter, &mut env);
    }

    fn open_survey(&mut self, names: &[&str]) {
        let paths: Vec<String> = names.iter().map(|name| self.f.path(name)).collect();
        let selected = paths[0].clone();
        self.with_env(|presenter, env| {
            presenter.open_survey(env, paths, &selected);
        });
    }

    /// The edit mode read `tone` as the stored one of `name`.
    fn read_stored(&mut self, name: &str, tone: ToneRecipe) {
        let path = self.f.path(name);
        self.f.presenter.edit_opened(&path, look(tone));
    }

    fn save_of(&mut self, name: &str) {
        let path = self.f.path(name);
        self.f.presenter.edit_saved(&path, true);
    }

    /// The edited full-resolution image on screen, watched; nothing of the test keeps it alive.
    fn watch_full_edit(&mut self) -> Weak<dyn Any + Send + Sync> {
        self.show(0);
        self.f.presenter.set_viewer_zoom(Some(1.0));
        self.settle();
        assert_eq!(self.renders.count(), 2, "the preview and the original");
        let Some(PlatformImage::Opaque(edited)) = self.last().image else {
            panic!("the edited original");
        };
        let watched = Arc::downgrade(&edited);
        drop(edited);
        lock(&self.f.sink_log).images.clear();
        watched
    }
}

// ---- crop (E7) ----

fn size(call: &ImageCall) -> (i32, i32) {
    (call.original_width, call.original_height)
}

impl Rig {
    fn info_size(&self) -> (i32, i32) {
        let info = self.f.presenter.shown_photo_info().expect("photo info");
        (info.width, info.height)
    }

    fn adjust_look(&mut self, name: &str, look: EditLook) {
        let path = self.f.path(name);
        self.f.presenter.edit_preview(&path, look);
    }
}

#[test]
fn a_saved_edit_reaches_a_copy_already_viewed() {
    let mut rig = Rig::new(&[A, B]);
    rig.show(0);
    rig.show(1);
    rig.adjust(B, tone());
    rig.settle();

    // The source now finds the recipe for the copy too.
    rig.source.edit(A);
    rig.save_of(B);
    rig.settle();
    rig.show(0);

    assert_eq!(rig.shown_tone(), Some(tone()));
    assert_eq!(rig.source.lookups(A), 2);
}

#[test]
fn a_save_that_ends_with_the_copy_on_screen_shows_the_edit() {
    let mut rig = Rig::new(&[A]);
    rig.show(0);
    rig.source.edit(A);

    rig.save_of(B);
    rig.settle();

    assert_eq!(rig.shown_tone(), Some(tone()));
    assert!(rig.last().is_same_source_swap);
}

#[test]
fn a_save_that_leaves_the_shown_copy_unedited_drops_the_old_edit() {
    let mut rig = Rig::new(&[A]);
    rig.source.edit(A);
    rig.show(0);
    lock(&rig.source.answers).remove(A);

    rig.save_of(B);
    rig.settle();

    let shown = rig.last().image.expect("an image");
    assert!(same_platform_image(&shown, &rig.cached_preview(A)));
}

#[test]
fn a_save_keeps_the_prepared_edit_of_the_next_photo() {
    let mut rig = Rig::new(&[A, B]);
    rig.source.edit(B);
    rig.show(0);

    rig.save_of(A);
    rig.settle();
    let before = rig.images().len();
    rig.show(1);

    assert!(edit_of(&rig.images()[before]).is_some(), "edited at once");
    assert_eq!(rig.source.lookups(B), 2, "asked again");
    assert_eq!(rig.renders.count(), 1, "the same tone is not rendered again");
}

#[test]
fn a_save_starts_the_running_prefetch_again() {
    let mut rig = Rig::new(&[A, B]);
    rig.source.edit(B);
    let gate = rig.source.gate(B);
    rig.present_only(0);

    rig.save_of(A);
    gate.open();
    rig.settle();
    let before = rig.images().len();
    rig.show(1);

    assert!(edit_of(&rig.images()[before]).is_some(), "edited at once");
}

#[test]
fn a_prepared_edit_that_the_save_removed_ends_unedited() {
    let mut rig = Rig::new(&[A, B]);
    rig.source.edit(B);
    rig.show(0);
    lock(&rig.source.answers).remove(B);

    rig.save_of(A);
    rig.show(1);

    let shown = rig.last().image.expect("an image");
    assert!(same_platform_image(&shown, &rig.cached_preview(B)));
}

#[test]
fn zooming_while_a_save_is_looked_up_never_shows_the_unedited_original() {
    let mut rig = Rig::new(&[A]);
    rig.source.edit(A);
    rig.show(0);
    let preview_edit = edit_of(&rig.last()).expect("edited").base;
    let gate = rig.source.gate(A);
    let before = rig.images().len();

    rig.save_of(B);
    rig.f.presenter.set_viewer_zoom(Some(1.0));
    rig.f.pump_until(|f| f.presenter.is_idle());
    assert!(rig.images()[before..].iter().all(|call| edit_of(call).is_some()));
    gate.open();
    rig.settle();

    assert!(rig.images()[before..].iter().all(|call| edit_of(call).is_some()));
    assert_ne!(edit_of(&rig.last()).expect("edited original").base, preview_edit);
}

#[test]
fn a_stored_tone_is_shown_and_forgotten_with_the_folder() {
    let mut rig = Rig::new(&[A]);
    rig.show(0);

    rig.read_stored(A, exposure(10));
    rig.settle();
    assert_eq!(rig.shown_tone(), Some(exposure(10)));

    rig.f.presenter.reset_file_identity();
    rig.show(0);
    assert_eq!(rig.shown_tone(), None);
}

#[test]
fn an_unsaved_tone_wins_over_the_stored_one() {
    let mut rig = Rig::new(&[A]);
    rig.show(0);
    rig.adjust(A, exposure(10));
    rig.settle();

    rig.read_stored(A, exposure(20));
    rig.settle();

    assert_eq!(rig.shown_tone(), Some(exposure(10)));
}

#[test]
fn the_survey_releases_the_full_resolution_edit() {
    let mut rig = Rig::new(&[A, B]);
    rig.source.edit(A);
    let watched = rig.watch_full_edit();

    rig.open_survey(&[A, B]);
    rig.settle();

    assert!(watched.upgrade().is_none());
}

#[test]
fn clearing_the_view_releases_the_full_resolution_edit() {
    let mut rig = Rig::new(&[A]);
    rig.source.edit(A);
    let watched = rig.watch_full_edit();

    rig.with_env(|presenter, env| {
        presenter.clear_presentation(env);
    });
    lock(&rig.f.sink_log).images.clear();
    rig.settle();

    assert!(watched.upgrade().is_none());
}

#[test]
fn opening_the_survey_drops_the_edit_jobs() {
    let mut rig = Rig::new(&[A, B]);
    rig.source.edit(A);
    rig.source.edit(B);
    let gate = rig.hold_renders();
    rig.present_only(0);
    assert!(rig.f.presenter.is_developing());

    rig.open_survey(&[A, B]);

    // The renders are still held: only dropped jobs let this end. One that had just finished may have left a report.
    rig.f.pump_until(|f| !f.presenter.is_developing());
    gate.open();
    rig.settle();
    assert!(!rig.any_edited());
}

#[test]
fn a_saved_crop_reaches_a_copy_already_viewed() {
    let mut rig = Rig::new(&[A, B]);
    rig.show(0);
    rig.show(1);
    rig.adjust_look(B, square());
    rig.settle();

    // The source now finds the recipe for the copy too.
    rig.source.crop(A);
    rig.save_of(B);
    rig.settle();
    rig.show(0);

    assert_eq!(edit_of(&rig.last()).expect("cropped").crop, square().crop);
    assert_eq!(size(&rig.last()), (4000, 4000));
    assert_eq!(rig.info_size(), (4000, 4000));
    assert_eq!(rig.source.lookups(A), 2);
}

#[test]
fn a_save_that_changes_only_the_crop_of_a_copy_replaces_its_edit() {
    let mut rig = Rig::new(&[A]);
    rig.source.edit(A);
    rig.show(0);
    let cropped = EditLook {
        crop: square().crop,
        ..look(tone())
    };
    lock(&rig.source.answers).insert(A.to_owned(), EditAnswer::Edit(cropped));

    rig.save_of(B);
    rig.settle();

    let shown = rig.last();
    assert_eq!(edit_of(&shown).expect("edited").crop, square().crop);
    assert_eq!(size(&shown), (4000, 4000));
    assert_eq!(rig.info_size(), (4000, 4000));
}

// Rust-only (D14): a turned photo is its turned size for the viewer, the info line and 100 % zoom.
#[test]
fn a_turned_photo_has_swapped_sides_also_at_full_size() {
    let mut rig = Rig::new(&[A]);
    rig.show(0);
    let turned = EditLook {
        geometry: Geometry {
            turns: 1,
            straighten: 0,
            ..Geometry::default()
        },
        ..EditLook::default()
    };

    rig.adjust_look(A, turned);
    rig.settle();
    assert_eq!(size(&rig.last()), (4000, 6000));
    assert_eq!(rig.info_size(), (4000, 6000));

    rig.f.presenter.set_viewer_zoom(Some(1.0));
    rig.settle();
    assert_eq!(size(&rig.last()), (4000, 6000));
    assert_eq!(rig.info_size(), (4000, 6000));
}

// Rust-only (D14): the swap says how far the picture turned from the one on screen, so that the view can follow it.
#[test]
fn a_swap_reports_the_quarter_turns_from_the_picture_on_screen() {
    let mut rig = Rig::new(&[A]);
    rig.show(0);
    let turned = |turns, exposure_value| EditLook {
        tone: exposure(exposure_value),
        geometry: Geometry {
            turns,
            straighten: 0,
            ..Geometry::default()
        },
        ..EditLook::default()
    };

    for (turns, exposure_value, step) in [(1, 0, 1), (1, 10, 0), (3, 10, 2), (0, 10, 1), (3, 10, 3)] {
        let before = rig.images().len();
        rig.adjust_look(A, turned(turns, exposure_value));
        rig.settle();
        let swaps = rig.images()[before..].to_vec();
        assert!(!swaps.is_empty() && swaps.iter().all(|call| call.is_same_source_swap));
        // Only the first picture with the new look turns; the original that follows it does not.
        let steps: Vec<i32> = swaps
            .iter()
            .map(|call| call.quarter_turns)
            .filter(|&n| n != 0)
            .collect();
        let expected: Vec<i32> = Some(step).filter(|&n| n != 0).into_iter().collect();
        assert_eq!(steps, expected, "to {turns} turns");
    }

    // The original of the same look swaps in unturned.
    let before = rig.images().len();
    rig.f.presenter.set_viewer_zoom(Some(1.0));
    rig.settle();
    assert!(rig.images()[before..].iter().all(|call| call.quarter_turns == 0));
}

#[test]
fn a_crop_swaps_in_with_the_cropped_size() {
    let mut rig = Rig::new(&[A]);
    rig.source.crop(A);
    let gate = rig.source.gate(A);
    rig.present_only(0);
    assert_eq!(size(&rig.last()), (6000, 4000));
    assert_eq!(rig.info_size(), (6000, 4000));

    gate.open();
    rig.settle();

    assert_eq!(edit_of(&rig.last()).expect("cropped").crop, square().crop);
    assert_eq!(size(&rig.last()), (4000, 4000));
    assert_eq!(rig.info_size(), (4000, 4000));
}

#[test]
fn a_crop_prepared_ahead_is_there_from_the_first_frame_and_stays_with_its_photo() {
    let mut rig = Rig::new(&[A, B]);
    rig.source.crop(B);
    rig.show(0);
    let before = rig.images().len();

    rig.show(1);
    assert_eq!(size(&rig.images()[before]), (4000, 4000));
    assert_eq!(rig.info_size(), (4000, 4000));

    // The previous photo is in RAM: its information must not be cut by the crop of the one just left.
    rig.show(0);
    assert_eq!(size(&rig.last()), (6000, 4000));
    assert_eq!(rig.info_size(), (6000, 4000));
}

#[test]
fn zoom_after_a_crop_keeps_the_cropped_size_at_every_step() {
    let mut rig = Rig::new(&[A]);
    rig.source.crop(A);
    rig.show(0);
    let before = rig.images().len();

    rig.f.presenter.set_viewer_zoom(Some(1.0));
    rig.settle();
    rig.f.presenter.set_viewer_zoom(None);

    // The cropped original is on screen since Fit: zooming and going back swaps nothing.
    assert_eq!(rig.images().len(), before);
    assert_eq!(size(&rig.last()), (4000, 4000));
    assert_eq!(rig.info_size(), (4000, 4000));
}

#[test]
fn a_cropped_photo_at_fit_is_shown_from_the_original() {
    let mut rig = Rig::new(&[A]);
    rig.source.crop(A);

    rig.show(0);

    let shown = edit_of(&rig.last()).expect("cropped").base;
    assert_ne!(shown, address(&rig.cached_preview(A)));
    assert_eq!(size(&rig.last()), (4000, 4000));
    assert_eq!(rig.renders.count(), 2, "the preview, then the original");
}

#[test]
fn a_cached_look_is_not_replaced_by_the_render_it_overtook() {
    let mut rig = Rig::new(&[A]);
    rig.show(0);
    rig.adjust(A, exposure(10));
    rig.settle();
    let gate = rig.hold_renders();
    rig.adjust(A, exposure(20));

    rig.adjust(A, exposure(10));
    assert_eq!(rig.shown_tone(), Some(exposure(10)));
    let before = rig.images().len();
    gate.open();
    rig.settle();

    assert_eq!(rig.images().len(), before);
}

#[test]
fn a_failed_render_keeps_the_uncropped_size() {
    let mut rig = Rig::new(&[A]);
    rig.source.crop(A);
    rig.renders.fail.store(true, Ordering::SeqCst);

    rig.show(0);

    assert!(!rig.any_edited());
    assert_eq!(size(&rig.last()), (6000, 4000));
    assert_eq!(rig.info_size(), (6000, 4000));
}

#[test]
fn adjusting_the_crop_resizes_the_photo_and_a_reset_gives_the_size_back() {
    let mut rig = Rig::new(&[A]);
    rig.show(0);

    rig.adjust_look(A, square());
    rig.settle();
    assert_eq!(size(&rig.last()), (4000, 4000));
    assert!(rig.last().is_same_source_swap);
    let shown = edit_of(&rig.last()).expect("cropped").base;
    assert_ne!(shown, address(&rig.cached_preview(A)), "the original, also at Fit");

    rig.adjust_look(A, EditLook::default());
    assert_eq!(size(&rig.last()), (6000, 4000));
    assert_eq!(rig.info_size(), (6000, 4000));
}

// ---- a look only read is not a look set here ----

#[test]
fn a_look_only_read_is_looked_up_again_after_a_save() {
    let mut rig = Rig::new(&[A]);
    rig.source.edit(A);
    rig.show(0);
    rig.read_stored(A, tone());
    rig.settle();

    // A copy of the picture was saved with another tone.
    lock(&rig.source.answers).insert(A.to_owned(), EditAnswer::Edit(look(exposure(10))));
    rig.save_of(B);
    rig.settle();

    assert_eq!(rig.shown_tone(), Some(exposure(10)));
}

#[test]
fn a_read_look_of_a_photo_left_is_looked_up_again() {
    let mut rig = Rig::new(&[A, B]);
    rig.source.edit(A);
    rig.show(0);
    rig.read_stored(A, tone());
    rig.show(1);
    let lookups = rig.source.lookups(A);

    lock(&rig.source.answers).insert(A.to_owned(), EditAnswer::Edit(look(exposure(10))));
    rig.save_of(B);
    rig.settle();
    rig.show(0);

    assert_eq!(rig.shown_tone(), Some(exposure(10)));
    assert!(rig.source.lookups(A) > lookups);
}

#[test]
fn a_look_set_in_this_window_wins_over_a_later_lookup() {
    let mut rig = Rig::new(&[A]);
    rig.show(0);
    rig.adjust(A, exposure(10));
    rig.settle();
    rig.save_of(A);
    rig.read_stored(A, exposure(10));

    lock(&rig.source.answers).insert(A.to_owned(), EditAnswer::Edit(look(exposure(20))));
    rig.save_of(B);
    rig.settle();

    assert_eq!(rig.shown_tone(), Some(exposure(10)));
}

#[test]
fn a_neutral_read_is_looked_up_again_after_a_save() {
    let mut rig = Rig::new(&[A]);
    rig.show(0);
    rig.read_stored(A, ToneRecipe::default());
    rig.settle();

    rig.source.edit(A);
    rig.save_of(B);
    rig.settle();

    assert_eq!(rig.shown_tone(), Some(tone()));
}

#[test]
fn a_cropped_raw_at_fit_is_shown_from_the_whole_embedded_jpeg() {
    let raw = "a.cr2";
    let decoder = Arc::new(EmbeddedRawDecoder { downscaled: true });
    let mut rig = Rig::over(PresenterFixture::new(decoder, &[raw]));
    rig.source.crop(raw);

    rig.show(0);

    let shown = edit_of(&rig.last()).expect("cropped").base;
    assert_ne!(shown, address(&rig.cached_preview(raw)));
    assert_eq!(size(&rig.last()), (4000, 4000), "the sensor size, cropped");
    assert_eq!(rig.renders.count(), 2, "the preview, then the embedded JPEG");
}

#[test]
fn adjusting_an_edited_raw_in_develop_renders_its_full_decode() {
    let raw = "a.cr2";
    let options = FixtureOptions {
        service: ServiceOptions {
            original_loading_mode: false,
            raw_full_decoder: Some(SizedDecoder::new()),
            raw_full_decode_enabled: true,
        },
        indicator_delay: Some(Arc::new(|_: Duration, _: &CancelToken| true)),
        ..FixtureOptions::default()
    };
    let decoder = Arc::new(EmbeddedRawDecoder { downscaled: true });
    let mut rig = Rig::over(PresenterFixture::with_options(decoder, &[raw], options));
    rig.source.edit(raw);
    rig.show(0);
    let preview = address(&rig.cached_preview(raw));
    rig.f.presenter.set_develop_open(true);
    rig.settle();
    let full = edit_of(&rig.last()).expect("the edited full decode").base;
    assert_ne!(full, preview);

    rig.f.presenter.set_edit_dragging(true);
    rig.adjust(raw, exposure(10));
    rig.settle();
    let dragged = rig.last();
    rig.f.presenter.set_edit_dragging(false);
    rig.adjust(raw, exposure(20));
    rig.settle();

    for (call, tone) in [(dragged, exposure(10)), (rig.last(), exposure(20))] {
        let edited = edit_of(&call).expect("an edited image");
        assert_eq!((edited.base, edited.tone), (full, tone));
        assert_eq!(size(&call), (6000, 4000));
    }
}

// ---- the display look (W10) ----

#[test]
fn a_display_look_replaces_the_screen_until_it_is_taken_away() {
    let mut rig = Rig::new(&[A]);
    rig.source.edit(A);
    rig.show(0);

    rig.f.presenter.set_display_look(Some(look(exposure(10))));
    rig.settle();
    assert_eq!(rig.shown_tone(), Some(exposure(10)));

    rig.f.presenter.set_display_look(None);
    rig.settle();
    assert_eq!(rig.shown_tone(), Some(tone()));
}

#[test]
fn display_looks_set_while_one_renders_wait_for_it_and_only_the_latest_follows() {
    // As a held key with the crop frame open: no drag.
    let mut rig = Rig::new(&[A]);
    rig.show(0);
    let gate = rig.hold_renders();
    let before = rig.images().len();

    for value in [10, 20, 30] {
        rig.f.presenter.set_display_look(Some(look(exposure(value))));
    }
    gate.open();
    rig.settle();

    let shown: Vec<_> = rig.images()[before..]
        .iter()
        .filter_map(|call| edit_of(call).map(|edited| edited.tone))
        .collect();
    assert_eq!(shown, [exposure(10), exposure(30)]);
    assert_eq!(rig.renders.count(), 2);
}

#[test]
fn a_lookup_that_ends_behind_a_display_look_is_not_shown() {
    let mut rig = Rig::new(&[A]);
    rig.source.edit(A);
    let gate = rig.source.gate(A);
    rig.present_only(0);

    rig.f.presenter.set_display_look(Some(EditLook::default()));
    gate.open();
    rig.settle();
    assert!(!rig.any_edited());

    rig.f.presenter.set_display_look(None);
    rig.settle();
    assert_eq!(rig.shown_tone(), Some(tone()));
}

#[test]
fn zoom_behind_a_neutral_display_look_stays_unedited() {
    let mut rig = Rig::new(&[A]);
    rig.source.edit(A);
    rig.show(0);
    rig.f.presenter.set_display_look(Some(EditLook::default()));

    rig.f.presenter.set_viewer_zoom(Some(1.0));
    rig.settle();
    assert_eq!(rig.shown_tone(), None);

    rig.f.presenter.set_display_look(None);
    rig.settle();
    assert_eq!(rig.shown_tone(), Some(tone()));
}
