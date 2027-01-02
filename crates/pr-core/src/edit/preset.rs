//! Rust-only, no C# counterpart (`docs/LIGHTROOM-PLAN.md`, E5; ADR-D-2026-12-22): named tone presets in
//! `presets.json` (see [`json_store`](crate::library::json_store) for the sharing and damage rules), and copy and paste
//! of the same values between photos.
//!
//! A preset and a copy hold every tone, colour and curve value, and the perspective correction of a photo that has one
//! ([`PresetValues::perspective`]). Applying or pasting never changes the crop, the turns,
//! the straighten angle, the lens corrections, the sensor development of a RAW, its AI noise reduction (the denoised
//! picture is one of that photo alone) or the local adjustments. A copy also
//! keeps the lens corrections of its photo, which only a paste of their own gives to another ([`EditClipboard::lens`]),
//! and its crop and straighten angle, likewise ([`EditClipboard::geometry`]).
//!
//! ```json
//! {"version": 1, "presets": [{"name": "Warm", "exposure": 20, "temperature": 15, "tint": 0, "contrast": 5,
//!   "develop": {"highlights": -40, "stamp": {"exposure": 20, "temperature": 15, "tint": 0, "contrast": 5}}}]}
//! ```
//!
//! An older build replaces only the first four values and keeps `develop`. The `stamp` there is a copy of the four
//! values the object was written with; when it differs, the object belongs to other values and counts as absent.
//!
//! The released build replaces a preset by writing a new stamp of the four values and keeps the `develop` keys it does
//! not know. So a stamp of a preset with colour mix, sharpening, noise reduction or vignette also holds `"fields": 2`,
//! and without it those values count as 0. Local contrast came later and needs `"fields": 3` in the same way, haze removal
//! and surface detail `"fields": 4`, the curves of free points `"fields": 5`, colour grading `"fields": 6`, film grain
//! `"fields": 7`, camera calibration `"fields": 8`, the perspective (the `persp_*` keys) `"fields": 9`. The seed of the grain belongs to a photo, so a preset and a copy
//! hold none.

use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use serde_json::{Map, Value};

use super::develop_json;
use super::recipe::{
    ColorMix, CropRecipe, Detail, DevelopSet, DevelopTone, EditRecipe, Geometry, Grading, Grain, LensRecipe,
    Perspective, Presence, Vignette,
};
use super::store::slider;
use crate::abstractions::FileSystem;
use crate::library::json_store::{JsonStore, StoreError};
use crate::output::app_backup::StoreMerge;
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
const DEVELOP: &str = "develop";
const STAMP: &str = "stamp";
/// In the stamp: which `develop` values were written with it. A release that adds `develop` values takes the next
/// number; a build drops the values newer than the marker of the stamp, group by group.
const FIELDS: &str = "fields";
/// The marker of colour mix, sharpening, noise reduction and vignette.
const FIELDS_DETAIL: u64 = 2;
/// The marker of local contrast; it covers the values of the earlier ones.
const FIELDS_PRESENCE: u64 = 3;
/// The marker of haze removal and surface detail; it covers the values of the earlier ones.
const FIELDS_HAZE_TEXTURE: u64 = 4;
/// The marker of the curves of free points; it covers the values of the earlier ones.
const FIELDS_CURVES: u64 = 5;
/// The marker of colour grading; it covers the values of the earlier ones.
const FIELDS_GRADING: u64 = 6;
/// The marker of film grain; it covers the values of the earlier ones.
const FIELDS_GRAIN: u64 = 7;
/// The marker of camera calibration; it covers the values of the earlier ones.
const FIELDS_CALIBRATION: u64 = 8;
/// The marker of the perspective correction; it covers the values of the earlier ones.
const FIELDS_PERSPECTIVE: u64 = 9;

