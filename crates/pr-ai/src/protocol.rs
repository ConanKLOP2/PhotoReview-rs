//! Framed messages between the app and the AI worker.
//!
//! Little endian. Header: magic `PRAI`, version `u16`, kind `u16`, body length `u32`. Body: text length `u32`, UTF-8
//! text, tensor count `u8`, then per tensor: element type `u8`, rank `u8`, `u32` dimensions, raw elements. Every length
//! is checked against a cap and against the bytes present before anything is allocated for it.

use std::io::Read;
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::manifest::ModelInput;

pub const MAGIC: [u8; 4] = *b"PRAI";
pub const VERSION: u16 = 1;
pub const HEADER_LEN: usize = 12;
pub const MAX_BODY: usize = 256 << 20;
pub const MAX_TEXT: usize = 64 << 10;
pub const MAX_TENSORS: usize = 16;
pub const MAX_RANK: usize = 6;

const DTYPE_F32: u8 = 1;
const DTYPE_U8: u8 = 2;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Hello = 1,
    Run = 2,
    Output = 3,
    Failed = 4,
    Cancel = 5,
}

impl Kind {
    fn from_code(code: u16) -> Option<Self> {
        [Self::Hello, Self::Run, Self::Output, Self::Failed, Self::Cancel]
            .into_iter()
            .find(|k| *k as u16 == code)
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum TensorData {
    F32(Vec<f32>),
    U8(Vec<u8>),
}

impl TensorData {
    pub fn len(&self) -> usize {
        match self {
            Self::F32(v) => v.len(),
            Self::U8(v) => v.len(),
        }
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Tensor {
    pub shape: Vec<u32>,
    pub data: TensorData,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Frame {
    pub kind: Kind,
    pub text: String,
    pub tensors: Vec<Tensor>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProtocolError {
    Truncated,
    BadMagic,
    BadVersion(u16),
    BadKind(u16),
    TooLarge,
    BadTensor,
    BadText,
    TrailingBytes,
}

impl std::fmt::Display for ProtocolError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Truncated => f.write_str("truncated frame"),
            Self::BadMagic => f.write_str("not a worker frame"),
            Self::BadVersion(v) => write!(f, "unsupported protocol version {v}"),
            Self::BadKind(k) => write!(f, "unknown frame kind {k}"),
            Self::TooLarge => f.write_str("length above the cap"),
            Self::BadTensor => f.write_str("bad tensor"),
            Self::BadText => f.write_str("text is not UTF-8"),
            Self::TrailingBytes => f.write_str("bytes left over in the frame"),
        }
    }
}

impl std::error::Error for ProtocolError {}

/// The text of a `Run` frame, as JSON. The tensors of the frame belong to `inputs`, in the same order.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunRequest {
    /// Absolute path of the model file.
    pub model: String,
    /// The worker opens the model only if the file has this SHA-256.
    pub sha256: String,
    pub cpu: bool,
    /// DXGI adapter index; without one, the adapter Windows ranks as high performance.
    pub adapter: Option<i32>,
    pub threads: Option<u16>,
    pub inputs: Vec<String>,
    /// 64-bit integer inputs filled with ones, which the worker makes itself: a frame carries no such tensor.
    #[serde(default)]
    pub ones: Vec<ModelInput>,
    /// Load from, or write, an optimised copy of the model beside it.
    #[serde(default)]
    pub optimized: bool,
    /// Give memory back while the model runs: slower, for the models that need gigabytes.
    #[serde(default)]
    pub lean: bool,
}

/// Why a run failed, on the first line of a `Failed` frame; the message follows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FailureKind {
    DeviceLost,
    ModelRefused,
    OutOfMemory,
    Other,
}

impl FailureKind {
    fn code(self) -> &'static str {
        match self {
            Self::DeviceLost => "device_lost",
            Self::ModelRefused => "model_refused",
            Self::OutOfMemory => "out_of_memory",
            Self::Other => "other",
        }
    }
}

/// A `Failed` frame; a message above the text cap is cut.
pub fn failed(kind: FailureKind, message: &str) -> Frame {
    let mut text = format!("{}\n{message}", kind.code());
    let mut end = text.len().min(MAX_TEXT);
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    text.truncate(end);
    Frame {
        kind: Kind::Failed,
        text,
        tensors: Vec::new(),
    }
}

/// The kind and the message of the text of a `Failed` frame; an unknown code is `Other`.
pub fn failure(text: &str) -> (FailureKind, &str) {
    let (code, message) = text.split_once('\n').unwrap_or((text, ""));
    let kind = [
        FailureKind::DeviceLost,
        FailureKind::ModelRefused,
        FailureKind::OutOfMemory,
    ]
    .into_iter()
    .find(|k| k.code() == code)
    .unwrap_or(FailureKind::Other);
    (kind, message)
}

