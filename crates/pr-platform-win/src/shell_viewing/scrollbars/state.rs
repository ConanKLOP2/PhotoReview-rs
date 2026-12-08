//! `ShellScrollBars` part 1 (W8-16f, contract `contracts/W8-16f.md`): `ScrollBars.cs` lines 11-142 (colours, options, the class declaration with ALL its
//! fields, constructor, state accessors). The geometry queries are `layout.rs` (W8-16f too); the message handling is `input.rs` and the painting is
//! `paint.rs` (W8-16g). Baseline `d92d6aae`.
//!
//! WP-26 (NE-3 a): the vertical and horizontal scroll bars of the main window, drawn by the shell instead of the WPF `ScrollBar` of `DarkScrollBars.xaml`.
//! They take space like WPF (the viewport engine already subtracts the thickness from the viewport) and handle the mouse: thumb drag, track paging with
//! repeat, and they SWALLOW every left press on a bar or the corner (never a pan of the image underneath). Registered BEFORE `ShellInput` in the window's
//! handler chain (the earlier handler sees the mouse first; the zoomed image's box covers the bars and would swallow the press).
//!
//! UI thread only. The window's handler list owns this object, so it holds the window by `Weak` (no reference cycle, D-W8B4V-7).

use std::cell::Cell;
use std::rc::{Rc, Weak};

use pr_app::input::primitives::{PointD, RectD};
use pr_app::input::surface::RenderHookId;
use pr_app::overlay::palette;
use pr_app::theme::{self, Theme, ThemeMetrics};
use pr_app::viewing::scrollbar_geometry::{ScrollAxis, ScrollBarMetrics};
use pr_app::viewport::render_geometry::ColorF;

use crate::host::contracts::{ShellWindowApi, WindowMessageHandler};
use crate::host::frame_clock::base::qpc_frequency;
use crate::shell_viewing::scrollbar_native;
use crate::shell_viewing::viewport_controller::ViewportController;

/// Colours of the bar and the thumb per state (C# `ScrollBarColors`, from `DarkScrollBars.xaml`).
#[derive(Debug, Clone, Copy)]
pub struct ScrollBarColors;

impl ScrollBarColors {
    /// `Dark.ScrollTrack` `#161616`: the bar background and the corner square. Equal to `palette::get("Dark.ScrollTrack")`.
    pub const TRACK: ColorF = palette::from_argb(0xFF16_1616);
    /// `Border Background="#4A4A4A"`.
    pub const THUMB: ColorF = palette::from_argb(0xFF4A_4A4A);
    /// `IsMouseOver`: `#6A6A6A`.
    pub const THUMB_HOVER: ColorF = palette::from_argb(0xFF6A_6A6A);
    /// `IsDragging`: `#7A7A7A`.
    pub const THUMB_PRESSED: ColorF = palette::from_argb(0xFF7A_7A7A);
}

/// C# `ScrollBarOptions` (default = the real run; tests replace single members).
#[derive(Clone)]
pub struct ScrollBarOptions {
    /// Metrics in DIP; default = `DarkScrollBars.xaml` = `ViewportControllerOptions::scroll_bar_thickness` 10, margins 2/1, minimum thumb 8, radius 4.
    pub metrics: ScrollBarMetrics,
    /// `(delay_ms, interval_ms)` of press-and-hold on the track (WPF `RepeatButton`); default `scrollbar_native::repeat_timing` (keyboard settings).
    pub repeat_timing: Rc<dyn Fn() -> (i32, i32)>,
    /// Asks for `WM_MOUSELEAVE` for the window handle so the hover state clears when the pointer leaves; default `scrollbar_native::track_mouse_leave`.
    pub track_mouse_leave: Rc<dyn Fn(isize)>,
    /// Ticks per second of `ViewportController::timestamp`; default `host::frame_clock::base::qpc_frequency()`.
    pub ticks_per_second: i64,
}

