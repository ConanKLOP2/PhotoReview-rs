//! Rust-only, no C# counterpart: the video in the Loupe. Draws the newest picture of the player over the poster, the
//! control bar or the error card on top, and takes the mouse of both.
//!
//! The pictures live in one GPU image that is written again for every frame and made anew only when the size or the
//! device changes. It is written after a pump of the view model, never inside a frame.

use std::cell::{Cell, RefCell};
use std::fmt;
use std::path::Path;
use std::rc::{Rc, Weak};
use std::time::{Duration, Instant};

use pr_app::input::primitives::{PointD, RectD};
use pr_app::services::render::DrawContext;
use pr_app::services::render::text::{TextRenderer, TextStyle, TextTrimming};
use pr_app::services::render::tiled::TiledGpuImage;
use pr_app::video::controller::{PauseReason, PlaybackState};
use pr_app::video::{PauseHandle, VideoFailure, VideoFrame, controls};
use pr_app::viewmodels::main::{ChangeSet, MainViewModel, VideoView};
use pr_app::viewport::render_geometry::{ColorF, ImageInterpolation, color_from_rgb};
use pr_core::catalog::types::is_video_path;
use pr_core::text::dotnet_path::get_file_name;
use pr_imaging::pixels::{PixelBuffer, PixelLayout};
use windows::Win32::Graphics::Direct2D::ID2D1Bitmap1;
use windows::Win32::UI::Shell::{SEE_MASK_FLAG_DDEWAIT, SEE_MASK_FLAG_NO_UI, SHELLEXECUTEINFOW, ShellExecuteExW};
use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
use windows::core::PCWSTR;

use crate::host::contracts::{ShellWindowApi, WindowMessage, WindowMessageHandler};
use crate::host::main_window::MainWindow;
use crate::host::main_window::core::{MainWindowFeature, MainWindowInner, canvas_color};
use crate::render::image_cache::policy::GpuImageBackend;
use crate::render::image_cache::upload::{D2dGpuImageBackend, DEFAULT_GUTTER, ResourcesBitmapDevice};
use crate::shell_input::native::{signed_high_word, signed_low_word};
use crate::shell_overlay::main_window::MainWindowOverlay;
use crate::shell_startup::apartment::StaApartment;
use crate::win32::messages::{
    WM_CAPTURECHANGED, WM_ENABLE, WM_LBUTTONDBLCLK, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEMOVE, WM_SIZE,
};
use crate::win32::structs::Lresult;

/// `wParam` of a `WM_SIZE` for a minimised window.
const SIZE_MINIMIZED: usize = 1;
/// The top of the image area, where the toolbar of the overlay is: a click there is not for the video.
const TOP_MARGIN: f64 = 72.0;
const TEXT_SIZE_DIP: f64 = 14.0;
const PLAY_BADGE: f64 = 64.0;
const TRACK_HEIGHT: f64 = 4.0;
const THUMB_SIZE: f64 = 12.0;
const CARD_MAX_WIDTH: f64 = 520.0;
const CARD_PADDING: f64 = 16.0;
const CARD_LINE_GAP: f64 = 8.0;

fn text_color() -> ColorF {
    color_from_rgb(0xFF, 0xFF, 0xFF, 0xFF)
}

fn plate_color() -> ColorF {
    color_from_rgb(0x00, 0x00, 0x00, 0xB0)
}

fn track_color() -> ColorF {
    color_from_rgb(0xFF, 0xFF, 0xFF, 0x60)
}

/// The pixels of `frame` in a buffer of their own; `None` for a frame whose size does not match its bytes.
pub(crate) fn pixel_buffer(frame: &VideoFrame) -> Option<PixelBuffer> {
    let width = i32::try_from(frame.width).ok()?;
    let height = i32::try_from(frame.height).ok()?;
    let mut buffer = PixelBuffer::allocate(width, height, PixelLayout::Bgr32).ok()?;
    copy_frame(&mut buffer, frame)?;
    Some(buffer)
}

/// Writes the rows of `frame` into `buffer`, which has its size.
fn copy_frame(buffer: &mut PixelBuffer, frame: &VideoFrame) -> Option<()> {
    let row = usize::try_from(frame.width).ok()?.checked_mul(4)?;
    let height = usize::try_from(frame.height).ok()?;
    if row == 0 || frame.pixels.len() < row.checked_mul(height)? {
        return None;
    }
    for (y, source) in (0..buffer.height()).zip(frame.pixels.chunks_exact(row)) {
        buffer.get_row_mut(y).ok()?.get_mut(..row)?.copy_from_slice(source);
    }
    Some(())
}

