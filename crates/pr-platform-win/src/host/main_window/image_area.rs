//! Rust-only (no C# twin): the image area of the workspace layout, the part of the client that the photo, its scroll bars and the overlay use.
//!
//! [`ImageAreaWindow`] stands in front of the shell window for everything that works in image space (viewport, scroll bars, input, menus, overlay):
//! the client size becomes the area size and incoming points become relative to the area origin. Drawing goes the other way through
//! [`OffsetDrawContext`]. The window's own concerns (surface, swap chain, decode box, startup prediction) keep the real client.
//!
//! With no area set (the Classic layout, and today's production state) every call forwards unchanged and nothing is wrapped or clipped.

use std::cell::RefCell;
use std::rc::Rc;

use pr_app::input::primitives::{PointD, RectD, SizeD};
use pr_app::services::render::surface::ImageTable;
use pr_app::services::render::{
    ColorF, DrawContext, GpuImage, ImageInterpolation, OrientedDrawContext, RenderError, TextLayout,
};
use pr_imaging::pixels::PixelBuffer;

use super::core::{MainWindow, MainWindowFeature, MainWindowInner};
use crate::host::contracts::{
    ClosingHandler, EventHandlerId, ShellCursor, ShellWindowApi, ShellWindowEvent, WindowEventHandler,
    WindowMessageHandler,
};
use crate::host::error::HostError;
use crate::win32::structs::Hwnd;

/// `(real client size in DIP, dpi scale) -> area in client DIP`.
///
/// It is called during paint, hit tests and modal commands (a modal command holds the view model for its whole message loop), so it must be pure
/// and must not borrow the view model or the viewer. The area origin must lie on a device pixel; it is not snapped here.
pub type ImageAreaFn = Rc<dyn Fn(SizeD, f64) -> RectD>;

/// The shell window as the image-space parts see it.
pub struct ImageAreaWindow {
    inner: Rc<dyn ShellWindowApi>,
    area: RefCell<Option<ImageAreaFn>>,
}

impl std::fmt::Debug for ImageAreaWindow {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ImageAreaWindow")
            .field("has_area", &self.area.borrow().is_some())
            .finish_non_exhaustive()
    }
}

impl ImageAreaWindow {
    /// No area: the whole client.
    pub fn new(inner: Rc<dyn ShellWindowApi>) -> Self {
        Self {
            inner,
            area: RefCell::new(None),
        }
    }

    /// Sets or removes the area function. Only stores it: see `MainWindow::image_area_changed`.
    pub fn set_area(&self, area: Option<ImageAreaFn>) {
        // The old function is dropped outside the borrow.
        let old = self.area.replace(area);
        drop(old);
    }

    /// The area for the current client and DPI; `None` when no area is set. A non-finite coordinate is 0; a negative or non-finite size is 0.
    pub fn area_rect(&self) -> Option<RectD> {
        let area = self.area.borrow().clone()?;
        let rect = area(self.inner.client_size_dip(), self.inner.dpi_scale());
        let coordinate = |value: f64| if value.is_finite() { value } else { 0.0 };
        let length = |value: f64| if value.is_finite() && value > 0.0 { value } else { 0.0 };
        Some(RectD {
            x: coordinate(rect.x),
            y: coordinate(rect.y),
            width: length(rect.width),
            height: length(rect.height),
        })
    }

    /// The area origin in client DIP; `(0, 0)` when no area is set.
    pub fn origin(&self) -> PointD {
        self.area_rect()
            .map_or(PointD { x: 0.0, y: 0.0 }, |area| PointD { x: area.x, y: area.y })
    }

    /// A real client point made relative to the area; unchanged when no area is set.
    fn to_area(&self, point: PointD) -> PointD {
        match self.area_rect() {
            Some(area) => PointD {
                x: point.x - area.x,
                y: point.y - area.y,
            },
            None => point,
        }
    }
}

