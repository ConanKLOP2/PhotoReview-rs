//! Rust-only, no C# counterpart (`docs/LIGHTROOM-PLAN.md`, E4): the options of an export and `export.json`, which keeps
//! the last ones used and the named export presets.
//!
//! ```json
//! {"version":1,"last":{"format":"jpeg","quality":92,"longest_side":0},
//!  "presets":[{"name":"Web","format":"jpeg","quality":85,"longest_side":2048}]}
//! ```
//!
//! The rules of [`JsonStore`] hold. A missing value is its default, a number is clamped, and unknown keys stay. An
//! entry with a format this build does not know was written by a newer one: as `last` it reads as the defaults, as a
//! preset it is neither offered nor replaced nor deleted.

use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use serde_json::{Map, Value};

use super::export_format::ExportFormat;
use super::preset::preset_name;
use crate::abstractions::FileSystem;
use crate::library::json_store::{JsonStore, StoreError};
use crate::text::ignore_case_key;

const VERSION: u64 = 1;
const LAST: &str = "last";
const PRESETS: &str = "presets";
const NAME: &str = "name";
const FORMAT: &str = "format";
const QUALITY: &str = "quality";
const LONGEST_SIDE: &str = "longest_side";

/// The most presets the file takes.
pub const MAX_PRESETS: usize = 50;

/// The options of one export.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ExportOptions {
    pub format: ExportFormat,
    /// Of a JPEG; the other formats do not lose anything.
    pub quality: i32,
    /// A photo with a longer side is made smaller; a smaller one is never enlarged.
    pub longest_side: Option<i32>,
}

impl Default for ExportOptions {
    fn default() -> Self {
        Self {
            format: ExportFormat::Jpeg,
            quality: 92,
            longest_side: None,
        }
    }
}

impl ExportOptions {
    /// With the numbers the file takes: a quality of 1 to 100, a side of 16 to 65535 (0 or less keeps the size).
    #[must_use]
    pub fn clamped(self) -> Self {
        Self {
            format: self.format,
            quality: self.quality.clamp(1, 100),
            longest_side: self
                .longest_side
                .filter(|side| *side > 0)
                .map(|side| side.clamp(16, 65_535)),
        }
    }
}

/// Some of the options, chosen on their own: what was not chosen is left as it is.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ExportChanges {
    pub format: Option<ExportFormat>,
    pub quality: Option<i32>,
    pub longest_side: Option<Option<i32>>,
}

impl ExportChanges {
    /// Every value of `options`.
    #[must_use]
    pub fn all(options: ExportOptions) -> Self {
        Self {
            format: Some(options.format),
            quality: Some(options.quality),
            longest_side: Some(options.longest_side),
        }
    }

    #[must_use]
    pub fn is_empty(self) -> bool {
        self == Self::default()
    }

    /// `options` with these values.
    #[must_use]
    pub fn over(self, options: ExportOptions) -> ExportOptions {
        ExportOptions {
            format: self.format.unwrap_or(options.format),
            quality: self.quality.unwrap_or(options.quality),
            longest_side: self.longest_side.unwrap_or(options.longest_side),
        }
    }

    /// These and then `newer`, which wins where both chose.
    #[must_use]
    pub fn then(self, newer: Self) -> Self {
        Self {
            format: newer.format.or(self.format),
            quality: newer.quality.or(self.quality),
            longest_side: newer.longest_side.or(self.longest_side),
        }
    }

    fn write(self, item: &mut Map<String, Value>) {
        let values = self.over(ExportOptions::default()).clamped();
        if self.format.is_some() {
            item.insert(FORMAT.into(), values.format.key().into());
        }
        if self.quality.is_some() {
            item.insert(QUALITY.into(), values.quality.into());
        }
        if self.longest_side.is_some() {
            item.insert(LONGEST_SIDE.into(), values.longest_side.unwrap_or(0).into());
        }
    }
}

/// One named set of options.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExportPreset {
    pub name: String,
    pub options: ExportOptions,
}

/// What `export.json` holds, as far as this build can use it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ExportSettings {
    pub last: ExportOptions,
    /// In the order of the file, the first of two entries of one name.
    pub presets: Vec<ExportPreset>,
}

