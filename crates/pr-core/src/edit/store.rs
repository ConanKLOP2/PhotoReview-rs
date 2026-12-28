//! Rust-only, no C# counterpart (`docs/LIGHTROOM-PLAN.md`, E1; ADR-D-2026-12-22): which recipe belongs to which
//! photo, kept in `edits.json` (see [`json_store`](crate::library::json_store) for the sharing and damage rules).
//!
//! A photo is known by its path and by a fingerprint of its image data, so a recipe is found again after a rename or
//! on a copy, and a rating written into a JPEG does not lose it. An entry is never moved to another path: a photo found
//! elsewhere gets its own copy ([`EditStore::adopt`]).
//!
//! `gone` marks an entry whose picture was not at its path when last seen; a live entry wins over it. At its own
//! path again, a `gone` entry counts unless a live entry of the same picture has lost its file (it was moved back).
//!
//! ```json
//! {"version": 1, "edits": [{"path": "D:\\p\\1.jpg", "hash": "<64 hex>", "length": 123,
//!   "exposure": 50, "temperature": 0, "tint": 0, "contrast": 0,
//!   "crop": {"ratio_width": 3, "ratio_height": 2, "size": 900, "offset_x": 0, "offset_y": -200}, "gone": true}]}
//! ```
//!
//! The crop is a [`CropRecipe`]. The first form of it (plan PR E1, written by no release) was a `left`, `top`, `width`,
//! `height` rectangle in 100 000 units per side. One as wide as it is high keeps the image's ratio and is read as that;
//! another cannot be converted without the image's size: it crops nothing and stays in the file.
//!
//! The later values are one object `develop` in the entry (ADR-D-2026-12-24). An older build rewrites the same file, and
//! its reset or adopt can drop an entry with that object, so a copy of every non-empty one is kept beside the entries:
//!
//! ```json
//! "develop_backup": [{"path": "D:\\p\\1.jpg", "hash": "<64 hex>", "length": 123, "develop": {"highlights": -40},
//!   "stamp": {"exposure": 50, "temperature": 0, "tint": 0, "contrast": 0}}]
//! ```
//!
//! The local adjustments are in their own file ([`local_store`](super::local_store)); `develop` holds its key as
//! `locals`. A recipe read here never has them: the key is beside it ([`EditEntry::locals`]), and a write leaves the key
//! alone unless it is told otherwise ([`LocalsChange`]).
//!
//! `gone` is stored as the entry has it; `stamp` records the older values at the time of writing. Reading the file puts
//! a lost object back from its copy; the next change of the entries writes it and rebuilds the copies.

use std::collections::{HashMap, HashSet};
use std::fmt::{self, Write as _};
use std::io::{self, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use serde_json::{Map, Value};

use super::develop_json;
use super::local_store::LocalsKey;
use super::recipe::{CROP_SIZE_FULL, CropRecipe, DevelopSet, EditRecipe};
use super::versions;
use crate::abstractions::{FileSystem, ReadSeek};
use crate::library::json_store::{JsonStore, MAX_BYTES, StoreError};
use crate::session::sha256_stream::{PortableSha256Provider, Sha256Provider};
use crate::text::ignore_case_key;

/// How much of the image data the fingerprint hashes. BMP and TIFF are hashed whole: uncompressed, pictures of one
/// size have one length and can start alike.
pub const HASHED_BYTES: u64 = 64 * 1024;
/// A JPEG with more segments than this before its image data is not walked further.
const MAX_SEGMENTS: usize = 4096;
/// Nor is one with more fill bytes than this, over all segments: each is a read of one byte.
const MAX_FILL_BYTES: u32 = 64 * 1024;

const VERSION: u64 = 1;
const EDITS: &str = "edits";
const PATH: &str = "path";
const HASH: &str = "hash";
const LENGTH: &str = "length";
const EXPOSURE: &str = "exposure";
const TEMPERATURE: &str = "temperature";
const TINT: &str = "tint";
const CONTRAST: &str = "contrast";
const CROP: &str = "crop";
const RATIO_WIDTH: &str = "ratio_width";
const RATIO_HEIGHT: &str = "ratio_height";
const SIZE: &str = "size";
const OFFSET_X: &str = "offset_x";
const OFFSET_Y: &str = "offset_y";
const CROP_KEYS: [&str; 5] = [RATIO_WIDTH, RATIO_HEIGHT, SIZE, OFFSET_X, OFFSET_Y];
/// Units per side of the E1 rectangle.
const E1_UNITS: u64 = 100_000;
const LEFT: &str = "left";
const TOP: &str = "top";
const WIDTH: &str = "width";
const HEIGHT: &str = "height";
const GONE: &str = "gone";
const DEVELOP: &str = "develop";
const BACKUP: &str = "develop_backup";
const STAMP: &str = "stamp";

/// What identifies the picture in a file.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Fingerprint {
    /// SHA-256 of the first [`HASHED_BYTES`] of the image data (all of it for BMP and TIFF).
    pub hash: [u8; 32],
    /// Bytes from the start of the image data to the end of the file; tells apart burst frames that start alike.
    pub length: u64,
}

