//! Rust-only (C5): layout, hit test and drawing of 2 to 4 compare cells, on a recording context. No GPU, no window.

#[path = "common/viewing_fakes.rs"]
mod viewing_fakes;

use std::sync::Arc;

use pr_app::input::primitives::{PointD, RectD, SizeD};
use pr_app::services::render::RenderError;
use pr_app::viewport::render_geometry::ImageInterpolation;
use pr_app::viewport::sync_view::{SyncCell, SyncView};
use pr_imaging::pixels::{PixelBuffer, PixelLayout};
use pr_platform_win::shell_viewing::compare::{self, CompareSide, GridFrame, layout};
use viewing_fakes::{FakeCache, RecordingContext};

const BOTTOM: f64 = layout::PANEL_BOTTOM_MARGIN;

fn size(width: f64, height: f64) -> SizeD {
    SizeD { width, height }
}

fn rect(x: f64, y: f64, width: f64, height: f64) -> RectD {
    RectD { x, y, width, height }
}

fn borders(client: SizeD, count: usize) -> Vec<RectD> {
    (0..count)
        .map(|index| layout::cell_above(client, count, index, BOTTOM))
        .collect()
}

fn pixels(width: i32, height: i32) -> Arc<PixelBuffer> {
    Arc::new(PixelBuffer::allocate(width, height, PixelLayout::Pbgra32).unwrap())
}

fn draw(
    context: &mut RecordingContext,
    cache: &FakeCache,
    images: &[Option<&PixelBuffer>],
    view: SyncView,
) -> Result<i32, RenderError> {
    let frame = GridFrame {
        images,
        selected: Some(0),
    };
    compare::draw_grid(
        cache,
        context,
        size(1216.0, 800.0),
        &frame,
        ImageInterpolation::Linear,
        BOTTOM,
        view,
    )
}

/// The uniform fit of a `width` x `height` bitmap, centred in `content`.
fn fitted(content: RectD, width: f64, height: f64) -> RectD {
    let scale = (content.width / width).min(content.height / height);
    let (width, height) = (width * scale, height * scale);
    rect(
        content.x + (content.width - width) / 2.0,
        content.y + (content.height - height) / 2.0,
        width,
        height,
    )
}

#[test]
fn grid_is_1x2_1x3_2x2_and_nothing_else() {
    assert_eq!((layout::MIN_CELLS, layout::MAX_CELLS), (2, 4));
    assert_eq!(layout::grid(0), None);
    assert_eq!(layout::grid(1), None);
    assert_eq!(layout::grid(2), Some((2, 1)));
    assert_eq!(layout::grid(3), Some((3, 1)));
    assert_eq!(layout::grid(4), Some((2, 2)));
    assert_eq!(layout::grid(5), None);
}

#[test]
fn two_cells_keep_the_compare_rectangles() {
    let client = size(1216.0, 800.0);
    assert_eq!(
        borders(client, 2),
        [rect(12.0, 12.0, 592.0, 744.0), rect(612.0, 12.0, 592.0, 744.0)]
    );
    assert_eq!(
        layout::content_above(client, CompareSide::Left, BOTTOM),
        rect(14.0, 14.0, 588.0, 740.0)
    );
    assert_eq!(
        layout::cell_content_above(client, 2, 1, BOTTOM),
        rect(614.0, 14.0, 588.0, 740.0)
    );
    assert_eq!(
        layout::border_above(size(f64::NAN, 800.0), CompareSide::Left, BOTTOM).x,
        12.0
    );
}

#[test]
fn three_cells_are_one_row_at_small_and_large_sizes() {
    assert_eq!(
        borders(size(316.0, 240.0), 3),
        [
            rect(12.0, 12.0, 92.0, 184.0),
            rect(112.0, 12.0, 92.0, 184.0),
            rect(212.0, 12.0, 92.0, 184.0),
        ]
    );
    assert_eq!(
        borders(size(1216.0, 800.0), 3),
        [
            rect(12.0, 12.0, 392.0, 744.0),
            rect(412.0, 12.0, 392.0, 744.0),
            rect(812.0, 12.0, 392.0, 744.0),
        ]
    );
    assert_eq!(
        layout::cell_content_above(size(316.0, 240.0), 3, 2, BOTTOM),
        rect(214.0, 14.0, 88.0, 180.0)
    );
}

