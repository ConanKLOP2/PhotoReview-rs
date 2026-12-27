//! Rust-only, no C# counterpart: what the read tools share. The photo object and its values, the page cursor and the
//! app settings, read without a write.

use std::path::Path;
use std::sync::Arc;

use pr_app::coordinators::folder_load::state::FolderLoadError;
use pr_app::coordinators::folder_load::{FolderListing, list_folder_photos};
use pr_app::coordinators::metadata::shown_photo_values;
use pr_core::catalog::types::CatalogEntry;
use pr_core::metadata::{Flag, Label};
use pr_core::settings::app_settings::AppSettings;
use pr_core::settings::metadata_settings::MetadataSettings;
use pr_core::settings::store::SettingsStore;
use pr_core::text::dotnet_path::get_file_name;
use pr_core::text::eq_ignore_case;
use pr_core::text::untrusted::clean_text;
use pr_core::time::DateTimeUtc;
use serde_json::{Map, Value, json};

use crate::guard::{Guard, GuardError};
use crate::server::Services;
use crate::tools::{Refusal, Stop};

pub(crate) const NAME_CHARS: usize = 260;
pub(crate) const CAMERA_CHARS: usize = 120;
pub(crate) const KEYWORD_CHARS: usize = 64;
pub(crate) const COLLECTION_CHARS: usize = 200;
const MAX_KEYWORDS: usize = 50;
const MAX_PAGE: i64 = 100;
const DEFAULT_PAGE: i64 = 50;

/// Whether a path may be given out: it is passed on unchanged, so one with control characters is left out.
pub(crate) fn shareable(path: &str) -> bool {
    !path.chars().any(char::is_control)
}

/// The settings of the app, read and never written: a missing or unreadable file gives the defaults.
pub(crate) fn app_settings(services: &Services) -> AppSettings {
    let texts = services.texts.as_ref();
    services
        .file_system
        .read_all_text(&services.paths.config_file)
        .ok()
        .and_then(|text| SettingsStore::parse_text(&text, texts).ok())
        .map_or_else(|| AppSettings::new(texts), |parsed| parsed.settings)
}

/// The photos of `folder` as the app lists them.
pub(crate) fn list(services: &Services, folder: &str, settings: &AppSettings) -> Result<FolderListing, Refusal> {
    list_folder_photos(Arc::clone(&services.file_system), folder, settings).map_err(|error| match error {
        FolderLoadError::DirectoryNotFound { .. } => Refusal::from(GuardError::NotFound),
        _ => Refusal::new("unreadable", "The folder cannot be read."),
    })
}

/// The other file of the pair `entry` stands for, seen from `path`.
pub(crate) fn partner<'a>(entry: &'a CatalogEntry, path: &str) -> Option<&'a str> {
    entry
        .capture_group
        .as_ref()?
        .image_paths()
        .iter()
        .map(String::as_str)
        .find(|member| !eq_ignore_case(member, path))
}

/// The values of one photo, cleaned. The default is that of a photo that cannot be read.
#[derive(Debug, Default)]
pub(crate) struct PhotoValues {
    pub(crate) rating: u8,
    pub(crate) flag: Option<Flag>,
    pub(crate) label: Option<String>,
    /// `label` is a text of its own, not one of the four colours, even when it reads like one.
    pub(crate) custom_label: bool,
    pub(crate) keywords: Vec<String>,
    pub(crate) readable: bool,
}

impl PhotoValues {
    /// What the app shows for `path`. When the photo or its sidecar leads out of the listed folders, or is only in the
    /// cloud, nothing is opened.
    pub(crate) fn read(services: &Services, guard: &Guard<'_>, settings: &MetadataSettings, path: &str) -> Self {
        let file = Path::new(path);
        let sidecar = file.with_extension("xmp");
        if guard.photo(path).is_err()
            || !sidecar.to_str().is_some_and(|sidecar| guard.leads_inside(sidecar))
            || (services.offline)(file)
            || (services.offline)(&sidecar)
        {
            return Self::default();
        }
        let Some(values) = shown_photo_values(services.file_system.as_ref(), path, settings) else {
            return Self::default();
        };
        let custom_label = matches!(values.label, Some(Label::Custom(_)));
        Self {
            custom_label,
            rating: values.rating.map_or(0, |rating| rating.stars()),
            flag: values.flag,
            label: values.label.map(|label| match label {
                Label::Red => "red".to_owned(),
                Label::Yellow => "yellow".to_owned(),
                Label::Green => "green".to_owned(),
                Label::Blue => "blue".to_owned(),
                Label::Custom(text) => clean_text(&text, KEYWORD_CHARS),
            }),
            keywords: values
                .keywords
                .iter()
                .map(|keyword| clean_text(keyword, KEYWORD_CHARS))
                .filter(|keyword| !keyword.is_empty())
                .collect(),
            readable: true,
        }
    }

