//! The painter of the second window: the picture that follows or is locked, the locked photo beside the current one, the
//! main window's cells and the caption. `layout` decides what goes where; the painter only carries it out.
//!
//! The Grid content is not drawn here (the canvas only). Overlays of the main window (crop, masks) are not repeated.

use std::cell::{Cell, RefCell};
use std::collections::BTreeSet;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use pr_app::input::primitives::{PointD, RectD, SizeD};
use pr_app::services::render::DrawContext;
use pr_app::services::render::gpu_image::PrefetchStatus;
use pr_app::services::render::surface::ImageTable;
use pr_app::services::render::text::{TextRenderer, TextStyle, TextTrimming};
use pr_app::viewport::render_geometry::{ColorF, color_from_rgb, image_interpolation_from_scaling_quality};
use pr_app::viewport::sync_view::SyncView;
use pr_app::windowing::second_screen::{MainView, follow_view};
use pr_core::model::enums::ScalingQuality;
use pr_imaging::pixels::PixelBuffer;

use super::{MainPictureSnapshot, SecondFrame, SecondFrameContent, SecondPainter};
use crate::host::frame_clock::base::HostFrameClock;
use crate::host::main_window::core::{WindowImageCache, canvas_color};
use crate::host::main_window::viewing::DEFER_UPLOAD_BYTES;
use crate::shell_viewing::compare::{self, CompareFrame, GridFrame};
use crate::shell_viewing::composer::{ComposerOptions, PresentationComposer, PresentationInputs, ScheduleOnUi};

/// A client lower than this (DIP) has no caption.
const CAPTION_MIN_CLIENT_HEIGHT: f64 = 160.0;
/// The widest the caption plate or a message gets, as a share of the client width.
const TEXT_MAX_SHARE: f64 = 0.9;
/// The gap between the caption plate and the left and bottom edges, DIP.
const CAPTION_MARGIN: f64 = 8.0;
const PLATE_PAD_X: f64 = 8.0;
const PLATE_PAD_Y: f64 = 4.0;
const PLATE_RADIUS: f64 = 4.0;
const TEXT_SIZE_DIP: f64 = 14.0;
/// How far the picture's shape may differ from the main photo's (preview rounding) and still take its zoom.
const SHAPE_TOLERANCE: f64 = 0.01;

/// One thing of a frame, in drawing order.
#[derive(Debug, Clone, Copy, PartialEq)]
enum DrawItem {
    /// The picture of `set_picture`.
    Picture { destination: RectD },
    /// The locked photo beside the picture, on a panel with `bottom` DIP free below it.
    Pair { bottom: f64 },
    /// The main window's cells, on the same panel.
    Cells { bottom: f64 },
    /// The caption on its plate at the bottom left.
    Caption { max_text_width: f64 },
    /// The text of an empty frame, in the middle.
    Message { max_text_width: f64 },
}

/// Both sides are positive and the two sizes have the same aspect ratio.
fn same_shape((width, height): (i32, i32), (other_width, other_height): (i32, i32)) -> bool {
    if width <= 0 || height <= 0 || other_width <= 0 || other_height <= 0 {
        return false;
    }
    let ratio = (f64::from(width) * f64::from(other_height)) / (f64::from(height) * f64::from(other_width));
    (ratio - 1.0).abs() <= SHAPE_TOLERANCE
}

/// Fitted in the client, or at the main window's zoom when that is not Fit and shows a photo of the same shape (a locked
/// photo of another shape would be stretched).
fn picture_destination(client: SizeD, dpi: f64, main: Option<&MainPictureSnapshot>, picture: (i32, i32)) -> RectD {
    let zoomed = main.filter(|main| !main.is_fit && same_shape(picture, main.source));
    let view = match zoomed {
        Some(main) => MainView {
            is_fit: false,
            image: main.image,
            client: main.client,
            dpi: main.dpi,
            source: picture,
        },
        None => MainView {
            is_fit: true,
            image: RectD::default(),
            client,
            dpi,
            source: picture,
        },
    };
    follow_view(&view, client, dpi)
}

