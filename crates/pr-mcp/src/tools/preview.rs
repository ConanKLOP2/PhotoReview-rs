//! Rust-only, no C# counterpart: `get_photo_preview`.

use pr_app::coordinators::reduced_picture::{ReducedPicture, ReducedPictureError};
use pr_core::sync::CancelToken;
use serde::Deserialize;
use serde_json::{Map, Value, json};

use super::{Refusal, Stop, ToolReply, ToolSpec, parse_arguments};
use crate::access::Access;
use crate::guard::GuardError;
use crate::limits::Limits;
use crate::server::Services;

pub(super) const NAME: &str = "get_photo_preview";

const SHORTEST_EDGE: i32 = 256;
const LONGEST_EDGE: i32 = 1024;
const DEFAULT_EDGE: i32 = 768;
/// A larger JPEG is made again, smaller.
const MAX_JPEG_BYTES: usize = 700 * 1024;
const MAX_RETRIES: usize = 2;

pub(super) fn spec() -> ToolSpec {
    ToolSpec::reading(
        NAME,
        "Photo preview",
        "Returns one reduced picture of a photo with the user's saved edits. Use it sparingly: pictures cost many \
tokens.",
        json!({
            "type": "object",
            "properties": {
                "path": {"type": "string"},
                "long_edge": {"type": "integer", "minimum": SHORTEST_EDGE, "maximum": LONGEST_EDGE},
            },
            "required": ["path"],
            "additionalProperties": false,
        }),
        json!({
            "type": "object",
            "properties": {
                "width": {"type": "integer"},
                "height": {"type": "integer"},
                "edited": {"type": "boolean"},
            },
            "required": ["width", "height", "edited"],
            "additionalProperties": false,
        }),
    )
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Arguments {
    path: String,
    long_edge: Option<i32>,
}

pub(super) fn run(services: &Services, limits: &mut Limits, arguments: &Map<String, Value>) -> Result<ToolReply, Stop> {
    let file_system = services.file_system.as_ref();
    let access = Access::load(file_system, &services.paths);
    access.require_pictures()?;
    let arguments: Arguments = parse_arguments(
        arguments,
        "params.arguments takes path (text) and optionally long_edge (whole number)",
    )?;
    let mut edge = arguments.long_edge.unwrap_or(DEFAULT_EDGE);
    if !(SHORTEST_EDGE..=LONGEST_EDGE).contains(&edge) {
        return Err(Stop::Arguments("long_edge must be 256 to 1024"));
    }
    let guarded = access.guard(file_system).photo(&arguments.path)?;
    if (services.offline)(guarded.as_path()) {
        return Err(Refusal::new("offline", "The photo is only in the cloud. Open it on this PC first.").into());
    }
    limits.picture()?;

    let path = guarded.as_path().to_string_lossy();
    let mut picture = render(services, &path, edge)?;
    for _ in 0..MAX_RETRIES {
        if picture.jpeg.len() <= MAX_JPEG_BYTES {
            break;
        }
        edge = edge.saturating_mul(3) / 4;
        picture = render(services, &path, edge)?;
    }
    Ok(ToolReply::Picture {
        json: json!({"width": picture.width, "height": picture.height, "edited": picture.edited}),
        jpeg: picture.jpeg,
    })
}

/// The texts of the failures of the system may name files: they are not passed on.
fn render(services: &Services, path: &str, edge: i32) -> Result<ReducedPicture, Refusal> {
    services
        .pictures
        .render(path, None, edge, &CancelToken::new())
        .map_err(|error| match error {
            ReducedPictureError::Missing => Refusal::from(GuardError::NotFound),
            ReducedPictureError::EditUnreadable | ReducedPictureError::EditNotDrawable(_) => Refusal::new(
                "edit_unreadable",
                "The saved edits of this photo cannot be drawn, so no picture is given.",
            ),
            ReducedPictureError::Canceled | ReducedPictureError::Unreadable(_) => {
                Refusal::new("unreadable", "The photo cannot be read.")
            }
        })
}
