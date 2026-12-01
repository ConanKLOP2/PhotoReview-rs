//! Rust-only (no C# counterpart): the appearance (theme) choice, stored in its OWN file `appearance.json` next to
//! `config.json`, so the config/journal/session JSON stays byte-identical to C# (the oracle tests diff them).
//!
//! Format: `{"appearance":"IosAuto"}`. Reading is lenient: a missing, unreadable, non-JSON or unknown value gives the
//! default ([`AppearanceChoice::IosAuto`]); it never fails and never logs a path. Writing is an atomic replace through
//! the existing [`FileSystem::write_all_text_atomic`] helper (not durable: losing the last choice on a power cut is fine).

use std::io;
use std::path::{Path, PathBuf};

use crate::abstractions::FileSystem;
use crate::app_paths::AppPaths;

/// File name of the appearance file, next to `config.json`.
pub const APPEARANCE_FILE_NAME: &str = "appearance.json";

/// What the user picked in Settings. `IosAuto` follows the Windows light/dark setting.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum AppearanceChoice {
    /// iOS look, light or dark as Windows says (the default of a new install).
    #[default]
    IosAuto,
    IosLight,
    IosDark,
    /// The original C# palette.
    ClassicDark,
}

impl AppearanceChoice {
    /// Every choice in the order of the Settings combo.
    pub const ALL: [AppearanceChoice; 4] = [Self::IosAuto, Self::IosLight, Self::IosDark, Self::ClassicDark];

    /// The stable name written to `appearance.json`.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::IosAuto => "IosAuto",
            Self::IosLight => "IosLight",
            Self::IosDark => "IosDark",
            Self::ClassicDark => "ClassicDark",
        }
    }

    /// Exact (case-insensitive, trimmed) name match; `None` for anything else.
    pub fn parse(text: &str) -> Option<Self> {
        let text = text.trim();
        Self::ALL.into_iter().find(|c| c.as_str().eq_ignore_ascii_case(text))
    }

    /// Position in [`Self::ALL`] (the combo index).
    pub fn index(self) -> usize {
        Self::ALL.iter().position(|c| *c == self).unwrap_or(0)
    }

    /// The choice at a combo index; `None` when out of range.
    pub fn from_index(index: usize) -> Option<Self> {
        Self::ALL.get(index).copied()
    }
}

/// `<config folder>\appearance.json` for these paths (the config folder is the parent of `config.json`).
pub fn appearance_path(paths: &AppPaths) -> PathBuf {
    paths.config_file.with_file_name(APPEARANCE_FILE_NAME)
}

/// Parses the file text; any problem gives the default.
pub fn parse_text(text: &str) -> AppearanceChoice {
    // A UTF-8 BOM (an editor touched the file) must not make the file unreadable.
    let text = text.trim_start_matches('\u{feff}');
    serde_json::from_str::<serde_json::Value>(text)
        .ok()
        .and_then(|v| {
            v.get("appearance")
                .and_then(|a| a.as_str())
                .and_then(AppearanceChoice::parse)
        })
        .unwrap_or_default()
}

/// The file text of `choice` (no trailing newline, like the other Rust-written JSON).
pub fn to_text(choice: AppearanceChoice) -> String {
    format!("{{\"appearance\":\"{}\"}}", choice.as_str())
}

/// Lenient read: missing or unreadable or invalid = the default.
pub fn load(file_system: &dyn FileSystem, path: &Path) -> AppearanceChoice {
    match file_system.read_all_text(path) {
        Ok(text) => parse_text(&text),
        Err(_) => AppearanceChoice::default(),
    }
}

/// Atomic write; creates the folder first.
pub fn save(file_system: &dyn FileSystem, path: &Path, choice: AppearanceChoice) -> io::Result<()> {
    if let Some(folder) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
        file_system.create_directory(folder)?;
    }
    file_system.write_all_text_atomic(path, &to_text(choice), false)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_text_reads_every_name_and_falls_back_to_the_default() {
        for choice in AppearanceChoice::ALL {
            assert_eq!(parse_text(&to_text(choice)), choice);
        }
        assert_eq!(
            parse_text("{\"appearance\":\"classicdark\"}"),
            AppearanceChoice::ClassicDark
        );
        assert_eq!(
            parse_text("\u{feff}{\"appearance\":\"IosDark\"}"),
            AppearanceChoice::IosDark
        );
        for bad in [
            "",
            "not json",
            "[]",
            "{}",
            "{\"appearance\":5}",
            "{\"appearance\":\"Neon\"}",
            "null",
        ] {
            assert_eq!(parse_text(bad), AppearanceChoice::IosAuto, "{bad}");
        }
    }

    #[test]
    fn default_is_ios_auto_and_index_round_trips() {
        assert_eq!(AppearanceChoice::default(), AppearanceChoice::IosAuto);
        for (i, choice) in AppearanceChoice::ALL.into_iter().enumerate() {
            assert_eq!(choice.index(), i);
            assert_eq!(AppearanceChoice::from_index(i), Some(choice));
        }
        assert_eq!(AppearanceChoice::from_index(4), None);
    }

    #[test]
    fn appearance_path_is_next_to_config_json() {
        let paths = AppPaths::new(Path::new(r"C:\Local"), None, false);
        let path = appearance_path(&paths);
        assert_eq!(path.parent(), paths.config_file.parent());
        assert_eq!(path.file_name().and_then(|n| n.to_str()), Some("appearance.json"));
    }

    #[test]
    fn save_then_load_round_trips_and_a_missing_file_is_the_default() {
        use crate::io::physical::PhysicalFileSystem;
        let root = pr_test_support::TempRoot::new("appearance");
        let path = root.path().join("sub").join(APPEARANCE_FILE_NAME);
        let fs = PhysicalFileSystem;
        assert_eq!(load(&fs, &path), AppearanceChoice::IosAuto);
        save(&fs, &path, AppearanceChoice::ClassicDark).expect("save");
        assert_eq!(load(&fs, &path), AppearanceChoice::ClassicDark);
        save(&fs, &path, AppearanceChoice::IosLight).expect("save again");
        assert_eq!(load(&fs, &path), AppearanceChoice::IosLight);
    }
}
