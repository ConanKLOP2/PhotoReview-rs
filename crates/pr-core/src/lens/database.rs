//! The compact form of the Lensfun database and its reader.
//!
//! The files are as untrusted as any file a user can replace: sizes and counts are limited, a file that cannot be read
//! is skipped with a log line, a lens or camera that lacks what it needs is skipped, and unknown elements and model
//! names are ignored. Every file starts with `<!DOCTYPE lensdatabase SYSTEM "lensfun-database.dtd">`, so a DTD is
//! allowed; nothing external is ever fetched (no entity resolver), and a file that declares an entity is refused.

use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};

use roxmltree::{Document, Node, ParsingOptions};

use crate::abstractions::Log;

/// Largest file read. The largest shipped one is 800 KB.
pub const MAX_FILE_BYTES: usize = 4 * 1024 * 1024;

/// Bytes of all files together.
const MAX_TOTAL_BYTES: usize = 32 * 1024 * 1024;
const MAX_FILES: usize = 256;
const MAX_NODES: u32 = 200_000;
/// Attributes of one tag; more would make the XML reader's duplicate check slow. The shipped files have at most 8.
const MAX_SIGNS_PER_TAG: usize = 64;
const MAX_NAMESPACES: usize = 16;
const MAX_NAME_BYTES: usize = 256;
const MAX_ENTRIES: usize = 20_000;
const MAX_ALIASES: usize = 64;
const MAX_CALIBRATIONS: usize = 4096;
/// Largest magnitude of a calibration coefficient.
const MAX_COEFFICIENT: f32 = 100.0;

/// Calibration of one focal length: `factor(r) = c0 + c1 r + c2 r^2 + c3 r^3 + c4 r^4`, in the model's own radius.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) struct Distortion {
    pub(super) focal: f32,
    pub(super) factor: [f32; 5],
}

/// Lateral colour of one focal length: `factor(r) = c0 + c1 r + c2 r^2` for red and blue.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) struct ColourEdges {
    pub(super) focal: f32,
    pub(super) red: [f32; 3],
    pub(super) blue: [f32; 3],
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) struct Falloff {
    pub(super) focal: f32,
    pub(super) aperture: f32,
    pub(super) distance: f32,
    pub(super) k: [f32; 3],
}

#[derive(Debug)]
pub(super) struct Mount {
    pub(super) name: Box<str>,
    pub(super) compat: Vec<Box<str>>,
}

/// A camera of the database.
#[derive(Debug)]
pub struct Camera {
    pub(super) maker: Box<str>,
    pub(super) model: Box<str>,
    pub(super) mount: Box<str>,
    pub(super) crop: f32,
    pub(super) variant: bool,
}

impl Camera {
    pub fn maker(&self) -> &str {
        &self.maker
    }

    pub fn model(&self) -> &str {
        &self.model
    }

    pub fn mount(&self) -> &str {
        &self.mount
    }

    pub fn crop_factor(&self) -> f64 {
        f64::from(self.crop)
    }
}

/// A lens of the database, calibrated at one crop factor.
#[derive(Debug)]
pub struct Lens {
    pub(super) maker: Box<str>,
    pub(super) model: Box<str>,
    /// The `lang="en"` model name.
    pub(super) english: Option<Box<str>>,
    pub(super) mounts: Box<[Box<str>]>,
    pub(super) crop: f32,
    /// Longer side over shorter side of the calibration pictures.
    pub(super) aspect: f32,
    /// The stored type when it is not rectilinear.
    pub(super) kind: Option<Box<str>>,
    /// Each sorted by focal length (then aperture and distance).
    pub(super) distortion: Box<[Distortion]>,
    pub(super) colour: Box<[ColourEdges]>,
    pub(super) falloff: Box<[Falloff]>,
}

impl Lens {
    pub fn maker(&self) -> &str {
        &self.maker
    }

    pub fn model(&self) -> &str {
        &self.model
    }

    /// The English name, else the stored one. The English name of a compact's lens is only "fixed lens".
    pub fn shown_name(&self) -> &str {
        self.english
            .as_deref()
            .filter(|english| !english.starts_with("fixed lens"))
            .unwrap_or(&self.model)
    }

    pub fn crop_factor(&self) -> f64 {
        f64::from(self.crop)
    }

    pub fn is_rectilinear(&self) -> bool {
        self.kind.is_none()
    }

    pub fn has_calibration(&self) -> bool {
        !self.distortion.is_empty() || !self.colour.is_empty() || !self.falloff.is_empty()
    }

    /// Every focal length that has a calibration, ascending.
    pub fn calibrated_focals(&self) -> Vec<f64> {
        let mut focals: Vec<f64> = (self.distortion.iter().map(|entry| entry.focal))
            .chain(self.colour.iter().map(|entry| entry.focal))
            .chain(self.falloff.iter().map(|entry| entry.focal))
            .map(f64::from)
            .collect();
        focals.sort_by(f64::total_cmp);
        focals.dedup();
        focals
    }
}