/// `area` cut at the top of the bottom panels of the overlay (`panel_top`, from the top of `area`), so that the control
/// bar is not under them; the whole `area` when the bar would not fit above it.
fn above_panel(area: RectD, panel_top: Option<f64>) -> RectD {
    match panel_top {
        Some(top) if top >= controls::BAR_HEIGHT && top < area.height => RectD { height: top, ..area },
        _ => area,
    }
}

/// `width` x `height` fitted into `area`, centred.
fn fitted(area: RectD, width: f64, height: f64) -> RectD {
    if width <= 0.0 || height <= 0.0 {
        return area;
    }
    let scale = (area.width / width).min(area.height / height);
    let (width, height) = (width * scale, height * scale);
    RectD {
        x: area.x + (area.width - width) / 2.0,
        y: area.y + (area.height - height) / 2.0,
        width,
        height,
    }
}

/// A length in DIP as device pixels.
fn device_pixels(length: f64, scale: f64) -> u32 {
    let pixels = (length * scale).round();
    if pixels.is_finite() && pixels > 0.0 {
        // Saturates far above any window.
        pixels as u32
    } else {
        0
    }
}

/// Opens the video at `path` in the program registered for it: the default action of the shell, without an error box of
/// its own. Only a video by its full path is opened. Blocking: workers only.
pub fn open_in_default_program(path: &str) -> Result<(), String> {
    if !is_video_path(path) || !Path::new(path).is_absolute() {
        return Err("not a video file".to_owned());
    }
    // Handlers of the shell expect an apartment; a thread that already has one keeps it.
    let _apartment = StaApartment::enter().ok();
    let file: Vec<u16> = path.encode_utf16().chain(Some(0)).collect();
    let mut info = SHELLEXECUTEINFOW {
        // The size of a small structure.
        cbSize: size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_FLAG_NO_UI | SEE_MASK_FLAG_DDEWAIT,
        lpFile: PCWSTR(file.as_ptr()),
        nShow: SW_SHOWNORMAL.0,
        ..Default::default()
    };
    // SAFETY: `info` is a live initialised structure; `file` is NUL-terminated and outlives the call, a null verb asks for
    // the default action and no process handle is asked for.
    unsafe { ShellExecuteExW(&mut info) }.map_err(|error| format!("ShellExecute failed ({})", error.code().0))
}

/// The GPU image the frames are written into.
struct Picture {
    pixels: PixelBuffer,
    image: Rc<TiledGpuImage<ID2D1Bitmap1>>,
    backend: D2dGpuImageBackend<ResourcesBitmapDevice>,
}

impl Drop for Picture {
    fn drop(&mut self) {
        self.backend.release(&self.image);
    }
}

struct VideoFeature {
    inner: Weak<MainWindowInner>,
    text: Rc<dyn TextRenderer>,
    language: String,
    /// What the last pump showed.
    view: RefCell<Option<VideoView>>,
    sequence: Cell<Option<u64>>,
    picture: RefCell<Option<Picture>>,
    epoch: Instant,
    mouse_moved: Cell<Duration>,
    /// A press of ours is down and we hold the capture.
    pressed: Cell<bool>,
    seeking: Cell<bool>,
    /// The button of the error card in the last frame.
    card_button: Cell<Option<RectD>>,
    /// Stops the player while the view model is borrowed.
    pause: RefCell<Option<PauseHandle>>,
    /// A dialog opened while the view model was borrowed: it is told after its next pump.
    dialog_missed: Cell<bool>,
}

impl fmt::Debug for VideoFeature {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("VideoFeature").finish_non_exhaustive()
    }
}

/// Adds the video of the Loupe to `main`. `language` is the code the texts of the error card are written in.
pub fn register(main: &MainWindow, text: Rc<dyn TextRenderer>, language: String) {
    let feature = Rc::new(VideoFeature {
        inner: Rc::downgrade(main.inner()),
        text,
        language,
        view: RefCell::new(None),
        sequence: Cell::new(None),
        picture: RefCell::new(None),
        epoch: Instant::now(),
        mouse_moved: Cell::new(Duration::ZERO),
        pressed: Cell::new(false),
        seeking: Cell::new(false),
        card_button: Cell::new(None),
        pause: RefCell::new(None),
        dialog_missed: Cell::new(false),
    });
    main.window()
        .insert_message_handler_first(Rc::new(Mouse(Rc::downgrade(&feature))));
    main.add_feature(feature);
}

