//! Rust-only, no C# counterpart (`docs/LIGHTROOM-PLAN.md`, E5; ADR-D-2026-12-22): named tone presets in
//! `presets.json` (see [`json_store`](crate::library::json_store) for the sharing and damage rules), and copy and paste
//! of the same values between photos.
//!
//! A preset and a copy hold the four sliders only: applying or pasting never changes the crop.
//!
//! ```json
//! {"version": 1, "presets": [{"name": "Warm", "exposure": 20, "temperature": 15, "tint": 0, "contrast": 5}]}
//! ```

use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use serde_json::{Map, Value};

use super::recipe::EditRecipe;
use super::store::slider;
use crate::abstractions::FileSystem;
use crate::library::json_store::{JsonStore, StoreError};
use crate::text::ignore_case_key;

/// The longest preset name, in characters.
pub const MAX_NAME_CHARS: usize = 64;

const VERSION: u64 = 1;
const PRESETS: &str = "presets";
const NAME: &str = "name";
const EXPOSURE: &str = "exposure";
const TEMPERATURE: &str = "temperature";
const TINT: &str = "tint";
const CONTRAST: &str = "contrast";

/// The values a preset or a copy carries. Applying them sets all four; nothing is added to what was there.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct PresetValues {
    /// Hundredths of an EV.
    pub exposure: i32,
    pub temperature: i32,
    pub tint: i32,
    pub contrast: i32,
}

impl PresetValues {
    /// The sliders of `recipe`, inside their ranges.
    #[must_use]
    pub fn of(recipe: &EditRecipe) -> Self {
        Self {
            exposure: recipe.exposure,
            temperature: recipe.temperature,
            tint: recipe.tint,
            contrast: recipe.contrast,
        }
        .clamped()
    }

    /// Every value inside its range.
    #[must_use]
    pub fn clamped(self) -> Self {
        // The ranges are those of a recipe, defined in one place.
        let recipe = EditRecipe {
            exposure: self.exposure,
            temperature: self.temperature,
            tint: self.tint,
            contrast: self.contrast,
            ..EditRecipe::default()
        }
        .clamped();
        Self {
            exposure: recipe.exposure,
            temperature: recipe.temperature,
            tint: recipe.tint,
            contrast: recipe.contrast,
        }
    }

    /// `recipe` with these sliders; its crop is returned as it is.
    #[must_use]
    pub fn apply_to(self, recipe: &EditRecipe) -> EditRecipe {
        let values = self.clamped();
        EditRecipe {
            exposure: values.exposure,
            temperature: values.temperature,
            tint: values.tint,
            contrast: values.contrast,
            crop: recipe.crop,
            ..*recipe
        }
    }
}

/// What was copied from a photo, kept in memory by its owner; neither the Windows clipboard nor a file.
#[derive(Debug, Clone, Copy, Default)]
pub struct EditClipboard {
    values: Option<PresetValues>,
}

impl EditClipboard {
    /// Replaces what was copied. An unedited photo is copied too: pasting it resets the tone.
    pub fn copy(&mut self, recipe: &EditRecipe) {
        self.values = Some(PresetValues::of(recipe));
    }

    /// Whether nothing has been copied yet.
    pub fn is_empty(&self) -> bool {
        self.values.is_none()
    }

    /// `target` with the copied sliders and its own crop; `None` when nothing has been copied.
    #[must_use]
    pub fn paste(&self, target: &EditRecipe) -> Option<EditRecipe> {
        self.values.map(|values| values.apply_to(target))
    }
}

/// `name` as it is stored (trimmed); `None` when it cannot be a preset name: empty, longer than [`MAX_NAME_CHARS`] or
/// with a control character.
#[must_use]
pub fn preset_name(name: &str) -> Option<String> {
    let name = name.trim();
    let usable = !name.is_empty() && name.chars().count() <= MAX_NAME_CHARS && !name.chars().any(char::is_control);
    usable.then(|| name.to_owned())
}