impl Fingerprint {
    /// The grain seed of this picture, which a copy or a renamed file keeps: from the first four bytes of the hash,
    /// never below 1.
    pub fn grain_seed(&self) -> i32 {
        let [first, second, third, fourth, ..] = self.hash;
        (i32::from_le_bytes([first, second, third, fourth]) & i32::MAX).max(1)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PhotoIdentity {
    pub fingerprint: Fingerprint,
    /// The image data was found by walking the JPEG segments, so metadata before it does not count.
    pub jpeg: bool,
}

struct ImageSpan {
    start: u64,
    length: u64,
    jpeg: bool,
    /// The whole image data is hashed (BMP, TIFF).
    whole: bool,
}

/// `None` at the end of the file.
fn read_byte<R: Read + ?Sized>(reader: &mut R) -> io::Result<Option<u8>> {
    let mut byte = [0];
    match reader.read_exact(&mut byte) {
        Ok(()) => Ok(Some(byte[0])),
        Err(error) if error.kind() == io::ErrorKind::UnexpectedEof => Ok(None),
        Err(error) => Err(error),
    }
}

/// The offset of the first DQT or SOF marker of a JPEG (the file starts with SOI and the reader is behind it).
/// `None` for anything else than a well-formed run of segments.
fn jpeg_image_start<R: Read + Seek + ?Sized>(reader: &mut R) -> io::Result<Option<u64>> {
    let mut position: u64 = 2;
    let mut fill: u32 = 0;
    for _ in 0..MAX_SEGMENTS {
        if read_byte(reader)? != Some(0xFF) {
            return Ok(None);
        }
        position = position.saturating_add(1);
        let marker = loop {
            let Some(byte) = read_byte(reader)? else {
                return Ok(None);
            };
            position = position.saturating_add(1);
            if byte != 0xFF {
                break byte;
            }
            fill = fill.saturating_add(1);
            if fill > MAX_FILL_BYTES {
                return Ok(None);
            }
        };
        match marker {
            0xDB | 0xC0..=0xC3 | 0xC5..=0xC7 | 0xC9..=0xCB | 0xCD..=0xCF => {
                return Ok(Some(position.saturating_sub(2)));
            }
            // Markers without a length.
            0x01 | 0xD0..=0xD7 => {}
            0x00 | 0xD9 | 0xDA => return Ok(None),
            _ => {
                let (Some(high), Some(low)) = (read_byte(reader)?, read_byte(reader)?) else {
                    return Ok(None);
                };
                let Some(body) = u16::from_be_bytes([high, low]).checked_sub(2) else {
                    return Ok(None);
                };
                reader.seek(SeekFrom::Current(i64::from(body)))?;
                position = position.saturating_add(2).saturating_add(u64::from(body));
            }
        }
    }
    Ok(None)
}

/// Where the image data is. The content decides, not the extension; only a bounded run of headers is read.
fn image_span<R: Read + Seek + ?Sized>(reader: &mut R) -> io::Result<ImageSpan> {
    let end = reader.seek(SeekFrom::End(0))?;
    reader.seek(SeekFrom::Start(0))?;
    let magic = [read_byte(reader)?, read_byte(reader)?];
    let mut start = None;
    if magic == [Some(0xFF), Some(0xD8)] {
        start = jpeg_image_start(reader)?;
    }
    Ok(ImageSpan {
        start: start.unwrap_or(0),
        length: end.saturating_sub(start.unwrap_or(0)),
        jpeg: start.is_some(),
        whole: matches!(
            magic,
            [Some(b'B'), Some(b'M')] | [Some(b'I'), Some(b'I')] | [Some(b'M'), Some(b'M')]
        ),
    })
}

fn identity_of<R: Read + Seek + ?Sized>(
    reader: &mut R,
    span: &ImageSpan,
    provider: &dyn Sha256Provider,
) -> io::Result<PhotoIdentity> {
    reader.seek(SeekFrom::Start(span.start))?;
    let mut rest = (&mut *reader).take(if span.whole { u64::MAX } else { HASHED_BYTES });
    let mut chunk = vec![0; 64 * 1024];
    let mut hasher = provider.start()?;
    loop {
        match rest.read(&mut chunk) {
            Ok(0) => break,
            Ok(count) => hasher.update(chunk.get(..count).unwrap_or_default())?,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(error) => return Err(error),
        }
    }
    Ok(PhotoIdentity {
        fingerprint: Fingerprint {
            hash: hasher.finish()?,
            length: span.length,
        },
        jpeg: span.jpeg,
    })
}

/// The identity of the photo `reader` holds. Takes any seekable source, so bytes already in RAM serve as well as a
/// file.
pub fn identify<R: Read + Seek + ?Sized>(reader: &mut R) -> io::Result<PhotoIdentity> {
    identify_with(reader, &PortableSha256Provider)
}

/// [`identify`] hashing with `provider`. Its error is returned: there is no identity then.
pub fn identify_with<R: Read + Seek + ?Sized>(
    reader: &mut R,
    provider: &dyn Sha256Provider,
) -> io::Result<PhotoIdentity> {
    let span = image_span(reader)?;
    identity_of(reader, &span, provider)
}

/// One entry of the file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EditEntry {
    pub path: String,
    pub fingerprint: Fingerprint,
    /// Without the local adjustments, whose key is `locals`.
    pub recipe: EditRecipe,
    pub locals: Option<LocalsKey>,
    pub gone: bool,
    /// `false`: its `develop` object is damaged or from a newer version. `recipe` then lacks those values, and the entry
    /// is neither used nor changed.
    pub readable: bool,
}

impl EditEntry {
    /// The entry shows its picture other than it is.
    pub fn changes_picture(&self) -> bool {
        !self.recipe.is_neutral() || self.locals.is_some()
    }
}

/// What a write does with the key of the local adjustments of an entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum LocalsChange {
    /// Leaves that of a live entry: the writer never loaded them. An entry marked `gone` that is written again loses
    /// it: a lookup that answers with such an entry gives its key, so a writer without one was shown another edit.
    #[default]
    Keep,
    /// The file of this key is stored already.
    Set(LocalsKey),
    Clear,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Match {
    None,
    /// Same path, same picture.
    Exact(EditRecipe),
    /// Same path, not a JPEG, other content: the recipe is kept and the change is to be reported.
    Changed(EditRecipe),
    /// The picture of an entry of another path; the caller persists it with [`EditStore::adopt`].
    Cloned {
        recipe: EditRecipe,
        from: String,
    },
    /// Entries of other paths with this picture disagree: treated as no edit.
    Ambiguous,
    /// An entry that would answer is not [`EditEntry::readable`]: the edit of this photo is unknown.
    Unreadable,
}

/// What [`EditBook::match_photo`] found. A recipe in it may be neutral, which means no edit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Lookup {
    /// `None` when the file did not have to be hashed.
    pub identity: Option<PhotoIdentity>,
    /// The local adjustments that go with the recipe in `found`.
    pub locals: Option<LocalsKey>,
    pub found: Match,
}

/// What [`EditBook::match_seen`] has read of one file. It stays true while the file does not change, whatever the book
/// holds.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Seen {
    image_length: Option<u64>,
    identity: Option<PhotoIdentity>,
}

/// The entries of the file in memory; answers without any disk access of its own (the caller's `exists` probe aside).
#[derive(Debug, Clone, Default)]
pub struct EditBook {
    entries: Vec<EditEntry>,
    by_path: HashMap<String, Vec<usize>>,
    by_print: HashMap<Fingerprint, Vec<usize>>,
    lengths: HashSet<u64>,
    /// The paths that have a stored version ([`versions`](super::versions)).
    versioned: HashSet<String>,
}

impl EditBook {
    fn new(entries: Vec<EditEntry>) -> Self {
        let mut by_path: HashMap<String, Vec<usize>> = HashMap::new();
        let mut by_print: HashMap<Fingerprint, Vec<usize>> = HashMap::new();
        let mut lengths = HashSet::new();
        for (index, entry) in entries.iter().enumerate() {
            by_path.entry(ignore_case_key(&entry.path)).or_default().push(index);
            by_print.entry(entry.fingerprint).or_default().push(index);
            lengths.insert(entry.fingerprint.length);
        }
        Self {
            entries,
            by_path,
            by_print,
            lengths,
            versioned: HashSet::new(),
        }
    }

