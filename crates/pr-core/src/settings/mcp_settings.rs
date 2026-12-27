//! Rust-only, no C# counterpart: what the assistant-access (MCP) server may do, in `mcp-settings.json`
//! ([`AppPaths::mcp_settings_file`](crate::app_paths::AppPaths)). The app owns the file.
//!
//! ```json
//! {"version": 1, "enabled": false, "allowPictures": false, "allowWrites": false, "allowTexts": false, "folders": []}
//! ```
//!
//! A missing file gives the defaults (everything off) and is writable. A file that cannot be understood (unreadable,
//! not a JSON object, newer version, a field of the wrong type, a folder [`check_folder`] would not take, more than
//! [`MAX_FOLDERS`] folders, bytes that are not text) gives everything off and is never overwritten. Unknown fields
//! survive a save. U+FFFD counts as "not text": the reader puts it in place of bytes it cannot decode.

use std::io;
use std::path::Path;

use serde_json::{Map, Value};

use crate::abstractions::FileSystem;
use crate::text::eq_ignore_case;

const VERSION: u64 = 1;
const ENABLED: &str = "enabled";
const ALLOW_PICTURES: &str = "allowPictures";
const ALLOW_WRITES: &str = "allowWrites";
const ALLOW_TEXTS: &str = "allowTexts";
const FOLDERS: &str = "folders";

/// The most folders the list holds.
pub const MAX_FOLDERS: usize = 32;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct McpSettings {
    pub enabled: bool,
    pub allow_pictures: bool,
    pub allow_writes: bool,
    /// Titles and captions may be read, and with `allow_writes` written.
    pub allow_texts: bool,
    /// The folders the server may work in, as [`check_folder`] returns them.
    pub folders: Vec<String>,
}

/// Why a folder is not added to the list.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FolderRefusal {
    NotAbsoluteDrivePath,
    WholeDrive,
    TooMany,
    AlreadyThere,
}

/// `folder` as it is kept in the list: `X:\name...` without trailing separators.
fn drive_folder(folder: &str) -> Result<String, FolderRefusal> {
    let not_absolute = Err(FolderRefusal::NotAbsoluteDrivePath);
    let [drive, b':', b'\\', ..] = folder.as_bytes() else {
        return not_absolute;
    };
    if !drive.is_ascii_alphabetic() {
        return not_absolute;
    }
    let trimmed = folder.trim_end_matches(['\\', '/']);
    // The three bytes matched above are ASCII; nothing is left of them but `X:` for a bare drive.
    let Some(names) = trimmed.get(3..) else {
        return Err(FolderRefusal::WholeDrive);
    };
    // Windows drops trailing dots and spaces of a name, which would turn `.. ` into `..`.
    let bad = |name: &str| {
        name.is_empty() || name.ends_with(['.', ' ']) || name.contains([':', '/']) || name.contains(char::is_control)
    };
    if names.split('\\').any(bad) {
        return not_absolute;
    }
    Ok(trimmed.to_owned())
}

/// The text to add to `existing` for `folder`. A folder inside a listed one is allowed.
pub fn check_folder(existing: &[String], folder: &str) -> Result<String, FolderRefusal> {
    let folder = drive_folder(folder)?;
    if existing
        .iter()
        .any(|listed| eq_ignore_case(listed.trim_end_matches(['\\', '/']), &folder))
    {
        return Err(FolderRefusal::AlreadyThere);
    }
    if existing.len() >= MAX_FOLDERS {
        return Err(FolderRefusal::TooMany);
    }
    Ok(folder)
}

/// The settings `fields` holds; `None` when a field of ours is not what this version writes.
fn parse(fields: &Map<String, Value>) -> Option<McpSettings> {
    let flag = |name: &str| fields.get(name).map_or(Some(false), Value::as_bool);
    let folders = match fields.get(FOLDERS) {
        None => Vec::new(),
        Some(list) => {
            let list = list.as_array().filter(|list| list.len() <= MAX_FOLDERS)?;
            list.iter()
                .map(|folder| drive_folder(folder.as_str()?).ok())
                .collect::<Option<Vec<_>>>()?
        }
    };
    Some(McpSettings {
        enabled: flag(ENABLED)?,
        allow_pictures: flag(ALLOW_PICTURES)?,
        allow_writes: flag(ALLOW_WRITES)?,
        allow_texts: flag(ALLOW_TEXTS)?,
        folders,
    })
}

/// The settings as loaded, with what is needed to save them without losing anything.
#[derive(Debug, Clone)]
pub struct McpSettingsFile {
    pub settings: McpSettings,
    writable: bool,
    fields: Map<String, Value>,
}

impl McpSettingsFile {
    pub fn load(file_system: &dyn FileSystem, path: &Path) -> Self {
        let mut loaded = Self {
            settings: McpSettings::default(),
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
    /// `PermissionDenied` for a file that must be left as it is, `InvalidInput` for a folder list or a text that would
    /// not load again, else what the write gives.
    pub fn save(&self, file_system: &dyn FileSystem, path: &Path) -> io::Result<()> {
        if !self.writable {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "assistant access settings file is damaged or newer and is not overwritten",
            ));
        }
        let settings = &self.settings;
        if settings.folders.len() > MAX_FOLDERS || settings.folders.iter().any(|folder| drive_folder(folder).is_err()) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "assistant access folder list is not valid",
            ));
        }
        let mut fields = self.fields.clone();
        fields.insert("version".into(), VERSION.into());
        fields.insert(ENABLED.into(), settings.enabled.into());
        fields.insert(ALLOW_PICTURES.into(), settings.allow_pictures.into());
        fields.insert(ALLOW_WRITES.into(), settings.allow_writes.into());
        fields.insert(ALLOW_TEXTS.into(), settings.allow_texts.into());
        fields.insert(FOLDERS.into(), settings.folders.clone().into());
        let text = serde_json::to_string_pretty(&Value::Object(fields)).map_err(io::Error::other)?;
        if text.contains(char::REPLACEMENT_CHARACTER) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "assistant access settings hold a character that would not load again",
            ));
        }
        file_system.write_all_text_atomic(path, &text, true)
    }
}
