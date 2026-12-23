//! Rust-only (Lightroom C3): the zoom and pan commands of the Compare view, on the view model, with no window.

use std::sync::Arc;

use pr_app::input::pointer::{CompareWheel, PointerInputController};
use pr_app::input::primitives::{PointD, RectD, SizeD};
use pr_app::input::touchpad_gestures::WheelInput;
use pr_app::viewmodels::compare::CompareViewModel;
use pr_app::viewmodels::compare_view::{CompareGesture, CompareRequest, apply_gesture};
use pr_app::viewmodels::format::context::{DateText, FormatContext};
use pr_app::viewport::sync_view::{SyncCell, SyncView};
use pr_core::model::enums::{FitWidthAnchor, MouseWheelAction};
use pr_core::settings::app_settings::AppSettings;
use pr_core::time::DateTimeUtc;
use pr_imaging::decode_types::{DecodedImage, DecodedImageOptions, PlatformImage};
use pr_l10n::catalog::LanguageCatalog;
use pr_l10n::localizer::Localizer;
use pr_l10n::template::NumberCulture;

#[derive(Debug)]
struct Dates;
impl DateText for Dates {
    fn general(&self, _: DateTimeUtc) -> Option<String> {
        None
    }
    fn invariant_general(&self, _: DateTimeUtc) -> String {
        String::new()
    }
}

fn content() -> RectD {
    RectD {
        x: 10.0,
        y: 20.0,
        width: 400.0,
        height: 400.0,
    }
}

/// A 2:1 photo, 4000 x 2000, previewed at 800 x 400: Fit is 400 x 200 (10 % of the original).
fn cell() -> SyncCell {
    SyncCell {
        content: content(),
        bitmap: SizeD {
            width: 800.0,
            height: 400.0,
        },
        source: SizeD {
            width: 4000.0,
            height: 2000.0,
        },
        dpi_scale: 1.0,
    }
}

fn after(gestures: &[CompareGesture]) -> SyncView {
    let mut view = SyncView::fit();
    for &gesture in gestures {
        apply_gesture(&mut view, &cell(), gesture, None, 0.25);
    }
    view
}

#[test]
fn zoom_steps_are_relative_and_fit_resets() {
    assert_eq!(after(&[CompareGesture::ZoomIn]).zoom(), 1.25);
    assert_eq!(after(&[CompareGesture::ZoomIn, CompareGesture::ZoomOut]).zoom(), 1.0);
    assert_eq!(after(&[CompareGesture::ZoomIn, CompareGesture::Fit]), SyncView::fit());
}

#[test]
fn actual_size_level_and_click_zoom_use_the_original() {
    assert_eq!(after(&[CompareGesture::ActualSize]).original_zoom(&cell()), Some(1.0));
    assert_eq!(after(&[CompareGesture::Level(200)]).original_zoom(&cell()), Some(2.0));
    let click = |toggles_fit| CompareGesture::ClickZoom {
        percent: 100,
        toggles_fit,
    };
    assert_eq!(after(&[click(true)]).original_zoom(&cell()), Some(1.0));
    assert_eq!(after(&[click(true), click(true)]), SyncView::fit());
    assert_eq!(after(&[click(false), click(false)]).original_zoom(&cell()), Some(1.0));
}

#[test]
fn fit_width_and_fit_height_fill_the_cell_on_that_side() {
    let width = after(&[
        CompareGesture::FitHeight,
        CompareGesture::FitWidth(FitWidthAnchor::Centre),
    ]);
    assert_eq!(width.image_rect(&cell()).width, 400.0);
    let height = after(&[CompareGesture::FitHeight]);
    assert_eq!(height.image_rect(&cell()).height, 400.0);
}

#[test]
fn fit_width_on_a_tall_photo_keeps_the_anchored_third_in_the_middle() {
    let tall = SyncCell {
        bitmap: SizeD {
            width: 400.0,
            height: 1600.0,
        },
        source: SizeD {
            width: 400.0,
            height: 1600.0,
        },
        ..cell()
    };
    let shown = |anchor| {
        let mut view = SyncView::fit();
        apply_gesture(&mut view, &tall, CompareGesture::FitWidth(anchor), None, 0.25);
        assert_eq!(view.image_rect(&tall).width, 400.0);
        view.centre().y
    };
    assert!(shown(FitWidthAnchor::TopThird) < 0.5);
    assert!(shown(FitWidthAnchor::BottomThird) > 0.5);
}