/// What [`ExportStore::save_preset`] did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ExportSaveOutcome {
    Saved,
    /// Already stored under this spelling with these options; nothing was written.
    Unchanged,
    /// Another preset has the name; nothing was written. Ask, then save again with it as `replacing`.
    NameTaken(ExportPreset),
    /// See [`preset_name`].
    InvalidName,
    /// [`MAX_PRESETS`] are stored; nothing was written.
    Full,
}

/// A preset of the file; no options: its format is unknown here.
struct Stored {
    name: String,
    options: Option<ExportOptions>,
}

struct Parsed {
    /// `None`: its format is unknown here.
    last: Option<ExportOptions>,
    presets: Vec<Stored>,
}

/// A whole number, one too large for `i64` as the largest.
fn integer(fields: &Map<String, Value>, key: &str) -> Result<Option<i64>, StoreError> {
    let Some(value) = fields.get(key) else {
        return Ok(None);
    };
    value
        .as_i64()
        .or_else(|| value.as_u64().map(|_| i64::MAX))
        .map(Some)
        .ok_or(StoreError::Damaged)
}

/// The options of an entry; `None` for an unknown format.
fn options(fields: &Map<String, Value>) -> Result<Option<ExportOptions>, StoreError> {
    let defaults = ExportOptions::default();
    let format = match fields.get(FORMAT) {
        None => Some(defaults.format),
        Some(value) => ExportFormat::parse(value.as_str().ok_or(StoreError::Damaged)?),
    };
    let quality = integer(fields, QUALITY)?.map_or(defaults.quality, |value| {
        i32::try_from(value.clamp(1, 100)).unwrap_or(defaults.quality)
    });
    let longest_side = match integer(fields, LONGEST_SIDE)? {
        None => defaults.longest_side,
        Some(value) => i32::try_from(value.clamp(0, 65_535)).ok(),
    };
    Ok(format.map(|format| {
        ExportOptions {
            format,
            quality,
            longest_side,
        }
        .clamped()
    }))
}

fn parse_preset(item: &Value) -> Result<Stored, StoreError> {
    let fields = item.as_object().ok_or(StoreError::Damaged)?;
    let name = fields
        .get(NAME)
        .and_then(Value::as_str)
        .and_then(preset_name)
        .ok_or(StoreError::Damaged)?;
    Ok(Stored {
        name,
        options: options(fields)?,
    })
}

/// `Damaged` for any shape this build does not write. The presets are in the order of the file, one for one.
fn parse(fields: &Map<String, Value>) -> Result<Parsed, StoreError> {
    let last = match fields.get(LAST) {
        None => Some(ExportOptions::default()),
        Some(last) => options(last.as_object().ok_or(StoreError::Damaged)?)?,
    };
    let presets = match fields.get(PRESETS) {
        None => Vec::new(),
        Some(list) => list
            .as_array()
            .ok_or(StoreError::Damaged)?
            .iter()
            .map(parse_preset)
            .collect::<Result<_, _>>()?,
    };
    Ok(Parsed { last, presets })
}

fn fill(item: &mut Map<String, Value>, name: &str, options: ExportOptions) {
    item.insert(NAME.into(), name.into());
    ExportChanges::all(options).write(item);
}

/// `export.json`. Names are compared ignoring case.
#[derive(Debug)]
pub struct ExportStore {
    store: JsonStore,
}

impl ExportStore {
    pub fn new(file_system: Arc<dyn FileSystem>, path: PathBuf) -> Self {
        Self {
            store: JsonStore::new(file_system, path, VERSION),
        }
    }

    #[must_use]
    pub fn with_lock_wait(mut self, wait: Duration) -> Self {
        self.store = self.store.with_lock_wait(wait);
        self
    }

    /// The defaults when there is no file; this then takes no lock and creates nothing.
    pub fn load(&self) -> Result<ExportSettings, StoreError> {
        if !self.store.exists() {
            return Ok(ExportSettings::default());
        }
        let parsed = parse(&self.store.read()?)?;
        let mut seen = HashSet::new();
        let presets = parsed
            .presets
            .into_iter()
            .filter(|stored| seen.insert(ignore_case_key(&stored.name)))
            .filter_map(|stored| {
                let name = stored.name;
                stored.options.map(|options| ExportPreset { name, options })
            })
            .collect();
        Ok(ExportSettings {
            last: parsed.last.unwrap_or_default(),
            presets,
        })
    }