    /// No edit and no version is stored.
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty() && self.versioned.is_empty()
    }

    /// A version that is not removed is stored under `path` (of whatever picture: the file is not read).
    pub fn has_versions(&self, path: &str) -> bool {
        self.versioned.contains(&ignore_case_key(path))
    }

    /// The entries of one path, oldest first.
    fn at_path(&self, path: &str) -> impl DoubleEndedIterator<Item = &EditEntry> {
        self.by_path
            .get(&ignore_case_key(path))
            .into_iter()
            .flatten()
            .filter_map(|&index| self.entries.get(index))
    }

    /// The entries of one picture, oldest first.
    fn of_print(&self, fingerprint: Fingerprint) -> impl Iterator<Item = &EditEntry> {
        self.by_print
            .get(&fingerprint)
            .into_iter()
            .flatten()
            .filter_map(|&index| self.entries.get(index))
    }

    /// The entry of the picture last seen at `path`.
    pub fn entry(&self, path: &str) -> Option<&EditEntry> {
        self.at_path(path)
            .rfind(|entry| !entry.gone)
            .or_else(|| self.at_path(path).next_back())
    }

    /// `exists` tells whether a file is at a path. It is asked only for a picture that is back at a path it had left
    /// and that has live entries elsewhere, or for a path without the picture's entry when the entries of other paths
    /// disagree (those whose file is missing are the path it just left); it can block on an unreachable share.
    pub fn find(&self, path: &str, identity: &PhotoIdentity, exists: &dyn Fn(&str) -> bool) -> Match {
        self.find_with_locals(path, identity, exists).0
    }

    /// [`Self::find`], with the key of the local adjustments that go with the recipe.
    pub fn find_with_locals(
        &self,
        path: &str,
        identity: &PhotoIdentity,
        exists: &dyn Fn(&str) -> bool,
    ) -> (Match, Option<LocalsKey>) {
        let fingerprint = identity.fingerprint;
        let same = |entry: &&EditEntry| entry.fingerprint == fingerprint;
        let exact = |entry: &EditEntry| {
            if entry.readable {
                (Match::Exact(entry.recipe.clone()), entry.locals)
            } else {
                (Match::Unreadable, None)
            }
        };
        if let Some(entry) = self
            .at_path(path)
            .rfind(|entry| !entry.gone && entry.fingerprint == fingerprint)
        {
            return exact(entry);
        }
        if let Some(own) = self.at_path(path).rfind(same) {
            // A live entry whose file is missing may be this picture before it was moved back, and then it is newer.
            // One whose file is there is another copy (a volume that was offline keeps its own recipe).
            let moved = self
                .of_print(fingerprint)
                .filter(|entry| !entry.gone && !exists(&entry.path));
            return agreed(moved).unwrap_or_else(|| exact(own));
        }
        let live = self.of_print(fingerprint).any(|entry| !entry.gone);
        let pool: Vec<&EditEntry> = self
            .of_print(fingerprint)
            .filter(|entry| !(live && entry.gone))
            .collect();
        match agreed(pool.iter().copied()) {
            Some((Match::Ambiguous, _)) => {
                // An entry whose file is missing is the path this photo just left; a copy still there keeps its own
                // recipe.
                let missing = pool.iter().copied().filter(|entry| !exists(&entry.path));
                return match agreed(missing) {
                    Some(found @ (Match::Cloned { .. }, _)) => found,
                    _ => (Match::Ambiguous, None),
                };
            }
            Some(found) => return found,
            None => {}
        }
        // Other image data in a JPEG is another picture; elsewhere it may be the same one, rewritten.
        match self.at_path(path).rfind(|entry| !entry.gone) {
            Some(entry) if !identity.jpeg && !entry.readable => (Match::Unreadable, None),
            Some(entry) if !identity.jpeg => (Match::Changed(entry.recipe.clone()), entry.locals),
            _ => (Match::None, None),
        }
    }

    /// [`Self::find`] that reads no more than it needs: nothing when nothing is stored, only the headers when no entry
    /// or version has this path or an image of this length.
    pub fn match_photo<R: Read + Seek + ?Sized>(
        &self,
        path: &str,
        reader: &mut R,
        exists: &dyn Fn(&str) -> bool,
    ) -> io::Result<Lookup> {
        self.match_photo_with(path, reader, exists, &PortableSha256Provider)
    }

    /// [`Self::match_photo`] hashing with `provider`.
    pub fn match_photo_with<R: Read + Seek + ?Sized>(
        &self,
        path: &str,
        reader: &mut R,
        exists: &dyn Fn(&str) -> bool,
        provider: &dyn Sha256Provider,
    ) -> io::Result<Lookup> {
        let unknown = Lookup {
            identity: None,
            locals: None,
            found: Match::None,
        };
        if self.is_empty() {
            return Ok(unknown);
        }
        let span = image_span(reader)?;
        let key = ignore_case_key(path);
        if !self.lengths.contains(&span.length) && !self.by_path.contains_key(&key) && !self.versioned.contains(&key) {
            return Ok(unknown);
        }
        let identity = identity_of(reader, &span, provider)?;
        let (found, locals) = self.find_with_locals(path, &identity, exists);
        Ok(Lookup {
            identity: Some(identity),
            locals,
            found,
        })
    }

    /// [`Self::match_photo_with`] for a file that is asked about again and again: `open` is called only for what
    /// `seen` does not hold yet. The caller drops `seen` when the file changes.
    pub fn match_seen(
        &self,
        path: &str,
        seen: &mut Seen,
        open: &dyn Fn() -> io::Result<Box<dyn ReadSeek>>,
        exists: &dyn Fn(&str) -> bool,
        provider: &dyn Sha256Provider,
    ) -> io::Result<Lookup> {
        let unknown = Lookup {
            identity: None,
            locals: None,
            found: Match::None,
        };
        if self.is_empty() {
            return Ok(unknown);
        }
        let key = ignore_case_key(path);
        let named = self.by_path.contains_key(&key) || self.versioned.contains(&key);
        let refused = |length: u64| !named && !self.lengths.contains(&length);
        if seen.image_length.is_some_and(refused) {
            return Ok(unknown);
        }
        let identity = match seen.identity {
            Some(identity) => identity,
            None => {
                let mut stream = open()?;
                let span = image_span(&mut *stream)?;
                seen.image_length = Some(span.length);
                if refused(span.length) {
                    return Ok(unknown);
                }
                let identity = identity_of(&mut *stream, &span, provider)?;
                seen.identity = Some(identity);
                identity
            }
        };
        let (found, locals) = self.find_with_locals(path, &identity, exists);
        Ok(Lookup {
            identity: Some(identity),
            locals,
            found,
        })
    }
}

/// A clone of the last of `pool` when all of it has one recipe, with its local adjustments; `None` when it is empty.
fn agreed<'a>(pool: impl Iterator<Item = &'a EditEntry>) -> Option<(Match, Option<LocalsKey>)> {
    let pool: Vec<&EditEntry> = pool.collect();
    let (first, last) = (pool.first()?, pool.last()?);
    Some(if pool.iter().any(|entry| !entry.readable) {
        (Match::Unreadable, None)
    } else if pool
        .iter()
        .any(|entry| entry.recipe != first.recipe || entry.locals != first.locals)
    {
        (Match::Ambiguous, None)
    } else {
        let found = Match::Cloned {
            recipe: first.recipe.clone(),
            from: last.path.clone(),
        };
        (found, first.locals)
    })
}

pub(super) fn hex(hash: &[u8; 32]) -> String {
    hash.iter().fold(String::with_capacity(64), |mut text, byte| {
        // Writing into a String cannot fail.
        let _ = write!(text, "{byte:02x}");
        text
    })
}

pub(super) fn unhex(text: &str) -> Option<[u8; 32]> {
    let digits = text.as_bytes();
    if digits.len() != 64 || !digits.iter().all(u8::is_ascii_hexdigit) {
        return None;
    }
    let mut hash = [0u8; 32];
    for (byte, pair) in hash.iter_mut().zip(digits.chunks_exact(2)) {
        *byte = u8::from_str_radix(std::str::from_utf8(pair).ok()?, 16).ok()?;
    }
    Some(hash)
}

/// The integer of `key`: 0 when absent, `None` when it is something else. One too large for `i64` saturates.
fn integer(fields: &Map<String, Value>, key: &str) -> Option<i64> {
    match fields.get(key) {
        None => Some(0),
        Some(Value::Number(number)) => number.as_i64().or_else(|| number.as_u64().map(|_| i64::MAX)),
        Some(_) => None,
    }
}

pub(super) fn slider(fields: &Map<String, Value>, key: &str) -> Option<i32> {
    let value = integer(fields, key)?;
    Some(i32::try_from(value).unwrap_or(if value < 0 { i32::MIN } else { i32::MAX }))
}

fn crop_side(fields: &Map<String, Value>, key: &str) -> Option<u64> {
    u64::try_from(integer(fields, key)?.max(0)).ok()
}

/// The E1 rectangle as a crop. Only one as wide as it is high (the image's own ratio) converts.
fn from_e1(left: u64, top: u64, width: u64, height: u64) -> Option<CropRecipe> {
    let side = width.min(E1_UNITS);
    if side == 0 || side != height.min(E1_UNITS) {
        return None;
    }
    let free = E1_UNITS.saturating_sub(side);
    // 0..=free becomes -1000..=1000, to the nearest step; a full side has no position.
    let offset = |at: u64| {
        let steps = at
            .min(free)
            .saturating_mul(2000)
            .saturating_add(free / 2)
            .checked_div(free);
        steps.map_or(0, |steps| i32::try_from(steps).unwrap_or(2000).saturating_sub(1000))
    };
    let size = i32::try_from(side.saturating_add(50) / 100).unwrap_or(CROP_SIZE_FULL);
    Some(CropRecipe {
        size: size.clamp(1, CROP_SIZE_FULL),
        offset_x: offset(left),
        offset_y: offset(top),
        ..CropRecipe::default()
    })
}

