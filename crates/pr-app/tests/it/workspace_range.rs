//! The masks by brightness and by colour of the workspace Develop: the panel, the map of the photo's colours, the red
//! picture and the picking of colours on the photo. Rust-only, no C# counterpart. A fake decoder gives a preview of
//! three grey or three coloured bands at a third of the photo's size; fake edit source, renderer and settings store.

use std::sync::Arc;
use std::time::Duration;

use pr_app::coordinators::develop::{EditAnswer, EditHandle, EditLook, EditSource, ToneRenderer};
use pr_app::input::primitives::{PointD, RectD};
use pr_app::input::review_command::ReviewCommand;
use pr_app::localization::range_texts::{self, RangeText};
use pr_app::localization::workspace_texts::{self, WorkspaceText};
use pr_app::viewmodels::main::{MaskKind, MaskValue, RangeChoice, RangeValue, SpotFinder, WorkspaceStore};
use pr_app::workspace::builder::PanelBuilder;
use pr_app::workspace::interact::Outcome;
use pr_app::workspace::panels::{self, PanelKind, PanelSnapshot, ShellSnapshot};
use pr_app::workspace::scene::{ItemKind, SceneItem};
use pr_core::edit::local::{Locals, Mask, MaskTone, Point, Range, RangeKind, Shape, Spot, SpotMode};
use pr_core::edit::recipe::{CropRecipe, EditRecipe, Geometry};
use pr_core::edit::store::Fingerprint;
use pr_core::library::json_store::StoreError;
use pr_core::model::enums::DecoderBackend;
use pr_core::settings::workspace_settings::{LayoutChoice, WorkspaceSettings};
use pr_core::sync::CancelToken;
use pr_imaging::decode_types::{
    DecodeRequest, DecodedImage, DecodedImageOptions, DecodedImageView, ImageInfo, PlatformImage,
};
use pr_imaging::decoder_traits::{DecodeError, ImageDecoder};
use pr_imaging::develop::RenderScale;
use pr_imaging::develop::mask::MaskWeight;
use pr_imaging::develop::range::range_weight;
use pr_imaging::develop::render::{LookError, healed_base, render_look};
use pr_imaging::pixels::{PixelBuffer, PixelLayout};

use crate::support::main_env::{EnvOptions, MainEnv};
use crate::workspace_masks::{
    add, editing as editing_without_pixels, overlay_frame, overlay_items, overlay_snapshot, settle, states, target,
};

const NAMES: [&str; 2] = ["a.jpg", "b.jpg"];
const RANGE_THREAD: &str = "PhotoReviewRs.RangeMap";
const UPRIGHT: (i32, i32) = (6000, 4000);
const PREVIEW: (i32, i32) = (2000, 1334);
/// The greys of the three upright bands of the preview, left to right.
const GREYS: [u8; 3] = [51, 115, 204];
/// The colours, red first, of the three upright bands of the coloured preview.
const RED: [u8; 3] = [200, 40, 40];
const GREEN: [u8; 3] = [40, 160, 60];
const BLUE: [u8; 3] = [30, 60, 190];
/// The fraction of the unturned photo in the middle of each band.
const BAND_MIDDLES: [f64; 3] = [1.0 / 6.0, 0.5, 5.0 / 6.0];
/// A narrow panel, high enough for everything.
const PANEL: RectD = RectD {
    x: 0.0,
    y: 0.0,
    width: 280.0,
    height: 2000.0,
};

/// A 6000 x 4000 photo whose preview has three vertical bands of these colours, red first.
#[derive(Debug)]
struct Bands([[u8; 3]; 3]);

impl ImageDecoder for Bands {
    fn decode(&self, _request: &DecodeRequest) -> Result<Arc<dyn DecodedImageView>, DecodeError> {
        let mut pixels = PixelBuffer::allocate(PREVIEW.0, PREVIEW.1, PixelLayout::Bgr32).expect("allocate");
        for (at, pixel) in pixels.bytes_mut().expect("bytes").chunks_exact_mut(4).enumerate() {
            let [red, green, blue] = self.0[(at % 2000) * 3 / 2000];
            pixel.copy_from_slice(&[blue, green, red, 255]);
        }
        let bytes = pixels.byte_count();
        let image = DecodedImage::new(
            PlatformImage::Pixels(Arc::new(pixels)),
            PREVIEW.0,
            PREVIEW.1,
            bytes,
            DecodedImageOptions {
                downscaled: true,
                orientation: 1,
                actual_backend: DecoderBackend::Wpf,
                original_width: UPRIGHT.0,
                original_height: UPRIGHT.1,
                exif: None,
                is_degraded_fallback: false,
            },
        )
        .unwrap_or_else(|error| panic!("test image: {error}"));
        Ok(Arc::new(image))
    }

    fn read_info(&self, _path: &str) -> Result<ImageInfo, DecodeError> {
        Ok(ImageInfo::new(UPRIGHT.0, UPRIGHT.1))
    }
}

/// Every photo has the same stored recipe.
struct Stored(EditRecipe);

impl EditSource for Stored {
    fn lookup(&self, _photo: &str) -> EditAnswer {
        EditAnswer::Unchanged
    }

    fn reset(&self) {}