/// What `frame` shows, given the pixel size of the picture (`None` without one).
fn layout(frame: &SecondFrame, picture: Option<(i32, i32)>) -> Vec<DrawItem> {
    let client = frame.client;
    let mut items = Vec::new();
    if !(client.width > 0.0 && client.height > 0.0) {
        return items;
    }
    let text_width = client.width * TEXT_MAX_SHARE;
    if let SecondFrameContent::Empty(text) = &frame.view {
        if !text.is_empty() {
            items.push(DrawItem::Message {
                max_text_width: text_width,
            });
        }
        return items;
    }
    if matches!(frame.view, SecondFrameContent::Grid) {
        return items;
    }
    let plate_width = text_width.min(client.width - 2.0 * CAPTION_MARGIN);
    let max_text_width = plate_width - 2.0 * PLATE_PAD_X;
    let captioned = frame.caption.as_ref().is_some_and(|caption| !caption.is_empty())
        && client.height >= CAPTION_MIN_CLIENT_HEIGHT
        && max_text_width > 0.0;
    let bottom = if captioned {
        compare::layout::PANEL_BOTTOM_MARGIN
    } else {
        compare::layout::PANEL_MARGIN
    };
    match &frame.view {
        SecondFrameContent::Follow | SecondFrameContent::Locked => {
            if let Some(picture) = picture {
                items.push(DrawItem::Picture {
                    destination: picture_destination(client, frame.dpi, frame.main.as_ref(), picture),
                });
            }
        }
        SecondFrameContent::Pair { .. } => items.push(DrawItem::Pair { bottom }),
        SecondFrameContent::MainCells => {
            let shown = frame
                .cells
                .as_ref()
                .is_some_and(|cells| compare::layout::grid(cells.images.len()).is_some());
            if shown {
                items.push(DrawItem::Cells { bottom });
            }
        }
        SecondFrameContent::Empty(_) | SecondFrameContent::Grid => {}
    }
    if captioned {
        items.push(DrawItem::Caption { max_text_width });
    }
    items
}

/// The caption plate at the bottom left and where its text starts, for a measured text of `size`.
fn caption_plate(client: SizeD, size: SizeD, max_text_width: f64) -> (RectD, PointD) {
    let width = size.width.min(max_text_width) + 2.0 * PLATE_PAD_X;
    let height = size.height + 2.0 * PLATE_PAD_Y;
    let plate = RectD {
        x: CAPTION_MARGIN,
        y: client.height - CAPTION_MARGIN - height,
        width,
        height,
    };
    let origin = PointD {
        x: plate.x + PLATE_PAD_X,
        y: plate.y + PLATE_PAD_Y,
    };
    (plate, origin)
}

fn text_color() -> ColorF {
    color_from_rgb(0xFF, 0xFF, 0xFF, 0xFF)
}

fn plate_color() -> ColorF {
    color_from_rgb(0x00, 0x00, 0x00, 0x99)
}

/// The painter of the second window. A window that passes on the main settings ([`Painter::set_viewing`]) makes it with
/// [`Painter::new`]; [`create`] gives it as the trait object, without them.
pub struct Painter {
    cache: Rc<dyn PrefetchStatus>,
    composer: PresentationComposer,
    text: Rc<dyn TextRenderer>,
    quality: Cell<ScalingQuality>,
    transition: Cell<Option<Duration>>,
    /// The last frame showed the picture, so a crossfade may freeze it.
    picture_shown: Cell<bool>,
    /// The bitmaps of the last frame that the composer does not hold (locked photo, cells).
    others: RefCell<Vec<i64>>,
    disposed: Cell<bool>,
}

impl std::fmt::Debug for Painter {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Painter").finish_non_exhaustive()
    }
}