/// The values a preset or a copy carries. Applying them sets all of them; nothing is added to what was there.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct PresetValues {
    /// Hundredths of an EV.
    pub exposure: i32,
    pub temperature: i32,
    pub tint: i32,
    pub contrast: i32,
    pub develop: DevelopTone,
    /// The perspective correction as it is seen on the screen (that of a photo with no quarter turn). `None`: the photo
    /// these values are given to keeps its own, which is so for every preset stored before this value and for values
    /// of a photo without a perspective; a preset or a copy never takes a perspective away.
    pub perspective: Option<Perspective>,
}

impl PresetValues {
    /// The tone, colour, curve and perspective values of `recipe`, inside their ranges.
    #[must_use]
    pub fn of(recipe: &EditRecipe) -> Self {
        Self {
            exposure: recipe.exposure,
            temperature: recipe.temperature,
            tint: recipe.tint,
            contrast: recipe.contrast,
            develop: recipe.develop.clone(),
            perspective: Some(recipe.geometry.perspective.turned(recipe.geometry.turns)),
        }
        .clamped()
    }

    /// Every value inside its range, and no grain seed.
    #[must_use]
    pub fn clamped(&self) -> Self {
        // The ranges are those of a recipe, defined in one place.
        let recipe = EditRecipe {
            exposure: self.exposure,
            temperature: self.temperature,
            tint: self.tint,
            contrast: self.contrast,
            develop: self.develop.clone(),
            ..EditRecipe::default()
        }
        .clamped();
        let mut develop = recipe.develop;
        develop.grain.seed = 0;
        Self {
            exposure: recipe.exposure,
            temperature: recipe.temperature,
            tint: recipe.tint,
            contrast: recipe.contrast,
            develop,
            perspective: self
                .perspective
                .map(Perspective::clamped)
                .filter(|perspective| !perspective.is_neutral()),
        }
    }

    /// `recipe` with these values; its crop, turns, straighten angle, perspective (when [`Self::perspective`] is
    /// `None`), lens corrections, sensor development, local
    /// adjustments and grain seed are returned as they are. So is its AI noise reduction, on one photo and on many: the
    /// denoised picture of another photo would replace what this one shows.
    #[must_use]
    pub fn apply_to(&self, recipe: &EditRecipe) -> EditRecipe {
        let mut values = self.clamped();
        if values.develop.grain.amount > 0 {
            values.develop.grain.seed = recipe.develop.grain.seed.max(0);
        }
        let turns = recipe.geometry.clamped().turns;
        let geometry = values.perspective.map_or(recipe.geometry, |seen| Geometry {
            perspective: seen.turned(4 - turns),
            ..recipe.geometry
        });
        EditRecipe {
            exposure: values.exposure,
            temperature: values.temperature,
            tint: values.tint,
            contrast: values.contrast,
            crop: recipe.crop,
            develop: values.develop,
            geometry,
            lens: recipe.lens,
            raw: recipe.raw,
            ai_noise: recipe.ai_noise.clone(),
            locals: recipe.locals.clone(),
        }
    }
}

/// The crop and the straighten angle of a copied photo, which only a paste of their own gives to another. The turns,
/// the perspective and everything else of the target stay.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct CopiedGeometry {
    /// As the copied photo showed it on screen (after its quarter turns); `None`: not cropped.
    pub crop: Option<CropRecipe>,
    /// Hundredths of a degree, positive is clockwise on screen.
    pub straighten: i32,
}

impl CopiedGeometry {
    #[must_use]
    pub fn of(recipe: &EditRecipe) -> Self {
        let turns = recipe.geometry.clamped().turns;
        Self {
            crop: recipe.crop.map(|crop| crop.turned(turns)),
            straighten: recipe.geometry.straighten,
        }
    }

