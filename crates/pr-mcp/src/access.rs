//! Rust-only, no C# counterpart: what the user allows, read from `mcp-settings.json` at every call, so a change in the
//! app takes effect on the next one.

use pr_core::abstractions::FileSystem;
use pr_core::app_paths::AppPaths;
use pr_core::settings::mcp_settings::{McpSettings, McpSettingsFile};

use crate::guard::Guard;
use crate::tools::Refusal;

const ACCESS_OFF: &str = "Assistant access is off. The user can turn it on in PhotoReview: workspace layout, panel \
Assistant access.";
const UNREADABLE: &str = "mcp-settings.json cannot be read";
const PICTURES_OFF: &str = "Showing pictures to the assistant is off. The user can turn it on in PhotoReview: \
workspace layout, panel Assistant access.";
const WRITES_OFF: &str = "Changes by the assistant are off. The user can turn them on in PhotoReview: workspace \
layout, panel Assistant access.";
const TEXTS_OFF: &str = "Titles and captions are off for the assistant. The user can turn them on in PhotoReview: \
workspace layout, panel Assistant access.";
pub(crate) const PACKAGED_CLIENT: &str = "This AI app runs PhotoReviewMcp inside its own package, so changes might not \
reach PhotoReview. Reading works; use Claude Code or another client for changes.";

/// Asked by every tool that changes something, before it touches anything.
///
/// # Errors
/// `packaged_client`.
pub(crate) fn require_unpackaged(packaged: bool) -> Result<(), Refusal> {
    if packaged {
        Err(Refusal::new("packaged_client", PACKAGED_CLIENT))
    } else {
        Ok(())
    }
}

/// The permissions of one call. Nothing is allowed while access is off.
#[derive(Debug, Clone)]
pub struct Access {
    settings: McpSettings,
    damaged: bool,
}

impl Access {
    pub fn load(file_system: &dyn FileSystem, paths: &AppPaths) -> Self {
        let file = McpSettingsFile::load(file_system, &paths.mcp_settings_file());
        Self {
            // A missing file is writable; only one that is there and not understood is not.
            damaged: !file.is_writable(),
            settings: file.settings,
        }
    }

    pub fn enabled(&self) -> bool {
        self.settings.enabled
    }

    pub fn allows_pictures(&self) -> bool {
        self.settings.enabled && self.settings.allow_pictures
    }

    pub fn allows_writes(&self) -> bool {
        self.settings.enabled && self.settings.allow_writes
    }

    pub fn allows_texts(&self) -> bool {
        self.settings.enabled && self.settings.allow_texts
    }

    /// The listed folders; none while access is off.
    pub fn folders(&self) -> &[String] {
        if self.settings.enabled {
            &self.settings.folders
        } else {
            &[]
        }
    }

    pub fn guard<'a>(&'a self, file_system: &'a dyn FileSystem) -> Guard<'a> {
        Guard::new(file_system, self.folders())
    }

    /// # Errors
    /// `access_off`.
    pub fn require_enabled(&self) -> Result<(), Refusal> {
        if self.damaged {
            Err(Refusal::new("access_off", UNREADABLE))
        } else if !self.settings.enabled {
            Err(Refusal::new("access_off", ACCESS_OFF))
        } else {
            Ok(())
        }
    }

    /// # Errors
    /// `access_off`, else `pictures_off`.
    pub fn require_pictures(&self) -> Result<(), Refusal> {
        self.require_enabled()?;
        if self.settings.allow_pictures {
            Ok(())
        } else {
            Err(Refusal::new("pictures_off", PICTURES_OFF))
        }
    }

    /// # Errors
    /// `access_off`, else `writes_off`.
    pub fn require_writes(&self) -> Result<(), Refusal> {
        self.require_enabled()?;
        if self.settings.allow_writes {
            Ok(())
        } else {
            Err(Refusal::new("writes_off", WRITES_OFF))
        }
    }

    /// # Errors
    /// `access_off`, else `texts_off`.
    pub fn require_texts(&self) -> Result<(), Refusal> {
        self.require_enabled()?;
        if self.settings.allow_texts {
            Ok(())
        } else {
            Err(Refusal::new("texts_off", TEXTS_OFF))
        }
    }
}