impl VideoFeature {
    fn inner(&self) -> Option<Rc<MainWindowInner>> {
        self.inner.upgrade().filter(|inner| !inner.is_disposed())
    }

    fn area(inner: &MainWindowInner) -> RectD {
        let window = inner.image_window();
        window.area_rect().unwrap_or_else(|| {
            let client = window.client_size_dip();
            RectD {
                x: 0.0,
                y: 0.0,
                width: client.width,
                height: client.height,
            }
        })
    }

    /// The bar's part of the image area.
    fn bar_area(inner: &MainWindowInner, area: RectD) -> RectD {
        let panel_top = inner
            .with_feature::<MainWindowOverlay, _>(|overlay| overlay.overlay().bottom_panels_top())
            .flatten();
        above_panel(area, panel_top)
    }

    /// The overlay, drawn over the video, has an element at `point`. It works in the image area.
    fn overlay_takes(inner: &MainWindowInner, area: RectD, point: PointD) -> bool {
        let point = PointD {
            x: point.x - area.x,
            y: point.y - area.y,
        };
        inner
            .with_feature::<MainWindowOverlay, _>(|overlay| overlay.overlay().hit_test(point))
            .unwrap_or(false)
    }

    /// Runs a view-model call when nobody holds the view model, and applies its changes when there are any: an empty
    /// set would call [`MainWindowFeature::on_changes`] again without end. False when the view model was held.
    fn run(inner: &MainWindowInner, call: impl FnOnce(&mut MainViewModel) -> ChangeSet) -> bool {
        let changes = match inner.view_model().try_borrow_mut() {
            Ok(mut view_model) => call(&mut view_model),
            Err(_) => return false,
        };
        if !changes.is_empty() {
            inner.apply_changes(&changes);
        }
        true
    }

    /// A dialog opens: the video stops, at once even when the view model is held by the call that opens it.
    fn pause_for_dialog(&self) {
        let Some(inner) = self.inner() else {
            return;
        };
        if !Self::run(&inner, |vm| vm.video_pause(PauseReason::Dialog)) {
            self.dialog_missed.set(true);
            let pause = self.pause.borrow().clone();
            if let Some(pause) = pause {
                pause();
            }
        }
    }

    /// Follows the view model: target size, picture and controls. Invalidates when something shown changed; the window
    /// keeps at most one repaint pending.
    fn update(&self) {
        let Some(inner) = self.inner() else {
            return;
        };
        // Cleared first: applying the changes of the pause comes back here.
        if self.dialog_missed.replace(false) && !Self::run(&inner, |vm| vm.video_pause(PauseReason::Dialog)) {
            self.dialog_missed.set(true);
        }
        Self::run(&inner, MainViewModel::video_follow);
        let area = Self::area(&inner);
        let scale = inner.image_window().dpi_scale();
        let (view, frame) = {
            let Ok(mut view_model) = inner.view_model().try_borrow_mut() else {
                return;
            };
            view_model.video_set_target_size(device_pixels(area.width, scale), device_pixels(area.height, scale));
            let pause = view_model.video_pause_handle();
            drop(self.pause.replace(pause));
            (view_model.video_view(), view_model.video_frame())
        };
        let sequence = frame.as_ref().map(|(sequence, _)| *sequence);
        let new_picture = self.sequence.replace(sequence) != sequence;
        if new_picture {
            match frame {
                Some((_, frame)) => self.upload(&inner, &frame),
                None => drop(self.picture.take()),
            }
        }
        let changed = *self.view.borrow() != view;
        if changed {
            *self.view.borrow_mut() = view;
        }
        if changed || new_picture {
            inner.image_window().invalidate();
        }
    }