impl ShellWindowApi for ImageAreaWindow {
    fn hwnd(&self) -> Hwnd {
        self.inner.hwnd()
    }
    fn dpi_scale(&self) -> f64 {
        self.inner.dpi_scale()
    }
    fn client_size_dip(&self) -> SizeD {
        match self.area_rect() {
            Some(area) => SizeD {
                width: area.width,
                height: area.height,
            },
            None => self.inner.client_size_dip(),
        }
    }
    fn is_active(&self) -> bool {
        self.inner.is_active()
    }
    fn is_loaded(&self) -> bool {
        self.inner.is_loaded()
    }
    fn subscribe(&self, event: ShellWindowEvent, handler: WindowEventHandler) -> EventHandlerId {
        self.inner.subscribe(event, handler)
    }
    fn subscribe_closing(&self, handler: ClosingHandler) -> EventHandlerId {
        self.inner.subscribe_closing(handler)
    }
    fn unsubscribe(&self, id: EventHandlerId) {
        self.inner.unsubscribe(id);
    }
    /// The same `Rc` goes through: `ShellWindow::remove_message_handler` finds a handler by identity.
    fn add_message_handler(&self, handler: Rc<dyn WindowMessageHandler>) {
        self.inner.add_message_handler(handler);
    }
    fn insert_message_handler_first(&self, handler: Rc<dyn WindowMessageHandler>) {
        self.inner.insert_message_handler_first(handler);
    }
    fn is_destroyed(&self) -> bool {
        self.inner.is_destroyed()
    }
    fn invalidate(&self) {
        self.inner.invalidate();
    }
    fn set_title(&self, title: &str) -> Result<(), HostError> {
        self.inner.set_title(title)
    }
    fn set_cursor(&self, cursor: ShellCursor) {
        self.inner.set_cursor(cursor);
    }
    fn capture_pointer(&self) {
        self.inner.capture_pointer();
    }
    fn release_pointer(&self) {
        self.inner.release_pointer();
    }
    fn has_pointer_capture(&self) -> bool {
        self.inner.has_pointer_capture()
    }
    fn screen_to_client_dip(&self, screen_pixel: PointD) -> PointD {
        self.to_area(self.inner.screen_to_client_dip(screen_pixel))
    }
    fn client_pixel_to_dip(&self, x: i32, y: i32) -> PointD {
        self.to_area(self.inner.client_pixel_to_dip(x, y))
    }
    fn close(&self) {
        self.inner.close();
    }
}

/// A draw context in image space: every destination is moved by the area origin. `clear` still clears the whole surface, and source rectangles are in
/// image pixels, so neither moves.
pub struct OffsetDrawContext<'a> {
    inner: &'a mut dyn DrawContext,
    origin: PointD,
}

impl std::fmt::Debug for OffsetDrawContext<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OffsetDrawContext")
            .field("origin", &self.origin)
            .finish_non_exhaustive()
    }
}

impl OffsetDrawContext<'_> {
    fn rect(&self, rect: RectD) -> RectD {
        RectD {
            x: rect.x + self.origin.x,
            y: rect.y + self.origin.y,
            width: rect.width,
            height: rect.height,
        }
    }

    fn point(&self, point: PointD) -> PointD {
        PointD {
            x: point.x + self.origin.x,
            y: point.y + self.origin.y,
        }
    }
}

impl DrawContext for OffsetDrawContext<'_> {
    fn clear(&mut self, color: ColorF) {
        self.inner.clear(color);
    }
    fn draw_image(
        &mut self,
        image: &dyn GpuImage,
        destination: RectD,
        source_pixels: Option<RectD>,
        interpolation: ImageInterpolation,
        opacity: f32,
    ) {
        let destination = self.rect(destination);
        self.inner
            .draw_image(image, destination, source_pixels, interpolation, opacity);
    }
    fn set_image_table(&mut self, table: ImageTable) -> Result<(), RenderError> {
        self.inner.set_image_table(table)
    }
    fn fill_rectangle(&mut self, rect: RectD, color: ColorF) {
        let rect = self.rect(rect);
        self.inner.fill_rectangle(rect, color);
    }
    fn fill_rounded_rectangle(&mut self, rect: RectD, radius: f64, color: ColorF) {
        let rect = self.rect(rect);
        self.inner.fill_rounded_rectangle(rect, radius, color);
    }
    fn draw_rectangle(&mut self, rect: RectD, color: ColorF, stroke_width: f64) {
        let rect = self.rect(rect);
        self.inner.draw_rectangle(rect, color, stroke_width);
    }
    fn draw_text(&mut self, layout: &dyn TextLayout, origin: PointD, color: ColorF) -> Result<(), RenderError> {
        let origin = self.point(origin);
        self.inner.draw_text(layout, origin, color)
    }
    fn push_clip(&mut self, rect: RectD) {
        let rect = self.rect(rect);
        self.inner.push_clip(rect);
    }
    fn pop_clip(&mut self) -> Result<(), RenderError> {
        self.inner.pop_clip()
    }
    fn push_opacity(&mut self, opacity: f32) {
        self.inner.push_opacity(opacity);
    }
    fn pop_opacity(&mut self) -> Result<(), RenderError> {
        self.inner.pop_opacity()
    }
    fn try_read_pixels(&mut self) -> Result<Option<PixelBuffer>, RenderError> {
        self.inner.try_read_pixels()
    }
    fn as_oriented(&mut self) -> Option<&mut dyn OrientedDrawContext> {
        if self.inner.as_oriented().is_some() {
            Some(self)
        } else {
            None
        }
    }
}

