//! Rust-only (no C# counterpart): the workspace layout choice, the panel flags, the thumbnail cell size and the "save CPU
//! and RAM" switch, stored in their own file `workspace.json` next to `config.json` (ADR-D-2026-12-24), so `config.json`
//! stays identical to C#.
//!
//! Format: `{"version":1,"layout":"classic","panels":{"top":true,"left":true,"right":true,"film":true},"cell":180}`.
//! Reading never fails: a missing, unreadable or damaged file, or a newer `version`, gives the defaults. A missing
//! field takes its default, an unknown field is ignored. Writing is an atomic replace and never overwrites a file of a
//! newer version. `"saveCpuAndRam":true` is written only while that switch is on; a value that is not a boolean reads as
//! off and leaves the other fields alone.

use std::io;
use std::path::Path;

use serde_json::{Map, Value};

use crate::abstractions::FileSystem;

/// File name of the workspace file, next to `config.json`.
pub const WORKSPACE_FILE_NAME: &str = "workspace.json";

const VERSION: u64 = 1;

/// Smallest thumbnail cell, DIP.
pub const MIN_CELL_DIP: u16 = 120;
/// Largest thumbnail cell, DIP.
pub const MAX_CELL_DIP: u16 = 280;
/// Thumbnail cell of a new install, DIP.
pub const DEFAULT_CELL_DIP: u16 = 180;

/// Which layout the main window uses.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum LayoutChoice {
    /// The photo fills the window (the C# layout).
    #[default]
    Classic,
    /// Side panels, grid and filmstrip.
    Workspace,
}

impl LayoutChoice {
    const fn as_str(self) -> &'static str {
        match self {
            Self::Classic => "classic",
            Self::Workspace => "workspace",
        }
    }

    fn parse(text: &str) -> Option<Self> {
        [Self::Classic, Self::Workspace]
            .into_iter()
            .find(|choice| choice.as_str().eq_ignore_ascii_case(text))
    }
}

/// Which workspace panels the user keeps open. An automatic collapse of a small window never changes them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PanelFlags {
    pub top: bool,
    pub left: bool,
    pub right: bool,
    pub film: bool,
}

impl Default for PanelFlags {
    fn default() -> Self {
        Self {
            top: true,
            left: true,
            right: true,
            film: true,
        }
    }
}

/// The content of `workspace.json`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WorkspaceSettings {
    pub layout: LayoutChoice,
    pub panels: PanelFlags,
    /// Thumbnail cell size in DIP, [`MIN_CELL_DIP`]..=[`MAX_CELL_DIP`].
    pub cell_dip: u16,
    /// Preload only around the current photo and keep a smaller preview cache.
    pub save_cpu_and_ram: bool,
}

impl Default for WorkspaceSettings {
    fn default() -> Self {
        Self {
            layout: LayoutChoice::Classic,
            panels: PanelFlags::default(),
            cell_dip: DEFAULT_CELL_DIP,
            save_cpu_and_ram: false,
        }
    }
}

/// Parses the file text; any damage or a newer version gives the defaults.
pub fn parse_text(text: &str) -> WorkspaceSettings {
    try_parse(text).unwrap_or_default()
}

fn json_of(text: &str) -> Option<Value> {
    // A UTF-8 BOM (an editor touched the file) must not make the file unreadable.
    serde_json::from_str(text.trim_start_matches('\u{feff}')).ok()
}

fn try_parse(text: &str) -> Option<WorkspaceSettings> {
    let value = json_of(text)?;
    let object = value.as_object()?;
    if object
        .get("version")
        .is_some_and(|v| !matches!(v.as_u64(), Some(0 | VERSION)))
    {
        return None;
    }
    let mut result = WorkspaceSettings::default();
    if let Some(layout) = object.get("layout") {
        result.layout = LayoutChoice::parse(layout.as_str()?)?;
    }
    if let Some(panels) = object.get("panels") {
        let panels = panels.as_object()?;
        read_flag(panels, "top", &mut result.panels.top)?;
        read_flag(panels, "left", &mut result.panels.left)?;
        read_flag(panels, "right", &mut result.panels.right)?;
        read_flag(panels, "film", &mut result.panels.film)?;
    }
    if let Some(cell) = object.get("cell") {
        let cell = cell.as_u64()?.clamp(u64::from(MIN_CELL_DIP), u64::from(MAX_CELL_DIP));
        result.cell_dip = u16::try_from(cell).unwrap_or(DEFAULT_CELL_DIP);
    }
    result.save_cpu_and_ram = object.get("saveCpuAndRam").and_then(Value::as_bool).unwrap_or(false);
    Some(result)
}

/// A missing flag keeps the value in `slot`; a flag that is not a boolean is damage (`None`).
fn read_flag(panels: &Map<String, Value>, name: &str, slot: &mut bool) -> Option<()> {
    if let Some(value) = panels.get(name) {
        *slot = value.as_bool()?;
    }
    Some(())
}

/// The file text of `value` (no trailing newline, like the other Rust-written JSON); the cell size is clamped.
pub fn to_text(value: &WorkspaceSettings) -> String {
    let PanelFlags { top, left, right, film } = value.panels;
    let low_resource = if value.save_cpu_and_ram {
        ",\"saveCpuAndRam\":true"
    } else {
        ""
    };
    format!(
        "{{\"version\":{VERSION},\"layout\":\"{}\",\"panels\":{{\"top\":{top},\"left\":{left},\"right\":{right},\"film\":{film}}},\"cell\":{}{low_resource}}}",
        value.layout.as_str(),
        value.cell_dip.clamp(MIN_CELL_DIP, MAX_CELL_DIP),
    )
}

/// Lenient read: missing or unreadable or damaged = the defaults.
pub fn load(fs: &dyn FileSystem, path: &Path) -> WorkspaceSettings {
    match fs.read_all_text(path) {
        Ok(text) => parse_text(&text),
        Err(_) => WorkspaceSettings::default(),
    }
}

/// Atomic write; creates the folder first. A file of a newer version is left as it is and reported as
/// [`io::ErrorKind::PermissionDenied`]; an existing file that cannot be read is not overwritten either.
pub fn save(fs: &dyn FileSystem, path: &Path, value: &WorkspaceSettings) -> io::Result<()> {
    match fs.read_all_text(path) {
        Ok(text) => {
            let newer = json_of(&text)
                .and_then(|v| v.get("version").and_then(Value::as_f64))
                .is_some_and(|version| version > VERSION as f64);
            if newer {
                return Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    "workspace.json was written by a newer version",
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
