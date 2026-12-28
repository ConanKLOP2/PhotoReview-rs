//! Rust-only (no C# counterpart): settings of colour management, stored in `colour-settings.json`.
//!
//! Format: `{"version":1,"monitorManagement":"off","proofProfile":"..","intent":"relative","blackPoint":true,
//! "simulatePaper":false,"warnGamut":false}`. Whether the proof is shown is not stored: it starts off in every session.
//! Reading never fails: a missing, unreadable or damaged file, or a newer `version`, gives the defaults; a field of the
//! wrong kind takes its default. Writing is an atomic replace and never overwrites a damaged file or one of a newer
//! version.

use std::io;
use std::path::Path;

use serde_json::{Map, Value, json};

use crate::abstractions::FileSystem;

const VERSION: u64 = 1;

/// Whether pictures are converted to the profile of the monitor.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum MonitorManagement {
    #[default]
    Off,
    Auto,
}

impl MonitorManagement {
    const ALL: [Self; 2] = [Self::Off, Self::Auto];

    const fn as_str(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Auto => "auto",
        }
    }
}

/// How colours outside the target of a proof are fitted into it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum RenderingIntent {
    Perceptual,
    #[default]
    Relative,
    Saturation,
    Absolute,
}

impl RenderingIntent {
    const ALL: [Self; 4] = [Self::Perceptual, Self::Relative, Self::Saturation, Self::Absolute];

    const fn as_str(self) -> &'static str {
        match self {
            Self::Perceptual => "perceptual",
            Self::Relative => "relative",
            Self::Saturation => "saturation",
            Self::Absolute => "absolute",
        }
    }
}

/// The content of `colour-settings.json`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ColourSettings {
    pub monitor_management: MonitorManagement,
    /// The ICC file a proof simulates.
    pub proof_profile: Option<String>,
    pub intent: RenderingIntent,
    pub black_point: bool,
    pub simulate_paper: bool,
    pub warn_gamut: bool,
}

impl Default for ColourSettings {
    fn default() -> Self {
        Self {
            monitor_management: MonitorManagement::Off,
            proof_profile: None,
            intent: RenderingIntent::Relative,
            black_point: true,
            simulate_paper: false,
            warn_gamut: false,
        }
    }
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

/// Parses the file text.
pub fn parse_text(text: &str) -> ColourSettings {
    let mut result = ColourSettings::default();
    let Some(object) = own_object(text) else {
        return result;
    };
    let flag = |name: &str, default: bool| object.get(name).and_then(Value::as_bool).unwrap_or(default);
    let word = |name: &str| object.get(name).and_then(Value::as_str);
    result.black_point = flag("blackPoint", result.black_point);
    result.simulate_paper = flag("simulatePaper", result.simulate_paper);
    result.warn_gamut = flag("warnGamut", result.warn_gamut);
    if let Some(value) = MonitorManagement::ALL
        .into_iter()
        .find(|value| word("monitorManagement") == Some(value.as_str()))
    {
        result.monitor_management = value;
    }
    if let Some(value) = RenderingIntent::ALL
        .into_iter()
        .find(|value| word("intent") == Some(value.as_str()))
    {
        result.intent = value;
    }
    result.proof_profile = word("proofProfile").filter(|path| !path.is_empty()).map(str::to_owned);
    result
}

/// The file text of `value`.
pub fn to_text(value: &ColourSettings) -> String {
    let mut file = json!({
        "version": VERSION,
        "monitorManagement": value.monitor_management.as_str(),
        "intent": value.intent.as_str(),
        "blackPoint": value.black_point,
        "simulatePaper": value.simulate_paper,
        "warnGamut": value.warn_gamut,
    });
    if let Some(profile) = &value.proof_profile {
        file["proofProfile"] = json!(profile);
    }
    file.to_string()
}

/// Lenient read: missing or unreadable or damaged = the defaults.
pub fn load(fs: &dyn FileSystem, path: &Path) -> ColourSettings {
    match fs.read_all_text(path) {
        Ok(text) => parse_text(&text),
        Err(_) => ColourSettings::default(),
    }
}

/// Atomic write; creates the folder first. A damaged file or one of a newer version is left as it is and reported as
/// [`io::ErrorKind::PermissionDenied`]; an existing file that cannot be read is not overwritten either.
pub fn save(fs: &dyn FileSystem, path: &Path, value: &ColourSettings) -> io::Result<()> {
    match fs.read_all_text(path) {
        Ok(text) => {
            if own_object(&text).is_none() {
                return Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    "colour-settings.json is damaged or from a newer version",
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