impl Painter {
    pub fn new(
        cache: Rc<dyn PrefetchStatus>,
        clock: Rc<dyn HostFrameClock>,
        invalidate: Rc<dyn Fn()>,
        schedule_on_ui: ScheduleOnUi,
        text: Rc<dyn TextRenderer>,
    ) -> Self {
        let composer = PresentationComposer::new(
            Rc::clone(&cache),
            clock,
            invalidate,
            schedule_on_ui,
            ComposerOptions::default(),
        );
        Self {
            cache,
            composer,
            text,
            quality: Cell::new(ScalingQuality::HighQuality),
            transition: Cell::new(None),
            picture_shown: Cell::new(false),
            others: RefCell::new(Vec::new()),
            disposed: Cell::new(false),
        }
    }

    /// The main window's settings: its scaling filter and the crossfade of a file change (`crossfade_duration`), `None`
    /// for no transition.
    pub fn set_viewing(&self, quality: ScalingQuality, transition: Option<Duration>) {
        self.quality.set(quality);
        self.transition.set(transition);
    }

    fn draw_caption(&self, context: &mut dyn DrawContext, client: SizeD, caption: &str, max_text_width: f64) {
        let Ok(layout) =
            self.text
                .create_layout(caption, &text_style(), max_text_width, TextTrimming::CharacterEllipsis)
        else {
            return;
        };
        let (plate, origin) = caption_plate(client, layout.size(), max_text_width);
        context.fill_rounded_rectangle(plate, PLATE_RADIUS, plate_color());
        context.push_clip(plate);
        // A failed text leaves the plate empty; the window has no one to tell.
        let _ = context.draw_text(&*layout, origin, text_color());
        let _ = context.pop_clip();
    }

    fn draw_message(&self, context: &mut dyn DrawContext, client: SizeD, message: &str, max_text_width: f64) {
        let Ok(layout) =
            self.text
                .create_layout(message, &text_style(), max_text_width, TextTrimming::CharacterEllipsis)
        else {
            return;
        };
        let size = layout.size();
        let origin = PointD {
            x: (client.width - size.width.min(max_text_width)) / 2.0,
            y: (client.height - size.height) / 2.0,
        };
        let _ = context.draw_text(&*layout, origin, text_color());
    }
}

fn text_style() -> TextStyle {
    TextStyle {
        font_size_dip: TEXT_SIZE_DIP,
        ..TextStyle::default()
    }
}

impl SecondPainter for Painter {
    fn set_picture(&self, picture: Option<Arc<PixelBuffer>>, is_file_change: bool) {
        if self.disposed.get() {
            return;
        }
        if picture.is_none() {
            self.composer.cancel_crossfade();
            self.picture_shown.set(false);
        } else if is_file_change
            && self.picture_shown.get()
            && let Some(duration) = self.transition.get()
        {
            // A refused crossfade is a plain swap.
            let _ = self.composer.begin_crossfade(duration);
        }
        // A refused upload keeps the previous version of the same photo on screen.
        let _ = self.composer.set_incoming(picture, is_file_change, DEFER_UPLOAD_BYTES);
    }

    fn set_proof(&self, on: bool) {
        self.composer.set_proof(on);
    }

    fn take_table_failure(&self) -> bool {
        self.composer.take_table_failure()
    }

