//! Rust-only, no C# counterpart (`docs/LIGHTROOM-PLAN.md`, R2): settings of the Lightroom-style features.
//!
//! They live in their own file ([`AppPaths::metadata_settings_file`](crate::app_paths::AppPaths)), never in
//! `config.json`, whose format stays the C# one. A damaged file or a newer version gives the defaults and is never
//! overwritten; unknown fields survive a save. A known field of the wrong type counts as damage too.
//!
//! One exception (R4c): a file that is there but cannot be understood (unreadable, not a JSON object, newer version, or
//! a `carrySidecars` that is not a boolean) may hold "off", so it reads as `carry_sidecars: false`. A missing file or
//! a file without the field gives the default, on.

use std::io;
use std::path::Path;

use serde_json::{Map, Value};

use crate::abstractions::FileSystem;
use crate::metadata::{LabelNames, TextEdit, TextField, parse_text};

const VERSION: u64 = 1;

/// Default size limit of the XMP backup folder.
pub const DEFAULT_BACKUP_CAP_BYTES: u64 = 200 * 1024 * 1024;
/// A smaller limit would not keep a single large sidecar.
pub const MIN_BACKUP_CAP_BYTES: u64 = 4 * 1024 * 1024;

/// The fields of a template, with their keys inside `metadataTemplate`.
const TEMPLATE_KEYS: [(TextField, &str); 3] = [
    (TextField::Creator, "creator"),
    (TextField::Copyright, "copyright"),
    (TextField::UsageTerms, "usageTerms"),
];

/// Texts set on photos by one command. An empty one is not part of the template.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MetadataTemplate {
    pub creator: Vec<String>,
    pub copyright: String,
    pub usage_terms: String,
}

impl MetadataTemplate {
    /// The fields a template can hold, in panel order.
    pub const FIELDS: [TextField; 3] = [TextField::Creator, TextField::Copyright, TextField::UsageTerms];

    pub fn is_empty(&self) -> bool {
        self.creator.is_empty() && self.copyright.is_empty() && self.usage_terms.is_empty()
    }

    /// The values of `field` as [`parse_text`] gives them; none for a field a template does not hold.
    pub fn values(&self, field: TextField) -> Vec<String> {
        let one = |text: &String| Vec::from_iter((!text.is_empty()).then(|| text.clone()));
        match field {
            TextField::Creator => self.creator.clone(),
            TextField::Copyright => one(&self.copyright),
            TextField::UsageTerms => one(&self.usage_terms),
            TextField::Title | TextField::Caption | TextField::City | TextField::Country => Vec::new(),
        }
    }

    /// Takes over `values` of [`parse_text`]; a field a template does not hold is ignored.
    pub fn set(&mut self, field: TextField, values: Vec<String>) {
        match field {
            TextField::Creator => self.creator = values,
            TextField::Copyright => self.copyright = values.into_iter().next().unwrap_or_default(),
            TextField::UsageTerms => self.usage_terms = values.into_iter().next().unwrap_or_default(),
            TextField::Title | TextField::Caption | TextField::City | TextField::Country => {}
        }
    }

    /// The write that sets the fields the template holds, and no other.
    pub fn edit(&self) -> TextEdit {
        TextEdit {
            set: Self::FIELDS
                .into_iter()
                .map(|field| (field, self.values(field)))
                .filter(|(_, values)| !values.is_empty())
                .collect(),
            only_if: Vec::new(),
        }
    }
}