/// The `crop` object of an entry: `None` when it is damaged, `Some(None)` when it crops nothing this build can show.
fn parse_crop(value: &Value) -> Option<Option<CropRecipe>> {
    let fields = value.as_object()?;
    if CROP_KEYS.iter().any(|key| fields.contains_key(*key)) {
        let size = if fields.contains_key(SIZE) {
            slider(fields, SIZE)?
        } else {
            CROP_SIZE_FULL
        };
        return Some(Some(CropRecipe {
            ratio_width: slider(fields, RATIO_WIDTH)?,
            ratio_height: slider(fields, RATIO_HEIGHT)?,
            size,
            offset_x: slider(fields, OFFSET_X)?,
            offset_y: slider(fields, OFFSET_Y)?,
        }));
    }
    Some(from_e1(
        crop_side(fields, LEFT)?,
        crop_side(fields, TOP)?,
        crop_side(fields, WIDTH)?,
        crop_side(fields, HEIGHT)?,
    ))
}

/// An E1 rectangle that could not be converted: it must survive a save that sets no crop.
fn is_unconverted(crop: &Value) -> bool {
    let side = |key: &str| {
        crop.as_object()
            .and_then(|fields| crop_side(fields, key))
            .is_some_and(|side| side > 0)
    };
    matches!(parse_crop(crop), Some(None)) && side(WIDTH) && side(HEIGHT)
}

/// The values of a `develop` object and the key of its local adjustments.
fn read_develop(
    develop: &Value,
    newest: Option<u64>,
) -> Result<(DevelopSet, Option<LocalsKey>), develop_json::Unreadable> {
    let set = match newest {
        Some(newest) => develop_json::read_up_to(develop, newest)?,
        None => develop_json::read(develop)?,
    };
    Ok((set, develop_json::read_locals_key(develop)?))
}

pub(super) fn parse_entry(item: &Value) -> Option<EditEntry> {
    parse_entry_up_to(item, None)
}

/// [`parse_entry`] that takes a `process` up to `newest`, for the records that have their own.
pub(super) fn parse_entry_up_to(item: &Value, newest: Option<u64>) -> Option<EditEntry> {
    let fields = item.as_object()?;
    let crop = match fields.get(CROP) {
        None => None,
        Some(crop) => parse_crop(crop)?,
    };
    let (set, locals, readable) = match fields.get(DEVELOP).map(|develop| read_develop(develop, newest)) {
        None => (DevelopSet::default(), None, true),
        Some(Ok((set, locals))) => (set, locals, true),
        Some(Err(_)) => (DevelopSet::default(), None, false),
    };
    let recipe = EditRecipe {
        exposure: slider(fields, EXPOSURE)?,
        temperature: slider(fields, TEMPERATURE)?,
        tint: slider(fields, TINT)?,
        contrast: slider(fields, CONTRAST)?,
        crop,
        develop: set.tone,
        geometry: set.geometry,
        lens: set.lens,
        raw: set.raw,
        ai_noise: set.ai_noise,
        locals: None,
    };
    Some(EditEntry {
        path: fields.get(PATH)?.as_str()?.to_owned(),
        fingerprint: Fingerprint {
            hash: unhex(fields.get(HASH)?.as_str()?)?,
            length: fields.get(LENGTH)?.as_u64()?,
        },
        recipe: recipe.clamped(),
        locals,
        gone: match fields.get(GONE) {
            None => false,
            Some(gone) => gone.as_bool()?,
        },
        readable,
    })
}

/// `Damaged` for any shape this build does not write. The result is in the order of the file.
pub(super) fn parse(fields: &Map<String, Value>) -> Result<Vec<EditEntry>, StoreError> {
    let Some(list) = fields.get(EDITS) else {
        return Ok(Vec::new());
    };
    list.as_array()
        .and_then(|list| list.iter().map(parse_entry).collect())
        .ok_or(StoreError::Damaged)
}

/// One record of `develop_backup`.
struct Backup<'a> {
    path: &'a str,
    fingerprint: Fingerprint,
    gone: bool,
    develop: &'a Value,
}

/// `None` for a record that gives nothing back.
fn parse_backup(item: &Value) -> Option<Backup<'_>> {
    let fields = item.as_object()?;
    Some(Backup {
        path: fields.get(PATH)?.as_str()?,
        fingerprint: Fingerprint {
            hash: unhex(fields.get(HASH)?.as_str()?)?,
            length: fields.get(LENGTH)?.as_u64()?,
        },
        gone: match fields.get(GONE) {
            None => false,
            Some(gone) => gone.as_bool()?,
        },
        develop: fields
            .get(DEVELOP)
            .filter(|develop| develop.as_object().is_some_and(|object| !object.is_empty()))?,
    })
}

/// The entries of the file, raw and parsed, in the same order, with what an older build dropped given back:
///
/// - an entry of the path, picture and `gone` state of a record that has no `develop` object gets that of the record;
/// - a record whose path and picture have no entry at all makes one with neutral older values, before the others.
///
/// A record never crosses between a live and a `gone` entry, and of several for one place the last counts.
///
/// A limit: an older adopt over an entry it had marked `gone` leaves a live entry that looks like its reset followed by
/// an edit, so the record of the live entry from before goes to that copy.
fn healed(fields: &Map<String, Value>) -> Result<(Vec<Value>, Vec<EditEntry>), StoreError> {
    let entries = parse(fields)?;
    let mut list = fields.get(EDITS).and_then(Value::as_array).cloned().unwrap_or_default();
    let Some(records) = fields.get(BACKUP).and_then(Value::as_array) else {
        return Ok((list, entries));
    };
    let mut places: HashMap<(String, Fingerprint), Vec<(usize, bool)>> = HashMap::new();
    for (index, entry) in entries.iter().enumerate() {
        let place = (ignore_case_key(&entry.path), entry.fingerprint);
        places.entry(place).or_default().push((index, entry.gone));
    }
    let mut added = HashSet::new();
    let mut front = Vec::new();
    let mut given = false;
    for record in records.iter().rev().filter_map(parse_backup) {
        let place = (ignore_case_key(record.path), record.fingerprint);
        if let Some(at) = places.get(&place) {
            let last = at.iter().rfind(|(_, gone)| *gone == record.gone);
            let item = last.and_then(|&(index, _)| list.get_mut(index));
            if let Some(fields) = item.and_then(Value::as_object_mut)
                && !fields.contains_key(DEVELOP)
            {
                fields.insert(DEVELOP.into(), record.develop.clone());
                given = true;
            }
        } else if added.insert((place, record.gone)) {
            let mut fields = Map::new();
            fill(&mut fields, record.path, record.fingerprint, &EditRecipe::default());
            fields.insert(DEVELOP.into(), record.develop.clone());
            let mut item = Value::Object(fields);
            if record.gone {
                set_gone(&mut item);
            }
            front.push(item);
        }
    }
    if front.is_empty() && !given {
        return Ok((list, entries));
    }
    front.reverse();
    front.append(&mut list);
    let entries = front.iter().map(parse_entry).collect::<Option<_>>();
    Ok((front, entries.ok_or(StoreError::Damaged)?))
}

/// The backup record of an entry; `None` without a non-empty `develop` object.
fn backup_of(item: &Value) -> Option<Value> {
    let fields = item.as_object()?;
    fields.get(DEVELOP)?.as_object().filter(|develop| !develop.is_empty())?;
    let copy = |keys: &[&str]| -> Map<String, Value> {
        keys.iter()
            .filter_map(|&key| Some((key.to_owned(), fields.get(key)?.clone())))
            .collect()
    };
    let mut record = copy(&[PATH, HASH, LENGTH, GONE, DEVELOP]);
    let stamp = copy(&[EXPOSURE, TEMPERATURE, TINT, CONTRAST, CROP]);
    record.insert(STAMP.into(), Value::Object(stamp));
    Some(Value::Object(record))
}

/// The entry holds `develop` keys this build does not know.
fn has_unknown(item: &Value) -> bool {
    item.get(DEVELOP)
        .and_then(Value::as_object)
        .is_some_and(develop_json::has_unknown_keys)
}