impl Default for ScrollBarOptions {
    fn default() -> Self {
        Self {
            metrics: ScrollBarMetrics::default(),
            repeat_timing: Rc::new(scrollbar_native::repeat_timing),
            track_mouse_leave: Rc::new(scrollbar_native::track_mouse_leave),
            ticks_per_second: qpc_frequency(),
        }
    }
}

impl std::fmt::Debug for ScrollBarOptions {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ScrollBarOptions")
            .field("metrics", &self.metrics)
            .field("ticks_per_second", &self.ticks_per_second)
            .finish_non_exhaustive()
    }
}

/// C# `ShellScrollBars`. Share it as `Rc<ShellScrollBars>`; it implements `WindowMessageHandler` (in `input.rs`). Every field is interior-mutable
/// (a handler can be re-entered by a nested `SendMessage`, D-W8B3H-6) and `pub(super)` so `layout.rs`, `input.rs` and `paint.rs` can use them.
pub struct ShellScrollBars {
    pub(super) window: Weak<dyn ShellWindowApi>,
    pub(super) viewport: Rc<ViewportController>,
    pub(super) is_compare_visible: Rc<dyn Fn() -> bool>,
    /// Rust-only (P-493): the room below the compare panel (`compare::layout::reserve_below`), set by the window each compare frame.
    pub(super) compare_bottom: Cell<f64>,
    pub(super) on_press: Option<Rc<dyn Fn()>>,
    pub(super) options: ScrollBarOptions,
    /// `Weak` to itself (`Rc::new_cyclic`): the frame-hook closure must not keep the bars alive.
    pub(super) this: Weak<ShellScrollBars>,
    pub(super) pointer_inside: Cell<bool>,
    pub(super) tracking: Cell<bool>,
    pub(super) pointer: Cell<PointD>,
    pub(super) dragging: Cell<bool>,
    pub(super) drag_axis: Cell<ScrollAxis>,
    pub(super) drag_grab: Cell<f64>,
    pub(super) paging: Cell<bool>,
    pub(super) page_axis: Cell<ScrollAxis>,
    pub(super) page_direction: Cell<i32>,
    pub(super) page_region_active: Cell<bool>,
    pub(super) next_repeat_ticks: Cell<i64>,
    /// C# `_frameHooked`: the id of the render-frame hook on the viewport controller while paging.
    pub(super) frame_hook: Cell<Option<RenderHookId>>,
    pub(super) drawn_frames: Cell<i64>,
    pub(super) disposed: Cell<bool>,
}

impl std::fmt::Debug for ShellScrollBars {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ShellScrollBars")
            .field("dragging", &self.dragging.get())
            .field("paging", &self.paging.get())
            .field("drawn_frames", &self.drawn_frames.get())
            .finish_non_exhaustive()
    }
}

impl ShellScrollBars {
    /// C# constructor `(window, viewport, isCompareVisible, onPress, options)`: builds the object with `Rc::new_cyclic` (all state false / zero) and
    /// registers it with `window.add_message_handler` (appended, so register BEFORE `ShellInput`). `on_press` runs for every press taken by a bar
    /// (C# `Window_PreviewMouseDown`: stops a kinetic glide). `options` `None` = `ScrollBarOptions::default()`.
    pub fn new(
        window: &Rc<dyn ShellWindowApi>,
        viewport: Rc<ViewportController>,
        is_compare_visible: Rc<dyn Fn() -> bool>,
        on_press: Option<Rc<dyn Fn()>>,
        options: Option<ScrollBarOptions>,
    ) -> Rc<ShellScrollBars> {
        // T6: the closure only stores `this`; it does not call the window or the viewport (no upgrade yet).
        let bars = Rc::new_cyclic(|this| ShellScrollBars {
            window: Rc::downgrade(window),
            viewport,
            is_compare_visible,
            compare_bottom: Cell::new(crate::shell_viewing::compare::layout::PANEL_BOTTOM_MARGIN),
            on_press,
            options: options.unwrap_or_default(),
            this: this.clone(),
            pointer_inside: Cell::new(false),
            tracking: Cell::new(false),
            pointer: Cell::new(PointD::default()),
            dragging: Cell::new(false),
            drag_axis: Cell::new(ScrollAxis::Vertical),
            drag_grab: Cell::new(0.0),
            paging: Cell::new(false),
            page_axis: Cell::new(ScrollAxis::Vertical),
            page_direction: Cell::new(0),
            page_region_active: Cell::new(false),
            next_repeat_ticks: Cell::new(0),
            frame_hook: Cell::new(None),
            drawn_frames: Cell::new(0),
            disposed: Cell::new(false),
        });
        window.add_message_handler(Rc::clone(&bars) as Rc<dyn WindowMessageHandler>);
        bars
    }

