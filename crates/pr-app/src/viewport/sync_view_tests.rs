use super::*;

const EPS: f64 = 1e-9;

fn point(x: f64, y: f64) -> PointD {
    PointD { x, y }
}

fn size(width: f64, height: f64) -> SizeD {
    SizeD { width, height }
}

fn rect(x: f64, y: f64, width: f64, height: f64) -> RectD {
    RectD { x, y, width, height }
}

/// A 400 x 300 cell at (`x`, 20) showing a `width` x `height` photo (bitmap = original).
fn cell_at(x: f64, width: f64, height: f64) -> SyncCell {
    SyncCell {
        content: rect(x, 20.0, 400.0, 300.0),
        bitmap: size(width, height),
        source: size(width, height),
        dpi_scale: 1.0,
    }
}

fn landscape() -> SyncCell {
    cell_at(10.0, 4000.0, 3000.0)
}

fn portrait() -> SyncCell {
    cell_at(420.0, 3000.0, 4000.0)
}

fn wide() -> SyncCell {
    cell_at(10.0, 6000.0, 1500.0)
}

fn zoomed(cell: &SyncCell, zoom: f64) -> SyncView {
    let mut view = SyncView::fit();
    view.zoom_to(cell, zoom, None);
    view
}

fn close(actual: f64, expected: f64) {
    assert!((actual - expected).abs() < EPS, "{actual} != {expected}");
}

/// The image point (normalised) drawn at `at`.
fn image_point(view: &SyncView, cell: &SyncCell, at: PointD) -> PointD {
    let r = view.image_rect(cell);
    point((at.x - r.x) / r.width, (at.y - r.y) / r.height)
}

/// No gap on an overflowing axis, centred on the others.
fn assert_clamped(view: &SyncView, cell: &SyncCell) {
    let r = view.image_rect(cell);
    let c = cell.content;
    for (start, length, origin, room) in [(r.x, r.width, c.x, c.width), (r.y, r.height, c.y, c.height)] {
        if length > room + 1e-6 {
            assert!(start <= origin + EPS, "gap before: {r:?} in {c:?}");
            assert!(start + length >= origin + room - EPS, "gap after: {r:?} in {c:?}");
        } else {
            close(start, origin + (room - length) / 2.0);
        }
    }
}

#[test]
fn image_rect_fit_is_exactly_the_uniform_stretch_rectangle() {
    let sizes = [
        (4000.0, 3000.0),
        (3000.0, 4000.0),
        (6016.0, 4016.0),
        (1.0, 7.0),
        (37.0, 11.0),
        (100.0, 100.0),
    ];
    let contents = [rect(14.0, 14.0, 373.5, 551.0), rect(0.5, 3.0, 640.0, 97.0)];
    for content in contents {
        for (width, height) in sizes {
            let cell = SyncCell {
                content,
                bitmap: size(width, height),
                source: size(width, height),
                dpi_scale: 1.5,
            };
            // The formula of the compare layer (`shell_viewing::compare::layout::image_above`).
            let scale = f64::min(content.width / width, content.height / height);
            let (w, h) = (width * scale, height * scale);
            let expected = rect(
                content.x + ((content.width - w) / 2.0),
                content.y + ((content.height - h) / 2.0),
                w,
                h,
            );
            assert_eq!(SyncView::fit().image_rect(&cell), expected);
        }
    }
}

#[test]
fn zoom_to_keeps_the_image_point_under_the_cursor() {
    let cell = landscape();
    for cursor in [point(210.0, 170.0), point(60.0, 70.0), point(380.0, 290.0)] {
        let mut view = SyncView::fit();
        for zoom in [1.5, 4.0, 9.0, 3.0] {
            let before = image_point(&view, &cell, cursor);
            assert!(view.zoom_to(&cell, zoom, Some(cursor)));
            let after = image_point(&view, &cell, cursor);
            // Zooming out next to an edge may be moved by the clamp; zooming in never is.
            if zoom > 3.0 || cursor == point(210.0, 170.0) {
                close(after.x, before.x);
                close(after.y, before.y);
            }
            assert_clamped(&view, &cell);
        }
    }
}

