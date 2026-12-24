//! Rust-only (no C# twin): the image area of the main window (`host::main_window::image_area`): the window adapter, the offset draw context, the
//! frame layers, the viewport and scroll bars over the adapter, and the tooltip offset. Fakes only; no window, no delays.
#![cfg(windows)]

#[path = "common/viewing_fakes.rs"]
mod viewing_fakes;
#[path = "common/viewing_scrollbars_fixture.rs"]
mod viewing_scrollbars_fixture;

use std::any::Any;
use std::cell::{Cell, RefCell};
use std::rc::Rc;

use pr_app::input::primitives::{PointD, RectD, SizeD};
use pr_app::services::render::{
    ColorF, DrawContext, GpuImage, ImageInterpolation, OrientedDrawContext, RenderError, TextLayout,
};
use pr_app::theme::Theme;
use pr_app::viewport::render_geometry::color_from_rgb;
use pr_app::viewport::types::ViewerStretchMode;
use pr_imaging::pixels::PixelBuffer;
use pr_platform_win::host::contracts::{ShellWindowApi, WindowMessage, WindowMessageHandler};
use pr_platform_win::host::main_window::core::MainWindowFeature;
use pr_platform_win::host::main_window::image_area::{
    ImageAreaFn, ImageAreaWindow, draw_in_area, draw_layers, frame_shows_image,
};
use pr_platform_win::shell_overlay::tooltips::{OffsetTooltips, OverlayTooltip, OverlayTooltips};
use pr_platform_win::shell_viewing::scrollbars::{ScrollBarOptions, ShellScrollBars};
use pr_platform_win::shell_viewing::viewport_controller::{
    ViewportContent, ViewportController, ViewportControllerOptions,
};
use pr_platform_win::win32::messages::{WM_LBUTTONDOWN, WM_MOUSEMOVE};
use pr_platform_win::win32::structs::{Lparam, Lresult, Wparam};
use viewing_fakes::{FakeHostClock, FakeRenderPoster, FakeWindow};
use viewing_scrollbars_fixture::{ScrollBarRig, ScrollWindow};

fn pt(x: f64, y: f64) -> PointD {
    PointD { x, y }
}

fn rect(x: f64, y: f64, width: f64, height: f64) -> RectD {
    RectD { x, y, width, height }
}

fn fixed_area(area: RectD) -> ImageAreaFn {
    Rc::new(move |_: SizeD, _: f64| area)
}

fn adapter_over(window: &Rc<FakeWindow>, area: Option<RectD>) -> Rc<ImageAreaWindow> {
    let adapter = Rc::new(ImageAreaWindow::new(Rc::clone(window) as Rc<dyn ShellWindowApi>));
    adapter.set_area(area.map(fixed_area));
    adapter
}

// ---- the window adapter ------------------------------------------------------------------------------------------------------------------------

#[test]
fn image_area_none_forwards_size_points_and_calls_unchanged() {
    let window = FakeWindow::new();
    window.dpi_scale.set(1.5);
    window.client_size.set(SizeD {
        width: 1000.25,
        height: 600.5,
    });
    window.client_origin_pixel.set(pt(30.0, 60.0));
    let adapter = adapter_over(&window, None);

    assert_eq!(
        adapter.client_size_dip(),
        SizeD {
            width: 1000.25,
            height: 600.5
        }
    );
    assert_eq!(adapter.dpi_scale(), 1.5);
    assert_eq!(adapter.screen_to_client_dip(pt(180.0, 120.0)), pt(100.0, 40.0));
    assert_eq!(adapter.client_pixel_to_dip(150, -30), pt(100.0, -20.0));
    assert_eq!(adapter.area_rect(), None);
    assert_eq!(adapter.origin(), pt(0.0, 0.0));
    adapter.invalidate();
    adapter.capture_pointer();
    assert!(adapter.has_pointer_capture());
    adapter.release_pointer();
    assert_eq!(
        (window.invalidations.get(), window.captures.get(), window.releases.get()),
        (1, 1, 1)
    );
}

struct Silent;

impl WindowMessageHandler for Silent {
    fn try_handle(&self, _message: &WindowMessage) -> Option<Lresult> {
        None
    }
}