    /// Rust-only (P-493): the DIP left below the compare panel, so the bars below it stay reachable.
    pub fn set_compare_bottom_margin(&self, bottom: f64) {
        self.compare_bottom.set(bottom);
    }

    /// Test seam: the value of [`Self::set_compare_bottom_margin`], to check that the window passes it on.
    #[doc(hidden)]
    pub fn compare_bottom_margin_for_tests(&self) -> f64 {
        self.compare_bottom.get()
    }

    /// C# `IsDragging`: the thumb is being dragged.
    pub fn is_dragging(&self) -> bool {
        self.dragging.get()
    }

    /// C# `IsPaging`: the mouse is held on a track (page repeat).
    pub fn is_paging(&self) -> bool {
        self.paging.get()
    }

    /// C# `DrawnFrames`: frames in which at least one bar was drawn (diagnostics, tests).
    pub fn drawn_frames(&self) -> i64 {
        self.drawn_frames.get()
    }
}

/// The colours of a scroll bar in one theme: track, thumb at rest, hovered and pressed.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ScrollBarPalette {
    pub track: ColorF,
    pub thumb: ColorF,
    pub thumb_hover: ColorF,
    pub thumb_pressed: ColorF,
}

impl ScrollBarPalette {
    /// The palette of `theme`. `ClassicDark` is exactly the [`ScrollBarColors`] constants (the iOS-only keys are `None` there, so the constants are
    /// the fallback); the iOS themes read `Dark.ScrollTrack`, `Dark.ScrollThumb` and `Dark.ScrollThumbHover`, and derive the pressed colour by
    /// moving the hover colour a quarter of the way towards `Dark.Text` (the tables have no pressed key).
    pub fn for_theme(theme: Theme) -> Self {
        let track = palette::get_in(theme, "Dark.ScrollTrack").unwrap_or(ScrollBarColors::TRACK);
        let thumb = palette::get_in(theme, "Dark.ScrollThumb").unwrap_or(ScrollBarColors::THUMB);
        let thumb_hover = palette::get_in(theme, "Dark.ScrollThumbHover").unwrap_or(ScrollBarColors::THUMB_HOVER);
        let thumb_pressed = match (
            palette::get_in(theme, "Dark.ScrollThumbHover"),
            palette::get_in(theme, "Dark.Text"),
        ) {
            (Some(hover), Some(text)) => mix(hover, text, 0.25),
            _ => ScrollBarColors::THUMB_PRESSED,
        };
        Self {
            track,
            thumb,
            thumb_hover,
            thumb_pressed,
        }
    }

    /// The palette of the active theme (read at every draw, so a theme change shows on the next frame).
    pub fn active() -> Self {
        Self::for_theme(theme::active())
    }
}

fn mix(from: ColorF, to: ColorF, t: f32) -> ColorF {
    let lerp = |a: f32, b: f32| a + (b - a) * t;
    ColorF {
        r: lerp(from.r, to.r),
        g: lerp(from.g, to.g),
        b: lerp(from.b, to.b),
        a: from.a,
    }
}

/// Across-axis width of an iOS thumb in DIP (a slim indicator inside the 10 DIP bar).
const IOS_THUMB_WIDTH: f64 = 5.0;