fn set_gone(item: &mut Value) {
    if let Some(fields) = item.as_object_mut() {
        fields.insert(GONE.into(), true.into());
    }
}

/// Writes what this build knows into an entry and keeps what it does not.
pub(super) fn fill(fields: &mut Map<String, Value>, path: &str, fingerprint: Fingerprint, recipe: &EditRecipe) {
    fields.insert(PATH.into(), path.into());
    fields.insert(HASH.into(), hex(&fingerprint.hash).into());
    fields.insert(LENGTH.into(), fingerprint.length.into());
    fields.insert(EXPOSURE.into(), recipe.exposure.into());
    fields.insert(TEMPERATURE.into(), recipe.temperature.into());
    fields.insert(TINT.into(), recipe.tint.into());
    fields.insert(CONTRAST.into(), recipe.contrast.into());
    fields.remove(GONE);
    // An entry that has the object keeps it, `{}` for neutral values, so that an older backup cannot come back. One that
    // never used the new values gets no key.
    let set = recipe.develop_set();
    if let Some(Value::Object(develop)) = fields.get_mut(DEVELOP) {
        develop_json::write(develop, &set);
    } else if !set.is_neutral() {
        let mut develop = Map::new();
        develop_json::write(&mut develop, &set);
        fields.insert(DEVELOP.into(), Value::Object(develop));
    }
    let old = fields.remove(CROP);
    let Some(crop) = recipe.crop else {
        if let Some(old) = old.filter(is_unconverted) {
            fields.insert(CROP.into(), old);
        }
        return;
    };
    let mut object = match old {
        Some(Value::Object(object)) => object,
        _ => Map::new(),
    };
    for key in [LEFT, TOP, WIDTH, HEIGHT] {
        object.remove(key);
    }
    object.insert(RATIO_WIDTH.into(), crop.ratio_width.into());
    object.insert(RATIO_HEIGHT.into(), crop.ratio_height.into());
    object.insert(SIZE.into(), crop.size.into());
    object.insert(OFFSET_X.into(), crop.offset_x.into());
    object.insert(OFFSET_Y.into(), crop.offset_y.into());
    fields.insert(CROP.into(), Value::Object(object));
}

/// The key of the local adjustments of an entry. Call it before [`fill`], which chooses `process` by it.
pub(super) fn fill_locals(fields: &mut Map<String, Value>, change: LocalsChange) {
    match change {
        LocalsChange::Keep => {}
        LocalsChange::Set(key) => {
            let develop = fields.entry(DEVELOP).or_insert_with(|| Value::Object(Map::new()));
            if let Value::Object(develop) = develop {
                develop_json::write_locals(develop, Some(key));
            }
        }
        LocalsChange::Clear => {
            if let Some(Value::Object(develop)) = fields.get_mut(DEVELOP) {
                develop_json::write_locals(develop, None);
            }
        }
    }
}

/// A photo of [`EditStore::update_many`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EditTarget {
    pub path: String,
    pub identity: PhotoIdentity,
}

/// What [`EditStore::update_many`] wrote for one photo.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EditUpdate {
    pub target: EditTarget,
    pub before: EditRecipe,
    pub after: EditRecipe,
}

/// Why [`EditStore::update_many`] left a photo alone although it could not ask about it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EditFailure {
    /// [`Match::Ambiguous`].
    Ambiguous,
    /// [`Match::Unreadable`].
    Unreadable,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct EditBatch {
    /// In the order of the targets.
    pub updates: Vec<EditUpdate>,
    /// The paths of the photos whose edit is not known.
    pub failed: Vec<(String, EditFailure)>,
}

/// A [`Match::Cloned`] for [`EditStore::adopt_many`] to persist.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EditCopy {
    /// Where the picture is.
    pub path: String,
    pub fingerprint: Fingerprint,
    /// The path of the entry it takes.
    pub from: String,
}

/// The raw entries of one change, what they describe, and where to find them. `entries` and `keys` are in the order of
/// `list`; a removed entry stays in place until [`Draft::finish`], so that the indices hold.
struct Draft<'a> {
    list: &'a mut Vec<Value>,
    entries: Vec<EditEntry>,
    keys: Vec<String>,
    /// `gone` as the entries were read: an earlier copy of an [`EditStore::update_many`] may have marked a later one's
    /// source.
    was_gone: Vec<bool>,
    removed: Vec<bool>,
    by_path: HashMap<String, Vec<usize>>,
    by_print: HashMap<Fingerprint, Vec<usize>>,
}

impl<'a> Draft<'a> {
    fn new(entries: Vec<EditEntry>, list: &'a mut Vec<Value>) -> Self {
        let keys: Vec<String> = entries.iter().map(|entry| ignore_case_key(&entry.path)).collect();
        let mut by_path: HashMap<String, Vec<usize>> = HashMap::new();
        let mut by_print: HashMap<Fingerprint, Vec<usize>> = HashMap::new();
        for (index, (entry, key)) in entries.iter().zip(&keys).enumerate() {
            by_path.entry(key.clone()).or_default().push(index);
            by_print.entry(entry.fingerprint).or_default().push(index);
        }
        Self {
            list,
            was_gone: entries.iter().map(|entry| entry.gone).collect(),
            removed: vec![false; entries.len()],
            entries,
            keys,
            by_path,
            by_print,
        }
    }

    /// Takes the `gone` marks of now for those as read, so that the next copy of [`EditStore::adopt_many`] is decided
    /// as if the ones before it had been written.
    fn reread_gone(&mut self) {
        self.was_gone.clear();
        self.was_gone.extend(self.entries.iter().map(|entry| entry.gone));
    }

    /// The entries still there among `indices`, oldest first.
    fn present(&self, indices: Option<&Vec<usize>>) -> Vec<usize> {
        indices
            .into_iter()
            .flatten()
            .copied()
            .filter(|&index| self.removed.get(index) == Some(&false))
            .collect()
    }

    fn is_at(&self, index: usize, key: &str) -> bool {
        self.keys.get(index).is_some_and(|own| own == key)
    }

    fn push(&mut self, item: Value, entry: EditEntry) {
        let index = self.entries.len();
        let key = ignore_case_key(&entry.path);
        self.by_path.entry(key.clone()).or_default().push(index);
        self.by_print.entry(entry.fingerprint).or_default().push(index);
        self.keys.push(key);
        self.removed.push(false);
        self.entries.push(entry);
        self.list.push(item);
    }

    fn put(&mut self, index: usize, item: Value, entry: EditEntry) {
        if let Some((slot, described)) = self.list.get_mut(index).zip(self.entries.get_mut(index)) {
            *slot = item;
            *described = entry;
        }
    }

    fn mark_gone(&mut self, index: usize) {
        if let Some((item, entry)) = self.list.get_mut(index).zip(self.entries.get_mut(index))
            && !entry.gone
        {
            set_gone(item);
            entry.gone = true;
        }
    }

