//! Rust-only, no C# counterpart: JSON-RPC 2.0 over stdio, one UTF-8 object per line.

use std::io::{self, BufRead, Write};

use serde_json::{Value, json};

use crate::server::Server;

/// The longest message read, without its line end.
pub const MAX_LINE_BYTES: usize = 1 << 20;

/// An error answer. The message is fixed text: nothing a client sent is repeated.
#[derive(Debug, Clone, Copy)]
pub(crate) struct RpcError {
    pub(crate) code: i64,
    pub(crate) message: &'static str,
}

impl RpcError {
    pub(crate) const PARSE: Self = Self::new(-32700, "parse error");
    pub(crate) const INVALID_REQUEST: Self = Self::new(-32600, "invalid request");
    pub(crate) const TOO_LONG: Self = Self::new(-32600, "message is longer than 1 MiB");
    pub(crate) const NOT_INITIALIZED: Self = Self::new(-32600, "initialize first");
    pub(crate) const METHOD_NOT_FOUND: Self = Self::new(-32601, "method not found");

    const fn new(code: i64, message: &'static str) -> Self {
        Self { code, message }
    }

    pub(crate) const fn invalid_params(message: &'static str) -> Self {
        Self::new(-32602, message)
    }
}

pub(crate) fn success(id: &Value, result: Value) -> Value {
    json!({"jsonrpc": "2.0", "id": id, "result": result})
}

pub(crate) fn failure(id: &Value, error: RpcError) -> Value {
    json!({"jsonrpc": "2.0", "id": id, "error": {"code": error.code, "message": error.message}})
}

enum Line {
    Complete,
    TooLong,
    End,
}

/// Reads up to the next line feed into `line`, without it and without a carriage return before it. A longer line than
/// [`MAX_LINE_BYTES`] is read to its end and not kept. A last line without a line feed is not a message: it may be
/// cut off.
fn read_line(input: &mut dyn BufRead, line: &mut Vec<u8>) -> io::Result<Line> {
    line.clear();
    let mut too_long = false;
    loop {
        let buffer = match input.fill_buf() {
            Ok(buffer) => buffer,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(error) => return Err(error),
        };
        if buffer.is_empty() {
            return Ok(Line::End);
        }
        let end = buffer.iter().position(|&byte| byte == b'\n');
        let part = &buffer[..end.unwrap_or(buffer.len())];
        // One byte more than the limit, for the carriage return.
        too_long = too_long || line.len().saturating_add(part.len()) > MAX_LINE_BYTES + 1;
        if !too_long {
            line.extend_from_slice(part);
        }
        let used = part.len() + usize::from(end.is_some());
        input.consume(used);
        if end.is_some() {
            break;
        }
    }
    if line.last() == Some(&b'\r') {
        line.pop();
    }
    Ok(if too_long || line.len() > MAX_LINE_BYTES {
        Line::TooLong
    } else {
        Line::Complete
    })
}

/// Answers the messages of `input` one at a time until it ends, flushing after each answer.
///
/// # Errors
/// What reading `input` or writing `output` gives.
pub fn serve(input: &mut dyn BufRead, output: &mut dyn Write, server: &mut Server) -> io::Result<()> {
    let mut line = Vec::new();
    loop {
        let answer = match read_line(input, &mut line)? {
            Line::End => return Ok(()),
            Line::TooLong => Some(failure(&Value::Null, RpcError::TOO_LONG)),
            Line::Complete if line.iter().all(u8::is_ascii_whitespace) => None,
            Line::Complete => match serde_json::from_slice::<Value>(&line) {
                Ok(message) => server.handle(&message),
                Err(_) => Some(failure(&Value::Null, RpcError::PARSE)),
            },
        };
        if let Some(answer) = answer {
            let mut bytes = serde_json::to_vec(&answer)?;
            bytes.push(b'\n');
            output.write_all(&bytes)?;
            output.flush()?;
        }
    }
}
