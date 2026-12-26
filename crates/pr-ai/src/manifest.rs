//! Description of one model file, and the check that a file on disk is that model.

use std::fs::File;
use std::io::{self, Read};
use std::path::Path;

use pr_core::session::store::Sha256;
use serde::{Deserialize, Serialize};

const MAX_DIMENSION: u32 = 65_536;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelInput {
    pub name: String,
    pub shape: Vec<u32>,
}

/// Input value = (pixel * `scale` - `mean`) / `std`, per channel.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Normalisation {
    pub scale: f32,
    pub mean: [f32; 3],
    pub std: [f32; 3],
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ModelManifest {
    pub id: String,
    pub feature: String,
    pub version: String,
    /// A bare file name inside the model folder.
    pub file: String,
    pub bytes: u64,
    /// 64 hexadecimal digits.
    pub sha256: String,
    pub inputs: Vec<ModelInput>,
    pub normalisation: Normalisation,
    pub licence: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Catalog {
    pub models: Vec<ModelManifest>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ManifestError {
    Json(String),
    /// The model id and the name of the refused field.
    Field(String, &'static str),
}

impl std::fmt::Display for ManifestError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Json(e) => write!(f, "manifest is not readable: {e}"),
            Self::Field(id, field) => write!(f, "manifest of '{id}': bad {field}"),
        }
    }
}

impl std::error::Error for ManifestError {}

impl ModelManifest {
    pub fn validate(&self) -> Result<(), ManifestError> {
        let bad = |field| Err(ManifestError::Field(self.id.clone(), field));
        for (value, field) in [
            (&self.id, "id"),
            (&self.feature, "feature"),
            (&self.version, "version"),
            (&self.licence, "licence"),
        ] {
            if value.trim().is_empty() {
                return bad(field);
            }
        }
        if matches!(self.file.as_str(), "" | "." | "..") || self.file.contains(['/', '\\', ':']) {
            return bad("file");
        }
        if self.bytes == 0 {
            return bad("bytes");
        }
        if self.sha256.len() != 64 || !self.sha256.bytes().all(|b| b.is_ascii_hexdigit()) {
            return bad("sha256");
        }
        let input_ok = |i: &ModelInput| {
            !i.name.is_empty() && !i.shape.is_empty() && i.shape.iter().all(|&d| d > 0 && d <= MAX_DIMENSION)
        };
        if self.inputs.is_empty() || !self.inputs.iter().all(input_ok) {
            return bad("inputs");
        }
        let n = &self.normalisation;
        let finite = n.scale.is_finite() && n.mean.iter().chain(&n.std).all(|v| v.is_finite());
        if !finite || n.std.contains(&0.0) {
            return bad("normalisation");
        }
        Ok(())
    }

    /// Whether a file of `bytes` bytes with this digest is the described model.
    pub fn matches(&self, bytes: u64, digest: &[u8; 32]) -> bool {
        self.bytes == bytes && self.sha256.eq_ignore_ascii_case(&hex(digest))
    }
}

/// Parses and validates a catalog; unknown members are ignored, ids must be unique.
pub fn parse(json: &str) -> Result<Catalog, ManifestError> {
    let catalog: Catalog = serde_json::from_str(json).map_err(|e| ManifestError::Json(e.to_string()))?;
    for (index, model) in catalog.models.iter().enumerate() {
        model.validate()?;
        if catalog.models.iter().take(index).any(|m| m.id == model.id) {
            return Err(ManifestError::Field(model.id.clone(), "id"));
        }
    }
    Ok(catalog)
}

pub fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// Length and SHA-256 of a file, read once in blocks.
pub fn file_digest(path: &Path) -> io::Result<(u64, [u8; 32])> {
    let mut file = File::open(path)?;
    let mut hasher = Sha256::new();
    let mut block = vec![0u8; 1 << 20];
    let mut total = 0u64;
    loop {
        let read = file.read(&mut block)?;
        if read == 0 {
            return Ok((total, hasher.finalize()));
        }
        hasher.update(&block[..read]);
        total = total.saturating_add(read as u64);
    }
}