#[test]
fn image_area_passes_the_same_handler_rc_for_add_and_insert_first() {
    let window = ScrollWindow::new(FakeWindow::new());
    let adapter = ImageAreaWindow::new(Rc::clone(&window) as Rc<dyn ShellWindowApi>);
    adapter.set_area(Some(fixed_area(rect(10.0, 10.0, 100.0, 100.0))));
    let added: Rc<dyn WindowMessageHandler> = Rc::new(Silent);
    let inserted: Rc<dyn WindowMessageHandler> = Rc::new(Silent);

    adapter.add_message_handler(Rc::clone(&added));
    adapter.insert_message_handler_first(Rc::clone(&inserted));

    let chain = window.handlers();
    assert_eq!(chain.len(), 2);
    assert!(std::ptr::addr_eq(Rc::as_ptr(&chain[0]), Rc::as_ptr(&inserted)));
    assert!(std::ptr::addr_eq(Rc::as_ptr(&chain[1]), Rc::as_ptr(&added)));
}

#[test]
fn image_area_size_is_the_area_and_both_point_conversions_subtract_the_origin_at_150_percent() {
    let window = FakeWindow::new();
    window.dpi_scale.set(1.5);
    window.client_origin_pixel.set(pt(30.0, 60.0));
    let adapter = adapter_over(&window, Some(rect(100.0, 40.0, 500.0, 300.0)));

    assert_eq!(
        adapter.client_size_dip(),
        SizeD {
            width: 500.0,
            height: 300.0
        }
    );
    assert_eq!(adapter.origin(), pt(100.0, 40.0));
    assert_eq!(adapter.client_pixel_to_dip(150, 60), pt(0.0, 0.0));
    assert_eq!(adapter.client_pixel_to_dip(-30, -15), pt(-120.0, -50.0));
    assert_eq!(adapter.screen_to_client_dip(pt(180.0, 120.0)), pt(0.0, 0.0));
}

#[test]
fn image_area_function_gets_the_real_client_and_dpi_again_after_a_resize() {
    let window = FakeWindow::new();
    window.dpi_scale.set(2.0);
    let adapter = adapter_over(&window, None);
    adapter.set_area(Some(Rc::new(|client: SizeD, dpi: f64| {
        rect(10.0, 0.0, client.width - 20.0, client.height / dpi)
    })));
    assert_eq!(adapter.area_rect(), Some(rect(10.0, 0.0, 980.0, 300.0)));

    window.resize(500.0, 400.0);

    assert_eq!(adapter.area_rect(), Some(rect(10.0, 0.0, 480.0, 200.0)));
}

#[test]
fn image_area_non_finite_or_negative_values_become_zero() {
    let window = FakeWindow::new();
    let adapter = adapter_over(&window, Some(rect(f64::NAN, f64::INFINITY, -1.0, f64::NAN)));
    assert_eq!(adapter.area_rect(), Some(rect(0.0, 0.0, 0.0, 0.0)));
}

#[test]
fn client_pixel_to_dip_treats_dpi_zero_as_one() {
    let window = FakeWindow::new();
    window.dpi_scale.set(0.0);
    assert_eq!(window.client_pixel_to_dip(12, -7), pt(12.0, -7.0));
}

// ---- drawing -----------------------------------------------------------------------------------------------------------------------------------