    /// The write of [`EditStore::save_with`]. `recipe` is clamped and without local adjustments; `left` has the paths,
    /// other than `path`, this photo was renamed from. The key of the local adjustments the entry then has is returned.
    /// An `Err` changes nothing.
    fn write(
        &mut self,
        path: &str,
        fingerprint: Fingerprint,
        recipe: &EditRecipe,
        left: &HashSet<String>,
        change: LocalsChange,
    ) -> Result<Option<LocalsKey>, StoreError> {
        let key = ignore_case_key(path);
        let at_path = self.present(self.by_path.get(&key));
        let of_print = self.present(self.by_print.get(&fingerprint));
        let own: Vec<usize> = of_print
            .iter()
            .copied()
            .filter(|&index| self.is_at(index, &key))
            .collect();
        // The entry a lookup of this path answers with is the one to write.
        let target = own
            .iter()
            .rev()
            .copied()
            .find(|&index| self.entries.get(index).is_some_and(|entry| !entry.gone))
            .or_else(|| own.last().copied());
        if target
            .and_then(|index| self.entries.get(index))
            .is_some_and(|entry| !entry.readable)
        {
            return Err(StoreError::Newer);
        }
        let written = target.and_then(|index| self.entries.get(index));
        // The masks of a `gone` entry were removed under the other path, or a lookup would have given them.
        let change = match change {
            LocalsChange::Keep if written.is_some_and(|entry| entry.gone) => LocalsChange::Clear,
            change => change,
        };
        let locals = match change {
            LocalsChange::Keep => written.and_then(|entry| entry.locals),
            LocalsChange::Set(key) => Some(key),
            LocalsChange::Clear => None,
        };
        // What a reset must not remove: unknown keys, and an older entry this build cannot read.
        let holds = own.iter().any(|&index| {
            self.entries.get(index).is_some_and(|entry| !entry.readable)
                || self.list.get(index).is_some_and(has_unknown)
        });
        // A reset of a picture that is also edited elsewhere stays as an entry: without it the next lookup would
        // take the other recipe again.
        let keep = !recipe.is_neutral()
            || locals.is_some()
            || holds
            || of_print.iter().any(|&index| {
                !self.is_at(index, &key)
                    && self
                        .entries
                        .get(index)
                        .is_some_and(|entry| !entry.readable || entry.changes_picture())
            });
        for &index in &at_path {
            if self
                .entries
                .get(index)
                .is_some_and(|entry| entry.fingerprint != fingerprint)
            {
                self.mark_gone(index);
            }
        }
        for &index in &of_print {
            if self.keys.get(index).is_some_and(|other| left.contains(other)) {
                self.mark_gone(index);
            }
        }
        if !keep {
            for index in own {
                if let Some(removed) = self.removed.get_mut(index) {
                    *removed = true;
                }
            }
            return Ok(None);
        }
        let entry = EditEntry {
            path: path.to_owned(),
            fingerprint,
            recipe: recipe.clone(),
            locals,
            gone: false,
            readable: true,
        };
        let found = target.and_then(|index| Some((index, self.list.get(index)?.as_object()?.clone())));
        match found {
            Some((index, mut fields)) => {
                fill_locals(&mut fields, change);
                fill(&mut fields, path, fingerprint, recipe);
                self.put(index, Value::Object(fields), entry);
            }
            None => {
                let mut fields = Map::new();
                fill_locals(&mut fields, change);
                fill(&mut fields, path, fingerprint, recipe);
                self.push(Value::Object(fields), entry);
            }
        }
        Ok(locals)
    }

    /// The copy of [`EditStore::adopt`]. `missing` has the paths without a file.
    fn adopt(&mut self, path: &str, fingerprint: Fingerprint, from: &str, missing: &HashSet<String>) {
        let key = ignore_case_key(path);
        let source_key = ignore_case_key(from);
        let at_path = self.present(self.by_path.get(&key));
        let of_print = self.present(self.by_print.get(&fingerprint));
        let live = |draft: &Self, index: usize| draft.entries.get(index).is_some_and(|entry| !entry.gone);
        // Another window was first.
        if of_print
            .iter()
            .any(|&index| live(self, index) && self.is_at(index, &key))
        {
            return;
        }
        let Some(source) = of_print
            .iter()
            .rev()
            .copied()
            .find(|&index| self.is_at(index, &source_key))
        else {
            return;
        };
        let Some((Value::Object(mut copy), source_entry)) =
            self.list.get(source).cloned().zip(self.entries.get(source).cloned())
        else {
            return;
        };
        let own = of_print.iter().rev().copied().find(|&index| self.is_at(index, &key));
        if own.is_some() && (self.was_gone.get(source) == Some(&true) || !missing.contains(&source_key)) {
            return;
        }
        let beside = own.is_some_and(|index| {
            self.entries.get(index).is_some_and(|entry| !entry.readable)
                || self.list.get(index).is_some_and(has_unknown)
        });
        copy.insert(PATH.into(), path.into());
        copy.remove(GONE);
        // Also when the source has none: a backup of what was here before must not be given to the copy.
        copy.entry(DEVELOP).or_insert_with(|| Value::Object(Map::new()));
        let left: Vec<usize> = of_print
            .iter()
            .copied()
            .filter(|&index| {
                self.keys
                    .get(index)
                    .zip(self.entries.get(index))
                    .is_some_and(|(entry_key, entry)| {
                        missing.contains(entry_key)
                            && (*entry_key == source_key
                                || (entry.readable
                                    && source_entry.readable
                                    && entry.recipe == source_entry.recipe
                                    && entry.locals == source_entry.locals))
                    })
            })
            .collect();
        for index in left.into_iter().chain(at_path) {
            self.mark_gone(index);
        }
        let entry = EditEntry {
            path: path.to_owned(),
            gone: false,
            ..source_entry
        };
        match own.filter(|_| !beside) {
            Some(index) => self.put(index, Value::Object(copy), entry),
            None => self.push(Value::Object(copy), entry),
        }
    }

    /// Takes the removed entries out of the list.
    fn finish(self) {
        let mut removed = self.removed.into_iter();
        self.list.retain(|_| !removed.next().unwrap_or(false));
    }
}

/// What [`merge_backup`] added to `edits.json`, and what it left.
#[derive(Debug, Default)]
pub(crate) struct EditsMerge {
    /// The added entries and version records, as written.
    pub added: Vec<Value>,
    pub entries: usize,
    pub versions: usize,
    /// Paths where the local edit differs; it stays.
    pub conflicts: Vec<String>,
    /// Paths of versions that could not be added.
    pub skipped: Vec<String>,
}

/// Whether two entries of one picture say the same. What cannot be read is compared as it is stored.
fn alike(a: &EditEntry, raw_a: &Value, b: &EditEntry, raw_b: &Value) -> bool {
    a.recipe == b.recipe
        && a.locals == b.locals
        && a.readable == b.readable
        && (a.readable || raw_a.get(DEVELOP) == raw_b.get(DEVELOP))
}

