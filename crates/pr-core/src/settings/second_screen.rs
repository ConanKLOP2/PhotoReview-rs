//! Rust-only (no C# counterpart): settings of the second screen, stored in `second-screen.json`.
//!
//! Format: `{"version":1,"open":false,"mode":"loupe","fullScreen":true,"followZoom":false,"caption":true,
//! "monitor":{"interfacePath":"..","deviceName":".."},"window":[left,top,right,bottom]}`.
//! Reading never fails: a missing, unreadable or damaged file, or a newer `version`, gives the defaults; a field of the
//! wrong kind takes its default. `locked` and `compare` read as `loupe`, because the locked photo is not kept.
//! Writing is an atomic replace and never overwrites a damaged file or one of a newer version.

use std::io;
use std::path::Path;

use serde_json::{Map, Value, json};

use crate::abstractions::FileSystem;

const VERSION: u64 = 1;
/// A window rectangle further out than this is damage.
const MAX_COORDINATE: i64 = 1_000_000;
/// So is a wider or higher one.
const MAX_SIDE: i64 = 100_000;

/// What the second window shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum SecondScreenMode {
    /// The photo of the main window.
    #[default]
    Loupe,
    /// One photo that stays.
    Locked,
    /// The locked photo beside the current one.
    Compare,
    Grid,
}

impl SecondScreenMode {
    const fn as_str(self) -> &'static str {
        match self {
            Self::Loupe => "loupe",
            Self::Locked => "locked",
            Self::Compare => "compare",
            Self::Grid => "grid",
        }
    }
}

/// The monitor the user put the window on.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct SavedMonitor {
    pub interface_path: String,
    pub device_name: String,
}

/// The content of `second-screen.json`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SecondScreenSettings {
    pub open: bool,
    pub mode: SecondScreenMode,
    pub full_screen: bool,
    pub follow_zoom: bool,
    pub caption: bool,
    pub monitor: Option<SavedMonitor>,
    /// The last window that was not full screen: left, top, right, bottom in physical pixels.
    pub window: Option<[i32; 4]>,
}

impl Default for SecondScreenSettings {
    fn default() -> Self {
        Self {
            open: false,
            mode: SecondScreenMode::Loupe,
            full_screen: true,
            follow_zoom: false,
            caption: true,
            monitor: None,
            window: None,
        }
    }
}

/// A rectangle a window can have.
pub fn is_sane_window([left, top, right, bottom]: [i32; 4]) -> bool {
    let inside = [left, top, right, bottom]
        .into_iter()
        .all(|value| (-MAX_COORDINATE..=MAX_COORDINATE).contains(&i64::from(value)));
    let side = |from: i32, to: i32| (1..=MAX_SIDE).contains(&(i64::from(to) - i64::from(from)));
    inside && side(left, right) && side(top, bottom)
}

/// The object of a file this version may read and replace; `None` for a damaged or newer one.
fn own_object(text: &str) -> Option<Map<String, Value>> {
    // A UTF-8 BOM (an editor touched the file) must not make the file unreadable.
    let Ok(Value::Object(object)) = serde_json::from_str(text.trim_start_matches('\u{feff}')) else {
        return None;
    };
    let ours = object
        .get("version")
        .is_none_or(|version| matches!(version.as_u64(), Some(0 | VERSION)));
    ours.then_some(object)
}

fn read_monitor(value: &Value) -> Option<SavedMonitor> {
    let text = |name: &str| value.get(name).and_then(Value::as_str).unwrap_or_default().to_owned();
    let monitor = SavedMonitor {
        interface_path: text("interfacePath"),
        device_name: text("deviceName"),
    };
    (monitor != SavedMonitor::default()).then_some(monitor)
}

fn read_window(value: &Value) -> Option<[i32; 4]> {
    let numbers: Vec<i32> = value
        .as_array()?
        .iter()
        .map(|number| number.as_i64().and_then(|number| i32::try_from(number).ok()))
        .collect::<Option<_>>()?;
    let window: [i32; 4] = numbers.try_into().ok()?;
    is_sane_window(window).then_some(window)
}

/// Parses the file text.
pub fn parse_text(text: &str) -> SecondScreenSettings {
    let mut result = SecondScreenSettings::default();
    let Some(object) = own_object(text) else {
        return result;
    };
    let flag = |name: &str, default: bool| object.get(name).and_then(Value::as_bool).unwrap_or(default);
    result.open = flag("open", result.open);
    result.full_screen = flag("fullScreen", result.full_screen);
    result.follow_zoom = flag("followZoom", result.follow_zoom);
    result.caption = flag("caption", result.caption);
    if object.get("mode").and_then(Value::as_str) == Some(SecondScreenMode::Grid.as_str()) {
        result.mode = SecondScreenMode::Grid;
    }
    result.monitor = object.get("monitor").and_then(read_monitor);
    result.window = object.get("window").and_then(read_window);
    result
}