/// Every call with the rectangle it used (a point is a rectangle of size 0; a call without one uses the default).
#[derive(Default)]
struct Recorder {
    ops: Vec<(&'static str, RectD)>,
    oriented: bool,
}

impl Recorder {
    fn record(&mut self, name: &'static str, rect: RectD) {
        self.ops.push((name, rect));
    }
}

impl DrawContext for Recorder {
    fn clear(&mut self, _: ColorF) {
        self.record("clear", RectD::default());
    }
    fn draw_image(
        &mut self,
        _: &dyn GpuImage,
        destination: RectD,
        source_pixels: Option<RectD>,
        _: ImageInterpolation,
        _: f32,
    ) {
        self.record("image", destination);
        self.record("source", source_pixels.unwrap_or_default());
    }
    fn fill_rectangle(&mut self, rect: RectD, _: ColorF) {
        self.record("fill", rect);
    }
    fn fill_rounded_rectangle(&mut self, rect: RectD, _: f64, _: ColorF) {
        self.record("rounded", rect);
    }
    fn draw_rectangle(&mut self, rect: RectD, _: ColorF, _: f64) {
        self.record("stroke", rect);
    }
    fn draw_text(&mut self, _: &dyn TextLayout, origin: PointD, _: ColorF) -> Result<(), RenderError> {
        self.record("text", rect(origin.x, origin.y, 0.0, 0.0));
        Ok(())
    }
    fn push_clip(&mut self, rect: RectD) {
        self.record("clip", rect);
    }
    fn pop_clip(&mut self) -> Result<(), RenderError> {
        self.record("pop", RectD::default());
        Ok(())
    }
    fn push_opacity(&mut self, _: f32) {
        self.record("opacity", RectD::default());
    }
    fn pop_opacity(&mut self) -> Result<(), RenderError> {
        self.record("pop_opacity", RectD::default());
        Ok(())
    }
    fn try_read_pixels(&mut self) -> Result<Option<PixelBuffer>, RenderError> {
        Ok(None)
    }
    fn as_oriented(&mut self) -> Option<&mut dyn OrientedDrawContext> {
        if self.oriented { Some(self) } else { None }
    }
}

impl OrientedDrawContext for Recorder {
    fn draw_image_oriented(
        &mut self,
        _: &dyn GpuImage,
        destination: RectD,
        _: i32,
        source_pixels: Option<RectD>,
        _: ImageInterpolation,
        _: f32,
    ) {
        self.record("oriented", destination);
        self.record("source", source_pixels.unwrap_or_default());
    }
}

struct Image;

impl GpuImage for Image {
    fn pixel_buffer_id(&self) -> i64 {
        1
    }
    fn pixel_width(&self) -> i32 {
        1
    }
    fn pixel_height(&self) -> i32 {
        1
    }
    fn gpu_bytes(&self) -> i64 {
        4
    }
    fn as_any(&self) -> &dyn Any {
        self
    }
}

struct Text;

impl TextLayout for Text {
    fn size(&self) -> SizeD {
        SizeD::default()
    }
    fn text(&self) -> &str {
        ""
    }
    fn as_any(&self) -> &dyn Any {
        self
    }
}

fn black() -> ColorF {
    color_from_rgb(0, 0, 0, 255)
}

#[test]
fn draw_in_area_without_an_area_records_the_same_calls_and_no_clip() {
    let mut recorder = Recorder::default();
    draw_in_area(&mut recorder, None, |context| {
        context.fill_rectangle(rect(1.0, 2.0, 3.0, 4.0), black());
    });
    assert_eq!(recorder.ops, [("fill", rect(1.0, 2.0, 3.0, 4.0))]);
}

#[test]
fn draw_in_area_moves_destinations_but_not_clear_or_source_and_pops_its_clip() {
    let area = rect(100.0, 50.0, 600.0, 400.0);
    let source = rect(5.0, 6.0, 7.0, 8.0);
    let mut recorder = Recorder {
        oriented: true,
        ..Recorder::default()
    };
    let given = rect(1.0, 2.0, 3.0, 4.0);

    draw_in_area(&mut recorder, Some(area), |context| {
        context.clear(black());
        context.draw_image(&Image, given, Some(source), ImageInterpolation::Linear, 1.0);
        context.fill_rectangle(given, black());
        context.fill_rounded_rectangle(given, 2.0, black());
        context.draw_rectangle(given, black(), 1.0);
        context.draw_text(&Text, pt(1.0, 2.0), black()).expect("text");
        context.push_clip(given);
        context.pop_clip().expect("clip");
        let oriented = context.as_oriented().expect("the inner context is oriented");
        oriented.draw_image_oriented(&Image, given, 6, Some(source), ImageInterpolation::Linear, 1.0);
    });

    let moved = rect(101.0, 52.0, 3.0, 4.0);
    let none = RectD::default();
    assert_eq!(
        recorder.ops,
        [
            ("clip", area),
            ("clear", none),
            ("image", moved),
            ("source", source),
            ("fill", moved),
            ("rounded", moved),
            ("stroke", moved),
            ("text", rect(101.0, 52.0, 0.0, 0.0)),
            ("clip", moved),
            ("pop", none),
            ("oriented", moved),
            ("source", source),
            ("pop", none),
        ]
    );
}

#[test]
fn offset_context_is_not_oriented_when_the_inner_one_is_not() {
    let mut recorder = Recorder::default();
    let mut oriented = true;
    draw_in_area(&mut recorder, Some(rect(1.0, 1.0, 10.0, 10.0)), |context| {
        oriented = context.as_oriented().is_some();
    });
    assert!(!oriented);
}

/// Fills one rectangle at (1, 1), in the space it declares.
struct Feature {
    window_space: bool,
}

impl MainWindowFeature for Feature {
    fn name(&self) -> &'static str {
        "feature"
    }
    fn draw_overlay(&self, context: &mut dyn DrawContext) {
        context.fill_rectangle(rect(1.0, 1.0, 2.0, 2.0), black());
    }
    fn draws_in_window_space(&self) -> bool {
        self.window_space
    }
    fn as_any(&self) -> &dyn Any {
        self
    }
}