#[test]
fn zoom_to_without_a_usable_anchor_zooms_on_the_cell_centre() {
    let cell = landscape();
    for anchor in [None, Some(point(f64::NAN, 5.0)), Some(point(5.0, f64::INFINITY))] {
        let mut view = SyncView::fit();
        assert!(view.zoom_to(&cell, 3.0, anchor));
        assert_eq!(view.centre(), point(0.5, 0.5));
        assert_eq!(view.image_rect(&cell), rect(-390.0, -280.0, 1200.0, 900.0));
    }
}

#[test]
fn zoom_to_cursor_in_the_letterbox_clamps_to_the_edge() {
    let cell = portrait();
    let mut view = SyncView::fit();
    // Left of the fitted portrait photo, inside the cell.
    view.zoom_to(&cell, 4.0, Some(point(425.0, 170.0)));
    assert_clamped(&view, &cell);
    close(view.image_rect(&cell).x, cell.content.x);
}

#[test]
fn zoom_by_multiplies_and_returns_to_fit() {
    let cell = landscape();
    let mut view = SyncView::fit();
    assert!(view.zoom_by(&cell, 2.0, Some(point(60.0, 70.0))));
    assert!(view.zoom_by(&cell, 1.5, None));
    close(view.zoom(), 3.0);
    assert!(view.zoom_by(&cell, 1.0 / 3.0, None));
    close(view.zoom(), 1.0);
    assert_eq!(view.centre(), point(0.5, 0.5));
}

#[test]
fn zoom_to_fit_or_below_resets_the_centre_and_reports_no_change_twice() {
    let cell = landscape();
    let mut view = zoomed(&cell, 4.0);
    view.pan(&cell, point(100.0, 50.0));
    assert!(view.zoom_to(&cell, 1.0, None));
    assert_eq!(view, SyncView::fit());
    assert!(!view.zoom_to(&cell, 1.0, None));
    assert_eq!(SyncView::default(), SyncView::fit());
}

#[test]
fn zoom_limits_follow_the_original_of_the_acting_cell() {
    // Fit is 10 % of the original: 800 % is 80x Fit, 10 % is Fit.
    let cell = landscape();
    close(zoomed(&cell, 1000.0).zoom(), 80.0);
    close(zoomed(&cell, f64::INFINITY).zoom(), 80.0);
    close(zoomed(&cell, 0.01).zoom(), 1.0);
    // A small photo is upscaled at Fit (400 %): 100 % is below Fit, 800 % is 2x Fit.
    let small = cell_at(10.0, 100.0, 75.0);
    close(zoomed(&small, 0.001).zoom(), 0.025);
    close(zoomed(&small, 50.0).zoom(), 2.0);
    // Fit above 800 %: still no zoom beyond Fit.
    let tiny = cell_at(10.0, 20.0, 15.0);
    close(zoomed(&tiny, 50.0).zoom(), 1.0);
}

#[test]
fn zoom_never_moves_against_the_request_when_another_cell_set_it() {
    let large = landscape();
    let small = cell_at(420.0, 100.0, 75.0);
    let mut view = zoomed(&large, 10.0);
    assert!(!view.zoom_by(&small, 1.25, None));
    close(view.zoom(), 10.0);
    assert!(view.zoom_by(&small, 0.5, None));
    close(view.zoom(), 5.0);
}

#[test]
fn a_zoom_that_leaves_the_zoom_unchanged_keeps_the_shared_centre() {
    let large = landscape();
    let small = cell_at(420.0, 75.0, 100.0);
    let mut view = zoomed(&large, 5.0);
    assert!(view.pan(&large, point(1e12, 0.0)));
    let before = view;
    // Past the small photo's own limit: the zoom stays 5x, so the clamp of that cell must not leak to the others.
    assert!(!view.zoom_by(&small, 1.25, Some(point(430.0, 30.0))));
    assert!(!view.zoom_to(&small, 5.0, None));
    assert_eq!(view, before);
}

#[test]
fn zoom_to_ignores_a_zoom_that_is_not_a_positive_number() {
    let cell = landscape();
    let mut view = zoomed(&cell, 4.0);
    let before = view;
    for zoom in [f64::NAN, 0.0, -2.0, f64::NEG_INFINITY] {
        assert!(!view.zoom_to(&cell, zoom, None));
        assert!(!view.zoom_by(&cell, zoom, None));
    }
    assert_eq!(view, before);
}