/// The values `raw` holds for `field`; `None` when they are not exactly what [`parse_text`] would keep.
fn template_value(field: TextField, raw: &Value) -> Option<Vec<String>> {
    let names = match field {
        TextField::Creator => raw
            .as_array()?
            .iter()
            .map(|name| name.as_str().map(str::to_owned))
            .collect::<Option<Vec<_>>>()?,
        _ => Vec::from_iter(Some(raw.as_str()?.to_owned()).filter(|text| !text.is_empty())),
    };
    let typed = names.join(";");
    parse_text(field, &typed).ok().filter(|values| *values == names)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MetadataSettings {
    /// Rating keys, badge and menu (P-496).
    pub rating_enabled: bool,
    /// Carry `.xmp` and `.acr` with file actions (P-497). On by default.
    pub carry_sidecars: bool,
    /// Write XMP into JPEG files (P-502).
    pub jpeg_xmp: bool,
    /// The command that writes tone settings of a RAW into its sidecar is on.
    pub settings_xmp: bool,
    /// A rating, flag or label key shows the next photo; Shift then stays. Off by default.
    pub auto_advance: bool,
    pub label_names: LabelNames,
    pub backup_cap_bytes: u64,
    pub template: MetadataTemplate,
}

impl Default for MetadataSettings {
    fn default() -> Self {
        Self {
            rating_enabled: false,
            carry_sidecars: true,
            jpeg_xmp: false,
            settings_xmp: false,
            auto_advance: false,
            label_names: LabelNames::default(),
            backup_cap_bytes: DEFAULT_BACKUP_CAP_BYTES,
            template: MetadataTemplate::default(),
        }
    }
}

/// The settings as loaded, with what is needed to save them without losing anything.
#[derive(Debug, Clone)]
pub struct MetadataSettingsFile {
    pub settings: MetadataSettings,
    writable: bool,
    fields: Map<String, Value>,
}

impl MetadataSettingsFile {
    pub fn load(file_system: &dyn FileSystem, path: &Path) -> Self {
        let mut loaded = Self {
            settings: MetadataSettings::default(),
            writable: false,
            fields: Map::new(),
        };
        let text = match file_system.read_all_text(path) {
            Ok(text) => text,
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                loaded.writable = true;
                return loaded;
            }
            Err(_) => return loaded.not_understood(),
        };
        let Ok(Value::Object(fields)) = serde_json::from_str(&text) else {
            return loaded.not_understood();
        };
        match fields.get("version") {
            None => {}
            Some(version) if version.as_u64().is_some_and(|v| v <= VERSION) => {}
            Some(_) => return loaded.not_understood(),
        }

        let settings = &mut loaded.settings;
        let flag = |name: &str, target: &mut bool| {
            if let Some(value) = fields.get(name).and_then(Value::as_bool) {
                *target = value;
            }
        };
        flag("ratingEnabled", &mut settings.rating_enabled);
        flag("jpegXmp", &mut settings.jpeg_xmp);
        flag("settingsXmp", &mut settings.settings_xmp);
        flag("autoAdvance", &mut settings.auto_advance);
        if let Some(value) = fields.get("carrySidecars") {
            settings.carry_sidecars = value.as_bool().unwrap_or(false);
        }
        if let Some(names) = fields.get("labelNames") {
            let name = |key: &str, target: &mut String| {
                if let Some(value) = names.get(key).and_then(Value::as_str)
                    && !value.is_empty()
                    && value.trim() == value
                {
                    value.clone_into(target);
                }
            };
            name("red", &mut settings.label_names.red);
            name("yellow", &mut settings.label_names.yellow);
            name("green", &mut settings.label_names.green);
            name("blue", &mut settings.label_names.blue);
        }
        if let Some(cap) = fields.get("backupCapBytes").and_then(Value::as_u64) {
            settings.backup_cap_bytes = cap.max(MIN_BACKUP_CAP_BYTES);
        }
        if let Some(template) = fields.get("metadataTemplate") {
            for (field, key) in TEMPLATE_KEYS {
                if let Some(values) = template.get(key).and_then(|raw| template_value(field, raw)) {
                    settings.template.set(field, values);
                }
            }
        }
        loaded.writable = fields_have_known_types(&fields);
        loaded.fields = fields;
        loaded
    }

    /// The defaults for a file that is left alone, with sidecar carrying off: see the module doc.
    fn not_understood(mut self) -> Self {
        self.settings.carry_sidecars = false;
        self
    }

    /// False when the file on disk must be left as it is. No sidecar is written either: its label names or its backup
    /// limit may not be what the user set, and a wrong limit would delete old backups.
    pub fn is_writable(&self) -> bool {
        self.writable
    }

    pub fn save(&self, file_system: &dyn FileSystem, path: &Path) -> io::Result<()> {
        if !self.writable {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "metadata settings file is damaged or newer and is not overwritten",
            ));
        }
        let mut fields = self.fields.clone();
        let settings = &self.settings;
        fields.insert("version".into(), VERSION.into());
        fields.insert("ratingEnabled".into(), settings.rating_enabled.into());
        fields.insert("carrySidecars".into(), settings.carry_sidecars.into());
        fields.insert("jpegXmp".into(), settings.jpeg_xmp.into());
        fields.insert("settingsXmp".into(), settings.settings_xmp.into());
        // Written once it was used, so that a file without it stays as it was.
        if settings.auto_advance || fields.contains_key("autoAdvance") {
            fields.insert("autoAdvance".into(), settings.auto_advance.into());
        }
        let mut names = match fields.remove("labelNames") {
            Some(Value::Object(names)) => names,
            _ => Map::new(),
        };
        let labels = &settings.label_names;
        for (key, value) in [
            ("red", &labels.red),
            ("yellow", &labels.yellow),
            ("green", &labels.green),
            ("blue", &labels.blue),
        ] {
            names.insert(key.into(), value.clone().into());
        }
        fields.insert("labelNames".into(), names.into());
        fields.insert("backupCapBytes".into(), settings.backup_cap_bytes.into());
        if !settings.template.is_empty() || fields.contains_key("metadataTemplate") {
            let mut template = match fields.remove("metadataTemplate") {
                Some(Value::Object(template)) => template,
                _ => Map::new(),
            };
            for (field, key) in TEMPLATE_KEYS {
                let values = settings.template.values(field);
                // Nothing of ours to say over a value this version ignores: it stays as it is.
                if values.is_empty()
                    && template
                        .get(key)
                        .is_some_and(|raw| template_value(field, raw).is_none())
                {
                    continue;
                }
                let raw = if field == TextField::Creator {
                    Value::from(values)
                } else {
                    Value::from(values.into_iter().next().unwrap_or_default())
                };
                template.insert(key.into(), raw);
            }
            fields.insert("metadataTemplate".into(), template.into());
        }
        let text = serde_json::to_string_pretty(&Value::Object(fields)).map_err(io::Error::other)?;
        file_system.write_all_text_atomic(path, &text, true)
    }
}

/// False when a field is there with a type this version does not write, so its value is lost.
fn fields_have_known_types(fields: &Map<String, Value>) -> bool {
    let all = |names: &[&str], known: fn(&Value) -> bool| names.iter().all(|name| fields.get(*name).is_none_or(known));
    all(
        &[
            "ratingEnabled",
            "carrySidecars",
            "jpegXmp",
            "settingsXmp",
            "autoAdvance",
        ],
        Value::is_boolean,
    ) && all(&["backupCapBytes"], Value::is_u64)
        && all(&["labelNames"], |names| {
            names.as_object().is_some_and(|names| {
                ["red", "yellow", "green", "blue"]
                    .iter()
                    .all(|key| names.get(*key).is_none_or(Value::is_string))
            })
        })
        && all(&["metadataTemplate"], |template| {
            template.as_object().is_some_and(|template| {
                template
                    .get("creator")
                    .is_none_or(|names| names.as_array().is_some_and(|names| names.iter().all(Value::is_string)))
                    && ["copyright", "usageTerms"]
                        .iter()
                        .all(|key| template.get(*key).is_none_or(Value::is_string))
            })
        })
}