#[test]
fn draw_layers_keeps_the_order_and_each_features_space_and_a_failed_photo_skips_them() {
    let area = rect(100.0, 50.0, 600.0, 400.0);
    let features: Vec<Rc<dyn MainWindowFeature>> = vec![
        Rc::new(Feature { window_space: false }),
        Rc::new(Feature { window_space: true }),
    ];
    let photo = rect(0.0, 0.0, 10.0, 10.0);
    let none = RectD::default();

    let mut recorder = Recorder::default();
    draw_layers(
        &mut recorder,
        Some(area),
        |context| {
            context.fill_rectangle(photo, black());
            true
        },
        &features,
    );
    assert_eq!(
        recorder.ops,
        [
            ("clip", area),
            ("fill", rect(100.0, 50.0, 10.0, 10.0)),
            ("pop", none),
            ("clip", area),
            ("fill", rect(101.0, 51.0, 2.0, 2.0)),
            ("pop", none),
            ("fill", rect(1.0, 1.0, 2.0, 2.0)),
        ]
    );

    let mut recorder = Recorder::default();
    draw_layers(&mut recorder, None, |_| false, &features);
    assert!(recorder.ops.is_empty(), "{:?}", recorder.ops);
}

/// Fills one rectangle under every overlay.
struct Underlay;

impl MainWindowFeature for Underlay {
    fn name(&self) -> &'static str {
        "underlay"
    }
    fn draw_underlay(&self, context: &mut dyn DrawContext) {
        context.fill_rectangle(rect(5.0, 5.0, 2.0, 2.0), black());
    }
    fn as_any(&self) -> &dyn Any {
        self
    }
}

#[test]
fn an_underlay_is_drawn_in_client_space_before_every_overlay() {
    let area = rect(100.0, 50.0, 600.0, 400.0);
    let features: Vec<Rc<dyn MainWindowFeature>> = vec![Rc::new(Feature { window_space: true }), Rc::new(Underlay)];
    let mut recorder = Recorder::default();
    draw_layers(&mut recorder, Some(area), |_| true, &features);
    let fills: Vec<_> = recorder
        .ops
        .iter()
        .filter(|(op, _)| *op == "fill")
        .map(|(_, r)| *r)
        .collect();
    assert_eq!(fills, [rect(5.0, 5.0, 2.0, 2.0), rect(1.0, 1.0, 2.0, 2.0)]);
}

#[test]
fn a_hidden_photo_counts_as_shown_when_there_is_one() {
    for (drawn, hidden, has_image, shown) in [
        (false, false, false, false),
        (false, false, true, false),
        (false, true, false, false),
        (false, true, true, true),
        (true, false, true, true),
        (true, true, true, true),
    ] {
        assert_eq!(
            frame_shows_image(drawn, hidden, has_image),
            shown,
            "{drawn} {hidden} {has_image}"
        );
    }
}

// ---- viewport and scroll bars over the adapter -------------------------------------------------------------------------------------------------

/// A 3000 x 2000 image at actual size.
fn actual_size_content() -> ViewportContent {
    ViewportContent {
        stretch: ViewerStretchMode::None,
        image_width: 3000.0,
        image_height: 2000.0,
        max_image_width: f64::INFINITY,
        max_image_height: f64::INFINITY,
        bitmap_width: 3000.0,
        bitmap_height: 2000.0,
        is_fit: false,
    }
}

fn viewport_over(
    window: Rc<dyn ShellWindowApi>,
    poster: &Rc<FakeRenderPoster>,
    cursor: Rc<Cell<Option<PointD>>>,
) -> Rc<ViewportController> {
    ViewportController::new(
        window,
        poster.clone(),
        FakeHostClock::new(),
        Rc::new(actual_size_content),
        Rc::new(|| {}),
        ViewportControllerOptions {
            cursor_screen_pixel: Box::new(move || cursor.get()),
            ..ViewportControllerOptions::default()
        },
    )
}

#[test]
fn viewport_over_the_adapter_lays_out_in_the_area_and_follows_a_new_area() {
    let window = FakeWindow::new();
    let adapter = adapter_over(&window, Some(rect(200.0, 100.0, 600.0, 400.0)));
    let poster = FakeRenderPoster::new();
    let cursor = Rc::new(Cell::new(Some(pt(450.0, 250.0))));
    let viewport = viewport_over(adapter.clone(), &poster, Rc::clone(&cursor));
    poster.drain();

    assert_eq!(viewport.viewport_size(), (600.0, 400.0));
    assert_eq!(viewport.viewport_width(), 590.0);
    assert_eq!(viewport.pointer_position(), Some(pt(250.0, 150.0)));
    cursor.set(Some(pt(100.0, 250.0))); // inside the client, left of the area
    assert_eq!(viewport.pointer_position(), None);

    adapter.set_area(Some(fixed_area(rect(0.0, 0.0, 400.0, 300.0))));
    viewport.invalidate_layout();
    poster.drain();

    assert_eq!(viewport.viewport_size(), (400.0, 300.0));
    assert_eq!(viewport.viewport_width(), 390.0);
}