/// Why a document was refused as a whole.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DocumentError {
    TooLarge,
    TooComplex,
    Entities,
    Malformed,
    NotADatabase,
}

/// Mounts, cameras and lenses of any number of documents.
#[derive(Debug, Default)]
pub struct LensDatabase {
    pub(super) mounts: Vec<Mount>,
    pub(super) cameras: Vec<Camera>,
    pub(super) lenses: Vec<Lens>,
}

impl LensDatabase {
    pub fn cameras(&self) -> &[Camera] {
        &self.cameras
    }

    pub fn lenses(&self) -> &[Lens] {
        &self.lenses
    }

    pub fn mount_count(&self) -> usize {
        self.mounts.len()
    }

    /// Adds what one document holds.
    pub fn add_document(&mut self, text: &str) -> Result<(), DocumentError> {
        if text.len() > MAX_FILE_BYTES {
            return Err(DocumentError::TooLarge);
        }
        if text.contains("<!ENTITY") {
            return Err(DocumentError::Entities);
        }
        let crowded = |tag: &str| tag.bytes().filter(|&byte| byte == b'=').count() > MAX_SIGNS_PER_TAG;
        if text.split('<').any(crowded) || text.matches("xmlns").count() > MAX_NAMESPACES {
            return Err(DocumentError::TooComplex);
        }
        let options = ParsingOptions {
            allow_dtd: true,
            nodes_limit: MAX_NODES,
            entity_resolver: None,
        };
        let text = text.strip_prefix('\u{feff}').unwrap_or(text);
        let document = Document::parse_with_options(text, options).map_err(|error| match error {
            roxmltree::Error::NodesLimitReached | roxmltree::Error::AttributesLimitReached => DocumentError::TooComplex,
            _ => DocumentError::Malformed,
        })?;
        let root = document.root_element();
        if !root.has_tag_name("lensdatabase") {
            return Err(DocumentError::NotADatabase);
        }
        for node in root.children().filter(Node::is_element) {
            match node.tag_name().name() {
                "mount" => self.add_mount(node),
                "camera" if self.cameras.len() < MAX_ENTRIES => self.cameras.extend(camera(node)),
                "lens" if self.lenses.len() < MAX_ENTRIES => self.lenses.extend(lens(node)),
                _ => {}
            }
        }
        Ok(())
    }

    /// Reads every `*.xml` of `folder`, in name order. `None` when no file of it could be read.
    pub fn load_folder(folder: &Path, log: &dyn Log) -> Option<Self> {
        let entries = match fs::read_dir(folder) {
            Ok(entries) => entries,
            Err(error) => {
                log.info(&format!("lens data is not installed ({}): {error}", folder.display()));
                return None;
            }
        };
        let mut files: Vec<PathBuf> = entries
            .filter_map(Result::ok)
            .map(|entry| entry.path())
            .filter(|path| {
                path.extension()
                    .is_some_and(|extension| extension.eq_ignore_ascii_case("xml"))
            })
            .collect();
        files.sort();
        files.truncate(MAX_FILES);
        let mut database = Self::default();
        let mut total = 0_usize;
        let mut read = 0_usize;
        for path in files {
            let text = match read_limited(&path) {
                Ok(text) => text,
                Err(reason) => {
                    log.warn(&format!("lens data skipped ({}): {reason}", path.display()));
                    continue;
                }
            };
            total = total.saturating_add(text.len());
            if total > MAX_TOTAL_BYTES {
                log.warn("lens data: the size limit of all files is reached, the rest is skipped");
                break;
            }
            match database.add_document(&text) {
                Ok(()) => read += 1,
                Err(error) => log.warn(&format!("lens data skipped ({}): {error:?}", path.display())),
            }
        }
        database.mounts.shrink_to_fit();
        database.cameras.shrink_to_fit();
        database.lenses.shrink_to_fit();
        (read > 0).then_some(database)
    }

    /// Bytes this value holds on the heap and itself, without the allocator's own overhead.
    pub fn memory_bytes(&self) -> usize {
        let names = |list: &[Box<str>]| size_of_val(list) + list.iter().map(|name| name.len()).sum::<usize>();
        let mounts: usize = (self.mounts.iter())
            .map(|mount| mount.name.len() + names(&mount.compat))
            .sum();
        let cameras: usize = (self.cameras.iter())
            .map(|camera| camera.maker.len() + camera.model.len() + camera.mount.len())
            .sum();
        let lenses: usize = (self.lenses.iter())
            .map(|lens| {
                lens.maker.len()
                    + lens.model.len()
                    + lens.english.as_ref().map_or(0, |name| name.len())
                    + names(&lens.mounts)
                    + lens.kind.as_ref().map_or(0, |kind| kind.len())
                    + size_of_val(&*lens.distortion)
                    + size_of_val(&*lens.colour)
                    + size_of_val(&*lens.falloff)
            })
            .sum();
        size_of::<Self>()
            + self.mounts.capacity() * size_of::<Mount>()
            + self.cameras.capacity() * size_of::<Camera>()
            + self.lenses.capacity() * size_of::<Lens>()
            + mounts
            + cameras
            + lenses
    }