/// Merges the object of another `edits.json` into `fields`, paths mapped by `map`. It only adds:
///
/// - an entry for a path and picture that has none here; one marked `gone` here stays so;
/// - no entry for a picture whose live entries here say something else ([`EditsMerge::conflicts`]); with no live one,
///   the `gone` entries count, since a lookup still answers with them;
/// - as `gone` where another picture has a live entry at the path;
/// - the versions, as [`versions::merge_records`] says.
///
/// Raw objects are carried, unknown keys and newer `process` values included. Versions that would take a file with
/// edits of its own past [`versions::MAX_VERSIONED_BYTES`] are left out and listed; into a file without any, the whole
/// backup fits as far as the store allows. [`StoreError::TooLarge`] when the result would not fit; `fields` is then not
/// to be written.
pub(crate) fn merge_backup(
    fields: &mut Map<String, Value>,
    incoming: &Map<String, Value>,
    map: &dyn Fn(&str) -> String,
) -> Result<EditsMerge, StoreError> {
    let (their_list, their_entries) = healed(incoming)?;
    let their_versions = versions::records(incoming)?;
    let (mut list, ours) = healed(fields)?;
    let mut records = versions::records(fields)?.to_vec();
    // The entries as they are here, so that two incoming entries do not count against each other.
    let book = EditBook::new(ours);
    let ours_raw = list.clone();
    let restore = ours_raw.is_empty() && records.is_empty();
    let mut merged = EditsMerge::default();
    let mut taken: HashSet<(String, Fingerprint)> = HashSet::new();
    let mut live: HashSet<String> = book
        .entries
        .iter()
        .filter(|entry| !entry.gone)
        .map(|entry| ignore_case_key(&entry.path))
        .collect();
    // The live ones first, and the newest of a place first: it is the one a lookup answers with.
    let mut theirs: Vec<(&Value, &EditEntry)> = their_list.iter().zip(&their_entries).rev().collect();
    theirs.sort_by_key(|(_, entry)| entry.gone);
    for (item, entry) in theirs {
        let path = map(&entry.path);
        let key = ignore_case_key(&path);
        if !taken.insert((key.clone(), entry.fingerprint)) {
            continue;
        }
        let differs = |index: &usize| {
            book.entries
                .get(*index)
                .zip(ours_raw.get(*index))
                .is_some_and(|(own, raw)| !alike(own, raw, entry, item))
        };
        let of_print = book
            .by_print
            .get(&entry.fingerprint)
            .map(Vec::as_slice)
            .unwrap_or_default();
        let at_path = of_print.iter().rev().copied().find(|&index| {
            book.entries
                .get(index)
                .is_some_and(|own| ignore_case_key(&own.path) == key)
        });
        if let Some(own) = at_path {
            if differs(&own) {
                merged.conflicts.push(path);
            }
            continue;
        }
        let is_live = |index: &usize| book.entries.get(*index).is_some_and(|own| !own.gone);
        let any_live = of_print.iter().any(is_live);
        let conflict = of_print
            .iter()
            .any(|index| (!any_live || is_live(index)) && differs(index));
        if conflict {
            merged.conflicts.push(path);
            continue;
        }
        let mut item = item.clone();
        if let Some(object) = item.as_object_mut() {
            object.insert(PATH.into(), path.into());
        }
        if !entry.gone && !live.insert(key) {
            set_gone(&mut item);
        }
        list.push(item.clone());
        merged.added.push(item);
        merged.entries += 1;
    }
    let (mut added, skipped) = versions::merge_records(&mut records, their_versions, map);
    merged.skipped = skipped;
    if merged.added.is_empty() && added.is_empty() {
        return Ok(merged);
    }
    let backups: Vec<Value> = list.iter().filter_map(backup_of).collect();
    if backups.is_empty() {
        fields.remove(BACKUP);
    } else {
        fields.insert(BACKUP.into(), backups.into());
    }
    fields.insert(EDITS.into(), list.into());
    if !added.is_empty() {
        versions::put_records(fields, records.clone());
    }
    fields.insert("version".into(), VERSION.into());
    // Measured as the store writes it.
    let measure = |fields: &Map<String, Value>| -> Result<u64, StoreError> {
        let text = serde_json::to_string_pretty(fields).map_err(io::Error::other)?;
        Ok(text.len() as u64)
    };
    let mut length = measure(fields)?;
    if !added.is_empty() && !restore && length > versions::MAX_VERSIONED_BYTES as u64 {
        // The entries alone then. The added records are the first ones.
        records.drain(..added.len().min(records.len()));
        versions::put_records(fields, records);
        let paths = added.iter().filter_map(|item| item.get(PATH).and_then(Value::as_str));
        merged.skipped.extend(paths.map(str::to_owned));
        added.clear();
        length = measure(fields)?;
    }
    if length > MAX_BYTES {
        return Err(StoreError::TooLarge);
    }
    merged.versions = added.len();
    merged.added.append(&mut added);
    Ok(merged)
}

pub struct EditStore {
    pub(super) store: JsonStore,
    pub(super) file_system: Arc<dyn FileSystem>,
}

impl fmt::Debug for EditStore {
    /// `dyn FileSystem` has no `Debug`.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("EditStore")
            .field("store", &self.store)
            .finish_non_exhaustive()
    }
}

impl EditStore {
    pub fn new(file_system: Arc<dyn FileSystem>, path: PathBuf) -> Self {
        Self {
            store: JsonStore::new(Arc::clone(&file_system), path, VERSION),
            file_system,
        }
    }

    #[must_use]
    pub fn with_lock_wait(mut self, wait: Duration) -> Self {
        self.store = self.store.with_lock_wait(wait);
        self
    }

    /// The file itself, for the backup.
    pub(crate) fn json(&self) -> &JsonStore {
        &self.store
    }

    /// With no file this takes no lock and creates nothing.
    pub fn load(&self) -> Result<EditBook, StoreError> {
        if !self.store.exists() {
            return Ok(EditBook::default());
        }
        let fields = self.store.read()?;
        let (_, entries) = healed(&fields)?;
        let mut book = EditBook::new(entries);
        for (path, fingerprint) in versions::live(&fields) {
            book.versioned.insert(ignore_case_key(&path));
            book.lengths.insert(fingerprint.length);
        }
        Ok(book)
    }

    /// The user's recipe for the picture at `path`; a neutral one is a reset. An entry of another picture that was at
    /// this path is kept, marked `gone`. So is an entry of this picture whose file is missing while the one at `path`
    /// is there: it is this photo before a rename, and must give way if the photo is renamed back. Unchanged values
    /// write nothing. An entry with unknown `develop` keys is never removed. Over an entry that is not
    /// [`EditEntry::readable`] this is [`StoreError::Newer`] and writes nothing. Call it off the UI thread: looking for
    /// the files can block on an unreachable share.
    pub fn save(&self, path: &str, fingerprint: Fingerprint, recipe: &EditRecipe) -> Result<(), StoreError> {
        self.save_with(path, fingerprint, recipe, LocalsChange::Keep)
    }

    /// [`Self::save`] that also says what becomes of the local adjustments; `recipe.locals` is not looked at. The file
    /// of a key that is set must be stored first. An entry with local adjustments is not a reset one.
    pub fn save_with(
        &self,
        path: &str,
        fingerprint: Fingerprint,
        recipe: &EditRecipe,
        locals: LocalsChange,
    ) -> Result<(), StoreError> {
        self.save_with_check(path, fingerprint, recipe, locals, &|| Ok(()))
    }

    /// [`Self::save_with`] that runs `check` under the lock of the file, before the change; its error writes nothing.
    /// What a new reference needs is made sure of there, where
    /// [`LocalStore::remove_unused`](super::local_store::LocalStore::remove_unused) cannot come in between.
    pub fn save_with_check(
        &self,
        path: &str,
        fingerprint: Fingerprint,
        recipe: &EditRecipe,
        locals: LocalsChange,
        check: &dyn Fn() -> io::Result<()>,
    ) -> Result<(), StoreError> {
        let recipe = recipe.clamped().without_locals();
        if recipe.is_neutral() && !matches!(locals, LocalsChange::Set(_)) && !self.store.exists() {
            return Ok(());
        }
        let key = ignore_case_key(path);
        // Before the lock of the change, as in `adopt`. Nothing is concluded about other entries when the photo itself
        // is not there.
        let left: HashSet<String> = if self.file_system.file_exists(Path::new(path)) {
            self.load()?
                .entries
                .iter()
                .filter(|entry| !entry.gone && entry.fingerprint == fingerprint)
                .filter(|entry| ignore_case_key(&entry.path) != key)
                .filter(|entry| !self.file_system.file_exists(Path::new(&entry.path)))
                .map(|entry| ignore_case_key(&entry.path))
                .collect()
        } else {
            HashSet::new()
        };
        self.change(|entries, list| {
            check()?;
            let mut draft = Draft::new(entries, list);
            draft.write(path, fingerprint, &recipe, &left, locals)?;
            draft.finish();
            Ok(())
        })
    }

    /// Persists a [`Match::Cloned`]: the picture at `path` gets its own copy of the entry of `from`. That entry stays;
    /// it is marked `gone` when its file is missing or its volume is offline, as is every other entry of this picture
    /// with the same recipe. A `gone` entry at `path` is replaced only by one whose file is missing; one with unknown
    /// `develop` keys, or not readable, stays beside the copy. The copy always has a `develop` object. Call it off the UI
    /// thread: looking for the files can block on an unreachable share.
    pub fn adopt(&self, path: &str, fingerprint: Fingerprint, from: &str) -> Result<(), StoreError> {
        self.adopt_many(&[EditCopy {
            path: path.to_owned(),
            fingerprint,
            from: from.to_owned(),
        }])
    }