#[test]
fn four_cells_are_two_by_two_at_small_and_large_sizes() {
    assert_eq!(
        borders(size(320.0, 240.0), 4),
        [
            rect(12.0, 12.0, 144.0, 88.0),
            rect(164.0, 12.0, 144.0, 88.0),
            rect(12.0, 108.0, 144.0, 88.0),
            rect(164.0, 108.0, 144.0, 88.0),
        ]
    );
    assert_eq!(
        borders(size(1216.0, 800.0), 4),
        [
            rect(12.0, 12.0, 592.0, 368.0),
            rect(612.0, 12.0, 592.0, 368.0),
            rect(12.0, 388.0, 592.0, 368.0),
            rect(612.0, 388.0, 592.0, 368.0),
        ]
    );
}

#[test]
fn cells_stay_inside_the_panel_and_do_not_overlap() {
    for (client, bottom) in [
        (size(320.0, 240.0), BOTTOM),
        (size(320.0, 240.0), 120.0),
        (size(1920.0, 1080.0), BOTTOM),
        (size(3840.0, 2160.0), BOTTOM),
    ] {
        let panel = layout::panel_above(client, bottom);
        for count in 2..=4 {
            let cells: Vec<RectD> = (0..count)
                .map(|index| layout::cell_above(client, count, index, bottom))
                .collect();
            for (index, cell) in cells.iter().enumerate() {
                assert!(cell.x >= panel.x && cell.right() <= panel.right());
                assert!(cell.y >= panel.y && cell.bottom() <= panel.bottom());
                let content = layout::cell_content_above(client, count, index, bottom);
                assert!(content.width > 0.0 && content.height > 0.0);
                for other in &cells[index + 1..] {
                    assert!(cell.right() < other.x || cell.bottom() < other.y);
                }
            }
        }
    }
}

#[test]
fn bad_count_or_index_and_empty_panel_give_empty_cells() {
    let client = size(1216.0, 800.0);
    for (count, index) in [(1, 0), (5, 0), (3, 3)] {
        let cell = layout::cell_above(client, count, index, BOTTOM);
        assert_eq!((cell.width, cell.height), (0.0, 0.0));
    }
    let point = PointD { x: 12.0, y: 12.0 };
    assert_eq!(layout::hit_test_cells_above(client, 5, point, BOTTOM), None);
    for count in 2..=4 {
        assert_eq!(
            layout::hit_test_cells_above(SizeD::default(), count, point, BOTTOM),
            None
        );
    }
}

#[test]
fn hit_test_finds_each_of_three_and_four_cells() {
    let client = size(1216.0, 800.0);
    let hit = |count, x, y, bottom| layout::hit_test_cells_above(client, count, PointD { x, y }, bottom);
    for count in [3, 4] {
        for (index, cell) in borders(client, count).iter().enumerate() {
            let centre = (cell.x + cell.width / 2.0, cell.y + cell.height / 2.0);
            assert_eq!(hit(count, centre.0, centre.1, BOTTOM), Some(index));
        }
    }
    assert_eq!(hit(4, 608.0, 200.0, BOTTOM), None);
    assert_eq!(hit(4, 300.0, 384.0, BOTTOM), None);
    assert_eq!(hit(4, 5.0, 5.0, BOTTOM), None);
    assert_eq!(hit(4, 12.0, 12.0, BOTTOM), Some(0));
    assert_eq!(hit(4, 300.0, 700.0, BOTTOM), Some(2));
    assert_eq!(hit(4, 300.0, 700.0, 400.0), None);
}