    fn draw(&self, context: &mut dyn DrawContext, frame: &SecondFrame) {
        context.clear(canvas_color());
        // Also for the grid thumbnails drawn after this.
        let _ = context.set_image_table(ImageTable::Screen);
        if self.disposed.get() {
            return;
        }
        self.composer.try_promote_pending();
        let picture = self.composer.current().filter(|buffer| !buffer.is_disposed());
        let items = layout(
            frame,
            picture.as_deref().map(|buffer| (buffer.width(), buffer.height())),
        );

        let others: Vec<i64> = match &frame.view {
            SecondFrameContent::Pair { locked } => locked
                .iter()
                .filter(|buffer| !buffer.is_disposed())
                .map(|buffer| buffer.id())
                .collect(),
            SecondFrameContent::MainCells => frame.cells.as_ref().map_or_else(Vec::new, |cells| {
                cells
                    .images
                    .iter()
                    .flatten()
                    .filter(|buffer| !buffer.is_disposed())
                    .map(|buffer| buffer.id())
                    .collect()
            }),
            _ => Vec::new(),
        };
        *self.others.borrow_mut() = others;

        if !items.iter().any(|item| matches!(item, DrawItem::Picture { .. })) {
            self.composer.cancel_crossfade();
        }
        self.picture_shown.set(false);
        let quality = self.quality.get();
        let interpolation = image_interpolation_from_scaling_quality(quality);
        // A device failure leaves the canvas; the surface rebuilds and repaints.
        for item in items {
            match item {
                DrawItem::Picture { destination } => {
                    let inputs = PresentationInputs {
                        viewport: frame.client,
                        main_destination: destination,
                        effective_quality: quality,
                        compare_quality: quality,
                        dpi_scale: frame.dpi,
                        compare_visible: false,
                        compare: CompareFrame::empty(),
                    };
                    let drawn = self.composer.draw(context, &inputs).is_ok_and(|done| done.main_drawn);
                    self.picture_shown.set(drawn);
                }
                DrawItem::Pair { bottom } => {
                    let SecondFrameContent::Pair { locked } = &frame.view else {
                        continue;
                    };
                    let pair = CompareFrame {
                        left: locked.as_deref(),
                        right: picture.as_deref(),
                        left_selected: false,
                        right_selected: false,
                    };
                    self.composer.select_photo_table(context);
                    let _ = compare::draw_synced(
                        &*self.cache,
                        context,
                        frame.client,
                        &pair,
                        interpolation,
                        bottom,
                        SyncView::fit(),
                    );
                    let _ = context.set_image_table(ImageTable::Screen);
                }
                DrawItem::Cells { bottom } => {
                    let Some(cells) = &frame.cells else {
                        continue;
                    };
                    let images: Vec<Option<&PixelBuffer>> = cells.images.iter().map(Option::as_deref).collect();
                    let grid = GridFrame {
                        images: &images,
                        selected: cells.selected,
                    };
                    self.composer.select_photo_table(context);
                    let _ = compare::draw_grid(
                        &*self.cache,
                        context,
                        frame.client,
                        &grid,
                        interpolation,
                        bottom,
                        cells.view,
                    );
                    let _ = context.set_image_table(ImageTable::Screen);
                }
                DrawItem::Caption { max_text_width } => {
                    if let Some(caption) = &frame.caption {
                        self.draw_caption(context, frame.client, caption, max_text_width);
                    }
                }
                DrawItem::Message { max_text_width } => {
                    if let SecondFrameContent::Empty(message) = &frame.view {
                        self.draw_message(context, frame.client, message, max_text_width);
                    }
                }
            }
        }
    }

    fn retained_ids(&self) -> Vec<i64> {
        let mut ids = BTreeSet::new();
        self.composer.collect_retained_ids(&mut ids);
        ids.extend(self.others.borrow().iter().copied());
        ids.into_iter().collect()
    }

    fn clear(&self) {
        self.composer.cancel_crossfade();
        self.composer.set(None);
        self.picture_shown.set(false);
        self.others.borrow_mut().clear();
    }

    fn dispose(&self) {
        self.disposed.set(true);
        self.composer.dispose();
        self.others.borrow_mut().clear();
    }
}

/// The painter over the second window's own GPU `cache`, its frame clock, its repaint request, its UI timer and its text renderer.
pub fn create(
    cache: Rc<WindowImageCache>,
    clock: Rc<dyn HostFrameClock>,
    invalidate: Rc<dyn Fn()>,
    schedule_on_ui: ScheduleOnUi,
    text: Rc<dyn TextRenderer>,
) -> Rc<dyn SecondPainter> {
    Rc::new(Painter::new(cache, clock, invalidate, schedule_on_ui, text))
}

#[cfg(test)]
#[path = "paint_tests.rs"]
mod tests;