    fn upload(&self, inner: &MainWindowInner, frame: &VideoFrame) {
        let Some(resources) = inner.device_resources() else {
            return;
        };
        let mut picture = self.picture.borrow_mut();
        let same = picture.as_mut().is_some_and(|picture| {
            i64::from(picture.pixels.width()) == i64::from(frame.width)
                && i64::from(picture.pixels.height()) == i64::from(frame.height)
                && picture.image.is_drawable(resources.generation())
        });
        if same && let Some(picture) = picture.as_mut() {
            if copy_frame(&mut picture.pixels, frame).is_some() {
                let height = picture.pixels.height();
                if let Err(error) = picture.backend.upload_rows(&picture.image, &picture.pixels, 0, height) {
                    inner
                        .log()
                        .error("The video picture could not be uploaded", Some(&error));
                }
            }
            return;
        }
        // The old bitmap goes before the new one is made.
        *picture = None;
        let Some(pixels) = pixel_buffer(frame) else {
            return;
        };
        let backend = D2dGpuImageBackend::new(ResourcesBitmapDevice::new(resources), None, DEFAULT_GUTTER);
        match backend.upload(&pixels, true) {
            Ok(image) => {
                image.set_uploaded_rows(pixels.height());
                *picture = Some(Picture { pixels, image, backend });
            }
            Err(error) => inner
                .log()
                .error("The video picture could not be uploaded", Some(&error)),
        }
    }

    fn bar_layout(&self, area: RectD, duration: Duration) -> controls::ControlsLayout {
        let time_width = self
            .layout_text(&controls::widest_time_text(duration), area.width)
            .map_or(0.0, |layout| layout.size().width);
        controls::layout(area, time_width)
    }

    fn layout_text(&self, text: &str, max_width: f64) -> Option<Box<dyn pr_app::services::render::text::TextLayout>> {
        let style = TextStyle {
            font_size_dip: TEXT_SIZE_DIP,
            ..TextStyle::default()
        };
        self.text
            .create_layout(text, &style, max_width, TextTrimming::CharacterEllipsis)
            .ok()
    }

    /// `text` in the middle of `bounds`.
    fn draw_centred(&self, context: &mut dyn DrawContext, text: &str, bounds: RectD) {
        let Some(layout) = self.layout_text(text, bounds.width) else {
            return;
        };
        let size = layout.size();
        let origin = PointD {
            x: bounds.x + (bounds.width - size.width.min(bounds.width)) / 2.0,
            y: bounds.y + (bounds.height - size.height) / 2.0,
        };
        // A failed text leaves the plate empty; there is nobody to tell.
        let _ = context.draw_text(&*layout, origin, text_color());
    }

    fn draw_bar(&self, context: &mut dyn DrawContext, area: RectD, view: &VideoView) {
        let layout = self.bar_layout(area, view.duration);
        context.fill_rectangle(layout.bar, plate_color());
        let playing = view.state == PlaybackState::Playing;
        self.draw_centred(
            context,
            if playing { "\u{275A}\u{275A}" } else { "\u{25B6}" },
            layout.play,
        );
        self.draw_centred(context, if view.muted { "\u{2715}" } else { "\u{266A}" }, layout.mute);
        if let Some(open) = layout.open {
            self.draw_centred(context, "\u{2197}", open);
        }
        let middle = layout.seek.y + layout.seek.height / 2.0;
        let thumb = layout.thumb_x(view.position, view.duration);
        let track = RectD {
            x: layout.seek.x,
            y: middle - TRACK_HEIGHT / 2.0,
            width: layout.seek.width,
            height: TRACK_HEIGHT,
        };
        context.fill_rectangle(track, track_color());
        context.fill_rectangle(
            RectD {
                width: (thumb - track.x).max(0.0),
                ..track
            },
            text_color(),
        );
        context.fill_rounded_rectangle(
            RectD {
                x: thumb - THUMB_SIZE / 2.0,
                y: middle - THUMB_SIZE / 2.0,
                width: THUMB_SIZE,
                height: THUMB_SIZE,
            },
            THUMB_SIZE / 2.0,
            text_color(),
        );
        if let Some(time) = layout.time {
            self.draw_centred(context, &controls::time_text(view.position, view.duration), time);
        }
    }

    fn draw_card(&self, context: &mut dyn DrawContext, area: RectD, view: &VideoView, failure: VideoFailure) {
        let card = controls::error_card(&self.language, get_file_name(&view.path), failure, &view.codec);
        let open = pr_app::localization::video_texts::open_externally(&self.language);
        let mut lines = vec![card.message];
        lines.extend(card.codec);
        lines.extend(card.hint);
        lines.push(open);
        let width = (area.width * 0.9).min(CARD_MAX_WIDTH);
        let line = TEXT_SIZE_DIP * 2.0;
        let count = lines.len() as f64;
        let height = count * line + (count - 1.0) * CARD_LINE_GAP + 2.0 * CARD_PADDING;
        let plate = RectD {
            x: area.x + (area.width - width) / 2.0,
            y: area.y + (area.height - height) / 2.0,
            width,
            height,
        };
        context.fill_rounded_rectangle(plate, 8.0, plate_color());
        let mut row = RectD {
            x: plate.x + CARD_PADDING,
            y: plate.y + CARD_PADDING,
            width: (plate.width - 2.0 * CARD_PADDING).max(0.0),
            height: line,
        };
        let last = lines.len() - 1;
        for (index, text) in lines.iter().enumerate() {
            if index == last {
                context.draw_rectangle(row, track_color(), 1.0);
                self.card_button.set(Some(row));
            }
            self.draw_centred(context, text, row);
            row.y += line + CARD_LINE_GAP;
        }
    }