#[test]
fn actual_size_is_100_percent_of_the_selected_cell_for_all_cells() {
    let selected = landscape();
    let other = cell_at(420.0, 8000.0, 6000.0);
    let mut view = SyncView::fit();
    assert!(view.actual_size(&selected, None));
    close(view.zoom(), 10.0);
    close(view.original_zoom(&selected).unwrap_or(0.0), 1.0);
    close(view.original_zoom(&other).unwrap_or(0.0), 0.5);
    close(view.image_rect(&selected).width, 4000.0);
    close(view.image_rect(&other).width, 4000.0);
}

#[test]
fn actual_size_counts_device_pixels_of_the_original_not_of_the_preview() {
    let mut cell = landscape();
    cell.bitmap = size(1600.0, 1200.0);
    cell.dpi_scale = 2.0;
    let mut view = SyncView::fit();
    assert!(view.actual_size(&cell, Some(point(60.0, 70.0))));
    close(view.image_rect(&cell).width, 2000.0);
    close(view.original_zoom(&cell).unwrap_or(0.0), 1.0);
    // A broken DPI reading counts as 1.0, as in the single view.
    cell.dpi_scale = f64::NAN;
    close(view.original_zoom(&cell).unwrap_or(0.0), 0.5);
}

#[test]
fn actual_size_without_a_known_original_does_nothing() {
    let mut cell = landscape();
    cell.source = size(0.0, 0.0);
    let mut view = SyncView::fit();
    assert!(!view.actual_size(&cell, None));
    assert_eq!(view.original_zoom(&cell), None);
    // Zoom still works, within Fit..8x Fit.
    view.zoom_to(&cell, 100.0, None);
    close(view.zoom(), MAX_ZOOM);
    view.zoom_to(&cell, 0.1, None);
    close(view.zoom(), 1.0);
}

#[test]
fn pan_moves_the_image_with_the_pointer_and_clamps_at_the_edges() {
    let cell = landscape();
    let mut view = zoomed(&cell, 2.0);
    let before = view.image_rect(&cell);
    assert!(view.pan(&cell, point(30.0, -20.0)));
    let after = view.image_rect(&cell);
    close(after.x - before.x, 30.0);
    close(after.y - before.y, -20.0);

    assert!(view.pan(&cell, point(1e12, 1e12)));
    close(view.image_rect(&cell).x, cell.content.x);
    close(view.image_rect(&cell).y, cell.content.y);
    assert!(!view.pan(&cell, point(5.0, 5.0)));
    // No dead zone on the way back.
    assert!(view.pan(&cell, point(-5.0, -5.0)));
    close(view.image_rect(&cell).x, cell.content.x - 5.0);
    close(view.image_rect(&cell).y, cell.content.y - 5.0);
}

#[test]
fn pan_leaves_an_axis_the_acting_cell_cannot_scroll() {
    let tall = portrait();
    let flat = wide();
    let mut view = zoomed(&tall, 3.0);
    view.pan(&tall, point(0.0, 100.0));
    let centre = view.centre();
    // At 3x the wide photo is exactly 300 DIP high in a 300 DIP cell: a vertical drag there must not move the others.
    assert!(view.pan(&flat, point(10.0, 40.0)));
    assert_eq!(view.centre().y, centre.y);
    assert!(view.centre().x < centre.x);
    assert!(!view.pan(&flat, point(0.0, 40.0)));
}

#[test]
fn pan_never_jumps_other_cells_from_an_axis_already_at_the_acting_cells_edge() {
    let (flat, tall) = (landscape(), portrait());
    let mut view = zoomed(&flat, 2.0);
    assert!(view.pan(&flat, point(1e12, 0.0)));
    close(view.centre().x, 0.25);
    // The tall photo scrolls less far: it already shows its own left edge, so dragging further right moves nothing.
    let before = view;
    assert!(!view.pan(&tall, point(5.0, 0.0)));
    assert_eq!(view, before);
    // The other axis of the same drag still moves, without touching the stuck one.
    assert!(view.pan(&tall, point(5.0, 10.0)));
    assert_eq!(view.centre().x, before.centre().x);
    assert!(view.centre().y < before.centre().y);
    // Dragging the other way moves the tall photo, so the shared centre follows what it shows.
    assert!(view.pan(&tall, point(-5.0, 0.0)));
    close(view.centre().x, 400.0 / 900.0 + 5.0 / 450.0);
}