    fn open(&self, _photo: &str) -> Result<EditHandle, String> {
        Ok(EditHandle {
            recipe: self.0.clone(),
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

struct NoWorkspaceFile;

impl WorkspaceStore for NoWorkspaceFile {
    fn save(&self, _value: &WorkspaceSettings) -> std::io::Result<()> {
        Ok(())
    }
}

fn editing_with(recipe: EditRecipe) -> MainEnv {
    editing_on(Bands(GREYS.map(|grey| [grey; 3])), recipe)
}

fn editing_in_colour() -> MainEnv {
    editing_on(Bands([RED, GREEN, BLUE]), EditRecipe::default())
}

fn editing_on(photo: Bands, recipe: EditRecipe) -> MainEnv {
    let mut env = MainEnv::with_options(EnvOptions {
        decoder: Arc::new(photo),
        ..EnvOptions::default()
    });
    let renderer: ToneRenderer = Arc::new(|_: &PlatformImage, look: &EditLook, _: RenderScale, _: &CancelToken| {
        Ok::<_, LookError>(Some(PlatformImage::Opaque(Arc::new(look.tone))))
    });
    env.vm
        .set_develop(Arc::new(Stored(recipe)) as Arc<dyn EditSource>, renderer);
    env.vm
        .set_edit_delay(Arc::new(|_: Duration, cancel: &CancelToken| !cancel.is_canceled()));
    env.vm.set_workspace_store(
        Arc::new(NoWorkspaceFile),
        WorkspaceSettings {
            layout: LayoutChoice::Workspace,
            ..WorkspaceSettings::default()
        },
    );
    let (folder, _) = env.images("album", &NAMES);
    env.open(&folder);
    env.vm.toggle_edit_mode();
    settle(&mut env);
    assert!(env.vm.edit_recipe().is_some());
    env
}

fn editing() -> MainEnv {
    editing_with(EditRecipe::default())
}

fn limit(env: &mut MainEnv, index: usize, luminance: bool) {
    let (photo, epoch) = target(env);
    let choice = if luminance {
        RangeChoice::Luminance
    } else {
        RangeChoice::None
    };
    env.vm.limit_mask(&photo, epoch, index, choice);
    settle(env);
}

fn set(env: &mut MainEnv, index: usize, value: MaskValue, to: i32) {
    let (photo, epoch) = target(env);
    env.vm.set_mask_value(&photo, epoch, index, value, to, false);
    settle(env);
}

fn select(env: &mut MainEnv, index: usize) {
    let (photo, epoch) = target(env);
    env.vm.select_mask(&photo, epoch, index);
}

/// Runs everything but the job that reads the map.
fn settle_without_map(env: &mut MainEnv) {
    env.settle_holding("the edit renders", &[RANGE_THREAD], |_| false);
}

fn said(env: &MainEnv, text: RangeText) -> bool {
    env.vm.status_text() == range_texts::text_for("en", text)
}

fn luma(env: &MainEnv, index: usize) -> (i32, i32, i32, i32) {
    match env.vm.masks()[index].range {
        Some(Range {
            kind:
                RangeKind::Luma {
                    from,
                    to,
                    soft_from,
                    soft_to,
                },
            ..
        }) => (from, to, soft_from, soft_to),
        ref other => panic!("no luminance range: {other:?}"),
    }
}

/// The alpha of the red picture against the shape weight times the range weight of the band under the pixel.
fn assert_picture_matches(env: &MainEnv, index: usize) {
    let mask = Arc::clone(&env.vm.masks()[index]);
    let range = mask.range.as_ref().expect("a range");
    let look = EditLook::of(&env.vm.edit_recipe().expect("a recipe"));
    let picture = overlay_frame(env).and_then(|frame| frame.picture).expect("a picture").0;
    let shape = MaskWeight::of(&mask.shape, mask.invert, UPRIGHT.0, UPRIGHT.1).expect("a weight");
    let (shown_width, shown_height) = look.size(UPRIGHT.0, UPRIGHT.1);
    let mut checked = [0_u32; 3];
    let mut red = 0_u32;
    for y in (0..picture.height()).step_by(5) {
        let row = picture.get_row(y).expect("a row");
        for x in (0..picture.width()).step_by(5) {
            let at =
                |pixel: i32, size: i32, shown: i32| (f64::from(pixel) + 0.5) * f64::from(shown) / f64::from(size) - 0.5;
            let (from_x, from_y) = look.source_point(
                at(x, picture.width(), shown_width),
                at(y, picture.height(), shown_height),
                UPRIGHT.0,
                UPRIGHT.1,
            );
            // Well inside a band and inside the photo.
            let band = [100.0..1900.0, 2100.0..3900.0, 4100.0..5900.0]
                .iter()
                .position(|band| band.contains(&from_x));
            let (Some(band), true) = (band, (100.0..3900.0).contains(&from_y)) else {
                continue;
            };
            let weight = range_weight(&range.kind, [GREYS[band]; 3]);
            let weight = if range.invert { 1.0 - weight } else { weight };
            let expected = (127.5 * shape.at(from_x, from_y) * weight).round();
            let alpha = row[usize::try_from(x).expect("a column") * 4 + 3];
            assert!(
                (f64::from(alpha) - expected).abs() <= 2.0,
                "({x}, {y}) band {band}: {alpha} instead of {expected}"
            );
            checked[band] += 1;
            red += u32::from(alpha > 30);
        }
    }
    assert!(checked.iter().all(|&count| count > 20), "{checked:?}");
    assert!(red > 20, "{red}");
}

#[test]
fn a_luminance_mask_covers_the_whole_photo_and_is_one_step() {
    let mut env = editing();
    add(&mut env, MaskKind::Luminance);

    assert_eq!(env.vm.masks()[0].shape, Shape::All);
    assert_eq!(luma(&env, 0), (0, 100, 10, 10));
    assert!(env.vm.mask_tool().is_some_and(|tool| !tool.fresh));
    assert_eq!(states(&env), 2);

    env.vm.edit_undo();
    settle(&mut env);
    assert!(env.vm.masks().is_empty());
}

#[test]
fn limiting_a_mask_and_taking_the_limit_away_are_steps_of_their_own() {
    let mut env = editing();
    add(&mut env, MaskKind::Linear);
    let before = states(&env);

    limit(&mut env, 0, true);
    assert_eq!(luma(&env, 0), (0, 100, 10, 10));
    limit(&mut env, 0, true);
    assert_eq!(states(&env), before + 1, "chosen already");
    let (photo, epoch) = target(&env);
    env.vm.invert_mask_range(&photo, epoch, 0);
    settle(&mut env);
    assert!(env.vm.masks()[0].range.as_ref().is_some_and(|range| range.invert));
    limit(&mut env, 0, false);
    assert_eq!(env.vm.masks()[0].range, None);
    assert_eq!(states(&env), before + 3);

    env.vm.edit_undo();
    settle(&mut env);
    assert!(env.vm.masks()[0].range.is_some());

    // A mask of the whole photo keeps its range.
    add(&mut env, MaskKind::Luminance);
    limit(&mut env, 1, false);
    assert!(env.vm.masks()[1].range.is_some());
    env.vm.delete_mask(&photo, epoch, 1);
    settle(&mut env);
    assert_eq!(env.vm.masks().len(), 1);
}

#[test]
fn the_ends_of_a_range_push_each_other_and_stay_in_range() {
    let mut env = editing();
    add(&mut env, MaskKind::Luminance);
    let to = MaskValue::Range(RangeValue::To);
    let from = MaskValue::Range(RangeValue::From);

    set(&mut env, 0, to, 60);
    let before = states(&env);
    let (photo, epoch) = target(&env);
    env.vm.set_mask_value(&photo, epoch, 0, from, 80, true);
    assert_eq!(luma(&env, 0), (80, 80, 10, 10));
    // Every frame of a drag starts from where it began.
    env.vm.set_mask_value(&photo, epoch, 0, from, 30, true);
    env.vm.edit_drag_end();
    settle(&mut env);
    assert_eq!(luma(&env, 0), (30, 60, 10, 10));
    assert_eq!(states(&env), before + 1);

    set(&mut env, 0, to, 10);
    assert_eq!(luma(&env, 0), (10, 10, 10, 10));
    set(&mut env, 0, to, 999);
    set(&mut env, 0, from, -5);
    set(&mut env, 0, MaskValue::Range(RangeValue::SoftFrom), 999);
    set(&mut env, 0, MaskValue::Range(RangeValue::SoftTo), -1);
    assert_eq!(luma(&env, 0), (0, 100, 100, 0));
}

#[test]
fn until_the_map_arrives_there_is_no_red_picture() {
    let mut env = editing();
    let (photo, epoch) = target(&env);
    env.vm.add_mask(&photo, epoch, MaskKind::Luminance);
    settle_without_map(&mut env);

    assert!(said(&env, RangeText::Reading), "{}", env.vm.status_text());
    let frame = overlay_frame(&env).expect("a frame");
    assert_eq!(frame.picture, None);
    assert!(frame.handles.is_empty() && frame.lines.is_empty());

    settle(&mut env);
    assert!(!said(&env, RangeText::Reading));
    assert!(overlay_frame(&env).and_then(|frame| frame.picture).is_some());
}

/// Adds a luminance mask and runs everything but the job that reads its map.
fn add_without_map(env: &mut MainEnv) {
    let (photo, epoch) = target(env);
    env.vm.add_mask(&photo, epoch, MaskKind::Luminance);
    settle_without_map(env);
    assert!(said(env, RangeText::Reading), "{}", env.vm.status_text());
}

#[test]
fn a_map_that_arrives_late_leaves_a_later_line_alone() {
    let refusal = workspace_texts::text_for("en", WorkspaceText::MaskNoRecycle);
    // A map that is read, and one that cannot be.
    for mut env in [editing(), editing_without_pixels()] {
        add_without_map(&mut env);
        env.vm.apply_workspace_command(ReviewCommand::MASK_NO_RECYCLE);
        assert_eq!(env.vm.status_text(), refusal);

        settle(&mut env);
        assert_eq!(env.vm.status_text(), refusal);
    }
}

#[test]
fn a_map_that_arrives_late_leaves_the_before_line_alone() {
    let before = workspace_texts::text_for("en", WorkspaceText::BeforeShown);
    for mut env in [editing(), editing_without_pixels()] {
        add_without_map(&mut env);
        env.vm.set_before_after(true);
        settle_without_map(&mut env);
        assert_eq!(env.vm.status_text(), before);

        settle(&mut env);
        assert_eq!(env.vm.status_text(), before);
    }
}

#[test]
fn a_map_of_a_closed_tool_or_another_photo_is_dropped() {
    let mut env = editing();
    let (photo, epoch) = target(&env);
    env.vm.add_mask(&photo, epoch, MaskKind::Luminance);
    settle_without_map(&mut env);
    env.vm.close_masks();
    assert!(!said(&env, RangeText::Reading));
    settle(&mut env);
    select(&mut env, 0);
    settle_without_map(&mut env);
    assert!(said(&env, RangeText::Reading), "nothing was kept");

    env.vm.step_by(1);
    settle(&mut env);
    assert!(!env.vm.is_masking());
    assert!(!said(&env, RangeText::Reading));
}

#[test]
fn a_new_map_is_read_for_other_spots_but_not_for_other_range_values() {
    let mut env = editing();
    add(&mut env, MaskKind::Luminance);
    let finder: SpotFinder = Arc::new(|_: &PlatformImage, _: &EditLook, _: Point, _: i32, _: &CancelToken| {
        Some(Point { x: 20_000, y: 20_000 })
    });
    env.vm.set_spot_finder(finder);

    let (photo, epoch) = target(&env);
    env.vm
        .set_mask_value(&photo, epoch, 0, MaskValue::Range(RangeValue::From), 40, false);
    env.vm.invert_mask_range(&photo, epoch, 0);
    env.vm.toggle_spot_tool(&photo, epoch);
    select(&mut env, 0);
    settle_without_map(&mut env);
    assert!(!said(&env, RangeText::Reading), "the map is still the right one");
    assert!(overlay_frame(&env).and_then(|frame| frame.picture).is_some());

    env.vm.toggle_spot_tool(&photo, epoch);
    env.vm.place_spot(&photo, epoch, PointD { x: 0.5, y: 0.5 });
    settle(&mut env);
    assert_eq!(env.vm.spots().len(), 1);
    select(&mut env, 0);
    settle_without_map(&mut env);
    assert!(said(&env, RangeText::Reading), "{}", env.vm.status_text());
    assert_eq!(overlay_frame(&env).and_then(|frame| frame.picture), None);
}

#[test]
fn a_photo_without_pixels_says_so_and_the_sliders_still_work() {
    let mut env = editing_without_pixels();
    add(&mut env, MaskKind::Luminance);

    assert!(said(&env, RangeText::Unreadable), "{}", env.vm.status_text());
    assert_eq!(overlay_frame(&env).expect("a frame").picture, None);
    set(&mut env, 0, MaskValue::Range(RangeValue::From), 25);
    assert_eq!(luma(&env, 0), (25, 100, 10, 10));
}

#[test]
fn the_red_picture_is_the_shape_weight_times_the_range_weight() {
    let mut env = editing();
    add(&mut env, MaskKind::Linear);
    limit(&mut env, 0, true);
    set(&mut env, 0, MaskValue::Range(RangeValue::From), 50);
    assert_picture_matches(&env, 0);

    let (photo, epoch) = target(&env);
    env.vm.invert_mask_range(&photo, epoch, 0);
    env.vm.invert_mask(&photo, epoch, 0);
    settle(&mut env);
    assert_picture_matches(&env, 0);
}

#[test]
fn the_red_picture_follows_crop_turn_and_straighten() {
    let mask = Mask {
        on: true,
        invert: false,
        shape: Shape::All,
        range: Some(Range {
            invert: false,
            kind: RangeKind::Luma {
                from: 50,
                to: 100,
                soft_from: 10,
                soft_to: 10,
            },
        }),
        tone: MaskTone::default(),
    };
    let mut env = editing_with(EditRecipe {
        geometry: Geometry {
            turns: 1,
            straighten: 700,
            ..Geometry::default()
        },
        crop: Some(CropRecipe {
            ratio_width: 1,
            ratio_height: 1,
            ..CropRecipe::default()
        }),
        locals: Some(Arc::new(Locals {
            masks: vec![Arc::new(mask)],
            spots: Vec::new(),
            removals: Vec::new(),
        })),
        ..EditRecipe::default()
    });
    select(&mut env, 0);
    settle(&mut env);
    assert!(env.vm.mask_frame().is_some());

    assert_picture_matches(&env, 0);
}

#[test]
fn a_drag_of_the_shape_does_not_weigh_the_range_again() {
    let mut env = editing();
    add(&mut env, MaskKind::Radial);
    limit(&mut env, 0, true);
    let picture = |env: &MainEnv| overlay_frame(env).and_then(|frame| frame.picture).expect("a picture");
    let first = picture(&env);
    let weighed = env.vm.range_pictures_weighed();

    set(&mut env, 0, MaskValue::Feather, 0);
    assert_ne!(picture(&env), first);
    assert_eq!(env.vm.range_pictures_weighed(), weighed);

    set(&mut env, 0, MaskValue::Range(RangeValue::From), 50);
    let _ = picture(&env);
    assert_eq!(env.vm.range_pictures_weighed(), weighed + 1);
}

fn items(env: &MainEnv, language: &str) -> (PanelSnapshot, Vec<SceneItem>) {
    let snapshot = panels::read(PanelKind::Masks, &env.vm, &ShellSnapshot::default());
    let mut builder = PanelBuilder::new(PanelKind::Masks.owner(), PANEL, language);
    panels::build(&snapshot, &mut builder);
    let items = builder.finish(false).items;
    (snapshot, items)
}

fn text_of(item: &SceneItem) -> Option<&str> {
    match &item.kind {
        ItemKind::Button { text, .. } | ItemKind::Check { text, .. } | ItemKind::Label { text } => Some(text),
        _ => None,
    }
}

fn click(env: &mut MainEnv, label: &str) {
    let (snapshot, items) = items(env, "en");
    let item = items
        .into_iter()
        .find(|item| text_of(item) == Some(label))
        .unwrap_or_else(|| panic!("no item {label}"));
    let outcome = Outcome::Click {
        id: item.id,
        at: PointD {
            x: item.rect.x,
            y: item.rect.y,
        },
        ctrl: false,
        shift: false,
    };
    let action = panels::action(&outcome, Some(item.rect), &snapshot).expect("an action");
    panels::apply(&mut env.vm, &action);
    settle(env);
}

#[test]
fn the_panel_adds_and_limits_masks_and_a_double_click_gives_the_default() {
    let mut env = editing();
    let has = |env: &MainEnv, label: &str| items(env, "en").1.iter().any(|item| text_of(item) == Some(label));

    click(&mut env, "Luminance range");
    assert_eq!(env.vm.masks()[0].shape, Shape::All);
    for label in ["Luminance 1", "From 0", "To 100", "Soft low 10", "Soft high 10"] {
        assert!(has(&env, label), "{label}");
    }
    assert!(!has(&env, "Invert") && !has(&env, "Limit by:"));
    click(&mut env, "Invert range");
    assert!(env.vm.masks()[0].range.as_ref().is_some_and(|range| range.invert));

    click(&mut env, "Add gradient");
    assert!(has(&env, "Invert") && has(&env, "Limit by:") && !has(&env, "Invert range"));
    click(&mut env, "Luminance");
    assert_eq!(luma(&env, 1), (0, 100, 10, 10));

    set(&mut env, 1, MaskValue::Range(RangeValue::SoftTo), 70);
    let (snapshot, shown) = items(&env, "en");
    let slider = shown
        .iter()
        .position(|item| text_of(item) == Some("Soft high 70"))
        .map(|at| shown[at + 1].clone())
        .expect("the slider under its label");
    let action = panels::action(&Outcome::DoubleClick(slider.id), Some(slider.rect), &snapshot).expect("an action");
    panels::apply(&mut env.vm, &action);
    settle(&mut env);
    assert_eq!(luma(&env, 1), (0, 100, 10, 10));

    click(&mut env, "None");
    assert_eq!(env.vm.masks()[1].range, None);
}

/// Every item with a code of `codes` lies inside the panel and over no other item; how many there are.
fn assert_laid_out(items: &[SceneItem], codes: std::ops::Range<u32>, language: &str) -> usize {
    let checked: Vec<&SceneItem> = items
        .iter()
        .filter(|item| codes.contains(&(item.id.index & 0xFF)))
        .collect();
    for item in &checked {
        let rect = item.rect;
        assert!(
            rect.x >= PANEL.x && rect.right() <= PANEL.right(),
            "{language} {rect:?}"
        );
        assert!(rect.width > 0.0 && rect.height > 0.0, "{language} {rect:?}");
        for other in items.iter().filter(|other| other.id != item.id) {
            let other = other.rect;
            let apart = rect.right() <= other.x
                || other.right() <= rect.x
                || rect.y + rect.height <= other.y
                || other.y + other.height <= rect.y;
            assert!(apart, "{language} {rect:?} over {other:?}");
        }
    }
    checked.len()
}

#[test]
fn the_range_controls_lie_inside_the_panel_without_overlap() {
    let mut env = editing();
    add(&mut env, MaskKind::Linear);
    limit(&mut env, 0, true);

    for language in ["en", "vi"] {
        let (_, items) = items(&env, language);
        // The range controls have the codes 130 to 169.
        assert_eq!(assert_laid_out(&items, 130..170, language), 15, "{language}");
    }
    for text in RangeText::ALL {
        let (en, vi) = (range_texts::text_for("en", text), range_texts::text_for("vi", text));
        assert!(!en.is_empty() && !vi.is_empty() && en != vi, "{text:?}");
    }
}

#[test]
fn the_classic_layout_takes_no_luminance_mask() {
    let mut env = editing();
    let (photo, epoch) = target(&env);
    env.vm.switch_layout();
    settle(&mut env);
    env.vm.add_mask(&photo, epoch, MaskKind::Luminance);
    settle(&mut env);

    assert!(env.vm.masks().is_empty());
}

fn pick(env: &mut MainEnv, index: usize, x: f64, y: f64) {
    let (photo, epoch) = target(env);
    env.vm.pick_range_color(&photo, epoch, index, PointD { x, y });
    settle(env);
}

fn toggle_pick(env: &mut MainEnv) {
    let (photo, epoch) = target(env);
    env.vm.toggle_color_pick(&photo, epoch);
    settle(env);
}

fn toggle_add(env: &mut MainEnv) {
    let (photo, epoch) = target(env);
    env.vm.toggle_color_add(&photo, epoch);
    settle(env);
}

fn remove_colour(env: &mut MainEnv, index: usize, at: usize) {
    let (photo, epoch) = target(env);
    env.vm.remove_range_color(&photo, epoch, index, at);
    settle(env);
}

fn limit_to(env: &mut MainEnv, index: usize, choice: RangeChoice) {
    let (photo, epoch) = target(env);
    env.vm.limit_mask(&photo, epoch, index, choice);
    settle(env);
}

fn undo(env: &mut MainEnv) {
    env.vm.edit_undo();
    settle(env);
}

fn colours(env: &MainEnv, index: usize) -> Vec<[u8; 3]> {
    match &env.vm.masks()[index].range {
        Some(Range {
            kind: RangeKind::Color { colors, .. },
            ..
        }) => colors.clone(),
        other => panic!("no colour range: {other:?}"),
    }
}

fn tolerance(env: &MainEnv, index: usize) -> i32 {
    match &env.vm.masks()[index].range {
        Some(Range {
            kind: RangeKind::Color { tolerance, .. },
            ..
        }) => *tolerance,
        other => panic!("no colour range: {other:?}"),
    }
}

fn picking(env: &MainEnv) -> bool {
    env.vm.mask_tool().is_some_and(|tool| tool.picking)
}

/// The alpha of the red picture at a fraction of it.
fn red_at(env: &MainEnv, x: f64, y: f64) -> u8 {
    let picture = overlay_frame(env).and_then(|frame| frame.picture).expect("a picture").0;
    let at = |share: f64, size: i32| (share * f64::from(size)) as usize;
    let row = i32::try_from(at(y, picture.height())).expect("a row");
    picture.get_row(row).expect("a row")[at(x, picture.width()) * 4 + 3]
}

fn nothing_is_red(env: &MainEnv) -> bool {
    let picture = overlay_frame(env).and_then(|frame| frame.picture).expect("a picture").0;
    picture.bytes().expect("bytes").iter().all(|&byte| byte == 0)
}

#[test]
fn a_colour_range_is_added_with_picking_on_and_is_one_step() {
    let mut env = editing_in_colour();
    add(&mut env, MaskKind::Color);

    assert_eq!(env.vm.masks()[0].shape, Shape::All);
    assert_eq!(
        env.vm.masks()[0].range,
        Some(Range {
            invert: false,
            kind: RangeKind::default_color(),
        })
    );
    assert!(picking(&env));
    assert!(env.vm.mask_tool().is_some_and(|tool| !tool.adding && !tool.fresh));
    assert_eq!(states(&env), 2);
    assert!(nothing_is_red(&env), "a range without a colour selects nothing");
    let shown = items(&env, "en").1;
    for label in ["Colour 1", "Click the photo to pick a colour", "Tolerance 30"] {
        assert!(shown.iter().any(|item| text_of(item) == Some(label)), "{label}");
    }

    undo(&mut env);
    assert!(env.vm.masks().is_empty());
}

#[test]
fn a_pick_replaces_the_colours_and_ends_the_picking() {
    let mut env = editing_in_colour();
    add(&mut env, MaskKind::Color);

    pick(&mut env, 0, BAND_MIDDLES[0], 0.5);
    assert_eq!(colours(&env, 0), [RED]);
    assert!(!picking(&env));
    assert_eq!(states(&env), 3);
    // At least 250/255 of the full weight, which is an alpha of half of it.
    assert!(red_at(&env, BAND_MIDDLES[0], 0.5) >= 125);
    assert_eq!(red_at(&env, BAND_MIDDLES[1], 0.5), 0);
    assert!(range_weight(&env.vm.masks()[0].range.as_ref().expect("a range").kind, [40, 40, 200]) * 255.0 >= 250.0);

    // Without picking a click on the photo takes no colour.
    pick(&mut env, 0, BAND_MIDDLES[1], 0.5);
    assert_eq!(colours(&env, 0), [RED]);

    toggle_pick(&mut env);
    pick(&mut env, 0, BAND_MIDDLES[1], 0.5);
    assert_eq!(colours(&env, 0), [GREEN]);
    undo(&mut env);
    assert_eq!(colours(&env, 0), [RED]);
}

#[test]
fn added_colours_stop_at_five_and_each_swatch_can_be_removed() {
    let mut env = editing_in_colour();
    add(&mut env, MaskKind::Color);
    toggle_add(&mut env);

    for band in [0, 1, 2, 0, 1] {
        pick(&mut env, 0, BAND_MIDDLES[band], 0.5);
    }
    assert_eq!(colours(&env, 0), [RED, GREEN, BLUE, RED, GREEN]);
    assert!(picking(&env), "adding goes on");
    let before = states(&env);
    assert_eq!(before, 7);

    pick(&mut env, 0, BAND_MIDDLES[2], 0.5);
    assert!(said(&env, RangeText::ColorsFull), "{}", env.vm.status_text());
    assert_eq!(colours(&env, 0), [RED, GREEN, BLUE, RED, GREEN]);
    assert_eq!(states(&env), before);

    remove_colour(&mut env, 0, 1);
    assert_eq!(colours(&env, 0), [RED, BLUE, RED, GREEN]);
    assert_eq!(states(&env), before + 1);
    remove_colour(&mut env, 0, 4);
    assert_eq!(states(&env), before + 1, "no such swatch");
    undo(&mut env);
    assert_eq!(colours(&env, 0), [RED, GREEN, BLUE, RED, GREEN]);
}

#[test]
fn removing_the_last_colour_of_an_inverted_range_leaves_the_photo_unchanged() {
    let mut env = editing_in_colour();
    add(&mut env, MaskKind::Color);
    pick(&mut env, 0, BAND_MIDDLES[0], 0.5);
    set(&mut env, 0, MaskValue::Tone(0), 200);
    let (photo, epoch) = target(&env);
    env.vm.invert_mask_range(&photo, epoch, 0);
    settle(&mut env);

    let mut grey = PixelBuffer::allocate(60, 40, PixelLayout::Bgr32).expect("allocate");
    for pixel in grey.bytes_mut().expect("bytes").chunks_exact_mut(4) {
        pixel.copy_from_slice(&[100, 100, 100, 255]);
    }
    let changes = |env: &MainEnv| {
        let look = EditLook::of(&env.vm.edit_recipe().expect("a recipe"));
        let rendered = render_look(&grey, &look).expect("a render");
        rendered.is_some_and(|picture| picture.bytes().expect("bytes") != grey.bytes().expect("bytes"))
    };
    assert!(changes(&env), "inverted, the grey is inside");

    remove_colour(&mut env, 0, 0);
    assert!(colours(&env, 0).is_empty());
    assert!(env.vm.masks()[0].range.as_ref().is_some_and(|range| range.invert));
    assert!(!changes(&env));
    assert!(nothing_is_red(&env));
}

#[test]
fn a_click_before_the_map_is_ready_or_for_another_mask_does_nothing() {
    let mut env = editing_in_colour();
    let (photo, epoch) = target(&env);
    env.vm.add_mask(&photo, epoch, MaskKind::Color);
    settle_without_map(&mut env);
    let at = PointD {
        x: BAND_MIDDLES[0],
        y: 0.5,
    };

    env.vm.pick_range_color(&photo, epoch, 0, at);
    assert!(colours(&env, 0).is_empty());
    assert!(picking(&env));
    assert_eq!(states(&env), 2);

    settle(&mut env);
    env.vm.pick_range_color(&photo, epoch, 1, at);
    env.vm.pick_range_color(&photo, epoch + 1, 0, at);
    env.vm.pick_range_color("other.jpg", epoch, 0, at);
    assert!(colours(&env, 0).is_empty());
    env.vm.pick_range_color(&photo, epoch, 0, at);
    settle(&mut env);
    assert_eq!(colours(&env, 0), [RED]);
}

#[test]
fn a_pick_reads_the_colour_under_the_click_of_a_cropped_turned_and_straightened_photo() {
    let mask = Mask {
        on: true,
        invert: false,
        shape: Shape::All,
        range: Some(Range {
            invert: false,
            kind: RangeKind::default_color(),
        }),
        tone: MaskTone::default(),
    };
    let mut env = editing_on(
        Bands([RED, GREEN, BLUE]),
        EditRecipe {
            geometry: Geometry {
                turns: 1,
                straighten: 700,
                ..Geometry::default()
            },
            crop: Some(CropRecipe {
                ratio_width: 1,
                ratio_height: 1,
                ..CropRecipe::default()
            }),
            locals: Some(Arc::new(Locals {
                masks: vec![Arc::new(mask)],
                spots: Vec::new(),
                removals: Vec::new(),
            })),
            ..EditRecipe::default()
        },
    );
    select(&mut env, 0);
    settle(&mut env);
    toggle_pick(&mut env);
    toggle_add(&mut env);

    let look = EditLook::of(&env.vm.edit_recipe().expect("a recipe"));
    let (width, height) = look.size(UPRIGHT.0, UPRIGHT.1);
    let source_x = |y: f64| {
        look.source_point(
            0.5 * f64::from(width) - 0.5,
            y * f64::from(height) - 0.5,
            UPRIGHT.0,
            UPRIGHT.1,
        )
        .0
    };
    // Well inside each band.
    for band in [100.0..1800.0, 2200.0..3800.0, 4200.0..5900.0] {
        let y = (1..100)
            .map(|step| f64::from(step) / 100.0)
            .find(|&y| band.contains(&source_x(y)))
            .expect("the band is on screen");
        pick(&mut env, 0, 0.5, y);
    }
    assert_eq!(colours(&env, 0), [RED, GREEN, BLUE]);
}

#[test]
fn esc_ends_the_picking_before_it_closes_the_tool() {
    let mut env = editing_in_colour();
    add(&mut env, MaskKind::Color);

    env.vm.apply_workspace_command(ReviewCommand::WORKSPACE_ESCAPE);
    assert!(env.vm.is_masking());
    assert!(!picking(&env));
    let shown = items(&env, "en").1;
    // A long hint is wrapped into rows.
    let all = shown.iter().filter_map(text_of).collect::<Vec<_>>().join(" ");
    let says = |hint: RangeText| all.contains(&range_texts::text_for("en", hint));
    assert!(says(RangeText::PickOffHint) && !says(RangeText::PickHint));
    env.vm.apply_workspace_command(ReviewCommand::WORKSPACE_ESCAPE);
    assert!(!env.vm.is_masking());
}

#[test]
fn enter_during_a_held_slider_ends_the_drag_and_then_the_picking() {
    let mut env = editing_in_colour();
    add(&mut env, MaskKind::Color);
    let before = states(&env);
    let (photo, epoch) = target(&env);
    env.vm.set_mask_value(&photo, epoch, 0, MaskValue::Tolerance, 60, true);
    env.vm.set_mask_value(&photo, epoch, 0, MaskValue::Tolerance, 70, true);
    assert_eq!(states(&env), before);

    env.vm.apply_workspace_command(ReviewCommand::WORKSPACE_ESCAPE);
    settle(&mut env);

    assert!(env.vm.is_masking());
    assert!(!picking(&env));
    assert_eq!(tolerance(&env, 0), 70);
    assert_eq!(states(&env), before + 1);
    assert!(env.vm.edit_drag_cancel().is_none(), "no drag is left open");
}

#[test]
fn another_mask_or_photo_ends_the_picking() {
    let mut env = editing_in_colour();
    add(&mut env, MaskKind::Color);
    add(&mut env, MaskKind::Color);
    assert!(picking(&env));

    select(&mut env, 0);
    assert!(!picking(&env));
    toggle_pick(&mut env);
    select(&mut env, 0);
    assert!(picking(&env), "the same mask");
    select(&mut env, 1);
    assert!(!picking(&env));

    // A step back takes the mask that was picked for.
    add(&mut env, MaskKind::Color);
    undo(&mut env);
    assert_eq!(env.vm.masks().len(), 2);
    assert!(!picking(&env));

    toggle_pick(&mut env);
    env.vm.step_by(1);
    settle(&mut env);
    assert!(!env.vm.is_masking());
}

#[test]
fn a_mask_can_be_limited_by_colour_and_its_tolerance_set() {
    let mut env = editing_in_colour();
    add(&mut env, MaskKind::Linear);
    let before = states(&env);

    limit_to(&mut env, 0, RangeChoice::Color);
    assert_eq!(tolerance(&env, 0), 30);
    assert!(colours(&env, 0).is_empty());
    assert!(!picking(&env));
    assert_eq!(states(&env), before + 1);
    limit_to(&mut env, 0, RangeChoice::Color);
    assert_eq!(states(&env), before + 1, "chosen already");

    set(&mut env, 0, MaskValue::Tolerance, 999);
    assert_eq!(tolerance(&env, 0), 100);
    set(&mut env, 0, MaskValue::Tolerance, -1);
    assert_eq!(tolerance(&env, 0), 0);

    toggle_pick(&mut env);
    limit_to(&mut env, 0, RangeChoice::Luminance);
    assert_eq!(luma(&env, 0), (0, 100, 10, 10));
    assert!(!picking(&env));
    limit_to(&mut env, 0, RangeChoice::Color);
    assert_eq!(tolerance(&env, 0), 30, "the defaults of the kind");
    assert!(!picking(&env));
}

#[test]
fn a_colour_range_chosen_again_after_a_step_back_does_not_pick() {
    for before_colour in [RangeChoice::None, RangeChoice::Luminance] {
        let mut env = editing_in_colour();
        add(&mut env, MaskKind::Linear);
        limit_to(&mut env, 0, before_colour);
        limit_to(&mut env, 0, RangeChoice::Color);
        toggle_pick(&mut env);
        assert!(picking(&env));
        undo(&mut env);
        assert!(!picking(&env));

        limit_to(&mut env, 0, RangeChoice::Color);

        assert!(colours(&env, 0).is_empty());
        assert!(!picking(&env));
    }
}

#[test]
fn the_panel_adds_a_colour_range_and_its_controls_work() {
    let mut env = editing_in_colour();

    click(&mut env, "Colour range");
    assert!(picking(&env));
    click(&mut env, "Add to selection");
    assert!(env.vm.mask_tool().is_some_and(|tool| tool.adding));
    click(&mut env, "Pick colour");
    assert!(!picking(&env));
    click(&mut env, "Pick colour");
    pick(&mut env, 0, BAND_MIDDLES[0], 0.5);
    pick(&mut env, 0, BAND_MIDDLES[2], 0.5);

    let (snapshot, shown) = items(&env, "en");
    let swatch = shown
        .iter()
        .find(|item| matches!(item.kind, ItemKind::Swatch { rgb: 0x00C8_2828, .. }))
        .expect("the swatch of the first colour");
    let outcome = Outcome::Click {
        id: swatch.id,
        at: PointD {
            x: swatch.rect.x,
            y: swatch.rect.y,
        },
        ctrl: false,
        shift: false,
    };
    let action = panels::action(&outcome, Some(swatch.rect), &snapshot).expect("an action");
    panels::apply(&mut env.vm, &action);
    settle(&mut env);
    assert_eq!(colours(&env, 0), [BLUE]);

    set(&mut env, 0, MaskValue::Tolerance, 70);
    let (snapshot, shown) = items(&env, "en");
    let slider = shown
        .iter()
        .position(|item| text_of(item) == Some("Tolerance 70"))
        .map(|at| shown[at + 1].clone())
        .expect("the slider under its label");
    let action = panels::action(&Outcome::DoubleClick(slider.id), Some(slider.rect), &snapshot).expect("an action");
    panels::apply(&mut env.vm, &action);
    settle(&mut env);
    assert_eq!(tolerance(&env, 0), 30);

    click(&mut env, "Add gradient");
    click(&mut env, "Colour");
    assert!(colours(&env, 1).is_empty());
}

#[test]
fn the_colour_controls_lie_inside_the_panel_with_five_swatches() {
    let mut env = editing_in_colour();
    add(&mut env, MaskKind::Linear);
    limit_to(&mut env, 0, RangeChoice::Color);
    toggle_pick(&mut env);
    toggle_add(&mut env);
    for band in [0, 1, 2, 0, 1] {
        pick(&mut env, 0, BAND_MIDDLES[band], 0.5);
    }
    assert_eq!(colours(&env, 0).len(), 5);

    for language in ["en", "vi"] {
        let (_, items) = items(&env, language);
        // Two buttons, two switches, five swatches, the label and the slider of the tolerance.
        assert_eq!(assert_laid_out(&items, 150..170, language), 11, "{language}");
    }
}

#[test]
fn while_picking_the_photo_takes_clicks_and_has_no_handles_and_no_brush() {
    for kind in [MaskKind::Radial, MaskKind::Brush] {
        let mut env = editing_in_colour();
        add(&mut env, kind);
        limit_to(&mut env, 0, RangeChoice::Color);
        toggle_pick(&mut env);

        let frame = overlay_frame(&env).expect("a frame");
        assert_eq!((frame.pick, frame.brush), (Some(0), None), "{kind:?}");
        assert!(frame.handles.is_empty(), "{kind:?}");
        let snapshot = overlay_snapshot(&env);
        let shown = overlay_items(&snapshot);
        assert_eq!(shown.len(), 1, "{kind:?}");
        let area = shown[0].clone();
        assert!(matches!(area.kind, ItemKind::DragArea), "{kind:?}");
        let at = |x: f64| PointD {
            x: area.rect.x + x * area.rect.width,
            y: area.rect.y + 0.5 * area.rect.height,
        };
        let drag = Outcome::Drag {
            id: area.id,
            from: at(0.1),
            at: at(0.9),
        };
        assert!(panels::action(&drag, Some(area.rect), &snapshot).is_none(), "{kind:?}");

        let click = Outcome::Click {
            id: area.id,
            at: at(BAND_MIDDLES[1]),
            ctrl: false,
            shift: false,
        };
        let action = panels::action(&click, Some(area.rect), &snapshot).expect("an action");
        panels::apply(&mut env.vm, &action);
        settle(&mut env);
        assert_eq!(colours(&env, 0), [GREEN], "{kind:?}");
    }
}

#[test]
fn reading_a_map_takes_the_kept_healed_picture_and_changes_nothing_in_the_cache() {
    let recipe = EditRecipe {
        locals: Some(Arc::new(Locals {
            masks: Vec::new(),
            spots: vec![Spot {
                mode: SpotMode::Clone,
                target: Point { x: 50_000, y: 50_000 },
                source: Point { x: 10_000, y: 50_000 },
                radius: 5_000,
                feather: 0,
                opacity: 100,
            }],
            removals: Vec::new(),
        })),
        ..EditRecipe::default()
    };
    let picture = |env: &MainEnv| {
        let picture = overlay_frame(env).and_then(|frame| frame.picture).expect("a picture").0;
        picture.bytes().expect("bytes").to_vec()
    };
    let mut plain = editing_with(recipe.clone());
    add(&mut plain, MaskKind::Luminance);
    let planes = plain.vm.presenter().develop_planes();
    assert_eq!((planes.heals(), planes.healed_bytes()), (0, 0), "the job keeps nothing");

    let mut env = editing_with(recipe);
    add_without_map(&mut env);
    let planes = env.vm.presenter().develop_planes();
    let base = env.vm.presenter().unedited_image().expect("a photo on screen");
    let look = EditLook::of(&env.vm.edit_recipe().expect("a recipe"));
    planes
        .lease()
        .run(|| healed_base(base.as_pixels().expect("pixels"), &look, &CancelToken::none()))
        .expect("heal");
    let counts = || {
        (
            planes.heals(),
            planes.grown_heals(),
            planes.healed_bytes(),
            planes.made(),
            planes.ranges_made(),
            planes.range_planes_made(),
        )
    };
    let before = counts();
    assert_eq!(planes.healed_reads(), 0);

    settle(&mut env);

    assert_eq!(planes.healed_reads(), 1, "the job took the kept picture as a reader");
    assert_eq!(counts(), before);
    assert!(picture(&env) == picture(&plain), "the same map");
}
