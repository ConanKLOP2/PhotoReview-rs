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
//!
//! `"upscale":2` or `4` enlarges with a local model; no key keeps the size. Any other number reads as an unknown format
//! does. It excludes a longest side, which wins over it.
//!
//! `"name_pattern"` and `"folder"` name the file and the folder it goes to ([`ExportTarget`]); no key is the photo's name
//! and the `Export` folder beside it. A value the export cannot use is kept and refuses the export.
//!
//! `"sharpening"` (`"screen"`, `"matte"` or `"glossy"`) sharpens for the output; no key does not, any other value
//! reads as an unknown format does. `"keywords_rating":true` keeps rating, label and keywords in the file.
//!
//! `"keep_location":true` keeps the position of the photo in the file. Only a preset holds it: `last` never does, so
//! that a choice of one run of the app does not give a location away in a later one. Within the run it stays chosen,
//! as every option does.
//!
//! An entry may hold a watermark (E5); switched off it keeps its values:
//!
//! ```json
//! "watermark":{"on":true,"kind":"text","text":"Me","image":"","color":"white","shadow":true,
//!              "anchor":"br","text_size":4,"image_size":20,"opacity":60,"margin":3}
//! ```
//!
//! A kind, colour or anchor this build does not know reads as no watermark in `last` and hides a preset.
//!
//! A watermark that is switched on with nothing to draw (no text, no picture file) is not read as none: `last` keeps
//! it, so that the export is refused, and a preset is hidden and kept.

use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use serde_json::{Map, Value};

use super::export_format::ExportFormat;
use super::preset::preset_name;
use crate::abstractions::FileSystem;
use crate::library::json_store::{JsonStore, StoreError};
use crate::output::app_backup::StoreMerge;
use crate::text::ignore_case_key;

const VERSION: u64 = 1;
const LAST: &str = "last";
const PRESETS: &str = "presets";
const NAME: &str = "name";
const FORMAT: &str = "format";
const QUALITY: &str = "quality";
const LONGEST_SIDE: &str = "longest_side";
const WATERMARK: &str = "watermark";
const UPSCALE: &str = "upscale";
const NAME_PATTERN: &str = "name_pattern";
const FOLDER: &str = "folder";
const SHARPENING: &str = "sharpening";
const KEYWORDS_RATING: &str = "keywords_rating";
const KEEP_LOCATION: &str = "keep_location";
const ON: &str = "on";
const KIND: &str = "kind";
const KIND_TEXT: &str = "text";
const KIND_IMAGE: &str = "image";
const TEXT: &str = "text";
const IMAGE: &str = "image";
const COLOR: &str = "color";
const WHITE: &str = "white";
const BLACK: &str = "black";
const SHADOW: &str = "shadow";
const ANCHOR: &str = "anchor";
const TEXT_SIZE: &str = "text_size";
const IMAGE_SIZE: &str = "image_size";
const OPACITY: &str = "opacity";
const MARGIN: &str = "margin";

/// The most characters of the text of a watermark.
pub const MAX_WATERMARK_TEXT: usize = 200;

/// The most presets the file takes.
pub const MAX_PRESETS: usize = 50;

/// Where a watermark sits on the picture.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum WatermarkAnchor {
    TopLeft,
    TopCenter,
    TopRight,
    MiddleLeft,
    Center,
    MiddleRight,
    BottomLeft,
    BottomCenter,
    #[default]
    BottomRight,
}

impl WatermarkAnchor {
    /// Row by row from the top left.
    pub const ALL: [Self; 9] = [
        Self::TopLeft,
        Self::TopCenter,
        Self::TopRight,
        Self::MiddleLeft,
        Self::Center,
        Self::MiddleRight,
        Self::BottomLeft,
        Self::BottomCenter,
        Self::BottomRight,
    ];

    /// The name in the file.
    #[must_use]
    pub const fn key(self) -> &'static str {
        match self {
            Self::TopLeft => "tl",
            Self::TopCenter => "tc",
            Self::TopRight => "tr",
            Self::MiddleLeft => "ml",
            Self::Center => "mc",
            Self::MiddleRight => "mr",
            Self::BottomLeft => "bl",
            Self::BottomCenter => "bc",
            Self::BottomRight => "br",
        }
    }

    #[must_use]
    pub fn parse(key: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|anchor| anchor.key() == key)
    }
}

/// What a watermark draws.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WatermarkSource {
    /// One line of text, white or black, with an optional shadow in the other colour.
    Text { text: String, white: bool, shadow: bool },
    /// The picture file at `path`, which is only read.
    Image { path: String },
}

