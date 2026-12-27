//! Rust-only (no C# counterpart): placement of the second screen's window, and where its picture goes when it follows
//! the zoom of the main window. Pure.

use pr_core::settings::second_screen::{SavedMonitor, SecondScreenSettings};
use pr_core::text::eq_ignore_case;

use super::monitor_layout::ScreenRect;
use crate::input::primitives::{RectD, SizeD};

/// Share of the work area a window that is not full screen takes, per cent of each side.
const WINDOW_PERCENT: i64 = 60;

/// One monitor, in physical pixels.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MonitorDesc {
    pub interface_path: String,
    pub device_name: String,
    pub rect: ScreenRect,
    pub work: ScreenRect,
    pub primary: bool,
}

/// Where the second window goes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Placement {
    /// Index into the monitors given.
    pub monitor: usize,
    pub rect: ScreenRect,
    pub full_screen: bool,
    /// The saved monitor is gone. The saved choice stays for when it is plugged in again.
    pub fell_back: bool,
}

fn narrow(value: i64) -> i32 {
    i32::try_from(value.clamp(i64::from(i32::MIN), i64::from(i32::MAX))).unwrap_or(0)
}

/// Left, top, width and height; an inverted side is empty.
fn parts(rect: ScreenRect) -> (i64, i64, i64, i64) {
    let width = (i64::from(rect.right) - i64::from(rect.left)).max(0);
    let height = (i64::from(rect.bottom) - i64::from(rect.top)).max(0);
    (i64::from(rect.left), i64::from(rect.top), width, height)
}

fn from_parts(left: i64, top: i64, width: i64, height: i64) -> ScreenRect {
    ScreenRect::new(narrow(left), narrow(top), narrow(left + width), narrow(top + height))
}

/// A window of 60 % of each side in the middle of `work`.
fn centred(work: ScreenRect) -> ScreenRect {
    let (left, top, width, height) = parts(work);
    let (w, h) = (width * WINDOW_PERCENT / 100, height * WINDOW_PERCENT / 100);
    from_parts(left + (width - w) / 2, top + (height - h) / 2, w, h)
}

/// `rect` moved, and shrunk when it must, so that it lies inside `work`.
fn clamped(rect: ScreenRect, work: ScreenRect) -> ScreenRect {
    let (left, top, width, height) = parts(work);
    let (x, y, w, h) = parts(rect);
    let (w, h) = (w.min(width), h.min(height));
    from_parts(
        x.min(left + width - w).max(left),
        y.min(top + height - h).max(top),
        w,
        h,
    )
}

/// The saved monitor: by interface path, else by device name.
fn find(saved: &SavedMonitor, monitors: &[MonitorDesc]) -> Option<usize> {
    let same = |a: &str, b: &str| !a.is_empty() && eq_ignore_case(a, b);
    monitors
        .iter()
        .position(|monitor| same(&monitor.interface_path, &saved.interface_path))
        .or_else(|| {
            monitors
                .iter()
                .position(|monitor| same(&monitor.device_name, &saved.device_name))
        })
}

/// Where to open the window; `None` without a monitor.
pub fn plan(saved: &SecondScreenSettings, monitors: &[MonitorDesc], main_index: usize) -> Option<Placement> {
    let main = if main_index < monitors.len() {
        main_index
    } else {
        monitors.iter().position(|monitor| monitor.primary).unwrap_or(0)
    };
    let main_monitor = monitors.get(main)?;
    let other = (0..monitors.len()).find(|&index| index != main);
    let windowed = |index: usize, rect: ScreenRect, fell_back: bool| Placement {
        monitor: index,
        rect,
        full_screen: false,
        fell_back,
    };
    let full = |index: usize, rect: ScreenRect| Placement {
        monitor: index,
        rect,
        full_screen: true,
        fell_back: false,
    };
    let Some(choice) = &saved.monitor else {
        return Some(
            match other.and_then(|index| monitors.get(index).map(|monitor| (index, monitor))) {
                Some((index, monitor)) if saved.full_screen => full(index, monitor.rect),
                Some((index, monitor)) => windowed(index, centred(monitor.work), false),
                None => windowed(main, centred(main_monitor.work), false),
            },
        );
    };
    let Some((index, monitor)) =
        find(choice, monitors).and_then(|index| monitors.get(index).map(|monitor| (index, monitor)))
    else {
        let index = other.unwrap_or(main);
        return Some(windowed(index, centred(monitors.get(index)?.work), true));
    };
    if saved.full_screen {
        return Some(full(index, monitor.rect));
    }
    let rect = saved.window.map_or_else(
        || centred(monitor.work),
        |[left, top, right, bottom]| clamped(ScreenRect::new(left, top, right, bottom), monitor.work),
    );
    Some(windowed(index, rect, false))
}

/// The monitor after `current`, around the end; 0 without a monitor.
pub fn next_monitor(current: usize, count: usize) -> usize {
    if count == 0 { 0 } else { (current % count + 1) % count }
}

/// What the main window shows, for [`follow_view`].
#[derive(Debug, Clone, Copy)]
pub struct MainView {
    pub is_fit: bool,
    /// The photo in DIP of the main client area, the scroll taken off.
    pub image: RectD,
    pub client: SizeD,
    pub dpi: f64,
    /// Pixels of the source, as shown.
    pub source: (i32, i32),
}

fn positive(value: f64) -> bool {
    value.is_finite() && value > 0.0
}

/// The whole photo in the middle of `client`; empty for bad numbers.
fn fit_rect((source_width, source_height): (i32, i32), client: SizeD) -> RectD {
    if source_width <= 0 || source_height <= 0 || !positive(client.width) || !positive(client.height) {
        return RectD::default();
    }
    let (source_width, source_height) = (f64::from(source_width), f64::from(source_height));
    let scale = (client.width / source_width).min(client.height / source_height);
    let (width, height) = (source_width * scale, source_height * scale);
    RectD {
        x: (client.width - width) / 2.0,
        y: (client.height - height) / 2.0,
        width,
        height,
    }
}

/// One axis: centred when the photo is smaller than the window, else with the share `at` of the photo in the middle and
/// no gap at either edge.
fn place(client: f64, length: f64, at: f64) -> f64 {
    if length <= client {
        (client - length) / 2.0
    } else {
        (client / 2.0 - at * length).clamp(client - length, 0.0)
    }
}

/// Where the second window draws the photo, in DIP of its client area: the fit rectangle while the main window fits the
/// photo, else as many device pixels per source pixel as there, with the same point in the middle.
pub fn follow_view(main: &MainView, client: SizeD, dpi: f64) -> RectD {
    let fit = fit_rect(main.source, client);
    let numbers = [
        main.image.width,
        main.image.height,
        main.client.width,
        main.client.height,
        main.dpi,
        client.width,
        client.height,
        dpi,
    ];
    if main.is_fit || !numbers.into_iter().all(positive) || !main.image.x.is_finite() || !main.image.y.is_finite() {
        return fit;
    }
    let width = main.image.width * main.dpi / dpi;
    let height = main.image.height * main.dpi / dpi;
    if !positive(width) || !positive(height) {
        return fit;
    }
    let across = (main.client.width / 2.0 - main.image.x) / main.image.width;
    let down = (main.client.height / 2.0 - main.image.y) / main.image.height;
    RectD {
        x: place(client.width, width, across),
        y: place(client.height, height, down),
        width,
        height,
    }
}