    /// Writes the chosen values into `last`; the others stay as the file has them now.
    pub fn remember(&self, changes: ExportChanges) -> Result<(), StoreError> {
        if changes.is_empty() {
            return Ok(());
        }
        self.store.update(|fields| {
            // An unknown format would hide every other value of the entry, so all of them are written then.
            let written = match parse(fields)?.last {
                Some(_) => changes,
                None => ExportChanges::all(changes.over(ExportOptions::default())),
            };
            let last = fields
                .entry(LAST)
                .or_insert_with(|| Value::Object(Map::new()))
                .as_object_mut()
                .ok_or(StoreError::Damaged)?;
            let before = last.clone();
            written.write(last);
            Ok(*last != before)
        })
    }

    /// Adds a preset, or replaces the one of this name. As [`super::preset::PresetStore::save`], a preset is replaced
    /// only when `replacing` is what is stored now. A name held by a preset that [`Self::load`] leaves out is
    /// [`StoreError::Newer`].
    pub fn save_preset(
        &self,
        name: &str,
        options: ExportOptions,
        replacing: Option<&ExportPreset>,
    ) -> Result<ExportSaveOutcome, StoreError> {
        let Some(name) = preset_name(name) else {
            return Ok(ExportSaveOutcome::InvalidName);
        };
        let options = options.clamped();
        let key = ignore_case_key(&name);
        let mut outcome = ExportSaveOutcome::Saved;
        self.store.update(|fields| {
            let parsed = parse(fields)?;
            let found = parsed
                .presets
                .iter()
                .enumerate()
                .find(|(_, stored)| ignore_case_key(&stored.name) == key);
            if let Some((_, stored)) = found {
                let Some(old) = stored.options else {
                    return Err(StoreError::Newer);
                };
                if stored.name == name && old == options {
                    outcome = ExportSaveOutcome::Unchanged;
                    return Ok(false);
                }
                if replacing.is_none_or(|replacing| replacing.name != stored.name || replacing.options != old) {
                    outcome = ExportSaveOutcome::NameTaken(ExportPreset {
                        name: stored.name.clone(),
                        options: old,
                    });
                    return Ok(false);
                }
            } else if parsed.presets.len() >= MAX_PRESETS {
                outcome = ExportSaveOutcome::Full;
                return Ok(false);
            }
            let list = fields
                .entry(PRESETS)
                .or_insert_with(|| Value::Array(Vec::new()))
                .as_array_mut()
                .ok_or(StoreError::Damaged)?;
            match found
                .and_then(|(at, _)| list.get_mut(at))
                .and_then(Value::as_object_mut)
            {
                Some(item) => fill(item, &name, options),
                None => {
                    let mut item = Map::new();
                    fill(&mut item, &name, options);
                    list.push(Value::Object(item));
                }
            }
            Ok(true)
        })?;
        Ok(outcome)
    }

    /// Deletes every entry of this name; `false` when there is none. A preset [`Self::load`] leaves out is
    /// [`StoreError::Newer`] and stays.
    pub fn delete_preset(&self, name: &str) -> Result<bool, StoreError> {
        let Some(name) = preset_name(name) else {
            return Ok(false);
        };
        if !self.store.exists() {
            return Ok(false);
        }
        let key = ignore_case_key(&name);
        let mut deleted = false;
        self.store.update(|fields| {
            let parsed = parse(fields)?;
            let named = |stored: &&Stored| ignore_case_key(&stored.name) == key;
            match parsed.presets.iter().find(named) {
                None => return Ok(false),
                Some(first) if first.options.is_none() => return Err(StoreError::Newer),
                Some(_) => {}
            }
            let mut doomed = parsed
                .presets
                .iter()
                .map(|stored| stored.options.is_some() && named(&stored));
            let list = fields
                .get_mut(PRESETS)
                .and_then(Value::as_array_mut)
                .ok_or(StoreError::Damaged)?;
            list.retain(|_| !doomed.next().unwrap_or(false));
            deleted = true;
            Ok(true)
        })?;
        Ok(deleted)
    }
}