/// A text or a picture drawn on an exported photo.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Watermark {
    pub source: WatermarkSource,
    pub anchor: WatermarkAnchor,
    /// Percent of the shorter side of the picture: the height of the letters of a text, the width of a picture.
    pub size: i32,
    /// Percent.
    pub opacity: i32,
    /// The distance from the edges, in percent of the shorter side of the picture.
    pub margin: i32,
}

impl Watermark {
    pub const TEXT_SIZE: i32 = 4;
    pub const IMAGE_SIZE: i32 = 20;
    pub const OPACITY: i32 = 60;
    pub const MARGIN: i32 = 3;

    /// With a trimmed text and the numbers the file takes; `None` when there is nothing to draw: a text that is empty,
    /// longer than [`MAX_WATERMARK_TEXT`] characters or with a control character, or no picture file.
    #[must_use]
    pub fn clamped(&self) -> Option<Self> {
        let (source, largest) = match &self.source {
            WatermarkSource::Text { text, white, shadow } => {
                let text = text.trim();
                if text.is_empty() || text.chars().count() > MAX_WATERMARK_TEXT || text.chars().any(char::is_control) {
                    return None;
                }
                let source = WatermarkSource::Text {
                    text: text.to_owned(),
                    white: *white,
                    shadow: *shadow,
                };
                (source, 20)
            }
            WatermarkSource::Image { path } => {
                if path.is_empty() || path.chars().any(char::is_control) {
                    return None;
                }
                (WatermarkSource::Image { path: path.clone() }, 100)
            }
        };
        Some(Self {
            source,
            anchor: self.anchor,
            size: self.size.clamp(1, largest),
            opacity: self.opacity.clamp(1, 100),
            margin: self.margin.clamp(0, 20),
        })
    }

    /// Into the object of the file; the keys of the other kind stay.
    fn write(&self, stored: &mut Map<String, Value>) {
        stored.insert(ON.into(), true.into());
        match &self.source {
            WatermarkSource::Text { text, white, shadow } => {
                stored.insert(KIND.into(), KIND_TEXT.into());
                stored.insert(TEXT.into(), text.as_str().into());
                stored.insert(COLOR.into(), if *white { WHITE } else { BLACK }.into());
                stored.insert(SHADOW.into(), (*shadow).into());
                stored.insert(TEXT_SIZE.into(), self.size.into());
            }
            WatermarkSource::Image { path } => {
                stored.insert(KIND.into(), KIND_IMAGE.into());
                stored.insert(IMAGE.into(), path.as_str().into());
                stored.insert(IMAGE_SIZE.into(), self.size.into());
            }
        }
        stored.insert(ANCHOR.into(), self.anchor.key().into());
        stored.insert(OPACITY.into(), self.opacity.into());
        stored.insert(MARGIN.into(), self.margin.into());
    }
}

/// How much an export enlarges a photo with a local model.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Upscale {
    X2,
    X4,
}

impl Upscale {
    pub const ALL: [Self; 2] = [Self::X2, Self::X4];

    /// Also the number in the file.
    #[must_use]
    pub const fn factor(self) -> u32 {
        match self {
            Self::X2 => 2,
            Self::X4 => 4,
        }
    }

    /// Whether an export in `format` can be enlarged.
    #[must_use]
    pub const fn takes(format: ExportFormat) -> bool {
        matches!(format, ExportFormat::Jpeg | ExportFormat::Png8 | ExportFormat::Tiff8)
    }

    fn parse(factor: i64) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|upscale| i64::from(upscale.factor()) == factor)
    }
}

/// What the picture is sharpened for, after it has its export size.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Sharpening {
    #[default]
    None,
    Screen,
    MattePaper,
    GlossyPaper,
}

impl Sharpening {
    /// In the order of the list.
    pub const ALL: [Self; 4] = [Self::None, Self::Screen, Self::MattePaper, Self::GlossyPaper];

    /// The name in the file; `None` for no sharpening, which has no key.
    #[must_use]
    pub const fn key(self) -> Option<&'static str> {
        match self {
            Self::None => None,
            Self::Screen => Some("screen"),
            Self::MattePaper => Some("matte"),
            Self::GlossyPaper => Some("glossy"),
        }
    }

    fn parse(key: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|choice| choice.key() == Some(key))
    }
}