    /// `recipe` with this crop and straighten angle. The crop ratio, size and place are those seen on the copied photo,
    /// so a landscape ratio stays a landscape ratio on a portrait photo. A source without a crop takes the crop away.
    #[must_use]
    pub fn apply_to(&self, recipe: &EditRecipe) -> EditRecipe {
        let turns = recipe.geometry.clamped().turns;
        let mut next = recipe.clone();
        next.crop = self.crop.map(|crop| crop.turned(4 - turns));
        next.geometry.straighten = self.straighten;
        next.clamped()
    }
}

/// What was copied from a photo, kept in memory by its owner; neither the Windows clipboard nor a file.
#[derive(Debug, Clone, Default)]
pub struct EditClipboard {
    copied: Option<(PresetValues, LensRecipe, CopiedGeometry)>,
}

impl EditClipboard {
    /// Replaces what was copied. An unedited photo is copied too: pasting it resets tone and colour. AI noise reduction
    /// is not copied: its picture is one of this photo.
    pub fn copy(&mut self, recipe: &EditRecipe) {
        self.copied = Some((
            PresetValues::of(recipe),
            recipe.lens.clamped(),
            CopiedGeometry::of(recipe),
        ));
    }

    /// The lens corrections of the copied photo, which [`Self::paste`] leaves out: they fit a lens, not a picture.
    #[must_use]
    pub fn lens(&self) -> Option<LensRecipe> {
        self.copied.as_ref().map(|(_, lens, _)| *lens)
    }

    /// The crop and straighten angle of the copied photo, which [`Self::paste`] leaves out.
    #[must_use]
    pub fn geometry(&self) -> Option<CopiedGeometry> {
        self.copied.as_ref().map(|(_, _, geometry)| *geometry)
    }

    /// Whether nothing has been copied yet.
    pub fn is_empty(&self) -> bool {
        self.copied.is_none()
    }

