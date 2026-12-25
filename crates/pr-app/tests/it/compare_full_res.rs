//! Rust-only (Lightroom C4): full-resolution images in the Compare cells, on the presenter with a scripted decoder.

use crate::support;

use std::sync::Arc;

use pr_app::coordinators::presenter::state::{PresentRequest, PresenterEnv};
use pr_app::input::primitives::RectD;
use pr_app::viewmodels::compare_view::{CompareGesture, CompareRequest};
use pr_core::abstractions::FileStat;
use pr_core::time::DateTimeUtc;
use pr_imaging::decode_types::DecodedImageView;
use support::present_helpers::{present, present_request};
use support::presenter_fakes::PresenterFixture;
use support::preview_fakes::{SizedDecoder, TIMEOUT};

const LEFT: &str = "photo.jpg";
const RIGHT: &str = "photo (1).jpg";

/// A compare pair on screen: previews 600 x 400 of 6000 x 4000 photos, in cells 400 DIP wide (Fit shows 400).
fn pair(decoder: Arc<SizedDecoder>, names: [&str; 2]) -> PresenterFixture {
    let mut f = PresenterFixture::new(decoder, &names);
    present(&mut f, 0);
    assert!(f.presenter.is_compare_visible());
    f
}

fn gesture(f: &mut PresenterFixture, gesture: CompareGesture) {
    let content = RectD {
        x: 0.0,
        y: 0.0,
        width: 400.0,
        height: 400.0,
    };
    f.presenter.compare_mut().apply_request(
        &CompareRequest {
            contents: [content, content],
            dpi_scale: 1.0,
            gesture,
            acting: None,
            anchor: None,
        },
        0.25,
    );
    let mut env = PresenterEnv {
        catalog: &mut f.catalog,
        settings: &f.settings,
        session: f.session.as_mut(),
        format: f.format.ctx(),
    };
    f.presenter.refresh_multi_detail(&mut env);
}

/// The pixel widths the two cells are drawn from.
fn shown(f: &PresenterFixture) -> [i32; 2] {
    let compare = f.presenter.compare();
    [compare.left_shown(), compare.right_shown()].map(|image| image.map_or(0, |image| image.pixel_width()))
}

#[test]
fn originals_load_only_past_the_preview_selected_cell_first_and_fit_shows_the_previews_again() {
    let decoder = SizedDecoder::new();
    let gate = decoder.gate(RIGHT);
    let mut f = pair(Arc::clone(&decoder), [LEFT, RIGHT]);
    f.presenter.compare_mut().select_right();

    // 500 DIP wide, still under the 600 pixels of the preview.
    gesture(&mut f, CompareGesture::ZoomIn);
    f.pump_until_idle();
    assert_eq!(decoder.total_original_decodes(), 0);

    gesture(&mut f, CompareGesture::ActualSize);
    assert!(decoder.wait_started(RIGHT), "the selected cell goes first");
    assert_eq!(decoder.original_decodes(LEFT), 0, "one decode at a time");
    assert_eq!(shown(&f), [600, 600], "the previews stay while loading");
    gate.open();
    f.pump_until_idle();
    assert_eq!(shown(&f), [6000, 6000]);

    gesture(&mut f, CompareGesture::Fit);
    assert_eq!(shown(&f), [600, 600]);
    gesture(&mut f, CompareGesture::ActualSize);
    assert_eq!(shown(&f), [6000, 6000], "held originals are reused");
    assert_eq!(decoder.total_original_decodes(), 2);
}

#[test]
fn leaving_cancels_the_loads_and_releases_the_originals() {
    let decoder = SizedDecoder::new();
    let gate = decoder.gate(LEFT);
    let mut f = pair(Arc::clone(&decoder), [LEFT, RIGHT]);
    gesture(&mut f, CompareGesture::ActualSize);
    assert!(decoder.wait_started(LEFT));

    let mut env = PresenterEnv {
        catalog: &mut f.catalog,
        settings: &f.settings,
        session: f.session.as_mut(),
        format: f.format.ctx(),
    };
    f.presenter.clear_presentation(&mut env);
    assert!(f.presenter.is_idle());
    gate.open();
    assert!(f.presenter.wait_for_event(TIMEOUT), "the late decode reports back");
    f.pump();

    assert_eq!(shown(&f), [0, 0]);
    assert_eq!(decoder.original_decodes(RIGHT), 0, "the second cell never started");
}