/// Where the file of an export goes and what it is called. The default is the `Export` folder beside the photo and the
/// photo's own name.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ExportTarget {
    /// See [`super::export_name::is_name_pattern`]; `None`: the name of the photo. A stored one that is not a pattern
    /// is kept, so that the export is refused.
    pub name_pattern: Option<String>,
    /// An existing folder, as a full path; `None`: `Export` beside each photo.
    pub folder: Option<String>,
}

impl ExportTarget {
    /// Without surrounding white space; a blank value is none.
    #[must_use]
    pub fn cleaned(self) -> Self {
        let clean = |value: Option<String>| {
            value
                .map(|value| value.trim().to_owned())
                .filter(|value| !value.is_empty())
        };
        Self {
            name_pattern: clean(self.name_pattern),
            folder: clean(self.folder),
        }
    }
}

/// The options of one export.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExportOptions {
    pub format: ExportFormat,
    /// Of a JPEG; the other formats do not lose anything.
    pub quality: i32,
    /// A photo with a longer side is made smaller; a smaller one is never enlarged.
    pub longest_side: Option<i32>,
    /// `None`: no watermark.
    pub watermark: Option<Arc<Watermark>>,
    /// Kept also for a format that is never enlarged; see [`Self::effective_upscale`].
    pub upscale: Option<Upscale>,
    pub target: ExportTarget,
    pub sharpening: Sharpening,
    /// The file keeps the rating, label and keywords of the photo.
    pub keywords_rating: bool,
    /// The file keeps the position of the photo (GPS). Off by default and never part of `last`.
    pub keep_location: bool,
}

impl Default for ExportOptions {
    fn default() -> Self {
        Self {
            format: ExportFormat::Jpeg,
            quality: 92,
            longest_side: None,
            watermark: None,
            upscale: None,
            target: ExportTarget::default(),
            sharpening: Sharpening::None,
            keywords_rating: false,
            keep_location: false,
        }
    }
}

impl ExportOptions {
    /// With the numbers the file takes: a quality of 1 to 100, a side of 16 to 65535 (0 or less keeps the size).
    #[must_use]
    pub fn clamped(self) -> Self {
        let longest_side = self
            .longest_side
            .filter(|side| *side > 0)
            .map(|side| side.clamp(16, 65_535));
        Self {
            format: self.format,
            quality: self.quality.clamp(1, 100),
            longest_side,
            watermark: self.watermark.and_then(|mark| mark.clamped().map(Arc::new)),
            upscale: self.upscale.filter(|_| longest_side.is_none()),
            target: self.target.cleaned(),
            sharpening: self.sharpening,
            keywords_rating: self.keywords_rating,
            keep_location: self.keep_location,
        }
    }

    /// The enlargement an export with these options makes: none with a longest side, and none for a 16-bit format, a
    /// DNG or an HDR JPEG.
    #[must_use]
    pub fn effective_upscale(&self) -> Option<Upscale> {
        self.upscale
            .filter(|_| Upscale::takes(self.format) && self.longest_side.is_none())
    }
}

/// Some of the options, chosen on their own: what was not chosen is left as it is.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ExportChanges {
    pub format: Option<ExportFormat>,
    pub quality: Option<i32>,
    pub longest_side: Option<Option<i32>>,
    pub watermark: Option<Option<Arc<Watermark>>>,
    pub upscale: Option<Option<Upscale>>,
    pub target: Option<ExportTarget>,
    pub sharpening: Option<Sharpening>,
    pub keywords_rating: Option<bool>,
    pub keep_location: Option<bool>,
}

impl ExportChanges {
    /// Every value of `options`.
    #[must_use]
    pub fn all(options: ExportOptions) -> Self {
        Self {
            format: Some(options.format),
            quality: Some(options.quality),
            longest_side: Some(options.longest_side),
            watermark: Some(options.watermark),
            upscale: Some(options.upscale),
            target: Some(options.target),
            sharpening: Some(options.sharpening),
            keywords_rating: Some(options.keywords_rating),
            keep_location: Some(options.keep_location),
        }
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        *self == Self::default()
    }

    /// `options` with these values. Of the longest side and the enlargement, choosing one clears the other.
    #[must_use]
    pub fn over(&self, options: ExportOptions) -> ExportOptions {
        let mut over = ExportOptions {
            format: self.format.unwrap_or(options.format),
            quality: self.quality.unwrap_or(options.quality),
            longest_side: self.longest_side.unwrap_or(options.longest_side),
            watermark: self.watermark.clone().unwrap_or(options.watermark),
            upscale: self.upscale.unwrap_or(options.upscale),
            target: self.target.clone().unwrap_or(options.target),
            sharpening: self.sharpening.unwrap_or(options.sharpening),
            keywords_rating: self.keywords_rating.unwrap_or(options.keywords_rating),
            keep_location: self.keep_location.unwrap_or(options.keep_location),
        };
        match (self.longest_side.flatten(), self.upscale.flatten()) {
            (Some(_), None) => over.upscale = None,
            (None, Some(_)) => over.longest_side = None,
            _ => {}
        }
        over
    }