/// One stored preset.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Preset {
    pub name: String,
    pub values: PresetValues,
}

/// What [`PresetStore::save`] did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SaveOutcome {
    Saved,
    /// Already stored under this spelling with these values; nothing was written.
    Unchanged,
    /// Another preset has the name; nothing was written. Ask, then save again with it as `replacing`.
    NameTaken(Preset),
    /// See [`preset_name`].
    InvalidName,
}

fn parse_preset(item: &Value) -> Option<Preset> {
    let fields = item.as_object()?;
    let values = PresetValues {
        exposure: slider(fields, EXPOSURE)?,
        temperature: slider(fields, TEMPERATURE)?,
        tint: slider(fields, TINT)?,
        contrast: slider(fields, CONTRAST)?,
    };
    Some(Preset {
        // As `save` stores it, so a hand-written " Warm " is the preset "Warm" and can be replaced.
        name: preset_name(fields.get(NAME)?.as_str()?)?,
        values: values.clamped(),
    })
}

/// `Damaged` for any shape this build does not write, a name [`preset_name`] refuses included; a name with spaces
/// around it is read trimmed. The result is in the order of the file, one for one.
fn parse(fields: &Map<String, Value>) -> Result<Vec<Preset>, StoreError> {
    let Some(list) = fields.get(PRESETS) else {
        return Ok(Vec::new());
    };
    list.as_array()
        .and_then(|list| list.iter().map(parse_preset).collect())
        .ok_or(StoreError::Damaged)
}

/// Writes what this build knows about a preset into `item`; other fields stay.
fn fill(item: &mut Map<String, Value>, name: &str, values: PresetValues) {
    item.insert(NAME.into(), name.into());
    item.insert(EXPOSURE.into(), values.exposure.into());
    item.insert(TEMPERATURE.into(), values.temperature.into());
    item.insert(TINT.into(), values.tint.into());
    item.insert(CONTRAST.into(), values.contrast.into());
}

/// The presets of `presets.json`. Names are compared ignoring case.
#[derive(Debug)]
pub struct PresetStore {
    store: JsonStore,
}

impl PresetStore {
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

    /// In the order of the file, the first of two entries of one name. With no file this takes no lock and creates
    /// nothing.
    pub fn load(&self) -> Result<Vec<Preset>, StoreError> {
        if !self.store.exists() {
            return Ok(Vec::new());
        }
        let mut presets = parse(&self.store.read()?)?;
        let mut seen = HashSet::new();
        presets.retain(|preset| seen.insert(ignore_case_key(&preset.name)));
        Ok(presets)
    }

    /// Adds a preset, or replaces the one of this name. A preset is replaced only when `replacing` is what is stored
    /// now, so the caller has asked about exactly that; the store itself never waits for an answer. With `replacing`
    /// given and the name no longer stored, the preset is added.
    pub fn save(
        &self,
        name: &str,
        values: PresetValues,
        replacing: Option<&Preset>,
    ) -> Result<SaveOutcome, StoreError> {
        let Some(name) = preset_name(name) else {
            return Ok(SaveOutcome::InvalidName);
        };
        let values = values.clamped();
        let key = ignore_case_key(&name);
        let mut outcome = SaveOutcome::Saved;
        self.store.update(|fields| {
            let stored = parse(fields)?;
            let found = stored
                .iter()
                .enumerate()
                .find(|(_, preset)| ignore_case_key(&preset.name) == key);
            if let Some((_, old)) = found {
                if old.name == name && old.values == values {
                    outcome = SaveOutcome::Unchanged;
                    return Ok(false);
                }
                if replacing != Some(old) {
                    outcome = SaveOutcome::NameTaken(old.clone());
                    return Ok(false);
                }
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
                Some(item) => fill(item, &name, values),
                None => {
                    let mut item = Map::new();
                    fill(&mut item, &name, values);
                    list.push(Value::Object(item));
                }
            }
            Ok(true)
        })?;
        Ok(outcome)
    }
}