fn element_count(shape: &[u32]) -> Option<usize> {
    shape
        .iter()
        .try_fold(1usize, |n, &d| n.checked_mul(usize::try_from(d).ok()?))
}

/// Starts the last line of the text of an `Output` frame; the lines before it are the names of the tensors.
const TIMING_MARK: &str = "#timing ";

/// What the stages of one run took in the worker, in milliseconds. A stage that did not run is zero.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct WorkerTimes {
    /// SHA-256 of the model file.
    pub hash: u64,
    /// Loading the runtime libraries.
    pub runtime: u64,
    /// Creating the session, which is the load of the model.
    pub session: u64,
    /// The model itself.
    pub run: u64,
}

impl WorkerTimes {
    #[must_use]
    pub fn millis(duration: Duration) -> u64 {
        u64::try_from(duration.as_millis()).unwrap_or(u64::MAX)
    }

    pub fn add(&mut self, other: Self) {
        self.hash = self.hash.saturating_add(other.hash);
        self.runtime = self.runtime.saturating_add(other.runtime);
        self.session = self.session.saturating_add(other.session);
        self.run = self.run.saturating_add(other.run);
    }

    #[must_use]
    pub fn line(&self) -> String {
        let Self {
            hash,
            runtime,
            session,
            run,
        } = self;
        format!("{TIMING_MARK}hash={hash} runtime={runtime} session={session} run={run}")
    }

    /// The times in the text of an `Output` frame; zero for what it does not tell.
    #[must_use]
    pub fn parse(text: &str) -> Self {
        let mut times = Self::default();
        let line = text.lines().next_back().and_then(|line| line.strip_prefix(TIMING_MARK));
        for (name, value) in line
            .unwrap_or_default()
            .split_whitespace()
            .filter_map(|word| word.split_once('='))
        {
            let Ok(value) = value.parse() else { continue };
            match name {
                "hash" => times.hash = value,
                "runtime" => times.runtime = value,
                "session" => times.session = value,
                "run" => times.run = value,
                _ => {}
            }
        }
        times
    }
}

/// The whole frame, header included.
pub fn encode(frame: &Frame) -> Result<Vec<u8>, ProtocolError> {
    if frame.text.len() > MAX_TEXT || frame.tensors.len() > MAX_TENSORS {
        return Err(ProtocolError::TooLarge);
    }
    let mut body_len = 4 + frame.text.len() + 1;
    for t in &frame.tensors {
        if t.shape.len() > MAX_RANK || element_count(&t.shape) != Some(t.data.len()) {
            return Err(ProtocolError::BadTensor);
        }
        let size = match &t.data {
            TensorData::F32(_) => 4,
            TensorData::U8(_) => 1,
        };
        body_len = t
            .data
            .len()
            .checked_mul(size)
            .and_then(|n| n.checked_add(2 + 4 * t.shape.len()))
            .and_then(|n| n.checked_add(body_len))
            .ok_or(ProtocolError::TooLarge)?;
        if body_len > MAX_BODY {
            return Err(ProtocolError::TooLarge);
        }
    }
    // Both casts are bounded by MAX_BODY and MAX_TEXT.
    let mut out = Vec::with_capacity(HEADER_LEN + body_len);
    out.extend_from_slice(&MAGIC);
    out.extend_from_slice(&VERSION.to_le_bytes());
    out.extend_from_slice(&(frame.kind as u16).to_le_bytes());
    out.extend_from_slice(&(body_len as u32).to_le_bytes());
    out.extend_from_slice(&(frame.text.len() as u32).to_le_bytes());
    out.extend_from_slice(frame.text.as_bytes());
    out.push(frame.tensors.len() as u8);
    for t in &frame.tensors {
        out.push(match t.data {
            TensorData::F32(_) => DTYPE_F32,
            TensorData::U8(_) => DTYPE_U8,
        });
        out.push(t.shape.len() as u8);
        for d in &t.shape {
            out.extend_from_slice(&d.to_le_bytes());
        }
        match &t.data {
            TensorData::F32(v) => v.iter().for_each(|x| out.extend_from_slice(&x.to_le_bytes())),
            TensorData::U8(v) => out.extend_from_slice(v),
        }
    }
    Ok(out)
}

fn take<'a>(rest: &mut &'a [u8], n: usize) -> Result<&'a [u8], ProtocolError> {
    let (head, tail) = rest.split_at_checked(n).ok_or(ProtocolError::Truncated)?;
    *rest = tail;
    Ok(head)
}

