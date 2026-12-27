//! Rust-only, no C# counterpart: what the read tools share. The photo object and its values, the page cursor and the
//! app settings, read without a write.

use std::io;
use std::path::Path;
use std::sync::Arc;

use pr_app::coordinators::folder_load::state::FolderLoadError;
use pr_app::coordinators::folder_load::{FolderListing, list_folder_photos};
use pr_app::coordinators::metadata::shown_photo_values;
use pr_core::abstractions::FileSystem;
use pr_core::catalog::types::{CatalogEntry, JPEG_EXTENSIONS, extension_in, get_extension};
use pr_core::metadata::{
    Flag, Label, TextField, TextValues, read, read_photo_sidecar, sidecar_target, try_read_jpeg_xmp,
};
use pr_core::settings::app_settings::AppSettings;
use pr_core::settings::metadata_settings::MetadataSettings;
use pr_core::settings::store::SettingsStore;
use pr_core::text::dotnet_path::{get_file_name, get_file_name_without_extension};
use pr_core::text::eq_ignore_case;
use pr_core::text::untrusted::{clean_lines, clean_text, has_hidden_text};
use pr_core::time::DateTimeUtc;
use serde_json::{Map, Value, json};

use crate::guard::{Guard, GuardError};
use crate::server::Services;
use crate::tools::{Refusal, Stop};

pub(crate) const NAME_CHARS: usize = 260;
pub(crate) const CAMERA_CHARS: usize = 120;
pub(crate) const KEYWORD_CHARS: usize = 64;
pub(crate) const COLLECTION_CHARS: usize = 200;
/// The typed limits of a title and a caption.
const TITLE_CHARS: usize = 256;
const CAPTION_CHARS: usize = 2000;
const MAX_KEYWORDS: usize = 50;
const MAX_PAGE: i64 = 100;
const DEFAULT_PAGE: i64 = 50;

/// Whether a path may be given out: it is passed on unchanged, so one with hidden text is left out.
pub(crate) fn shareable(path: &str) -> bool {
    !has_hidden_text(path)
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

pub(crate) fn is_jpeg(path: &str) -> bool {
    extension_in(JPEG_EXTENSIONS, get_extension(path))
}

/// The first JPEG with the base name of `path` in its folder: the one the writer would read.
pub(crate) fn jpeg_beside(file_system: &dyn FileSystem, path: &str) -> io::Result<Option<String>> {
    let Some(folder) = Path::new(path).parent() else {
        return Ok(None);
    };
    let base = get_file_name_without_extension(path);
    Ok(file_system
        .enumerate_files(folder, &format!("{base}.*"))?
        .into_iter()
        .filter_map(|file| file.into_os_string().into_string().ok())
        .find(|file| is_jpeg(file) && eq_ignore_case(get_file_name_without_extension(file), base)))
}

/// The texts inside the JPEG that speaks for `path` in a field its `.xmp` does not hold: itself, or the one a new
/// sidecar of this photo would start with. `Err` when they are not known.
fn jpeg_texts(
    services: &Services,
    guard: &Guard<'_>,
    settings: &MetadataSettings,
    path: &str,
    paired: Option<&str>,
) -> Result<Option<Arc<TextValues>>, ()> {
    let file_system = services.file_system.as_ref();
    let jpeg = if is_jpeg(path) {
        path.to_owned()
    } else {
        // A photo that gets no sidecar takes nothing from a JPEG.
        if sidecar_target(file_system, path).map_err(drop)?.is_err() {
            return Ok(None);
        }
        let found = match paired.filter(|paired| is_jpeg(paired)) {
            Some(paired) => Some(paired.to_owned()),
            None => jpeg_beside(file_system, path).map_err(drop)?,
        };
        let Some(jpeg) = found else {
            return Ok(None);
        };
        jpeg
    };
    if guard.photo(&jpeg).is_err() || (services.offline)(Path::new(&jpeg)) {
        return Err(());
    }
    match try_read_jpeg_xmp(file_system, &jpeg, &settings.label_names) {
        Ok(values) => Ok(values.text),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(_) => Err(()),
    }
}

/// A title as one line, a caption with its line feeds, at most as long as a typed one.
pub(crate) fn clean_field(field: TextField, text: &str) -> String {
    if field == TextField::Caption {
        clean_lines(text, CAPTION_CHARS)
    } else {
        clean_text(text, TITLE_CHARS)
    }
}

/// What is given out for the stored values of a title or caption, and whether that is exactly what is stored.
pub(crate) fn given_text(field: TextField, stored: &[String]) -> (Option<String>, bool) {
    let Some(first) = stored.first() else {
        return (None, true);
    };
    let clean = clean_field(field, first);
    let exact = stored.len() == 1 && clean == *first;
    ((!clean.is_empty()).then_some(clean), exact)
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
    /// As stored; given out only through [`PhotoValues::text_field`].
    text: Option<Arc<TextValues>>,
    /// The sidecar, or the XMP of the JPEG, is refused as a whole or cannot be read, so the texts are not known.
    text_refused: bool,
    /// The texts of the JPEG that `text` does not show; a field it holds is not called empty.
    jpeg_text: Option<Arc<TextValues>>,
    /// The JPEG's texts are not known, so a field that `text` does not hold is not called empty.
    jpeg_unknown: bool,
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
            text: values.text,
            text_refused: false,
            jpeg_text: None,
            jpeg_unknown: false,
        }
    }

    /// Call before [`PhotoValues::text_field`], with what [`PhotoValues::read`] got: a sidecar or JPEG the app cannot
    /// read shows no text there, though it may hold one. `paired` is the other file of the pair `path` stands for.
    pub(crate) fn check_text(
        &mut self,
        services: &Services,
        guard: &Guard<'_>,
        settings: &MetadataSettings,
        path: &str,
        paired: Option<&str>,
    ) {
        let lacking = |field: TextField| {
            self.text
                .as_ref()
                .is_none_or(|text| !text.is_refused(field) && text.get(field).is_empty())
        };
        if !self.readable || !(lacking(TextField::Title) || lacking(TextField::Caption)) {
            return;
        }
        if self.text.is_none() {
            match read_photo_sidecar(services.file_system.as_ref(), path) {
                Ok(Some(bytes)) => self.text_refused = read(&bytes, &settings.label_names).is_err(),
                Ok(None) => {}
                Err(_) => self.text_refused = true,
            }
            if self.text_refused {
                return;
            }
        }
        match jpeg_texts(services, guard, settings, path, paired) {
            Ok(texts) => self.jpeg_text = texts,
            Err(()) => self.jpeg_unknown = true,
        }
    }

    /// [`given_text`] of `field`; nothing, and not exact, when it is not known.
    pub(crate) fn text_field(&self, field: TextField) -> (Option<String>, bool) {
        match &self.text {
            _ if !self.readable || self.text_refused => (None, false),
            Some(text) if text.is_refused(field) => (None, false),
            Some(text) if !text.get(field).is_empty() => given_text(field, text.get(field)),
            _ if self.jpeg_unknown
                || self
                    .jpeg_text
                    .as_ref()
                    .is_some_and(|text| text.is_refused(field) || !text.get(field).is_empty()) =>
            {
                (None, false)
            }
            _ => (None, true),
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
