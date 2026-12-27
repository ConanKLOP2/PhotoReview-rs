//! What the tests of the server share.

use std::io::{self, BufReader, Cursor};
use std::path::Path;

use pr_app::coordinators::develop::EditLook;
use pr_app::coordinators::reduced_picture::{ReducedPicture, ReducedPictureError, ReducedPictureSource};
use pr_core::abstractions::{FileReplacer, SourceReadPriority};
use pr_core::sync::CancelToken;
use pr_imaging::metadata_reader::{ExifRead, ExifReader};
use pr_mcp::{Server, serve};
use serde_json::{Value, json};

/// Stands for what the tools under test never call.
pub(crate) struct Unused;

impl FileReplacer for Unused {
    fn is_read_only(&self, _: &Path) -> io::Result<bool> {
        Err(io::ErrorKind::Unsupported.into())
    }

    fn replace(&self, _: &Path, _: &Path, _: &Path) -> io::Result<()> {
        Err(io::ErrorKind::Unsupported.into())
    }
}

impl ExifReader for Unused {
    fn read_exif(&self, _: &str, _: SourceReadPriority) -> ExifRead {
        ExifRead::Absent
    }
}

impl ReducedPictureSource for Unused {
    fn render(
        &self,
        _: &str,
        _: Option<EditLook>,
        _: i32,
        _: &CancelToken,
    ) -> Result<ReducedPicture, ReducedPictureError> {
        Err(ReducedPictureError::Missing)
    }
}

pub(crate) fn send(server: &mut Server, message: &Value) -> Value {
    let mut reader = BufReader::new(Cursor::new(format!("{message}\n").into_bytes()));
    let mut output = Vec::new();
    serve(&mut reader, &mut output, server).expect("serve");
    serde_json::from_slice(&output).expect("one answer")
}

pub(crate) fn call(server: &mut Server, name: &str, arguments: &Value) -> Value {
    send(
        server,
        &json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call",
            "params": {"name": name, "arguments": arguments}}),
    )
}

/// Checks types, `required` and `additionalProperties`, the parts of JSON Schema the tools use.
pub(crate) fn check_schema(schema: &Value, value: &Value, at: &str) {
    let fits = |kind: &str| match kind {
        "object" => value.is_object(),
        "array" => value.is_array(),
        "string" => value.is_string(),
        "boolean" => value.is_boolean(),
        "integer" => value.is_i64() || value.is_u64(),
        "number" => value.is_number(),
        "null" => value.is_null(),
        other => panic!("{at}: unexpected schema type {other}"),
    };
    let allowed = match &schema["type"] {
        Value::Array(kinds) => kinds.iter().any(|kind| fits(kind.as_str().expect("type"))),
        kind => fits(kind.as_str().expect("type")),
    };
    assert!(allowed, "{at}: {value} is not {}", schema["type"]);
    if let Some(object) = value.as_object() {
        let properties = schema["properties"].as_object().expect("properties");
        for name in schema["required"].as_array().into_iter().flatten() {
            let name = name.as_str().expect("name");
            assert!(object.contains_key(name), "{at}: {name} is missing");
        }
        for (name, value) in object {
            match properties.get(name) {
                Some(schema) => check_schema(schema, value, name),
                None => assert_ne!(schema["additionalProperties"], false, "{at}: {name} is extra"),
            }
        }
    }
    for item in value.as_array().into_iter().flatten() {
        check_schema(&schema["items"], item, at);
    }
}

pub(crate) fn xmp(attributes: &str, keywords: &[&str]) -> String {
    let items: String = keywords.iter().map(|word| format!("<rdf:li>{word}</rdf:li>")).collect();
    let subject = if keywords.is_empty() {
        String::new()
    } else {
        format!("<dc:subject><rdf:Bag>{items}</rdf:Bag></dc:subject>")
    };
    format!(
        "<x:xmpmeta xmlns:x=\"adobe:ns:meta/\"><rdf:RDF xmlns:rdf=\"http://www.w3.org/1999/02/22-rdf-syntax-ns#\">\
<rdf:Description rdf:about=\"\" xmlns:xmp=\"http://ns.adobe.com/xap/1.0/\" \
xmlns:dc=\"http://purl.org/dc/elements/1.1/\" xmlns:xmpDM=\"http://ns.adobe.com/xmp/1.0/DynamicMedia/\" \
{attributes}>{subject}</rdf:Description></rdf:RDF></x:xmpmeta>"
    )
}