    /// These and then `newer`, which wins where both chose.
    #[must_use]
    pub fn then(self, newer: Self) -> Self {
        let mut longest_side = newer.longest_side.or(self.longest_side);
        let mut upscale = newer.upscale.or(self.upscale);
        match (newer.longest_side.flatten(), newer.upscale.flatten()) {
            (Some(_), None) => upscale = Some(None),
            (None, Some(_)) => longest_side = Some(None),
            _ => {}
        }
        Self {
            format: newer.format.or(self.format),
            quality: newer.quality.or(self.quality),
            longest_side,
            watermark: newer.watermark.or(self.watermark),
            upscale,
            target: newer.target.or(self.target),
            sharpening: newer.sharpening.or(self.sharpening),
            keywords_rating: newer.keywords_rating.or(self.keywords_rating),
            keep_location: newer.keep_location.or(self.keep_location),
        }
    }

    fn write(&self, item: &mut Map<String, Value>) {
        let values = self.over(ExportOptions::default()).clamped();
        if self.target.is_some() {
            for (key, value) in [
                (NAME_PATTERN, &values.target.name_pattern),
                (FOLDER, &values.target.folder),
            ] {
                match value {
                    Some(value) => {
                        item.insert(key.into(), value.as_str().into());
                    }
                    None => {
                        item.remove(key);
                    }
                }
            }
        }
        // The defaults have no key, so that an entry that never chose them stays as it was.
        if self.sharpening.is_some() {
            match values.sharpening.key() {
                Some(key) => {
                    item.insert(SHARPENING.into(), key.into());
                }
                None => {
                    item.remove(SHARPENING);
                }
            }
        }
        if self.keywords_rating.is_some() {
            if values.keywords_rating {
                item.insert(KEYWORDS_RATING.into(), true.into());
            } else {
                item.remove(KEYWORDS_RATING);
            }
        }
        if self.keep_location.is_some() {
            if values.keep_location {
                item.insert(KEEP_LOCATION.into(), true.into());
            } else {
                item.remove(KEEP_LOCATION);
            }
        }
        if self.format.is_some() {
            item.insert(FORMAT.into(), values.format.key().into());
        }
        if self.quality.is_some() {
            item.insert(QUALITY.into(), values.quality.into());
        }
        if self.longest_side.is_some() {
            item.insert(LONGEST_SIDE.into(), values.longest_side.unwrap_or(0).into());
            if values.longest_side.is_some() {
                item.remove(UPSCALE);
            }
        }
        if self.upscale.is_some() {
            match values.upscale {
                Some(upscale) => {
                    item.insert(UPSCALE.into(), upscale.factor().into());
                    item.insert(LONGEST_SIDE.into(), 0.into());
                }
                None => {
                    item.remove(UPSCALE);
                }
            }
        }
        if self.watermark.is_none() {
            return;
        }
        match values.watermark {
            Some(mark) => {
                let stored = item.entry(WATERMARK).or_insert_with(|| Value::Object(Map::new()));
                if let Some(stored) = stored.as_object_mut() {
                    mark.write(stored);
                }
            }
            // Switched off, its values stay; an entry that never had one gets no key.
            None => {
                let on = item.get_mut(WATERMARK).and_then(|stored| stored.get_mut(ON));
                if let Some(on) = on.filter(|on| **on == Value::Bool(true)) {
                    *on = false.into();
                }
            }
        }
    }
}

/// One named set of options.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExportPreset {
    pub name: String,
    pub options: ExportOptions,
}

/// What the export options dialog is opened with (E6).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExportDialogRequest {
    pub options: ExportOptions,
    /// The watermark set up last: it fills the watermark controls while `options` has none.
    pub mark: Option<Arc<Watermark>>,
    /// Whether the dialog shows the choice to enlarge.
    pub upscale_offered: bool,
    /// The presets [`ExportStore::load`] offers.
    pub presets: Vec<ExportPreset>,
    /// The language code of the texts.
    pub language: String,
    /// What will be exported, already worded for the user.
    pub scope: String,
}

