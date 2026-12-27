//! Rust-only, no C# counterpart: `photoreview_status`, the one tool that answers while access is off.

use pr_core::settings::metadata_settings::MetadataSettingsFile;
use pr_core::text::untrusted::clean_text;
use serde_json::{Map, Value, json};

use super::{BadArguments, ToolReply, ToolSpec};
use crate::access::Access;
use crate::guard::MAX_PATH_CHARS;
use crate::server::Services;

pub(super) const NAME: &str = "photoreview_status";

pub(super) fn spec() -> ToolSpec {
    ToolSpec {
        name: NAME,
        title: "PhotoReview status",
        description: "Shows whether PhotoReview lets assistants in, which folders are visible and what is allowed.",
        input_schema: json!({"type": "object", "properties": {}, "additionalProperties": false}),
        output_schema: json!({
            "type": "object",
            "properties": {
                "enabled": {"type": "boolean"},
                "allow_pictures": {"type": "boolean"},
                "allow_writes": {"type": "boolean"},
                "ratings_enabled": {"type": "boolean"},
                "folders": {"type": "array", "items": {"type": "string"}},
                "version": {"type": "string"},
            },
            "required": ["enabled", "allow_pictures", "allow_writes", "ratings_enabled", "folders", "version"],
            "additionalProperties": false,
        }),
        read_only: true,
        destructive: false,
        idempotent: true,
        writes: false,
    }
}

pub(super) fn run(services: &Services, arguments: &Map<String, Value>) -> Result<ToolReply, BadArguments> {
    if !arguments.is_empty() {
        return Err(BadArguments("params.arguments takes no fields"));
    }
    let file_system = services.file_system.as_ref();
    let access = Access::load(file_system, &services.paths);
    let metadata = MetadataSettingsFile::load(file_system, &services.paths.metadata_settings_file());
    let folders: Vec<String> = access
        .folders()
        .iter()
        .map(|folder| clean_text(folder, MAX_PATH_CHARS))
        .collect();
    Ok(ToolReply::Json(json!({
        "enabled": access.enabled(),
        "allow_pictures": access.allows_pictures(),
        "allow_writes": access.allows_writes(),
        "ratings_enabled": metadata.settings.rating_enabled,
        "folders": folders,
        "version": env!("CARGO_PKG_VERSION"),
    })))
}