    /// `target` with the copied values ([`PresetValues::apply_to`]: its own crop, turns, straighten angle, lens
    /// corrections, sensor development and local adjustments); `None` when nothing has been copied.
    #[must_use]
    pub fn paste(&self, target: &EditRecipe) -> Option<EditRecipe> {
        self.copied.as_ref().map(|(values, ..)| values.apply_to(target))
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
// One short-lived result of a save the user asked for; a box would only add noise at every match.
#[allow(clippy::large_enum_variant)]
pub enum SaveOutcome {
    Saved,
    /// Already stored under this spelling with these values; nothing was written.
    Unchanged,
    /// Another preset has the name; nothing was written. Ask, then save again with it as `replacing`.
    NameTaken(Preset),
    /// See [`preset_name`].
    InvalidName,
}

/// What [`PresetStore::delete`] or [`PresetStore::rename`] did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PresetChange {
    Done,
    /// The preset is not stored as the caller saw it any more (changed or gone); nothing was written.
    Changed,
    /// Another preset has the new name; nothing was written.
    NameTaken,
    /// See [`preset_name`].
    InvalidName,
}

/// The place of `expected` in the file. `Ok(None)`: it is not stored like that any more. A preset of a newer build is
/// [`StoreError::Newer`].
fn place_of(stored: &[Stored], expected: &Preset) -> Result<Option<usize>, StoreError> {
    let key = ignore_case_key(&expected.name);
    let Some((at, found)) = stored
        .iter()
        .enumerate()
        .find(|(_, stored)| ignore_case_key(&stored.preset.name) == key)
    else {
        return Ok(None);
    };
    if !found.readable {
        return Err(StoreError::Newer);
    }
    Ok((found.preset == *expected).then_some(at))
}

/// The four first values of a preset, or of the stamp that repeats them.
fn first_values(fields: &Map<String, Value>) -> Option<PresetValues> {
    let values = PresetValues {
        exposure: slider(fields, EXPOSURE)?,
        temperature: slider(fields, TEMPERATURE)?,
        tint: slider(fields, TINT)?,
        contrast: slider(fields, CONTRAST)?,
        develop: DevelopTone::default(),
        perspective: None,
    };
    Some(values.clamped())
}

/// The `develop` values and the perspective that go with `first`; `None` when this build cannot use them (a newer `process`, a wrong type).
/// Without a stamp equal to `first` they were written for other values and count as 0.
fn read_develop(item: &Map<String, Value>, first: &PresetValues) -> Option<(DevelopTone, Option<Perspective>)> {
    let Some(develop) = item.get(DEVELOP) else {
        return Some((DevelopTone::default(), None));
    };
    let stamp = develop.get(STAMP).and_then(Value::as_object);
    if stamp.and_then(first_values).as_ref() != Some(first) {
        return Some((DevelopTone::default(), None));
    }
    let marker = stamp.and_then(|stamp| stamp.get(FIELDS)).and_then(Value::as_u64);
    let mut develop = develop.clone();
    if let Some(fields) = develop.as_object_mut() {
        // Before reading: left-over points would take the place of the curve the older build wrote, and a left-over of
        // a wrong shape would make the preset unreadable.
        if marker.is_none_or(|marker| marker < FIELDS_CURVES) {
            for key in develop_json::CURVE_KEYS {
                fields.remove(key);
            }
        }
        if marker.is_none_or(|marker| marker < FIELDS_GRADING) {
            for key in develop_json::GRADE_KEYS {
                fields.remove(key);
            }
        }
        if marker.is_none_or(|marker| marker < FIELDS_GRAIN) {
            for key in develop_json::GRAIN_KEYS {
                fields.remove(key);
            }
        }
        if marker.is_none_or(|marker| marker < FIELDS_CALIBRATION) {
            fields.remove(develop_json::CALIBRATION);
        }
        if marker.is_none_or(|marker| marker < FIELDS_PERSPECTIVE) {
            for key in develop_json::PERSPECTIVE_KEYS {
                fields.remove(key);
            }
        }
    }
    let set = develop_json::read(&develop).ok()?;
    let perspective = Some(set.geometry.perspective).filter(|perspective| !perspective.is_neutral());
    let mut tone = set.tone;
    tone.grain.seed = 0;
    if marker.is_none_or(|marker| marker < FIELDS_DETAIL) {
        // Left over from before an older build replaced the preset.
        tone.mix = ColorMix::default();
        tone.detail = Detail::default();
        tone.vignette = Vignette::default();
    }
    if marker.is_none_or(|marker| marker < FIELDS_PRESENCE) {
        tone.presence = Presence::default();
    }
    if marker.is_none_or(|marker| marker < FIELDS_HAZE_TEXTURE) {
        tone.presence.dehaze = 0;
        tone.presence.texture = 0;
    }
    Some((tone, perspective))
}

/// A preset of the file.
struct Stored {
    preset: Preset,
    /// `false`: its new values cannot be used, so it is neither offered nor replaced.
    readable: bool,
}

fn parse_preset(item: &Value) -> Option<Stored> {
    let fields = item.as_object()?;
    let first = first_values(fields)?;
    let develop = read_develop(fields, &first);
    let readable = develop.is_some();
    Some(Stored {
        preset: Preset {
            // As `save` stores it, so a hand-written " Warm " is the preset "Warm" and can be replaced.
            name: preset_name(fields.get(NAME)?.as_str()?)?,
            values: {
                let (develop, perspective) = develop.unwrap_or_default();
                PresetValues {
                    develop,
                    perspective,
                    ..first
                }
            },
        },
        readable,
    })
}

/// `Damaged` for any shape this build does not write, a name [`preset_name`] refuses included; a name with spaces
/// around it is read trimmed. The result is in the order of the file, one for one.
fn parse(fields: &Map<String, Value>) -> Result<Vec<Stored>, StoreError> {
    let Some(list) = fields.get(PRESETS) else {
        return Ok(Vec::new());
    };
    list.as_array()
        .and_then(|list| list.iter().map(parse_preset).collect())
        .ok_or(StoreError::Damaged)
}

/// Writes what this build knows about a preset into `item`; other fields stay.
fn fill(item: &mut Map<String, Value>, name: &str, values: &PresetValues) {
    item.insert(NAME.into(), name.into());
    fill_first(item, values);
    fill_develop(item, values);
}

fn fill_first(item: &mut Map<String, Value>, values: &PresetValues) {
    item.insert(EXPOSURE.into(), values.exposure.into());
    item.insert(TEMPERATURE.into(), values.temperature.into());
    item.insert(TINT.into(), values.tint.into());
    item.insert(CONTRAST.into(), values.contrast.into());
}

/// A preset that never had new values gets no `develop` key. Unknown keys inside one stay.
fn fill_develop(item: &mut Map<String, Value>, values: &PresetValues) {
    let neutral = values.develop.is_neutral() && values.perspective.is_none();
    if neutral && !item.contains_key(DEVELOP) {
        return;
    }
    let stored = item.entry(DEVELOP).or_insert_with(|| Value::Object(Map::new()));
    if !stored.is_object() {
        // It reads as 0 already.
        if neutral {
            return;
        }
        *stored = Value::Object(Map::new());
    }
    let Some(develop) = stored.as_object_mut() else {
        return;
    };
    develop.remove(STAMP);
    // The default rest: a preset belongs to no photo, so it names no denoised picture.
    let set = DevelopSet {
        tone: values.develop.clone(),
        geometry: Geometry {
            perspective: values.perspective.unwrap_or_default(),
            ..Geometry::default()
        },
        ..DevelopSet::default()
    };
    develop_json::write(develop, &set);
    if develop.is_empty() {
        item.remove(DEVELOP);
    } else {
        let mut stamp = Map::new();
        fill_first(&mut stamp, values);
        let tone = &values.develop;
        let marker = if values.perspective.is_some() {
            Some(FIELDS_PERSPECTIVE)
        } else if !tone.calibration.is_neutral() {
            Some(FIELDS_CALIBRATION)
        } else if tone.grain != Grain::default() {
            Some(FIELDS_GRAIN)
        } else if tone.grading != Grading::default() {
            Some(FIELDS_GRADING)
        } else if tone.curves.is_some() {
            Some(FIELDS_CURVES)
        } else if tone.presence.dehaze != 0 || tone.presence.texture != 0 {
            Some(FIELDS_HAZE_TEXTURE)
        } else if !tone.presence.is_neutral() {
            Some(FIELDS_PRESENCE)
        } else if !tone.mix.is_neutral() || !tone.detail.is_neutral() || !tone.vignette.is_neutral() {
            Some(FIELDS_DETAIL)
        } else {
            None
        };
        if let Some(marker) = marker {
            stamp.insert(FIELDS.into(), marker.into());
        }
        develop.insert(STAMP.into(), Value::Object(stamp));
    }
}

/// For a restore of a backup: presets under a new name are added; one whose name is taken by another stays out.
pub(crate) fn merge_backup(
    fields: &mut Map<String, Value>,
    incoming: &Map<String, Value>,
) -> Result<StoreMerge, StoreError> {
    let parsed = parse(incoming)?;
    let their_raw = incoming.get(PRESETS).and_then(Value::as_array).into_iter().flatten();
    let mut ours = parse(fields)?;
    let mut list = fields
        .get(PRESETS)
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let mut merge = StoreMerge::default();
    for (theirs, item) in parsed.into_iter().zip(their_raw) {
        let key = ignore_case_key(&theirs.preset.name);
        let found = ours.iter().position(|own| ignore_case_key(&own.preset.name) == key);
        match found {
            Some(at) => {
                let same = list.get(at) == Some(item)
                    || ours.get(at).is_some_and(|own| {
                        own.readable && theirs.readable && own.preset.values == theirs.preset.values
                    });
                if !same {
                    merge.conflicts.push(theirs.preset.name);
                }
            }
            None => {
                list.push(item.clone());
                ours.push(theirs);
                merge.added += 1;
            }
        }
    }
    if merge.added > 0 {
        fields.insert(PRESETS.into(), list.into());
    }
    Ok(merge)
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

    /// The file itself, for the backup.
    pub(crate) fn json(&self) -> &JsonStore {
        &self.store
    }

    /// In the order of the file, the first of two entries of one name. One with new values this build cannot use is
    /// left out. With no file this takes no lock and creates nothing.
    pub fn load(&self) -> Result<Vec<Preset>, StoreError> {
        if !self.store.exists() {
            return Ok(Vec::new());
        }
        let mut stored = parse(&self.store.read()?)?;
        let mut seen = HashSet::new();
        stored.retain(|stored| seen.insert(ignore_case_key(&stored.preset.name)));
        Ok(stored
            .into_iter()
            .filter(|stored| stored.readable)
            .map(|stored| stored.preset)
            .collect())
    }

    /// Adds a preset, or replaces the one of this name. A preset is replaced only when `replacing` is what is stored
    /// now, so the caller has asked about exactly that; the store itself never waits for an answer. With `replacing`
    /// given and the name no longer stored, the preset is added. A name held by a preset that [`Self::load`] leaves out
    /// is [`StoreError::Newer`].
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
                .find(|(_, stored)| ignore_case_key(&stored.preset.name) == key);
            if let Some((_, stored)) = found {
                if !stored.readable {
                    return Err(StoreError::Newer);
                }
                let old = &stored.preset;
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
                Some(item) => fill(item, &name, &values),
                None => {
                    let mut item = Map::new();
                    fill(&mut item, &name, &values);
                    list.push(Value::Object(item));
                }
            }
            Ok(true)
        })?;
        Ok(outcome)
    }

    /// Removes the preset `expected`, with the same compare-before-write rule as [`Self::save`]: only when it is stored
    /// exactly so. Every other entry and unknown key stays, those this build cannot read included.
    pub fn delete(&self, expected: &Preset) -> Result<PresetChange, StoreError> {
        let mut outcome = PresetChange::Done;
        self.store.update(|fields| {
            let stored = parse(fields)?;
            let Some(at) = place_of(&stored, expected)? else {
                outcome = PresetChange::Changed;
                return Ok(false);
            };
            let list = fields
                .get_mut(PRESETS)
                .and_then(Value::as_array_mut)
                .ok_or(StoreError::Damaged)?;
            if at >= list.len() {
                return Err(StoreError::Damaged);
            }
            list.remove(at);
            Ok(true)
        })?;
        Ok(outcome)
    }

    /// Gives the preset `expected` the name `new_name`; its values and unknown keys stay. A change of the case only is
    /// allowed.
    pub fn rename(&self, expected: &Preset, new_name: &str) -> Result<PresetChange, StoreError> {
        let Some(new_name) = preset_name(new_name) else {
            return Ok(PresetChange::InvalidName);
        };
        let key = ignore_case_key(&new_name);
        let mut outcome = PresetChange::Done;
        self.store.update(|fields| {
            let stored = parse(fields)?;
            let Some(at) = place_of(&stored, expected)? else {
                outcome = PresetChange::Changed;
                return Ok(false);
            };
            let taken = stored
                .iter()
                .enumerate()
                .any(|(other, stored)| other != at && ignore_case_key(&stored.preset.name) == key);
            if taken && key != ignore_case_key(&expected.name) {
                outcome = PresetChange::NameTaken;
                return Ok(false);
            }
            if expected.name == new_name {
                return Ok(false);
            }
            let item = fields
                .get_mut(PRESETS)
                .and_then(Value::as_array_mut)
                .and_then(|list| list.get_mut(at))
                .and_then(Value::as_object_mut)
                .ok_or(StoreError::Damaged)?;
            item.insert(NAME.into(), new_name.clone().into());
            Ok(true)
        })?;
        Ok(outcome)
    }
}