/// One change of the presets made in the dialog, to be stored in the order of [`ExportDialogResult::preset_changes`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ExportPresetChange {
    /// The arguments of [`ExportStore::save_preset`].
    Save {
        name: String,
        options: ExportOptions,
        replacing: Option<ExportPreset>,
    },
    /// The argument of [`ExportStore::delete_preset`].
    Delete { name: String },
}

/// How the export options dialog was left.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExportDialogResult {
    /// The chosen options; those of the request after Cancel.
    pub options: ExportOptions,
    /// Export now; otherwise at most keep the options.
    pub run: bool,
    pub preset_changes: Vec<ExportPresetChange>,
}

/// What `export.json` holds, as far as this build can use it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ExportSettings {
    pub last: ExportOptions,
    /// The watermark `last` has set up, also while it is switched off.
    pub mark: Option<Arc<Watermark>>,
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

fn boolean(fields: &Map<String, Value>, key: &str, default: bool) -> Result<bool, StoreError> {
    match fields.get(key) {
        None => Ok(default),
        Some(value) => value.as_bool().ok_or(StoreError::Damaged),
    }
}

fn string<'a>(fields: &'a Map<String, Value>, key: &str, default: &'a str) -> Result<&'a str, StoreError> {
    match fields.get(key) {
        None => Ok(default),
        Some(value) => value.as_str().ok_or(StoreError::Damaged),
    }
}

/// A number of a watermark, before [`Watermark::clamped`].
fn percent(fields: &Map<String, Value>, key: &str, default: i32) -> Result<i32, StoreError> {
    Ok(integer(fields, key)?.map_or(default, |value| i32::try_from(value.clamp(0, 1000)).unwrap_or(default)))
}

/// The watermark of an entry, `Some(None)` when it has none or it is switched off; `None` when its kind, colour or
/// anchor is unknown here. One that is on with nothing to draw comes as it is stored.
fn watermark(fields: &Map<String, Value>) -> Result<Option<Option<Arc<Watermark>>>, StoreError> {
    let Some(value) = fields.get(WATERMARK) else {
        return Ok(Some(None));
    };
    let stored = value.as_object().ok_or(StoreError::Damaged)?;
    let on = boolean(stored, ON, false)?;
    let kind = string(stored, KIND, KIND_TEXT)?;
    let text = string(stored, TEXT, "")?;
    let image = string(stored, IMAGE, "")?;
    let color = string(stored, COLOR, WHITE)?;
    let shadow = boolean(stored, SHADOW, true)?;
    let anchor = string(stored, ANCHOR, WatermarkAnchor::default().key())?;
    let text_size = percent(stored, TEXT_SIZE, Watermark::TEXT_SIZE)?;
    let image_size = percent(stored, IMAGE_SIZE, Watermark::IMAGE_SIZE)?;
    let opacity = percent(stored, OPACITY, Watermark::OPACITY)?;
    let margin = percent(stored, MARGIN, Watermark::MARGIN)?;

    let white = match color {
        WHITE => true,
        BLACK => false,
        _ => return Ok(None),
    };
    let (source, size) = match kind {
        KIND_TEXT => {
            let source = WatermarkSource::Text {
                text: text.to_owned(),
                white,
                shadow,
            };
            (source, text_size)
        }
        KIND_IMAGE => (WatermarkSource::Image { path: image.to_owned() }, image_size),
        _ => return Ok(None),
    };
    let Some(anchor) = WatermarkAnchor::parse(anchor) else {
        return Ok(None);
    };
    let mark = Watermark {
        source,
        anchor,
        size,
        opacity,
        margin,
    };
    Ok(Some(on.then(|| Arc::new(mark.clamped().unwrap_or(mark)))))
}

/// The watermark of an entry as it would be when switched on; `None` when there is none that can be drawn.
fn set_up_watermark(fields: &Map<String, Value>) -> Option<Arc<Watermark>> {
    let mut stored = fields.get(WATERMARK)?.as_object()?.clone();
    stored.insert(ON.into(), true.into());
    let mut entry = Map::new();
    entry.insert(WATERMARK.into(), Value::Object(stored));
    let mark = watermark(&entry).ok().flatten().flatten();
    mark.filter(|mark| mark.clamped().is_some())
}