    pub(crate) fn flag_name(&self) -> &'static str {
        match self.flag {
            Some(Flag::Picked) => "pick",
            Some(Flag::Rejected) => "reject",
            Some(Flag::Unflagged) | None => "none",
        }
    }
}

/// The photo object.
pub(crate) fn photo_object(
    path: &str,
    paired: Option<&str>,
    size: Option<u64>,
    modified: Option<DateTimeUtc>,
    values: &PhotoValues,
) -> Map<String, Value> {
    let keywords: Vec<&String> = values.keywords.iter().take(MAX_KEYWORDS).collect();
    [
        ("path", json!(path)),
        ("name", json!(clean_text(get_file_name(path), NAME_CHARS))),
        ("paired_path", json!(paired.filter(|paired| shareable(paired)))),
        ("size", json!(size)),
        ("modified", json!(modified.map(DateTimeUtc::to_json))),
        ("rating", json!(values.rating)),
        ("flag", json!(values.flag_name())),
        ("label", json!(values.label)),
        ("keywords", json!(keywords)),
        ("keywords_cut", json!(values.keywords.len() > MAX_KEYWORDS)),
        ("readable", json!(values.readable)),
    ]
    .into_iter()
    .map(|(name, value)| (name.to_owned(), value))
    .collect()
}

pub(crate) const PHOTO_FIELDS: [&str; 11] = [
    "path",
    "name",
    "paired_path",
    "size",
    "modified",
    "rating",
    "flag",
    "label",
    "keywords",
    "keywords_cut",
    "readable",
];

/// The schemas of the fields of the photo object.
pub(crate) fn photo_properties() -> Map<String, Value> {
    let text = json!({"type": "string"});
    let optional_text = json!({"type": ["string", "null"]});
    [
        ("path", text.clone()),
        ("name", text.clone()),
        ("paired_path", optional_text.clone()),
        ("size", json!({"type": ["integer", "null"]})),
        ("modified", optional_text.clone()),
        ("rating", json!({"type": "integer"})),
        ("flag", text.clone()),
        ("label", optional_text),
        ("keywords", json!({"type": "array", "items": {"type": "string"}})),
        ("keywords_cut", json!({"type": "boolean"})),
        ("readable", json!({"type": "boolean"})),
    ]
    .into_iter()
    .map(|(name, schema)| (name.to_owned(), schema))
    .collect()
}

/// The page size of `limit`.
pub(crate) fn page_limit(limit: Option<i64>) -> Result<usize, Stop> {
    let limit = limit.unwrap_or(DEFAULT_PAGE);
    usize::try_from(limit)
        .ok()
        .filter(|_| (1..=MAX_PAGE).contains(&limit))
        .ok_or(Stop::Arguments("limit must be 1 to 100"))
}

/// Where the next page starts, and in which list.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Cursor {
    hash: u64,
    offset: usize,
}

impl Cursor {
    /// `<16 hex>-<offset>`; `None` without a cursor.
    pub(crate) fn parse(text: Option<&str>) -> Result<Option<Self>, Stop> {
        let Some(text) = text else {
            return Ok(None);
        };
        let parsed = text.split_once('-').and_then(|(hash, offset)| {
            let digits = hash.len() == 16
                && hash.bytes().all(|byte| byte.is_ascii_hexdigit())
                && offset.bytes().all(|byte| byte.is_ascii_digit());
            if !digits {
                return None;
            }
            Some(Self {
                hash: u64::from_str_radix(hash, 16).ok()?,
                offset: offset.parse().ok()?,
            })
        });
        parsed
            .map(Some)
            .ok_or(Stop::Params("params.arguments.cursor is malformed"))
    }
}

/// One list that is given out in pages.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Paged {
    hash: u64,
}

impl Paged {
    /// FNV-1a 64 of the paths, each followed by a zero byte.
    pub(crate) fn new<'a>(paths: impl Iterator<Item = &'a str>) -> Self {
        let mut hash = 0xcbf2_9ce4_8422_2325_u64;
        for path in paths {
            for byte in path.bytes().chain([0]) {
                hash = (hash ^ u64::from(byte)).wrapping_mul(0x0100_0000_01b3);
            }
        }
        Self { hash }
    }

    /// The first index of the page asked for.
    pub(crate) fn start(self, cursor: Option<Cursor>) -> Result<usize, Refusal> {
        match cursor {
            None => Ok(0),
            Some(cursor) if cursor.hash == self.hash => Ok(cursor.offset),
            Some(_) => Err(Refusal::retry(
                "listing_changed",
                "The folder changed. Start again without a cursor.",
            )),
        }
    }

    /// The cursor of the page from `offset`, when the list of `length` goes on there.
    pub(crate) fn next(self, offset: usize, length: usize) -> Option<String> {
        (offset < length).then(|| format!("{:016x}-{offset}", self.hash))
    }
}