/// The thumb rectangle and corner radius to draw in `theme`. `ClassicDark`: the layout's thumb and `classic_radius` unchanged. iOS: the thumb slimmed
/// across the bar to `IOS_THUMB_WIDTH` (centred, never wider than the layout's), with a full capsule radius (half of the shorter side).
pub fn thumb_shape_for(theme: Theme, axis: ScrollAxis, thumb: RectD, classic_radius: f64) -> (RectD, f64) {
    if matches!(theme, Theme::ClassicDark) {
        return (thumb, classic_radius);
    }
    let mut rect = thumb;
    match axis {
        ScrollAxis::Vertical => {
            let width = rect.width.min(IOS_THUMB_WIDTH);
            rect.x += (rect.width - width) / 2.0;
            rect.width = width;
        }
        ScrollAxis::Horizontal => {
            let height = rect.height.min(IOS_THUMB_WIDTH);
            rect.y += (rect.height - height) / 2.0;
            rect.height = height;
        }
    }
    let radius = ThemeMetrics::clamp_radius(f64::MAX / 4.0, rect.width, rect.height);
    (rect, radius)
}

#[cfg(test)]
mod theme_tests {
    use super::*;

    #[test]
    fn classic_palette_is_the_original_constants() {
        let p = ScrollBarPalette::for_theme(Theme::ClassicDark);
        assert_eq!(p.track, ScrollBarColors::TRACK);
        assert_eq!(p.thumb, ScrollBarColors::THUMB);
        assert_eq!(p.thumb_hover, ScrollBarColors::THUMB_HOVER);
        assert_eq!(p.thumb_pressed, ScrollBarColors::THUMB_PRESSED);
        assert_eq!(ScrollBarPalette::active(), p);
    }

    #[test]
    fn ios_palette_differs_from_classic_and_comes_from_the_tables() {
        let classic = ScrollBarPalette::for_theme(Theme::ClassicDark);
        for theme in [Theme::IosLight, Theme::IosDark] {
            let p = ScrollBarPalette::for_theme(theme);
            assert_ne!(p.track, classic.track, "{theme:?}");
            assert_ne!(p.thumb, classic.thumb, "{theme:?}");
            assert_eq!(p.track, palette::get_in(theme, "Dark.ScrollTrack").unwrap());
            assert_eq!(p.thumb, palette::get_in(theme, "Dark.ScrollThumb").unwrap());
            assert_eq!(p.thumb_hover, palette::get_in(theme, "Dark.ScrollThumbHover").unwrap());
            assert_ne!(p.thumb_pressed, p.thumb_hover);
        }
    }

    #[test]
    fn classic_thumb_is_unchanged_and_ios_thumb_is_a_slim_capsule() {
        let thumb = RectD {
            x: 991.0,
            y: 20.0,
            width: 8.0,
            height: 120.0,
        };
        assert_eq!(
            thumb_shape_for(Theme::ClassicDark, ScrollAxis::Vertical, thumb, 4.0),
            (thumb, 4.0)
        );
        let (rect, radius) = thumb_shape_for(Theme::IosLight, ScrollAxis::Vertical, thumb, 4.0);
        assert_eq!((rect.x, rect.width, rect.y, rect.height), (992.5, 5.0, 20.0, 120.0));
        assert_eq!(radius, 2.5);
        let h = RectD {
            x: 20.0,
            y: 591.0,
            width: 120.0,
            height: 8.0,
        };
        let (rect, radius) = thumb_shape_for(Theme::IosDark, ScrollAxis::Horizontal, h, 4.0);
        assert_eq!((rect.y, rect.height, rect.x, rect.width), (592.5, 5.0, 20.0, 120.0));
        assert_eq!(radius, 2.5);
        // A thumb already thinner than the iOS width is not widened; a very short one stays a capsule.
        let tiny = RectD {
            x: 0.0,
            y: 0.0,
            width: 3.0,
            height: 2.0,
        };
        let (rect, radius) = thumb_shape_for(Theme::IosLight, ScrollAxis::Vertical, tiny, 4.0);
        assert_eq!((rect.width, radius), (3.0, 1.0));
    }
}
