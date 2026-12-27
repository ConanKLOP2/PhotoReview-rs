//! Rust-only, no C# counterpart: the tools, their listing and the shape of their answers.

mod analysis;
mod collections;
mod marks;
mod members;
mod photos;
mod preview;
mod status;
mod texts;

use std::sync::LazyLock;

use pr_core::text::base64;
use serde::de::DeserializeOwned;
use serde_json::{Map, Value, json};

use crate::guard::GuardError;
use crate::limits::Limits;
use crate::server::Services;

/// One entry of `tools/list`.
#[derive(Debug, Clone)]
pub struct ToolSpec {
    pub name: &'static str,
    pub title: &'static str,
    pub description: &'static str,
    pub input_schema: Value,
    pub output_schema: Value,
    pub read_only: bool,
    pub destructive: bool,
    pub idempotent: bool,
    /// The tool changes something, so the client asks the user every time.
    pub writes: bool,
}

impl ToolSpec {
    /// A tool that only reads.
    fn reading(
        name: &'static str,
        title: &'static str,
        description: &'static str,
        input_schema: Value,
        output_schema: Value,
    ) -> Self {
        Self {
            name,
            title,
            description,
            input_schema,
            output_schema,
            read_only: true,
            destructive: false,
            idempotent: true,
            writes: false,
        }
    }

    /// A tool that changes marks, texts or collections. Repeating a call changes nothing more.
    fn writing(
        name: &'static str,
        title: &'static str,
        description: &'static str,
        destructive: bool,
        input_schema: Value,
        output_schema: Value,
    ) -> Self {
        Self {
            read_only: false,
            destructive,
            writes: true,
            ..Self::reading(name, title, description, input_schema, output_schema)
        }
    }

    pub fn listing(&self) -> Value {
        let mut listing = json!({
            "name": self.name,
            "title": self.title,
            "description": self.description,
            "inputSchema": self.input_schema,
            "outputSchema": self.output_schema,
            "annotations": {
                "title": self.title,
                "readOnlyHint": self.read_only,
                "destructiveHint": self.destructive,
                "idempotentHint": self.idempotent,
                "openWorldHint": false,
            },
        });
        if self.writes {
            listing["_meta"] = json!({"anthropic/requiresUserInteraction": true});
        }
        listing
    }
}

/// Every tool, in the order listed. The list does not depend on the settings.
pub fn specs() -> &'static [ToolSpec] {
    static TOOLS: LazyLock<Vec<ToolSpec>> = LazyLock::new(|| {
        vec![
            status::spec(),
            photos::list_spec(),
            photos::info_spec(),
            preview::spec(),
            analysis::spec(),
            collections::list_spec(),
            collections::get_spec(),
            marks::set_spec(),
            marks::keywords_spec(),
            texts::spec(),
            members::add_spec(),
            members::remove_spec(),
        ]
    });
    &TOOLS
}

pub(crate) fn list() -> Value {
    json!({"tools": specs().iter().map(ToolSpec::listing).collect::<Vec<_>>()})
}

/// Why a tool does not do its work.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Refusal {
    pub code: &'static str,
    pub message: String,
    /// The same call may work later.
    pub retry: bool,
}

impl Refusal {
    pub fn new(code: &'static str, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
            retry: false,
        }
    }

    pub fn retry(code: &'static str, message: impl Into<String>) -> Self {
        Self {
            retry: true,
            ..Self::new(code, message)
        }
    }
}

/// What a tool answers.
#[derive(Debug, Clone, PartialEq)]
pub enum ToolReply {
    Json(Value),
    /// An error result that still tells what became of each photo: not one could be tried.
    Untried(Value),
    Picture {
        json: Value,
        jpeg: Vec<u8>,
    },
    Refused {
        code: &'static str,
        message: String,
        retry: bool,
    },
}

impl From<Refusal> for ToolReply {
    fn from(refusal: Refusal) -> Self {
        Self::Refused {
            code: refusal.code,
            message: refusal.message,
            retry: refusal.retry,
        }
    }
}

impl ToolReply {
    /// The result of `tools/call`.
    pub fn into_result(self) -> Value {
        let text = |value: &Value| json!({"type": "text", "text": value.to_string()});
        match self {
            Self::Json(json) => json!({"content": [text(&json)], "structuredContent": json}),
            Self::Untried(json) => json!({"content": [text(&json)], "structuredContent": json, "isError": true}),
            Self::Picture { json, jpeg } => {
                let image = json!({"type": "image", "data": base64::encode(&jpeg), "mimeType": "image/jpeg"});
                json!({"content": [image, text(&json)], "structuredContent": json})
            }
            Self::Refused { code, message, retry } => {
                let error = json!({"error": {"code": code, "message": message, "retry": retry}});
                json!({"content": [text(&error)], "isError": true})
            }
        }
    }
}

/// Why a call ends without the answer of the tool.
#[derive(Debug)]
pub(crate) enum Stop {
    Refused(Refusal),
    /// Arguments that do not fit the tool. The text names the field and is fixed, so no value is repeated.
    Arguments(&'static str),
    /// A protocol error (-32602), with a fixed text too.
    Params(&'static str),
}

impl From<Refusal> for Stop {
    fn from(refusal: Refusal) -> Self {
        Self::Refused(refusal)
    }
}

impl From<GuardError> for Stop {
    fn from(error: GuardError) -> Self {
        Self::Refused(error.into())
    }
}

/// The arguments as `T`, which refuses unknown fields; `message` says what the tool takes.
fn parse_arguments<T: DeserializeOwned>(arguments: &Map<String, Value>, message: &'static str) -> Result<T, Stop> {
    serde_json::from_value(Value::Object(arguments.clone())).map_err(|_| Stop::Arguments(message))
}

/// Runs the tool `name`; `None` when there is none.
pub(crate) fn call(
    services: &Services,
    limits: &mut Limits,
    name: &str,
    arguments: &Map<String, Value>,
) -> Option<Result<ToolReply, Stop>> {
    match name {
        status::NAME => Some(status::run(services, arguments)),
        photos::LIST_NAME => Some(photos::list_photos(services, arguments)),
        photos::INFO_NAME => Some(photos::get_photo_info(services, arguments)),
        preview::NAME => Some(preview::run(services, limits, arguments)),
        analysis::NAME => Some(analysis::run(services, arguments)),
        collections::LIST_NAME => Some(collections::list_collections(services, arguments)),
        collections::GET_NAME => Some(collections::get_collection(services, arguments)),
        marks::SET_NAME => Some(marks::set_marks(services, limits, arguments)),
        marks::KEYWORDS_NAME => Some(marks::edit_keywords(services, limits, arguments)),
        texts::NAME => Some(texts::set_text(services, limits, arguments)),
        members::ADD_NAME => Some(members::add_to_collection(services, limits, arguments)),
        members::REMOVE_NAME => Some(members::remove_from_collection(services, limits, arguments)),
        _ => None,
    }
}