    fn controls_visible(&self, view: &VideoView) -> bool {
        controls::visible(view.state, view.dragging, self.epoch.elapsed(), self.mouse_moved.get())
    }

    /// The left button went down at `point` (client DIP); true when it is ours.
    fn press(&self, point: PointD) -> bool {
        let Some(inner) = self.inner() else {
            return false;
        };
        let Some(view) = self.view.borrow().clone() else {
            return false;
        };
        let area = Self::area(&inner);
        if !area.contains(point) || Self::overlay_takes(&inner, area, point) {
            return false;
        }
        if matches!(view.state, PlaybackState::Failed(_)) {
            let button = self.card_button.get().is_some_and(|button| button.contains(point));
            if button {
                inner.update_view_model(MainViewModel::video_open_externally);
            }
            return button;
        }
        if self.controls_visible(&view) {
            let layout = self.bar_layout(Self::bar_area(&inner, area), view.duration);
            match layout.hit(point) {
                Some(controls::ControlHit::Play) => {
                    inner.update_view_model(MainViewModel::video_toggle_play);
                    return true;
                }
                Some(controls::ControlHit::Mute) => {
                    inner.update_view_model(MainViewModel::video_toggle_mute);
                    return true;
                }
                Some(controls::ControlHit::Open) => {
                    inner.update_view_model(MainViewModel::video_open_externally);
                    return true;
                }
                Some(controls::ControlHit::Seek) => {
                    self.seeking.set(true);
                    let target = layout.time_at(point.x, view.duration);
                    inner.update_view_model(|vm| vm.video_seek_begin(target));
                    return true;
                }
                Some(controls::ControlHit::Bar) => return true,
                None => {}
            }
        }
        if point.y < area.y + TOP_MARGIN {
            return false;
        }
        inner.update_view_model(MainViewModel::video_toggle_play);
        true
    }

    fn moved(&self, point: PointD) {
        let Some(inner) = self.inner() else {
            return;
        };
        let Some(view) = self.view.borrow().clone() else {
            return;
        };
        let shown = self.controls_visible(&view);
        self.mouse_moved.set(self.epoch.elapsed());
        if self.seeking.get() {
            let layout = self.bar_layout(Self::bar_area(&inner, Self::area(&inner)), view.duration);
            let target = layout.time_at(point.x, view.duration);
            inner.update_view_model(|vm| vm.video_seek_drag(target));
        } else if !shown && self.controls_visible(&view) {
            inner.image_window().invalidate();
        }
    }

    fn end_seek(&self) {
        if self.seeking.replace(false)
            && let Some(inner) = self.inner()
        {
            inner.update_view_model(MainViewModel::video_seek_end);
        }
    }
}

impl MainWindowFeature for VideoFeature {
    fn name(&self) -> &'static str {
        "video"
    }

    fn release_renderer(&self) {
        drop(self.picture.take());
        self.sequence.set(None);
    }

    fn dispose(&self) {
        self.release_renderer();
    }

    fn draw_underlay(&self, context: &mut dyn DrawContext) {
        self.card_button.set(None);
        let view = self.view.borrow();
        let (Some(view), Some(inner)) = (view.as_ref(), self.inner()) else {
            return;
        };
        let area = Self::area(&inner);
        if view.state != PlaybackState::Idle
            && let Some(picture) = self.picture.borrow().as_ref()
        {
            // Opaque: a zoomed or panned poster does not show around the video.
            context.fill_rectangle(area, canvas_color());
            let destination = fitted(
                area,
                f64::from(picture.pixels.width()),
                f64::from(picture.pixels.height()),
            );
            context.draw_image(&*picture.image, destination, None, ImageInterpolation::Linear, 1.0);
        }
        match view.state {
            PlaybackState::Failed(failure) => self.draw_card(context, area, view, failure),
            PlaybackState::Idle => {
                let badge = RectD {
                    x: area.x + (area.width - PLAY_BADGE) / 2.0,
                    y: area.y + (area.height - PLAY_BADGE) / 2.0,
                    width: PLAY_BADGE,
                    height: PLAY_BADGE,
                };
                context.fill_rounded_rectangle(badge, PLAY_BADGE / 2.0, plate_color());
                self.draw_centred(context, "\u{25B6}", badge);
            }
            _ if self.controls_visible(view) => self.draw_bar(context, Self::bar_area(&inner, area), view),
            _ => {}
        }
    }

    fn on_changes(&self, _changes: &ChangeSet) {
        self.update();
    }

    fn on_image_area_changed(&self) {
        self.update();
    }

    fn as_any(&self) -> &dyn std::any::Any {
        self
    }
}

