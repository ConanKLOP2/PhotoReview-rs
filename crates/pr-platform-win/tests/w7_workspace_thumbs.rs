//! Rust-only (workspace plan W7): where a thumbnail lies in its cell, and what the painter keeps uploaded. No window
//! and no GPU: the real cache policy runs on a fake backend.

#[path = "common/overlay_fakes.rs"]
mod overlay_fakes;

use std::any::Any;
use std::cell::Cell as Counter;
use std::rc::Rc;
use std::sync::Arc;

use overlay_fakes::{FakeTextRenderer, RecordingDrawContext};
use pr_app::input::primitives::RectD;
use pr_app::services::render::gpu_image::GpuImage;
use pr_app::workspace::palette::WorkspacePalette;
use pr_app::workspace::panels::filmstrip::Cell;
use pr_app::workspace::scene::{ItemKind, Scene, SceneItem, WidgetId};
use pr_imaging::pixels::{PixelBuffer, PixelLayout};
use pr_platform_win::gfx::com::GfxError;
use pr_platform_win::render::image_cache::policy::{
    BudgetedImageCache, CachedImage, DEFAULT_STRIPE_BYTES, GpuImageBackend, StripeScheduler, StripeToken,
};
use pr_platform_win::shell_workspace::thumbs::{
    INSET, MAX_UPLOADS_PER_FRAME, ThumbnailUploads, paint, paint_selection, picture_rect, visible_pixel_ids,
};

const OWNER: u16 = 7;

struct FakeImage {
    id: i64,
    width: i32,
    height: i32,
    rows: Counter<i32>,
    released: Counter<bool>,
}

impl CachedImage for FakeImage {
    fn pixel_buffer_id(&self) -> i64 {
        self.id
    }
    fn pixel_height(&self) -> i32 {
        self.height
    }
    fn gpu_bytes(&self) -> i64 {
        i64::from(self.width) * i64::from(self.height) * 4
    }
    fn uploaded_rows(&self) -> i32 {
        self.rows.get()
    }
    fn set_uploaded_rows(&self, rows: i32) {
        self.rows.set(rows);
    }
    fn is_complete(&self) -> bool {
        self.rows.get() >= self.height
    }
    fn is_released(&self) -> bool {
        self.released.get()
    }
    fn set_released(&self, released: bool) {
        self.released.set(released);
    }
}

impl GpuImage for FakeImage {
    fn pixel_buffer_id(&self) -> i64 {
        self.id
    }
    fn pixel_width(&self) -> i32 {
        self.width
    }
    fn pixel_height(&self) -> i32 {
        self.height
    }
    fn gpu_bytes(&self) -> i64 {
        CachedImage::gpu_bytes(self)
    }
    fn as_any(&self) -> &dyn Any {
        self
    }
}

#[derive(Default)]
struct FakeBackend {
    uploads: Rc<Counter<usize>>,
}

impl GpuImageBackend for FakeBackend {
    type Image = FakeImage;

    fn upload(&self, pixels: &PixelBuffer, _with_data: bool) -> Result<Rc<FakeImage>, GfxError> {
        self.uploads.set(self.uploads.get() + 1);
        Ok(Rc::new(FakeImage {
            id: pixels.id(),
            width: pixels.width(),
            height: pixels.height(),
            rows: Counter::new(0),
            released: Counter::new(false),
        }))
    }

    fn upload_rows(&self, _: &FakeImage, _: &PixelBuffer, _: i32, _: i32) -> Result<(), GfxError> {
        Ok(())
    }

    fn release(&self, _image: &FakeImage) {}

    fn subscribe_device_recreated(&self, _handler: Box<dyn Fn()>) -> u64 {
        0
    }

    fn unsubscribe_device_recreated(&self, _id: u64) {}
}

struct NoStripes;

impl StripeScheduler for NoStripes {
    fn schedule_stripe(&self, _token: StripeToken) {}
}

/// The production cache policy behind the painter's trait.
struct Uploads {
    cache: Rc<BudgetedImageCache<FakeBackend>>,
    uploads: Rc<Counter<usize>>,
}

impl Uploads {
    fn new(budget: i64) -> Self {
        let backend = FakeBackend::default();
        let uploads = Rc::clone(&backend.uploads);
        let cache = BudgetedImageCache::new(backend, Rc::new(NoStripes), budget, DEFAULT_STRIPE_BYTES).unwrap();
        Self { cache, uploads }
    }
}

impl ThumbnailUploads for Uploads {
    fn is_uploaded(&self, pixel_buffer_id: i64) -> bool {
        self.cache.contains(pixel_buffer_id)
    }
    fn image(&self, pixels: &PixelBuffer) -> Option<Rc<dyn GpuImage>> {
        let image = self.cache.get_or_upload(pixels).ok()?;
        Some(image)
    }
    fn retain(&self, ids: &[i64]) {
        self.cache.retain(ids).unwrap();
    }
}

fn square(index: u32) -> RectD {
    RectD {
        x: f64::from(index) * 100.0,
        y: 0.0,
        width: 92.0,
        height: 92.0,
    }
}