    /// Mounts of the same name, of one or several documents, are one.
    fn add_mount(&mut self, node: Node<'_, '_>) {
        let Some(name) = primary_text(node, "name") else {
            return;
        };
        let index = match self.mounts.iter().position(|mount| same(&mount.name, name)) {
            Some(index) => index,
            None if self.mounts.len() < MAX_ENTRIES => {
                self.mounts.push(Mount {
                    name: name.into(),
                    compat: Vec::new(),
                });
                self.mounts.len() - 1
            }
            None => return,
        };
        let mount = &mut self.mounts[index];
        for other in children(node, "compat").filter_map(trimmed) {
            if mount.compat.len() < MAX_ALIASES && !mount.compat.iter().any(|known| same(known, other)) {
                mount.compat.push(other.into());
            }
        }
    }
}

/// Mount names compare without case.
pub(super) fn same(left: &str, right: &str) -> bool {
    left.eq_ignore_ascii_case(right)
}

fn read_limited(path: &Path) -> Result<String, String> {
    let file = fs::File::open(path).map_err(|error| error.to_string())?;
    let metadata = file.metadata().map_err(|error| error.to_string())?;
    if !metadata.is_file() {
        return Err("not a file".to_owned());
    }
    let mut text = String::new();
    // One byte more than the limit, so that `add_document` sees a longer file as too large.
    let limit = u64::try_from(MAX_FILE_BYTES).unwrap_or(u64::MAX).saturating_add(1);
    file.take(limit)
        .read_to_string(&mut text)
        .map_err(|error| error.to_string())?;
    Ok(text)
}

fn children<'a, 'input: 'a>(node: Node<'a, 'input>, name: &'static str) -> impl Iterator<Item = Node<'a, 'input>> {
    node.children()
        .filter(move |child| child.is_element() && child.has_tag_name(name))
}

/// The text of an element; `None` when it is empty or too long.
fn trimmed<'a>(node: Node<'a, '_>) -> Option<&'a str> {
    let text = node.text()?.trim();
    (!text.is_empty() && text.len() <= MAX_NAME_BYTES).then_some(text)
}

/// The text of the child `name` without a `lang` attribute, else of the first one.
fn primary_text<'a>(node: Node<'a, '_>, name: &'static str) -> Option<&'a str> {
    children(node, name)
        .find(|child| child.attribute("lang").is_none())
        .or_else(|| children(node, name).next())
        .and_then(trimmed)
}

fn number(text: &str) -> Option<f32> {
    text.trim().parse::<f32>().ok().filter(|value| value.is_finite())
}

/// A positive number of a sensible size, for focal lengths, apertures and distances.
fn positive(text: &str) -> Option<f32> {
    number(text).filter(|value| *value > 0.0 && *value <= 1.0e6)
}

fn crop_factor(node: Node<'_, '_>) -> Option<f32> {
    let crop = number(children(node, "cropfactor").next().and_then(trimmed)?)?;
    (0.1..=100.0).contains(&crop).then_some(crop)
}

fn camera(node: Node<'_, '_>) -> Option<Camera> {
    Some(Camera {
        maker: primary_text(node, "maker")?.into(),
        model: primary_text(node, "model")?.into(),
        mount: primary_text(node, "mount")?.into(),
        crop: crop_factor(node)?,
        variant: children(node, "variant").next().is_some(),
    })
}

/// `"4:3"` or `"1.333"`, longer over shorter side; 3:2 when absent or unreadable.
fn aspect_ratio(text: Option<&str>) -> f32 {
    let ratio = text.and_then(|text| match text.split_once(':') {
        Some((long, short)) => Some(positive(long)? / positive(short)?),
        None => positive(text),
    });
    match ratio {
        Some(ratio) if ratio >= 1.0 => ratio.min(4.0),
        Some(ratio) => (1.0 / ratio).min(4.0),
        None => 1.5,
    }
}