/// The mouse, and what pauses the video from outside: a minimised window and a dialog.
struct Mouse(Weak<VideoFeature>);

impl WindowMessageHandler for Mouse {
    fn try_handle(&self, message: &WindowMessage) -> Option<Lresult> {
        let feature = self.0.upgrade()?;
        let point = || {
            let scale = feature.inner().map_or(1.0, |inner| inner.image_window().dpi_scale());
            let scale = if scale > 0.0 { scale } else { 1.0 };
            PointD {
                x: f64::from(signed_low_word(message.lparam)) / scale,
                y: f64::from(signed_high_word(message.lparam)) / scale,
            }
        };
        match message.msg {
            WM_LBUTTONDOWN | WM_LBUTTONDBLCLK => {
                let inner = feature.inner()?;
                if inner.image_window().has_pointer_capture() || !feature.press(point()) {
                    return None;
                }
                feature.pressed.set(true);
                inner.image_window().capture_pointer();
                Some(0)
            }
            WM_LBUTTONUP => {
                if !feature.pressed.replace(false) {
                    return None;
                }
                feature.end_seek();
                if let Some(inner) = feature.inner() {
                    inner.image_window().release_pointer();
                }
                Some(0)
            }
            WM_MOUSEMOVE => {
                feature.moved(point());
                feature.pressed.get().then_some(0)
            }
            WM_CAPTURECHANGED => {
                if feature.pressed.replace(false) {
                    feature.end_seek();
                }
                None
            }
            WM_SIZE if message.wparam == SIZE_MINIMIZED => {
                if let Some(inner) = feature.inner() {
                    VideoFeature::run(&inner, |vm| vm.video_pause(PauseReason::Minimized));
                }
                None
            }
            WM_ENABLE if message.wparam == 0 => {
                feature.pause_for_dialog();
                None
            }
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;

    #[test]
    fn a_frame_is_copied_row_by_row_into_a_buffer_of_its_size() {
        let frame = VideoFrame {
            pixels: Arc::new((0..24).collect()),
            width: 3,
            height: 2,
            generation: 1,
        };
        let buffer = pixel_buffer(&frame).unwrap_or_else(|| panic!("a buffer"));
        assert_eq!(&buffer.get_row(1).unwrap_or_default()[..12], &frame.pixels[12..24]);
        let short = VideoFrame {
            pixels: Arc::new(vec![0; 23]),
            ..frame
        };
        assert!(pixel_buffer(&short).is_none());
    }

    #[test]
    fn only_a_video_by_its_full_path_is_handed_to_the_shell() {
        // Refused before the shell is called.
        assert!(open_in_default_program(r"C:\videos\a.exe").is_err());
        assert!(open_in_default_program("a.mp4").is_err());
    }

    #[test]
    fn the_bar_stays_above_the_bottom_panels_when_they_leave_room() {
        let area = RectD {
            x: 10.0,
            y: 20.0,
            width: 800.0,
            height: 600.0,
        };
        assert_eq!(above_panel(area, Some(500.0)), RectD { height: 500.0, ..area });
        assert_eq!(above_panel(area, None), area);
        assert_eq!(above_panel(area, Some(700.0)), area);
        assert_eq!(above_panel(area, Some(10.0)), area);
    }

    #[test]
    fn the_picture_is_fitted_and_centred() {
        let area = RectD {
            x: 10.0,
            y: 20.0,
            width: 200.0,
            height: 100.0,
        };
        assert_eq!(
            fitted(area, 100.0, 100.0),
            RectD {
                x: 60.0,
                y: 20.0,
                width: 100.0,
                height: 100.0
            }
        );
        assert_eq!(device_pixels(100.0, 1.5), 150);
        assert_eq!(device_pixels(-1.0, 1.0), 0);
    }
}