fn cell(index: u32, width: i32) -> Cell {
    let pixels = PixelBuffer::allocate(width, 10, PixelLayout::Pbgra32).unwrap();
    Cell::detached(index, square(index), Some(Arc::new(pixels)))
}

fn scene_of(indices: impl IntoIterator<Item = u32>) -> Scene {
    let mut scene = Scene::default();
    for index in indices {
        scene.push(SceneItem {
            id: WidgetId { owner: OWNER, index },
            rect: square(index),
            kind: ItemKind::Thumbnail {
                path: String::new(),
                selected: false,
                current: false,
                marked: false,
            },
            enabled: true,
        });
    }
    scene
}

/// One frame: the pictures drawn and whether one is left for the next frame.
fn pass(scene: &Scene, cells: &[Cell], uploads: &Uploads) -> (Vec<RectD>, bool) {
    let mut context = RecordingDrawContext::new();
    let mut budget = MAX_UPLOADS_PER_FRAME;
    let waiting = paint(
        &mut context,
        scene,
        OWNER,
        cells,
        uploads,
        &FakeTextRenderer::new(),
        &mut budget,
    );
    (context.images, waiting)
}

/// 30 cells of 400 bytes over a cache for 20 of them.
fn crowded() -> (Scene, Vec<Cell>, Uploads) {
    let cells: Vec<Cell> = (0..30).map(|index| cell(index, 10)).collect();
    (scene_of(0..30), cells, Uploads::new(20 * 400))
}

#[test]
fn retained_cells_over_budget_are_uploaded_once_and_then_stay() {
    let (scene, cells, uploads) = crowded();
    uploads.retain(&visible_pixel_ids(&cells, &[]));

    assert!(pass(&scene, &cells, &uploads).1);
    assert!(pass(&scene, &cells, &uploads).1);
    let (drawn, waiting) = pass(&scene, &cells, &uploads);
    assert_eq!((drawn.len(), waiting, uploads.uploads.get()), (30, false, 30));

    let (drawn, waiting) = pass(&scene, &cells, &uploads);
    assert_eq!((drawn.len(), waiting, uploads.uploads.get()), (30, false, 30));
}

#[test]
fn without_retain_cells_over_budget_never_finish() {
    let (scene, cells, uploads) = crowded();

    for frame in 0..8 {
        assert!(pass(&scene, &cells, &uploads).1, "frame {frame}");
    }
    assert_eq!(uploads.uploads.get(), 8 * MAX_UPLOADS_PER_FRAME);
}

#[test]
fn one_retain_names_the_pictures_of_the_grid_and_of_the_filmstrip() {
    let grid = [cell(0, 10), Cell::detached(1, square(1), None)];
    let film = [cell(2, 10)];
    let id = |cell: &Cell| cell.pixels.as_ref().unwrap().id();

    assert_eq!(visible_pixel_ids(&grid, &film), [id(&grid[0]), id(&film[0])]);
    assert!(visible_pixel_ids(&[], &[]).is_empty());
}

#[test]
fn cells_in_any_order_get_their_own_picture() {
    // The picture of cell `i` is `i + 1` wide, so its place in the cell tells which one it is.
    let cells: Vec<Cell> = [5_u32, 2, 9, 3]
        .into_iter()
        .map(|index| cell(index, i32::try_from(index).unwrap() + 1))
        .collect();
    let uploads = Uploads::new(1 << 20);

    // 0 and 7 have no cell.
    let (drawn, waiting) = pass(&scene_of([0, 2, 3, 5, 7, 9]), &cells, &uploads);

    let expected: Vec<RectD> = [2_u32, 3, 5, 9]
        .into_iter()
        .map(|index| picture_rect(square(index), i32::try_from(index).unwrap() + 1, 10))
        .collect();
    assert_eq!(drawn, expected);
    assert!(!waiting);
}

#[test]
fn the_picture_keeps_its_aspect_inside_the_selection_frame() {
    let cell = RectD {
        x: 10.0,
        y: 20.0,
        width: 92.0,
        height: 92.0,
    };
    let room = 92.0 - 2.0 * INSET;

    let wide = picture_rect(cell, 320, 160);
    assert_eq!((wide.width, wide.height), (room, room / 2.0));
    assert_eq!((wide.x, wide.y), (10.0 + INSET, 20.0 + (92.0 - room / 2.0) / 2.0));

    let tall = picture_rect(cell, 160, 320);
    assert_eq!((tall.width, tall.height), (room / 2.0, room));
    assert_eq!(tall.y, 20.0 + INSET);
}

#[test]
fn the_current_cell_stands_out_among_the_selected_ones() {
    let cell = RectD {
        x: 0.0,
        y: 0.0,
        width: 92.0,
        height: 92.0,
    };
    let palette = WorkspacePalette::default();
    let drawn = |current| {
        let mut context = RecordingDrawContext::new();
        paint_selection(&mut context, cell, current, &palette);
        context
    };

    let (current, other) = (drawn(true), drawn(false));

    assert_eq!(current.strokes, [(cell, palette.text, 2.0)]);
    assert_eq!(other.strokes, [(cell, palette.accent, 2.0)]);
    assert_eq!((current.fills.len(), other.fills.len()), (1, 1), "both are washed");
}