#[test]
fn a_failed_load_keeps_the_preview_says_so_and_is_not_retried() {
    let decoder = SizedDecoder::new();
    decoder.fail(LEFT);
    let mut f = pair(Arc::clone(&decoder), [LEFT, RIGHT]);
    let status = f.presenter.status_text().to_owned();

    gesture(&mut f, CompareGesture::ActualSize);
    f.pump_until_idle();
    assert_eq!(shown(&f), [600, 6000]);
    assert_eq!(f.presenter.status_text(), format!("{status} | Preview only: {LEFT}"));

    gesture(&mut f, CompareGesture::Fit);
    assert_eq!(f.presenter.status_text(), status);
    gesture(&mut f, CompareGesture::ActualSize);
    f.pump_until_idle();
    assert_eq!(decoder.original_decodes(LEFT), 1);
}

#[test]
fn a_raw_without_the_full_decoder_is_never_decoded_again_and_says_preview_only() {
    let decoder = SizedDecoder::new();
    let mut f = pair(Arc::clone(&decoder), ["photo.cr2", "photo (1).cr2"]);

    gesture(&mut f, CompareGesture::ActualSize);

    f.pump_until_idle();
    assert_eq!(decoder.total_original_decodes(), 0);
    assert!(
        f.presenter
            .status_text()
            .contains("Preview only: photo.cr2, photo (1).cr2"),
        "{}",
        f.presenter.status_text()
    );
}

/// The cells are `width` DIP wide after a resize, a DPI change or a taller status panel; no gesture follows.
fn resize(f: &mut PresenterFixture, width: f64) {
    let content = RectD {
        x: 0.0,
        y: 0.0,
        width,
        height: width,
    };
    let mut env = PresenterEnv {
        catalog: &mut f.catalog,
        settings: &f.settings,
        session: f.session.as_mut(),
        format: f.format.ctx(),
    };
    f.presenter.compare_layout_changed(&mut env, [content, content], 1.0);
}

#[test]
fn a_layout_change_alone_loads_the_originals_and_releases_them_again() {
    let decoder = SizedDecoder::new();
    let mut f = pair(Arc::clone(&decoder), [LEFT, RIGHT]);
    // 500 DIP wide, still under the 600 pixels of the preview.
    gesture(&mut f, CompareGesture::ZoomIn);
    f.pump_until_idle();
    assert_eq!(decoder.total_original_decodes(), 0);

    resize(&mut f, 800.0);
    f.pump_until_idle();
    assert_eq!(shown(&f), [6000, 6000]);

    resize(&mut f, 400.0);
    assert_eq!(shown(&f), [600, 600]);
}

#[test]
fn a_rewritten_file_forgets_the_failed_decode_and_tries_again() {
    let decoder = SizedDecoder::new();
    decoder.fail(LEFT);
    let mut f = pair(Arc::clone(&decoder), [LEFT, RIGHT]);
    gesture(&mut f, CompareGesture::ActualSize);
    f.pump_until_idle();
    assert_eq!(decoder.original_decodes(LEFT), 1);

    // A write of this photo ended: a failure may only have met the write.
    let left = f.presenter.compare().left_path().expect("left").to_owned();
    let stat = FileStat {
        length: 1,
        last_write_utc: DateTimeUtc::default(),
    };
    f.presenter.restat_cached_path(&left, stat, stat).expect("restat");
    gesture(&mut f, CompareGesture::ActualSize);
    f.pump_until_idle();

    assert_eq!(decoder.original_decodes(LEFT), 2);
}

#[test]
fn a_kept_selection_does_not_outlive_compare() {
    let mut f = pair(SizedDecoder::new(), [LEFT, RIGHT]);
    f.presenter.compare_mut().select_right();
    f.presenter.keep_compare_selection(0);
    present_request(&mut f, PresentRequest::new(0)).expect("present");
    assert!(f.presenter.multi_selected_path().is_some(), "kept while Compare stays");
    f.pump_until_idle();

    // Compare is switched off while the re-present after a write is still on its way.
    f.presenter.keep_compare_selection(0);
    f.presenter.compare_mut().set_visible(false);
    let mut request = PresentRequest::new(0);
    request.allow_compare = false;
    present_request(&mut f, request).expect("present");
    assert_eq!(f.presenter.multi_selected_path(), None);
    f.pump_until_idle();
}
