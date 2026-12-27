//! Rust-only, no C# counterpart: how the photo analysis by a hosted model is set up, in `analysis-settings.json`
//! ([`AppPaths::analysis_settings_file`](crate::app_paths::AppPaths)). The API key is not in this file or in these
//! types.
//!
//! ```json
//! {"version": 1, "enabled": false, "model": "claude-opus-5-6", "runLimitCents": 100}
//! ```
//!
//! A missing file gives the defaults (off) and is writable. A file that cannot be understood (unreadable, not a JSON
//! object, newer version, a field of the wrong type, a model this build does not know, bytes that are not text) gives
//! the defaults, so the analysis is off, and is never overwritten: nothing is sent to a model the user did not choose.
//! A run limit that is not one of [`RUN_LIMITS_CENTS`] reads as the next lower one, or the lowest. Unknown fields
//! survive a save. U+FFFD counts as "not text": the reader puts it in place of bytes it cannot decode.

use std::fmt;
use std::io;
use std::path::Path;

use serde_json::{Map, Value};

use crate::abstractions::FileSystem;
use crate::analysis::models::AnalysisModel;

const VERSION: u64 = 1;
const ENABLED: &str = "enabled";
const MODEL: &str = "model";
const RUN_LIMIT: &str = "runLimitCents";

/// The limits of one run the user chooses from, in cents, ascending.
pub const RUN_LIMITS_CENTS: [u32; 4] = [50, 100, 200, 500];
const DEFAULT_RUN_LIMIT_CENTS: u32 = 100;
const NANO_PER_CENT: u64 = 10_000_000;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AnalysisSettings {
    pub enabled: bool,
    pub model: AnalysisModel,
    /// The most one run may cost.
    pub run_limit_cents: u32,
}

impl Default for AnalysisSettings {
    fn default() -> Self {
        Self {
            enabled: false,
            model: AnalysisModel::default(),
            run_limit_cents: DEFAULT_RUN_LIMIT_CENTS,
        }
    }
}

impl AnalysisSettings {
    /// The run limit in nano-dollars, the unit of the prices.
    pub fn limit_nano(&self) -> u64 {
        u64::from(self.run_limit_cents).saturating_mul(NANO_PER_CENT)
    }
}

/// The listed limit for `cents`.
fn listed_limit(cents: u64) -> u32 {
    let [lowest, ..] = RUN_LIMITS_CENTS;
    RUN_LIMITS_CENTS
        .into_iter()
        .rev()
        .find(|&limit| u64::from(limit) <= cents)
        .unwrap_or(lowest)
}

/// The settings `fields` holds; `None` when a field of ours is not what this version understands.
fn parse(fields: &Map<String, Value>) -> Option<AnalysisSettings> {
    let defaults = AnalysisSettings::default();
    Some(AnalysisSettings {
        enabled: fields.get(ENABLED).map_or(Some(defaults.enabled), Value::as_bool)?,
        model: match fields.get(MODEL) {
            None => defaults.model,
            Some(id) => AnalysisModel::from_id(id.as_str()?)?,
        },
        run_limit_cents: match fields.get(RUN_LIMIT) {
            None => defaults.run_limit_cents,
            Some(cents) => listed_limit(cents.as_u64()?),
        },
    })
}

/// The settings as loaded, with what is needed to save them without losing anything.
#[derive(Clone)]
pub struct AnalysisSettingsFile {
    pub settings: AnalysisSettings,
    writable: bool,
    fields: Map<String, Value>,
}

impl fmt::Debug for AnalysisSettingsFile {
    /// Without the unknown fields: someone may have typed a secret into the file.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AnalysisSettingsFile")
            .field("settings", &self.settings)
            .field("writable", &self.writable)
            .finish_non_exhaustive()
    }
}

impl AnalysisSettingsFile {
    pub fn load(file_system: &dyn FileSystem, path: &Path) -> Self {
        let mut loaded = Self {
            settings: AnalysisSettings::default(),
            writable: false,
            fields: Map::new(),
        };
        let text = match file_system.read_all_text(path) {
            Ok(text) => text,
            Err(error) => {
                loaded.writable = error.kind() == io::ErrorKind::NotFound;
                return loaded;
            }
        };
        if text.contains(char::REPLACEMENT_CHARACTER) {
            return loaded;
        }
        let Ok(Value::Object(fields)) = serde_json::from_str(&text) else {
            return loaded;
        };
        let known_version = fields
            .get("version")
            .is_none_or(|version| version.as_u64().is_some_and(|v| v <= VERSION));
        if let Some(settings) = parse(&fields).filter(|_| known_version) {
            loaded.settings = settings;
            loaded.writable = true;
            loaded.fields = fields;
        }
        loaded
    }

    /// False when the file on disk must be left as it is.
    pub fn is_writable(&self) -> bool {
        self.writable
    }

    /// # Errors
    /// `PermissionDenied` for a file that must be left as it is, else what the write gives.
    pub fn save(&self, file_system: &dyn FileSystem, path: &Path) -> io::Result<()> {
        if !self.writable {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "photo analysis settings file is damaged or newer and is not overwritten",
            ));
        }
        let settings = &self.settings;
        let mut fields = self.fields.clone();
        fields.insert("version".into(), VERSION.into());
        fields.insert(ENABLED.into(), settings.enabled.into());
        fields.insert(MODEL.into(), settings.model.id().into());
        fields.insert(RUN_LIMIT.into(), listed_limit(settings.run_limit_cents.into()).into());
        let text = serde_json::to_string_pretty(&Value::Object(fields)).map_err(io::Error::other)?;
        file_system.write_all_text_atomic(path, &text, true)
    }
}