/// The file text of `value`.
pub fn to_text(value: &SecondScreenSettings) -> String {
    let mut file = json!({
        "version": VERSION,
        "open": value.open,
        "mode": value.mode.as_str(),
        "fullScreen": value.full_screen,
        "followZoom": value.follow_zoom,
        "caption": value.caption,
    });
    if let Some(monitor) = &value.monitor {
        file["monitor"] = json!({
            "interfacePath": monitor.interface_path,
            "deviceName": monitor.device_name,
        });
    }
    if let Some(window) = value.window {
        file["window"] = json!(window);
    }
    file.to_string()
}

/// Lenient read: missing or unreadable or damaged = the defaults.
pub fn load(fs: &dyn FileSystem, path: &Path) -> SecondScreenSettings {
    match fs.read_all_text(path) {
        Ok(text) => parse_text(&text),
        Err(_) => SecondScreenSettings::default(),
    }
}

/// Atomic write; creates the folder first. A damaged file or one of a newer version is left as it is and reported as
/// [`io::ErrorKind::PermissionDenied`]; an existing file that cannot be read is not overwritten either.
pub fn save(fs: &dyn FileSystem, path: &Path, value: &SecondScreenSettings) -> io::Result<()> {
    match fs.read_all_text(path) {
        Ok(text) => {
            if own_object(&text).is_none() {
                return Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    "second-screen.json is damaged or from a newer version",
                ));
            }
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(error),
    }
    if let Some(folder) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
        fs.create_directory(folder)?;
    }
    fs.write_all_text_atomic(path, &to_text(value), false)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::io::physical::PhysicalFileSystem;
    use pr_test_support::TempRoot;

    fn full() -> SecondScreenSettings {
        SecondScreenSettings {
            open: true,
            mode: SecondScreenMode::Grid,
            full_screen: false,
            follow_zoom: true,
            caption: false,
            monitor: Some(SavedMonitor {
                interface_path: r"\\?\DISPLAY#ABC#1".to_owned(),
                device_name: r"\\.\DISPLAY2".to_owned(),
            }),
            window: Some([-1920, 10, -800, 700]),
        }
    }

    #[test]
    fn what_is_written_reads_back() {
        for value in [SecondScreenSettings::default(), full()] {
            assert_eq!(parse_text(&to_text(&value)), value);
        }
    }

    #[test]
    fn a_locked_or_compare_mode_reads_as_loupe() {
        for mode in [SecondScreenMode::Locked, SecondScreenMode::Compare] {
            let written = to_text(&SecondScreenSettings { mode, ..full() });
            assert_eq!(parse_text(&written).mode, SecondScreenMode::Loupe, "{mode:?}");
        }
    }

    #[test]
    fn an_insane_rectangle_is_dropped() {
        for window in [
            "[0,0,0,10]",
            "[0,0,10,-1]",
            "[0,0,100001,10]",
            "[1000000,0,1000001,10]",
            "[0,0,10]",
            "[0,0,10,10,10]",
            "[0,0,10,\"10\"]",
            "[0,0,10,9999999999]",
        ] {
            let text = format!("{{\"version\":1,\"open\":true,\"window\":{window}}}");
            let read = parse_text(&text);
            assert_eq!(read.window, None, "{window}");
            assert!(read.open, "{window}");
        }
        assert!(is_sane_window([0, 0, 100_000, 1]));
    }

    #[test]
    fn a_damaged_or_newer_file_gives_the_defaults_and_is_not_overwritten() {
        let root = TempRoot::new("second-screen-settings");
        let path = root.join("second-screen.json");
        for text in ["{", "[1]", "{\"version\":2,\"open\":true}", "{\"version\":\"1\"}"] {
            std::fs::write(&path, text).unwrap_or_else(|error| panic!("write: {error}"));
            assert_eq!(
                load(&PhysicalFileSystem, &path),
                SecondScreenSettings::default(),
                "{text}"
            );
            let refused = save(&PhysicalFileSystem, &path, &full()).map_err(|error| error.kind());
            assert_eq!(refused, Err(io::ErrorKind::PermissionDenied), "{text}");
            assert_eq!(std::fs::read_to_string(&path).ok().as_deref(), Some(text));
        }
    }

    #[test]
    fn a_save_creates_the_file_and_replaces_it() {
        let root = TempRoot::new("second-screen-save");
        let path = root.join("data").join("second-screen.json");
        assert_eq!(load(&PhysicalFileSystem, &path), SecondScreenSettings::default());
        for value in [full(), SecondScreenSettings::default()] {
            assert!(save(&PhysicalFileSystem, &path, &value).is_ok());
            assert_eq!(load(&PhysicalFileSystem, &path), value);
        }
    }
}