#[test]
fn can_pan_and_pan_need_a_photo_larger_than_its_cell() {
    let mut view = SyncView::fit();
    let pan = CompareGesture::Pan(PointD { x: -10.0, y: 0.0 });
    assert!(!apply_gesture(&mut view, &cell(), CompareGesture::CanPan, None, 0.25));
    assert!(!apply_gesture(&mut view, &cell(), pan, None, 0.25));
    apply_gesture(&mut view, &cell(), CompareGesture::Level(100), None, 0.25);
    assert!(apply_gesture(&mut view, &cell(), CompareGesture::CanPan, None, 0.25));
    assert!(apply_gesture(&mut view, &cell(), pan, None, 0.25));
    assert!(view.centre().x > 0.5);
}

#[test]
fn an_anchor_outside_the_acting_cell_zooms_at_its_centre() {
    let zoomed = |anchor| {
        let mut view = SyncView::fit();
        apply_gesture(&mut view, &cell(), CompareGesture::Level(100), anchor, 0.25);
        apply_gesture(&mut view, &cell(), CompareGesture::ZoomIn, anchor, 0.25);
        view
    };
    assert_eq!(zoomed(Some(PointD { x: 900.0, y: 900.0 })), zoomed(None));
    assert_ne!(zoomed(Some(PointD { x: 390.0, y: 220.0 })), zoomed(None));
}

#[test]
fn the_wheel_follows_the_wheel_mode_and_navigation_stays_ignored() {
    let mut controller = PointerInputController::new(10_000.0);
    let mut settings = AppSettings::default();
    let mut route = |settings: &AppSettings, delta, ctrl| {
        controller.route_compare_wheel(WheelInput::new(delta, false, ctrl, 0), settings, false)
    };
    settings.mouse_wheel_action = MouseWheelAction::Zoom;
    assert_eq!(route(&settings, 120, false), CompareWheel::ZoomIn);
    assert_eq!(route(&settings, -120, false), CompareWheel::ZoomOut);
    settings.mouse_wheel_action = MouseWheelAction::Navigate;
    assert_eq!(route(&settings, -120, false), CompareWheel::Ignore);
    assert_eq!(route(&settings, 120, true), CompareWheel::ZoomIn);
}

#[test]
fn a_new_pair_starts_at_fit_unless_keep_zoom_is_on() {
    let catalog = LanguageCatalog::try_parse(
        include_str!("../../../../assets/languages/en.json"),
        "en.json",
        &mut Vec::new(),
    )
    .unwrap();
    let texts = Localizer::create(&catalog, &[], &[]);
    let numbers = NumberCulture::invariant();
    let ctx = FormatContext {
        texts: &texts,
        numbers: &numbers,
        group_separator: ",",
        dates: &Dates,
    };
    let preview = Arc::new(
        DecodedImage::new(
            PlatformImage::Opaque(Arc::new(())),
            800,
            400,
            4,
            DecodedImageOptions::default(),
        )
        .unwrap(),
    );
    let zoomed_pair = || {
        let mut vm = CompareViewModel::new(&ctx);
        vm.set_left_path(Some("a.jpg".into()));
        vm.set_right_path(Some("a.cr2".into()));
        vm.set_left_image(Some(Arc::clone(&preview)));
        assert!(vm.apply_request(
            &CompareRequest {
                contents: [content(), content()],
                dpi_scale: 1.0,
                gesture: CompareGesture::ZoomIn,
                acting: None,
                anchor: None,
            },
            0.25,
        ));
        vm
    };

    let mut same = zoomed_pair();
    same.start_pair(("a.jpg", "a.cr2"), false);
    assert_eq!(same.view().zoom(), 1.25);

    let mut other = zoomed_pair();
    other.clear(&ctx);
    assert_eq!(other.view().zoom(), 1.25, "clear keeps the view for keep-zoom");
    other.start_pair(("b.jpg", "b.cr2"), true);
    assert_eq!(other.view().zoom(), 1.25);
    other.start_pair(("b.jpg", "b.cr2"), false);
    assert_eq!(other.view(), SyncView::fit());
}
