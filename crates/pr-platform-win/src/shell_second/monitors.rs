//! The monitors the second window can be put on.

use pr_app::windowing::monitor_layout::ScreenRect;
use pr_app::windowing::second_screen::MonitorDesc;
use pr_core::settings::second_screen::SavedMonitor;

use crate::win32::api::user32;
use crate::win32::messages::MONITOR_DEFAULTTONEAREST;
use crate::win32::structs::{Hwnd, MonitorInfoEx, Rect, new_monitor_info_ex};

/// `MONITORINFOF_PRIMARY`.
const PRIMARY_FLAG: u32 = 1;

/// Where the monitor list comes from (the seam of the tests).
pub trait MonitorSource {
    /// Every monitor, in the order of the system.
    fn monitors(&self) -> Vec<MonitorDesc>;
    /// The rectangle of the monitor nearest to `hwnd`.
    fn rect_of(&self, hwnd: Hwnd) -> Option<ScreenRect>;
}

fn screen_rect(rect: &Rect) -> ScreenRect {
    ScreenRect::new(rect.left, rect.top, rect.right, rect.bottom)
}

/// One monitor from what Windows says about it. `interface_path` may be empty.
pub fn describe(info: &MonitorInfoEx, interface_path: String) -> MonitorDesc {
    MonitorDesc {
        interface_path,
        device_name: device_name(info),
        rect: screen_rect(&info.monitorInfo.rcMonitor),
        work: screen_rect(&info.monitorInfo.rcWork),
        primary: info.monitorInfo.dwFlags & PRIMARY_FLAG != 0,
    }
}

fn device_name(info: &MonitorInfoEx) -> String {
    let length = info
        .szDevice
        .iter()
        .position(|&unit| unit == 0)
        .unwrap_or(info.szDevice.len());
    String::from_utf16_lossy(&info.szDevice[..length])
}

/// The monitor with the rectangle `rect`, else the primary one, else the first.
pub fn index_of(monitors: &[MonitorDesc], rect: Option<ScreenRect>) -> usize {
    rect.and_then(|rect| monitors.iter().position(|monitor| monitor.rect == rect))
        .or_else(|| monitors.iter().position(|monitor| monitor.primary))
        .unwrap_or(0)
}

/// What is stored of a monitor the user chose.
pub fn saved_monitor(monitor: &MonitorDesc) -> SavedMonitor {
    SavedMonitor {
        interface_path: monitor.interface_path.clone(),
        device_name: monitor.device_name.clone(),
    }
}

/// The monitors of this computer.
#[derive(Debug, Clone, Copy, Default)]
pub struct Win32Monitors;

impl MonitorSource for Win32Monitors {
    fn monitors(&self) -> Vec<MonitorDesc> {
        let Ok(items) = user32::enum_display_monitors(None) else {
            return Vec::new();
        };
        items
            .iter()
            .filter_map(|item| {
                let mut info = new_monitor_info_ex();
                user32::get_monitor_info_ex(item.monitor, &mut info).ok()?;
                let path = user32::monitor_interface_path(&device_name(&info)).unwrap_or_default();
                Some(describe(&info, path))
            })
            .collect()
    }

    fn rect_of(&self, hwnd: Hwnd) -> Option<ScreenRect> {
        let monitor = user32::monitor_from_window(hwnd, MONITOR_DEFAULTTONEAREST);
        let mut info = new_monitor_info_ex();
        user32::get_monitor_info_ex(monitor, &mut info).ok()?;
        Some(screen_rect(&info.monitorInfo.rcMonitor))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn info(name: &str, left: i32, flags: u32) -> MonitorInfoEx {
        let mut info = new_monitor_info_ex();
        for (slot, unit) in info.szDevice.iter_mut().zip(name.encode_utf16()) {
            *slot = unit;
        }
        info.monitorInfo.rcMonitor = Rect {
            left,
            top: 0,
            right: left + 1920,
            bottom: 1080,
        };
        info.monitorInfo.rcWork = Rect {
            left,
            top: 0,
            right: left + 1920,
            bottom: 1040,
        };
        info.monitorInfo.dwFlags = flags;
        info
    }

    #[test]
    fn a_monitor_maps_its_name_rectangles_and_primary_flag() {
        let described = describe(&info(r"\\.\DISPLAY2", -1920, 0), "path".to_owned());
        assert_eq!(
            described,
            MonitorDesc {
                interface_path: "path".to_owned(),
                device_name: r"\\.\DISPLAY2".to_owned(),
                rect: ScreenRect::new(-1920, 0, 0, 1080),
                work: ScreenRect::new(-1920, 0, 0, 1040),
                primary: false,
            }
        );
        assert!(describe(&info("A", 0, PRIMARY_FLAG), String::new()).primary);
        assert_eq!(
            saved_monitor(&described),
            SavedMonitor {
                interface_path: "path".to_owned(),
                device_name: r"\\.\DISPLAY2".to_owned(),
            }
        );
    }

    #[test]
    fn the_index_is_the_matching_rectangle_else_the_primary_monitor() {
        let monitors = [
            describe(&info("A", -1920, 0), String::new()),
            describe(&info("B", 0, PRIMARY_FLAG), String::new()),
        ];
        assert_eq!(index_of(&monitors, Some(monitors[0].rect)), 0);
        assert_eq!(index_of(&monitors, Some(ScreenRect::new(5, 5, 6, 6))), 1);
        assert_eq!(index_of(&monitors, None), 1);
        assert_eq!(index_of(&[], None), 0);
    }
}