fn take_array<const N: usize>(rest: &mut &[u8]) -> Result<[u8; N], ProtocolError> {
    take(rest, N)?.try_into().map_err(|_| ProtocolError::Truncated)
}

fn parse_header(mut header: &[u8]) -> Result<(Kind, usize), ProtocolError> {
    let rest = &mut header;
    if take_array::<4>(rest)? != MAGIC {
        return Err(ProtocolError::BadMagic);
    }
    let version = u16::from_le_bytes(take_array(rest)?);
    if version != VERSION {
        return Err(ProtocolError::BadVersion(version));
    }
    let code = u16::from_le_bytes(take_array(rest)?);
    let kind = Kind::from_code(code).ok_or(ProtocolError::BadKind(code))?;
    let len = usize::try_from(u32::from_le_bytes(take_array(rest)?)).map_err(|_| ProtocolError::TooLarge)?;
    if len > MAX_BODY {
        return Err(ProtocolError::TooLarge);
    }
    Ok((kind, len))
}

fn parse_body(kind: Kind, mut body: &[u8]) -> Result<Frame, ProtocolError> {
    let rest = &mut body;
    let text_len = usize::try_from(u32::from_le_bytes(take_array(rest)?)).map_err(|_| ProtocolError::TooLarge)?;
    if text_len > MAX_TEXT {
        return Err(ProtocolError::TooLarge);
    }
    let text = std::str::from_utf8(take(rest, text_len)?)
        .map_err(|_| ProtocolError::BadText)?
        .to_owned();
    let [count] = take_array::<1>(rest)?;
    if usize::from(count) > MAX_TENSORS {
        return Err(ProtocolError::TooLarge);
    }
    let mut tensors = Vec::with_capacity(usize::from(count));
    for _ in 0..count {
        let [dtype, rank] = take_array::<2>(rest)?;
        if usize::from(rank) > MAX_RANK {
            return Err(ProtocolError::BadTensor);
        }
        let mut shape = Vec::with_capacity(usize::from(rank));
        for _ in 0..rank {
            shape.push(u32::from_le_bytes(take_array(rest)?));
        }
        let elements = element_count(&shape).ok_or(ProtocolError::TooLarge)?;
        let data = match dtype {
            DTYPE_F32 => {
                let bytes = take(rest, elements.checked_mul(4).ok_or(ProtocolError::TooLarge)?)?;
                TensorData::F32(
                    bytes
                        .chunks_exact(4)
                        .map(|c| f32::from_le_bytes([c[0], c[1], c[2], c[3]]))
                        .collect(),
                )
            }
            DTYPE_U8 => TensorData::U8(take(rest, elements)?.to_vec()),
            _ => return Err(ProtocolError::BadTensor),
        };
        tensors.push(Tensor { shape, data });
    }
    if !rest.is_empty() {
        return Err(ProtocolError::TrailingBytes);
    }
    Ok(Frame { kind, text, tensors })
}

/// The first frame of `bytes` and the number of bytes it used.
pub fn decode(bytes: &[u8]) -> Result<(Frame, usize), ProtocolError> {
    let header = bytes.get(..HEADER_LEN).ok_or(ProtocolError::Truncated)?;
    let (kind, len) = parse_header(header)?;
    let end = HEADER_LEN + len;
    let body = bytes.get(HEADER_LEN..end).ok_or(ProtocolError::Truncated)?;
    Ok((parse_body(kind, body)?, end))
}

/// Reads one frame from a stream. Memory grows with the bytes that arrive, not with the announced length.
pub fn read_frame(reader: &mut impl Read) -> std::io::Result<Frame> {
    let invalid = |e: ProtocolError| std::io::Error::new(std::io::ErrorKind::InvalidData, e);
    let mut header = [0u8; HEADER_LEN];
    reader.read_exact(&mut header)?;
    let (kind, len) = parse_header(&header).map_err(invalid)?;
    let mut body = Vec::new();
    reader.take(len as u64).read_to_end(&mut body)?;
    if body.len() != len {
        return Err(invalid(ProtocolError::Truncated));
    }
    parse_body(kind, &body).map_err(invalid)
}

#[cfg(test)]
mod tests {
    use super::WorkerTimes;

    #[test]
    fn worker_times_are_read_back_from_the_last_line() {
        let times = WorkerTimes {
            hash: 1,
            runtime: 2,
            session: 3,
            run: 4,
        };
        let text = format!("out\nother\n{}", times.line());
        assert_eq!(WorkerTimes::parse(&text), times);
        assert_eq!(WorkerTimes::parse("out"), WorkerTimes::default());
    }
}
