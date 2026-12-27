//! Rust-only, no C# counterpart: the tools, their listing and the shape of their answers.

mod status;

use std::sync::LazyLock;

use pr_core::text::base64;
use serde_json::{Map, Value, json};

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
    static TOOLS: LazyLock<Vec<ToolSpec>> = LazyLock::new(|| vec![status::spec()]);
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

/// Arguments that do not fit the tool. The text names the field and is fixed, so no value is repeated.
#[derive(Debug)]
pub(crate) struct BadArguments(pub(crate) &'static str);

/// Runs the tool `name`; `None` when there is none.
pub(crate) fn call(
    services: &Services,
    name: &str,
    arguments: &Map<String, Value>,
) -> Option<Result<ToolReply, BadArguments>> {
    match name {
        status::NAME => Some(status::run(services, arguments)),
        _ => None,
    }
}