fn lens(node: Node<'_, '_>) -> Option<Lens> {
    let maker = primary_text(node, "maker")?;
    let model = primary_text(node, "model")?;
    let english = children(node, "model")
        .find(|child| child.attribute("lang") == Some("en"))
        .and_then(trimmed)
        .filter(|english| *english != model);
    let mounts: Vec<Box<str>> = children(node, "mount")
        .filter_map(trimmed)
        .take(MAX_ALIASES)
        .map(Into::into)
        .collect();
    if mounts.is_empty() {
        return None;
    }
    let kind = children(node, "type")
        .next()
        .and_then(trimmed)
        .filter(|kind| !same(kind, "rectilinear"));
    let mut distortion = Vec::new();
    let mut colour = Vec::new();
    let mut falloff = Vec::new();
    for calibration in children(node, "calibration") {
        for entry in calibration.children().filter(Node::is_element) {
            match entry.tag_name().name() {
                "distortion" if distortion.len() < MAX_CALIBRATIONS => distortion.extend(distortion_of(entry)),
                "tca" if colour.len() < MAX_CALIBRATIONS => colour.extend(colour_of(entry)),
                "vignetting" if falloff.len() < MAX_CALIBRATIONS => falloff.extend(falloff_of(entry)),
                _ => {}
            }
        }
    }
    distortion.sort_by(|a: &Distortion, b| a.focal.total_cmp(&b.focal));
    colour.sort_by(|a: &ColourEdges, b| a.focal.total_cmp(&b.focal));
    falloff.sort_by(|a: &Falloff, b| {
        (a.focal.total_cmp(&b.focal))
            .then_with(|| a.aperture.total_cmp(&b.aperture))
            .then_with(|| a.distance.total_cmp(&b.distance))
    });
    Some(Lens {
        maker: maker.into(),
        model: model.into(),
        english: english.map(Into::into),
        mounts: mounts.into_boxed_slice(),
        crop: crop_factor(node)?,
        aspect: aspect_ratio(children(node, "aspect-ratio").next().and_then(trimmed)),
        kind: kind.map(Into::into),
        distortion: distortion.into_boxed_slice(),
        colour: colour.into_boxed_slice(),
        falloff: falloff.into_boxed_slice(),
    })
}

/// The coefficient `name`, `default` when the attribute is absent; `None` when it is not a number of a sensible size.
fn coefficient(node: Node<'_, '_>, name: &'static str, default: f32) -> Option<f32> {
    match node.attribute(name) {
        None => Some(default),
        Some(text) => number(text).filter(|value| value.abs() <= MAX_COEFFICIENT),
    }
}

/// `poly3`: `Rd = Ru (1 - k1 + k1 Ru^2)`; `poly5`: `Rd = Ru (1 + k1 Ru^2 + k2 Ru^4)`;
/// `ptlens`: `Rd = Ru (a Ru^3 + b Ru^2 + c Ru + 1 - a - b - c)`.
fn distortion_of(node: Node<'_, '_>) -> Option<Distortion> {
    let focal = positive(node.attribute("focal")?)?;
    let read = |name: &'static str| coefficient(node, name, 0.0);
    let factor = match node.attribute("model")? {
        "poly3" => {
            let k1 = read("k1")?;
            [1.0 - k1, 0.0, k1, 0.0, 0.0]
        }
        "poly5" => [1.0, 0.0, read("k1")?, 0.0, read("k2")?],
        "ptlens" => {
            let (a, b, c) = (read("a")?, read("b")?, read("c")?);
            [1.0 - a - b - c, c, b, a, 0.0]
        }
        _ => return None,
    };
    Some(Distortion { focal, factor })
}

/// `linear`: `Rd = k Ru`; `poly3`: `Rd = Ru (b Ru^2 + c Ru + v)`; red and blue against green.
fn colour_of(node: Node<'_, '_>) -> Option<ColourEdges> {
    let focal = positive(node.attribute("focal")?)?;
    let (red, blue) = match node.attribute("model")? {
        "linear" => (
            [coefficient(node, "kr", 1.0)?, 0.0, 0.0],
            [coefficient(node, "kb", 1.0)?, 0.0, 0.0],
        ),
        "poly3" => (
            [
                coefficient(node, "vr", 1.0)?,
                coefficient(node, "cr", 0.0)?,
                coefficient(node, "br", 0.0)?,
            ],
            [
                coefficient(node, "vb", 1.0)?,
                coefficient(node, "cb", 0.0)?,
                coefficient(node, "bb", 0.0)?,
            ],
        ),
        _ => return None,
    };
    Some(ColourEdges { focal, red, blue })
}

/// `pa`: `Cd = Cs (1 + k1 r^2 + k2 r^4 + k3 r^6)`.
fn falloff_of(node: Node<'_, '_>) -> Option<Falloff> {
    if node.attribute("model")? != "pa" {
        return None;
    }
    let k = |name: &'static str| node.attribute(name).and_then(|_| coefficient(node, name, 0.0));
    Some(Falloff {
        focal: positive(node.attribute("focal")?)?,
        aperture: positive(node.attribute("aperture")?)?,
        distance: positive(node.attribute("distance")?)?,
        k: [k("k1")?, k("k2")?, k("k3")?],
    })
}