    /// [`Self::adopt`] for each of `copies`, in that order, in one locked write: the file is left as that many calls
    /// would leave it. An `Err` means nothing was written. Call it off the UI thread: looking for the files can block on
    /// an unreachable share.
    pub fn adopt_many(&self, copies: &[EditCopy]) -> Result<(), StoreError> {
        if copies.is_empty() || !self.store.exists() {
            return Ok(());
        }
        let mut sources: HashMap<Fingerprint, HashSet<String>> = HashMap::new();
        for copy in copies {
            let of_print = sources.entry(copy.fingerprint).or_default();
            of_print.insert(ignore_case_key(&copy.from));
        }
        // Before the lock of the change: other windows must not wait for an unreachable share.
        let loaded = self.load()?;
        let entries = loaded
            .entries
            .iter()
            .filter(|entry| {
                sources
                    .get(&entry.fingerprint)
                    .is_some_and(|from| !entry.gone || from.contains(&ignore_case_key(&entry.path)))
            })
            .map(|entry| entry.path.as_str());
        // The paths of the copies too: after its copy, each is an entry a later one can ask about.
        let paths = entries.chain(copies.iter().map(|copy| copy.path.as_str()));
        let mut probed = HashSet::new();
        let mut missing = HashSet::new();
        for path in paths {
            let key = ignore_case_key(path);
            if probed.insert(key.clone()) && !self.file_system.file_exists(Path::new(path)) {
                missing.insert(key);
            }
        }
        self.change(|entries, list| {
            let mut draft = Draft::new(entries, list);
            for copy in copies {
                draft.adopt(&copy.path, copy.fingerprint, &copy.from, &missing);
                draft.reread_gone();
            }
            draft.finish();
            Ok(())
        })
    }

    /// Changes the recipes of many photos in one locked write. `change` is given each photo's recipe as a lookup finds
    /// it (neutral without one) and answers the new one; `None`, or the same values, leaves the photo alone. It may be
    /// asked more than once about a photo. A moved or copied photo gets its entry as [`EditStore::adopt`] and then
    /// [`EditStore::save`] would give it. A photo whose edit is ambiguous or unreadable is reported in
    /// [`EditBatch::failed`] and not asked about. A path named twice counts once. An `Err` means nothing was written.
    /// Call it off the UI thread: looking for the files can block on an unreachable share.
    ///
    /// The local adjustments of a photo stay as they are, and no recipe given or returned here has them.
    pub fn update_many(
        &self,
        targets: &[EditTarget],
        change: &dyn Fn(&EditTarget, &EditRecipe) -> Option<EditRecipe>,
    ) -> Result<EditBatch, StoreError> {
        self.update_many_with_keys(targets, change).map(|(batch, _)| batch)
    }

    /// [`Self::update_many`], with the key of the local adjustments of each of [`EditBatch::updates`], in that order.
    pub fn update_many_with_keys(
        &self,
        targets: &[EditTarget],
        change: &dyn Fn(&EditTarget, &EditRecipe) -> Option<EditRecipe>,
    ) -> Result<(EditBatch, Vec<Option<LocalsKey>>), StoreError> {
        let mut seen = HashSet::new();
        let targets: Vec<(String, &EditTarget)> = targets
            .iter()
            .map(|target| (ignore_case_key(&target.path), target))
            .filter(|(key, _)| seen.insert(key.clone()))
            .collect();
        // Without a file, only a recipe that is not neutral is worth creating it.
        let worth = |target: &EditTarget| {
            change(target, &EditRecipe::default()).is_some_and(|after| !after.clamped().without_locals().is_neutral())
        };
        if targets.is_empty() || (!self.store.exists() && !targets.iter().any(|(_, target)| worth(target))) {
            return Ok((EditBatch::default(), Vec::new()));
        }
        // Before the lock of the change, as in `adopt`: every path a match or a write of these photos can ask about.
        let prints: HashSet<Fingerprint> = targets.iter().map(|(_, target)| target.identity.fingerprint).collect();
        let loaded = self.load()?;
        let paths = loaded
            .entries
            .iter()
            .filter(|entry| prints.contains(&entry.fingerprint))
            .map(|entry| entry.path.as_str())
            .chain(targets.iter().map(|(_, target)| target.path.as_str()));
        let mut probed = HashSet::new();
        let mut missing = HashSet::new();
        for path in paths {
            let key = ignore_case_key(path);
            if probed.insert(key.clone()) && !self.file_system.file_exists(Path::new(path)) {
                missing.insert(key);
            }
        }
        let mut batch = EditBatch::default();
        let mut keys = Vec::new();
        self.change(|entries, list| {
            // Every photo is matched against the file as it was, so that one write of the batch cannot change what
            // the next photo is found to have.
            let book = EditBook::new(entries.clone());
            let exists = |path: &str| !missing.contains(&ignore_case_key(path));
            let mut planned = Vec::new();
            for (key, target) in &targets {
                // The key goes with the answer: a rewritten file matches an entry of another fingerprint, whose key
                // the write would not find by itself.
                let (found, locals) = book.find_with_locals(&target.path, &target.identity, &exists);
                let (before, from) = match found {
                    Match::None => (EditRecipe::default(), None),
                    Match::Exact(recipe) | Match::Changed(recipe) => (recipe, None),
                    Match::Cloned { recipe, from } => (recipe, Some(from)),
                    Match::Ambiguous => {
                        batch.failed.push((target.path.clone(), EditFailure::Ambiguous));
                        continue;
                    }
                    Match::Unreadable => {
                        batch.failed.push((target.path.clone(), EditFailure::Unreadable));
                        continue;
                    }
                };
                let Some(after) = change(target, &before).map(|after| after.clamped().without_locals()) else {
                    continue;
                };
                if after != before {
                    let locals = locals.map_or(LocalsChange::Keep, LocalsChange::Set);
                    planned.push((key, *target, from, before, after, locals));
                }
            }
            let mut draft = Draft::new(entries, list);
            // All copies first: each takes its source as it was.
            for (_, target, from, ..) in &planned {
                if let Some(from) = from {
                    draft.adopt(&target.path, target.identity.fingerprint, from, &missing);
                }
            }
            for (key, target, _, before, after, locals) in planned {
                let fingerprint = target.identity.fingerprint;
                // Nothing is concluded about other entries when the photo itself is not there.
                let left: HashSet<String> = if missing.contains(key) {
                    HashSet::new()
                } else {
                    book.of_print(fingerprint)
                        .filter(|entry| !entry.gone)
                        .map(|entry| ignore_case_key(&entry.path))
                        .filter(|other| other != key && missing.contains(other))
                        .collect()
                };
                match draft.write(&target.path, fingerprint, &after, &left, locals) {
                    Ok(locals) => {
                        keys.push(locals);
                        batch.updates.push(EditUpdate {
                            target: target.clone(),
                            before,
                            after,
                        });
                    }
                    // Its only error: the entry to write cannot be read.
                    Err(_) => batch.failed.push((target.path.clone(), EditFailure::Unreadable)),
                }
            }
            draft.finish();
            Ok(())
        })?;
        Ok((batch, keys))
    }

    /// Reloads the file and lets `change` edit the raw entries (`entries` describes them, in the same order). Nothing
    /// is written when the entries stay the same as they were read, what was given back from the backups included;
    /// otherwise the backups are rebuilt from the entries.
    fn change(
        &self,
        change: impl FnOnce(Vec<EditEntry>, &mut Vec<Value>) -> Result<(), StoreError>,
    ) -> Result<(), StoreError> {
        self.store.update(|fields| {
            let (mut list, entries) = healed(fields)?;
            let before = list.clone();
            change(entries, &mut list)?;
            if list == before {
                return Ok(false);
            }
            let backups: Vec<Value> = list.iter().filter_map(backup_of).collect();
            if backups.is_empty() {
                fields.remove(BACKUP);
            } else {
                fields.insert(BACKUP.into(), backups.into());
            }
            fields.insert(EDITS.into(), list.into());
            Ok(true)
        })
    }
}