/// The options of an entry; `None` for an unknown format or enlargement. The flag: its watermark is unknown here and reads as none.
fn options(fields: &Map<String, Value>) -> Result<Option<(ExportOptions, bool)>, StoreError> {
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
    let upscale = match integer(fields, UPSCALE)? {
        None => Some(None),
        Some(factor) => Upscale::parse(factor).map(Some),
    };
    let sharpening = match fields.get(SHARPENING) {
        None => Some(Sharpening::None),
        Some(value) => Sharpening::parse(value.as_str().ok_or(StoreError::Damaged)?),
    };
    let keywords_rating = boolean(fields, KEYWORDS_RATING, false)?;
    let keep_location = boolean(fields, KEEP_LOCATION, false)?;
    let mark = watermark(fields)?;
    let unknown_mark = mark.is_none();
    let target_value = |key| Ok::<_, StoreError>(Some(string(fields, key, "")?.to_owned()));
    let target = ExportTarget {
        name_pattern: target_value(NAME_PATTERN)?,
        folder: target_value(FOLDER)?,
    };
    Ok(format
        .zip(upscale)
        .zip(sharpening)
        .map(|((format, upscale), sharpening)| {
            let mut options = ExportOptions {
                format,
                quality,
                longest_side,
                watermark: None,
                upscale,
                target,
                sharpening,
                keywords_rating,
                keep_location,
            }
            .clamped();
            // Set after the clamp, which would drop a mark that has nothing to draw.
            options.watermark = mark.flatten();
            (options, unknown_mark)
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
        options: options(fields)?
            .filter(|(options, unknown_mark)| {
                !unknown_mark && options.watermark.as_ref().is_none_or(|mark| mark.clamped().is_some())
            })
            .map(|(options, _)| options),
    })
}

/// `Damaged` for any shape this build does not write. The presets are in the order of the file, one for one.
fn parse(fields: &Map<String, Value>) -> Result<Parsed, StoreError> {
    let last = match fields.get(LAST) {
        None => Some(ExportOptions::default()),
        Some(last) => options(last.as_object().ok_or(StoreError::Damaged)?)?.map(|(options, _)| ExportOptions {
            keep_location: false,
            ..options
        }),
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

fn fill(item: &mut Map<String, Value>, name: &str, options: &ExportOptions) {
    item.insert(NAME.into(), name.into());
    ExportChanges::all(options.clone()).write(item);
}

/// For a restore of a backup: export presets under a new name are added; one whose name is taken by another stays out.
/// The last used options are not part of it.
pub(crate) fn merge_backup(
    fields: &mut Map<String, Value>,
    incoming: &Map<String, Value>,
) -> Result<StoreMerge, StoreError> {
    let parsed = parse(incoming)?.presets;
    let their_raw = incoming.get(PRESETS).and_then(Value::as_array).into_iter().flatten();
    let mut ours = parse(fields)?.presets;
    let mut list = fields
        .get(PRESETS)
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let mut merge = StoreMerge::default();
    for (theirs, item) in parsed.into_iter().zip(their_raw) {
        let key = ignore_case_key(&theirs.name);
        match ours.iter().position(|own| ignore_case_key(&own.name) == key) {
            Some(at) => {
                let same = list.get(at) == Some(item)
                    || ours
                        .get(at)
                        .is_some_and(|own| own.options.is_some() && own.options == theirs.options);
                if !same {
                    merge.conflicts.push(theirs.name);
                }
            }
            None if ours.len() >= MAX_PRESETS => merge.skipped.push(theirs.name),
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

    /// The file itself, for the backup.
    pub(crate) fn json(&self) -> &JsonStore {
        &self.store
    }

    /// The defaults when there is no file; this then takes no lock and creates nothing.
    pub fn load(&self) -> Result<ExportSettings, StoreError> {
        if !self.store.exists() {
            return Ok(ExportSettings::default());
        }
        let fields = self.store.read()?;
        let parsed = parse(&fields)?;
        let mark = fields.get(LAST).and_then(Value::as_object).and_then(set_up_watermark);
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
            mark,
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
            last.remove(KEEP_LOCATION);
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
                let Some(old) = &stored.options else {
                    return Err(StoreError::Newer);
                };
                if stored.name == name && *old == options {
                    outcome = ExportSaveOutcome::Unchanged;
                    return Ok(false);
                }
                if replacing.is_none_or(|replacing| replacing.name != stored.name || replacing.options != *old) {
                    outcome = ExportSaveOutcome::NameTaken(ExportPreset {
                        name: stored.name.clone(),
                        options: old.clone(),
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
                Some(item) => fill(item, &name, &options),
                None => {
                    let mut item = Map::new();
                    fill(&mut item, &name, &options);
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