#[test]
fn scroll_bars_over_the_adapter_lie_in_the_area_and_a_thumb_press_at_real_pixels_drags() {
    let fake = FakeWindow::new();
    fake.dpi_scale.set(1.5);
    let window = ScrollWindow::new(fake);
    let adapter = Rc::new(ImageAreaWindow::new(Rc::clone(&window) as Rc<dyn ShellWindowApi>));
    adapter.set_area(Some(fixed_area(rect(200.0, 100.0, 600.0, 400.0))));
    let window_api: Rc<dyn ShellWindowApi> = adapter;
    let poster = FakeRenderPoster::new();
    let viewport = viewport_over(Rc::clone(&window_api), &poster, Rc::new(Cell::new(None)));
    let bars = ShellScrollBars::new(
        &window_api,
        Rc::clone(&viewport),
        Rc::new(|| false),
        None,
        Some(ScrollBarOptions {
            repeat_timing: Rc::new(|| (500, 50)),
            track_mouse_leave: Rc::new(|_| {}),
            ticks_per_second: 1000,
            ..ScrollBarOptions::default()
        }),
    );
    poster.drain();
    let layout = bars.current_layout();
    assert_eq!(layout.vertical.bar, rect(590.0, 0.0, 10.0, 390.0));

    let thumb = layout.vertical.thumb;
    let x = ((200.0 + thumb.x + thumb.width / 2.0) * 1.5).round() as i32;
    let y = ((100.0 + thumb.y + thumb.height / 2.0) * 1.5).round() as i32;
    let send = |msg: u32, wparam: Wparam, lparam: Lparam| {
        let outcome = window.dispatch(msg, wparam, lparam);
        poster.drain();
        outcome
    };
    let before = viewport.vertical_offset();

    assert!(send(WM_LBUTTONDOWN, 1, ScrollBarRig::pack(x, y)).is_some());
    assert!(bars.is_dragging());
    send(WM_MOUSEMOVE, 1, ScrollBarRig::pack(x, y + 90));

    assert!(viewport.vertical_offset() > before);
}

// ---- tooltips ----------------------------------------------------------------------------------------------------------------------------------

#[derive(Default)]
struct Tips {
    slice: Cell<usize>,
    bounds: RefCell<Vec<RectD>>,
    theme: Cell<Option<Theme>>,
    disposed: Cell<bool>,
}

impl OverlayTooltips for Tips {
    fn sync(&self, tools: &[OverlayTooltip], _dpi_scale: f64) {
        self.slice.set(tools.as_ptr() as usize);
        *self.bounds.borrow_mut() = tools.iter().map(|tool| tool.bounds).collect();
    }
    fn relay_mouse(&self, _message: u32, _wparam: Wparam, _lparam: Lparam) {}
    fn apply_theme(&self, theme: Theme) {
        self.theme.set(Some(theme));
    }
    fn dispose(&self) {
        self.disposed.set(true);
    }
}

#[test]
fn offset_tooltips_move_the_bounds_keep_the_slice_at_the_zero_origin_and_forward_the_rest() {
    let tips = Rc::new(Tips::default());
    let origin = Rc::new(Cell::new(pt(0.0, 0.0)));
    let offset = OffsetTooltips::new(Rc::clone(&tips) as Rc<dyn OverlayTooltips>, {
        let origin = Rc::clone(&origin);
        Box::new(move || origin.get())
    });
    let tools = [OverlayTooltip {
        id: "fit".to_owned(),
        bounds: rect(1.0, 2.0, 3.0, 4.0),
        text: "Fit".to_owned(),
    }];

    offset.sync(&tools, 1.0);
    assert_eq!(tips.slice.get(), tools.as_ptr() as usize);

    origin.set(pt(100.0, 50.0));
    offset.sync(&tools, 1.0);
    assert_eq!(*tips.bounds.borrow(), [rect(101.0, 52.0, 3.0, 4.0)]);

    offset.apply_theme(Theme::IosDark);
    offset.dispose();
    assert_eq!(tips.theme.get(), Some(Theme::IosDark));
    assert!(tips.disposed.get());
}
