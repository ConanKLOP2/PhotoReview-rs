//! Rust-only (no C# counterpart): people in photos.
//!
//! This is biometric data. It stays on this PC, is off until the user consents and can be wiped. Names, embeddings and
//! the paths tied to them never go to a log, the MCP server or the photo analysis.

pub mod cluster;
pub mod store;

use std::fmt;

use serde::de::Error as _;
use serde::{Deserialize, Deserializer, Serialize, Serializer};

use crate::text::base64;

/// Values of one face embedding.
pub const EMBEDDING_LEN: usize = 128;

/// A face embedding as it is stored and compared: the direction of the model's vector in one byte a value. Cosine
/// ignores the length, so the largest value is scaled to 127 and no scale is kept. Stored as base64.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Embedding([i8; EMBEDDING_LEN]);

impl fmt::Debug for Embedding {
    /// The values are not for logs.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Embedding(..)")
    }
}

impl Embedding {
    /// `None` unless there are [`EMBEDDING_LEN`] finite values that are not all zero.
    pub fn from_values(values: &[f32]) -> Option<Self> {
        if values.len() != EMBEDDING_LEN || !values.iter().all(|value| value.is_finite()) {
            return None;
        }
        let largest = values.iter().fold(0.0f32, |largest, value| largest.max(value.abs()));
        if largest <= 0.0 {
            return None;
        }
        let mut bytes = [0i8; EMBEDDING_LEN];
        for (byte, value) in bytes.iter_mut().zip(values) {
            // Within -127..=127 by the division.
            *byte = (value / largest * 127.0).round() as i8;
        }
        Some(Self(bytes))
    }

    /// Cosine similarity, -1..=1; 0 for an embedding of zeros, which only a damaged file can hold.
    pub fn cosine(&self, other: &Self) -> f32 {
        let (mut dot, mut mine, mut theirs) = (0i32, 0i32, 0i32);
        for (&a, &b) in self.0.iter().zip(&other.0) {
            let (a, b) = (i32::from(a), i32::from(b));
            // At most 128 * 128 * 128.
            dot += a * b;
            mine += a * a;
            theirs += b * b;
        }
        if mine == 0 || theirs == 0 {
            return 0.0;
        }
        (f64::from(dot) / (f64::from(mine) * f64::from(theirs)).sqrt()) as f32
    }

    fn encode(&self) -> String {
        base64::encode(&self.0.map(|value| value.to_le_bytes()[0]))
    }

    fn decode(text: &str) -> Option<Self> {
        let mut bytes = [0i8; EMBEDDING_LEN];
        let mut filled = 0;
        let (mut bits, mut count) = (0u32, 0u32);
        for symbol in text.bytes().take_while(|&symbol| symbol != b'=') {
            let sextet = match symbol {
                b'A'..=b'Z' => symbol - b'A',
                b'a'..=b'z' => symbol - b'a' + 26,
                b'0'..=b'9' => symbol - b'0' + 52,
                b'+' => 62,
                b'/' => 63,
                _ => return None,
            };
            bits = ((bits << 6) | u32::from(sextet)) & 0x3FFF;
            count += 6;
            if count >= 8 {
                count -= 8;
                *bytes.get_mut(filled)? = i8::from_le_bytes([(bits >> count) as u8]);
                filled += 1;
            }
        }
        (filled == EMBEDDING_LEN).then_some(Self(bytes))
    }
}

impl Serialize for Embedding {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.encode())
    }
}

impl<'de> Deserialize<'de> for Embedding {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let text = String::deserialize(deserializer)?;
        Self::decode(&text).ok_or_else(|| D::Error::custom("not an embedding"))
    }
}

/// Intersection over union of two boxes given as x, y, width, height; 0 for an empty or non-finite one.
pub fn overlap(a: [f32; 4], b: [f32; 4]) -> f32 {
    let [ax, ay, aw, ah] = a;
    let [bx, by, bw, bh] = b;
    let width = ((ax + aw).min(bx + bw) - ax.max(bx)).max(0.0);
    let height = ((ay + ah).min(by + bh) - ay.max(by)).max(0.0);
    let common = width * height;
    let union = aw * ah + bw * bh - common;
    if common > 0.0 && union > 0.0 && union.is_finite() {
        common / union
    } else {
        0.0
    }
}