#[test]
fn pan_at_fit_or_with_a_non_finite_delta_does_nothing() {
    let cell = landscape();
    let mut view = SyncView::fit();
    assert!(!view.pan(&cell, point(10.0, 10.0)));
    let mut view_zoomed = zoomed(&cell, 2.0);
    let before = view_zoomed;
    assert!(!view_zoomed.pan(&cell, point(f64::NAN, 1.0)));
    assert!(!view_zoomed.pan(&cell, point(1.0, f64::INFINITY)));
    assert!(!view_zoomed.pan(&cell, point(0.0, 0.0)));
    assert_eq!(view_zoomed, before);
    assert_eq!(view, SyncView::fit());
}

#[test]
fn empty_cells_give_an_empty_rectangle_and_change_nothing() {
    let good = landscape();
    let mut no_bitmap = good;
    no_bitmap.bitmap = size(0.0, 0.0);
    let mut nan_bitmap = good;
    nan_bitmap.bitmap = size(f64::NAN, 10.0);
    let mut no_room = good;
    no_room.content = rect(10.0, 20.0, 0.0, 300.0);
    let mut negative_room = good;
    negative_room.content = rect(10.0, 20.0, 400.0, -1.0);
    let mut nan_origin = good;
    nan_origin.content.x = f64::NAN;
    let mut infinite_bitmap = good;
    infinite_bitmap.bitmap = size(f64::INFINITY, 10.0);
    let mut negative_bitmap = good;
    negative_bitmap.bitmap = size(-4000.0, -3000.0);
    let mut sliver = good;
    sliver.bitmap = size(f64::MAX, f64::MIN_POSITIVE);

    let cells = [
        no_bitmap,
        nan_bitmap,
        no_room,
        negative_room,
        nan_origin,
        infinite_bitmap,
        negative_bitmap,
        sliver,
    ];
    for cell in cells {
        let mut view = zoomed(&good, 4.0);
        let before = view;
        let r = view.image_rect(&cell);
        assert_eq!((r.width, r.height), (0.0, 0.0), "{cell:?}");
        assert!(r.x.is_finite() && r.y.is_finite(), "{cell:?}");
        assert!(!view.zoom_to(&cell, 2.0, None), "{cell:?}");
        assert!(!view.actual_size(&cell, None), "{cell:?}");
        assert!(!view.pan(&cell, point(10.0, 10.0)), "{cell:?}");
        assert_eq!(view, before);
    }
}

#[test]
fn any_sequence_stays_finite_and_clamped_in_photos_of_different_aspect() {
    let cells = [landscape(), portrait(), wide(), cell_at(420.0, 100.0, 75.0)];
    let deltas = [point(73.0, -41.0), point(-900.0, 13.0), point(5.0, 800.0)];
    let zooms = [1.7, 6.0, 0.4, 2.0, 1.05, 30.0];
    let mut view = SyncView::fit();
    let mut step = 0;
    for _ in 0..3 {
        for acting in &cells {
            for &zoom in &zooms {
                let delta = deltas[step % deltas.len()];
                view.zoom_to(acting, zoom, Some(point(delta.x.abs(), delta.y.abs())));
                view.pan(acting, delta);
                step += 1;
                assert!(view.zoom() > 0.0 && view.zoom().is_finite());
                assert!((0.0..=1.0).contains(&view.centre().x) && (0.0..=1.0).contains(&view.centre().y));
                for cell in &cells {
                    let r = view.image_rect(cell);
                    assert!([r.x, r.y, r.width, r.height].iter().all(|v| v.is_finite()));
                    assert_clamped(&view, cell);
                }
            }
        }
    }
}

#[test]
fn a_source_with_one_unknown_side_is_unknown() {
    for source in [size(4000.0, 0.0), size(0.0, 3000.0)] {
        let mut cell = landscape();
        cell.source = source;
        assert_eq!(SyncView::fit().original_zoom(&cell), None, "{source:?}");
    }
}

#[test]
fn overflows_only_beyond_the_tolerance() {
    assert!(!overflows(300.0 + OVERFLOW_TOLERANCE, 300.0));
    assert!(overflows(300.0 + 2.0 * OVERFLOW_TOLERANCE, 300.0));
}