#[test]
fn hit_test_above_still_maps_to_the_sides() {
    let client = size(1216.0, 800.0);
    let hit = |x| layout::hit_test_above(client, PointD { x, y: 400.0 }, BOTTOM);
    assert_eq!(hit(300.0), Some(CompareSide::Left));
    assert_eq!(hit(900.0), Some(CompareSide::Right));
    assert_eq!(hit(608.0), None);
}

#[test]
fn scenes_of_three_and_four_cells_draw_each_image_fitted_in_reading_order() {
    let image = pixels(40, 30);
    let images = [Some(&*image); 4];
    for count in [3, 4] {
        let mut context = RecordingContext::default();
        let drawn = draw(&mut context, &FakeCache::default(), &images[..count], SyncView::fit()).unwrap();
        assert_eq!(drawn as usize, count);
        let expected: Vec<RectD> = (0..count)
            .map(|index| {
                let content = layout::cell_content_above(size(1216.0, 800.0), count, index, BOTTOM);
                fitted(content, 40.0, 30.0)
            })
            .collect();
        assert_eq!(context.image_rects, expected);
        assert_eq!(context.depth, 0);
        let panel = layout::panel_above(size(1216.0, 800.0), BOTTOM);
        assert_eq!(context.calls[0], format!("fill:{panel:?}"));
        // The panel fill, then per cell four border bars, push, image and pop.
        assert_eq!(context.calls.len(), 1 + 7 * count);
    }
}

#[test]
fn missing_and_disposed_images_keep_the_border_only() {
    let mut disposed = PixelBuffer::allocate(8, 8, PixelLayout::Pbgra32).unwrap();
    disposed.dispose();
    let images = [None, Some(&disposed), None, Some(&disposed)];
    let mut context = RecordingContext::default();
    assert_eq!(
        draw(&mut context, &FakeCache::default(), &images, SyncView::fit()),
        Ok(0)
    );
    assert_eq!(context.calls.len(), 17);
    assert!(context.calls.iter().all(|call| call.starts_with("fill:")));
}

#[test]
fn grid_of_one_or_five_cells_draws_nothing() {
    let image = pixels(8, 8);
    for count in [0, 1, 5] {
        let images = vec![Some(&*image); count];
        let mut context = RecordingContext::default();
        assert_eq!(
            draw(&mut context, &FakeCache::default(), &images, SyncView::fit()),
            Ok(0)
        );
        assert!(context.calls.is_empty());
    }
}

#[test]
fn draw_grid_pops_the_clip_when_the_cache_fails() {
    let image = pixels(8, 8);
    let images = [Some(&*image); 3];
    let mut context = RecordingContext::default();
    let cache = FakeCache { fail: true };
    assert!(draw(&mut context, &cache, &images, SyncView::fit()).is_err());
    assert_eq!(context.depth, 0);
    assert_eq!(context.calls.last().map(String::as_str), Some("pop"));
}

#[test]
fn zoomed_view_grows_every_cell_image() {
    let image = pixels(40, 30);
    let images = [Some(&*image); 4];
    let mut view = SyncView::fit();
    let cell = SyncCell {
        content: layout::cell_content_above(size(1216.0, 800.0), 4, 0, BOTTOM),
        bitmap: size(40.0, 30.0),
        source: size(0.0, 0.0),
        dpi_scale: 1.0,
    };
    assert!(view.zoom_to(&cell, 2.0, None));
    let mut fit = RecordingContext::default();
    draw(&mut fit, &FakeCache::default(), &images, SyncView::fit()).unwrap();
    let mut zoomed = RecordingContext::default();
    draw(&mut zoomed, &FakeCache::default(), &images, view).unwrap();
    assert_eq!(zoomed.image_rects.len(), 4);
    for (small, large) in fit.image_rects.iter().zip(&zoomed.image_rects) {
        assert_eq!(large.width, small.width * 2.0);
        assert_eq!(large.height, small.height * 2.0);
    }
}