impl OrientedDrawContext for OffsetDrawContext<'_> {
    fn draw_image_oriented(
        &mut self,
        image: &dyn GpuImage,
        destination: RectD,
        exif_orientation: i32,
        source_pixels: Option<RectD>,
        interpolation: ImageInterpolation,
        opacity: f32,
    ) {
        let destination = self.rect(destination);
        // `as_oriented` hands this context out only when the inner one can draw oriented images.
        if let Some(inner) = self.inner.as_oriented() {
            inner.draw_image_oriented(
                image,
                destination,
                exif_orientation,
                source_pixels,
                interpolation,
                opacity,
            );
        }
    }
}

/// Runs `draw` in image space. `None`: on `context` itself, no clip. `Some(area)`: clipped to the area and moved to its origin.
pub fn draw_in_area(context: &mut dyn DrawContext, area: Option<RectD>, draw: impl FnOnce(&mut dyn DrawContext)) {
    let Some(area) = area else {
        draw(context);
        return;
    };
    context.push_clip(area);
    draw(&mut OffsetDrawContext {
        inner: &mut *context,
        origin: PointD { x: area.x, y: area.y },
    });
    // The clip was pushed above; a failure would only surface at `EndDraw`, which reports it.
    let _ = context.pop_clip();
}

/// Rust-only (W8): a frame counts as showing the image when it drew it, or when the photo is hidden (the grid) and there
/// is one: nothing may wait for a frame that will never come.
pub fn frame_shows_image(drawn: bool, hidden: bool, has_image: bool) -> bool {
    drawn || (hidden && has_image)
}

/// The layers of one frame: the photo (with its scroll bars) in image space, then every feature's underlay in client space, then every feature in registration order, each in its own space
/// (`MainWindowFeature::draws_in_window_space`). `photo` returns `false` when the frame failed: no feature draws then.
pub fn draw_layers(
    context: &mut dyn DrawContext,
    area: Option<RectD>,
    photo: impl FnOnce(&mut dyn DrawContext) -> bool,
    features: &[Rc<dyn MainWindowFeature>],
) {
    let mut drawn = true;
    draw_in_area(context, area, |context| drawn = photo(context));
    if !drawn {
        return;
    }
    for feature in features {
        feature.draw_underlay(context);
    }
    for feature in features {
        if feature.draws_in_window_space() {
            feature.draw_overlay(context);
        } else {
            draw_in_area(context, area, |context| feature.draw_overlay(context));
        }
    }
}

impl MainWindowInner {
    /// The window as the image-space parts see it.
    pub(crate) fn image_window(&self) -> &Rc<ImageAreaWindow> {
        &self.area_window
    }

    /// The body of [`MainWindow::set_photo_hidden`].
    pub(crate) fn set_photo_hidden(&self, hidden: bool) {
        if self.photo_hidden.replace(hidden) == hidden {
            return;
        }
        if hidden && let Some(composer) = self.current_composer() {
            composer.cancel_crossfade();
        }
        self.window.invalidate();
    }

    /// Sets or removes the colour behind the photo that replaces the theme's canvas.
    pub(crate) fn set_canvas_override(&self, color: Option<ColorF>) {
        self.canvas_override.set(color);
    }

    /// Tells the features that the image area is about to change.
    pub(crate) fn image_area_changing(&self) {
        for feature in self.feature_snapshot() {
            feature.on_image_area_changing();
        }
    }

    /// The body of [`MainWindow::image_area_changed`].
    pub(crate) fn image_area_changed(&self) {
        if self.disposed.get() {
            return;
        }
        if let Some(composer) = self.current_composer() {
            composer.cancel_crossfade();
        }
        self.update_fit_size();
        self.viewport.invalidate_layout();
        for feature in self.feature_snapshot() {
            feature.on_image_area_changed();
        }
        self.window.invalidate();
    }
}

impl MainWindow {
    /// The window as the image-space parts see it (the overlay attaches to this one).
    pub fn image_window(&self) -> Rc<ImageAreaWindow> {
        Rc::clone(&self.inner.area_window)
    }

    /// Sets the image area (`None` = the whole client). Only stores it: call [`image_area_changed`](Self::image_area_changed) afterwards.
    pub fn set_image_area(&self, area: Option<ImageAreaFn>) {
        self.inner.area_window.set_area(area);
    }

    /// Stops (or resumes) drawing the photo and its scroll bars.
    pub fn set_photo_hidden(&self, hidden: bool) {
        self.inner.set_photo_hidden(hidden);
    }

    /// The image area moved or changed size: the crossfade ends, Fit and the layout follow the new area and the features are told. The decode box
    /// comes from the real client, so it does not change and nothing is decoded again. Never call it while a view-model or viewer borrow is held.
    pub fn image_area_changed(&self) {
        self.inner.image_area_changed();
    }
}
