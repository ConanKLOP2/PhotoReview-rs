//! Rust-only, no C# counterpart: the pictures that belong to an edit (results of the local AI tools), one file per
//! content in `edit-blobs`, named by the SHA-256 of its bytes. The name is written as a
//! [`LocalsKey`](super::local_store::LocalsKey) is, so a build that does not know this folder still counts a key in
//! `edits.json` as a reference.
//!
//! A file is a header of 32 bytes (magic, version, kind, two zero bytes, then little-endian width, height,
//! width and height of the source frame, payload length) followed by the payload:
//! - a mask: one byte a pixel, run-length coded row by row. A control byte below 128 is followed by that many plus one
//!   literal bytes; any other says how often (control - 125 times) the one byte after it repeats;
//! - a patch: BGRA, 4 bytes a pixel, row by row;
//! - a base picture: bytes this store does not look into, written and read in chunks;
//! - a camera profile: the bytes of the `.dcp` file the user chose. Its sizes are 1 and mean nothing.
//!
//! A file is never changed, only moved into place whole, so writing needs no lock.
//! [`LocalStore::remove_unused_with_blobs`](super::local_store::LocalStore::remove_unused_with_blobs) removes the files
//! nothing names, so a writer of a reference has to call [`BlobStore::restore`] under the lock of `edits.json`.

use std::borrow::Cow;
use std::fmt::{self, Write as _};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use crate::abstractions::FileSystem;
use crate::io::physical::new_guid_n;
use crate::session::store::Sha256;

const MAGIC: [u8; 4] = *b"PRBL";
const VERSION: u8 = 1;
const HEADER_LEN: usize = 32;
const EXTENSION: &str = "blob";
const CHUNK: usize = 64 * 1024;

const TAG_MASK: u8 = 1;
const TAG_PATCH: u8 = 2;
const TAG_BASE: u8 = 3;
const TAG_PROFILE: u8 = 4;

/// A run shorter than this is stored as literals.
const MIN_RUN: usize = 3;
const MAX_RUN: usize = MIN_RUN + 127;
const MAX_LITERALS: usize = 128;

/// Longest side of a mask or a patch.
pub const MAX_BLOB_SIDE: u32 = 2048;
/// Largest file of each kind, header included.
pub const MAX_MASK_BYTES: u64 = 5 * 1024 * 1024;
pub const MAX_PATCH_BYTES: u64 = 18 * 1024 * 1024;
pub const MAX_BASE_BYTES: u64 = 1024 * 1024 * 1024;
/// Largest camera profile, header not included.
pub const MAX_PROFILE_BYTES: u64 = 16 * 1024 * 1024;

/// The name of a stored content: the SHA-256 of its file.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct BlobKey(pub(super) [u8; 32]);

impl BlobKey {
    /// The key written by [`Self::to_hex`]; `None` for anything else than 64 lower-case hex digits.
    pub fn parse(text: &str) -> Option<Self> {
        let digits = text.as_bytes();
        if digits.len() != 64 || !digits.iter().all(|digit| matches!(digit, b'0'..=b'9' | b'a'..=b'f')) {
            return None;
        }
        let mut hash = [0u8; 32];
        for (byte, pair) in hash.iter_mut().zip(digits.chunks_exact(2)) {
            *byte = u8::from_str_radix(std::str::from_utf8(pair).ok()?, 16).ok()?;
        }
        Some(Self(hash))
    }

    pub fn to_hex(self) -> String {
        self.0.iter().fold(String::with_capacity(64), |mut text, byte| {
            // Writing into a String cannot fail.
            let _ = write!(text, "{byte:02x}");
            text
        })
    }
}

/// Size of the stored picture and of the frame it was made from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BlobShape {
    pub width: u32,
    pub height: u32,
    pub source_width: u32,
    pub source_height: u32,
}

impl BlobShape {
    fn is_empty(self) -> bool {
        self.width == 0 || self.height == 0 || self.source_width == 0 || self.source_height == 0
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BlobKind {
    /// One byte a pixel.
    Mask,
    /// BGRA, four bytes a pixel.
    Patch,
}

/// A mask or a patch, small enough to be held whole.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Blob {
    pub kind: BlobKind,
    pub shape: BlobShape,
    /// Rows from the top, without padding.
    pub pixels: Vec<u8>,
}

/// Why nothing was stored.
#[derive(Debug)]
pub enum PutError {
    /// Empty or oversized, or the content is not as long as its shape or length says.
    Invalid,
    Io(io::Error),
}

impl fmt::Display for PutError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Invalid => f.write_str("the picture of the edit cannot be stored"),
            Self::Io(error) => write!(f, "{error}"),
        }
    }
}

impl std::error::Error for PutError {}

/// Why there is no content.
#[derive(Debug)]
pub enum GetError {
    /// There is no file of this key.
    Missing,
    /// The file does not hold the bytes of its name, or is larger than any stored content.
    Damaged,
    /// The bytes are intact but not something this build reads, or not of the kind asked for.
    Unreadable,
    Io(io::Error),
}

impl fmt::Display for GetError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Missing => f.write_str("the picture of the edit is missing"),
            Self::Damaged => f.write_str("the picture of the edit is damaged"),
            Self::Unreadable => f.write_str("the picture of the edit is from a newer version or damaged"),
            Self::Io(error) => write!(f, "{error}"),
        }
    }
}

impl std::error::Error for GetError {}

#[derive(Debug, Clone, Copy)]
struct Header {
    tag: u8,
    shape: BlobShape,
    payload_len: u64,
}

impl Header {
    fn encode(self) -> [u8; HEADER_LEN] {
        let mut bytes = [0u8; HEADER_LEN];
        bytes[..4].copy_from_slice(&MAGIC);
        bytes[4] = VERSION;
        bytes[5] = self.tag;
        bytes[8..12].copy_from_slice(&self.shape.width.to_le_bytes());
        bytes[12..16].copy_from_slice(&self.shape.height.to_le_bytes());
        bytes[16..20].copy_from_slice(&self.shape.source_width.to_le_bytes());
        bytes[20..24].copy_from_slice(&self.shape.source_height.to_le_bytes());
        bytes[24..].copy_from_slice(&self.payload_len.to_le_bytes());
        bytes
    }

    /// `None` for anything this build does not write, sizes beyond the limits of the kind included.
    fn parse(bytes: &[u8]) -> Option<Self> {
        let bytes: &[u8; HEADER_LEN] = bytes.try_into().ok()?;
        if bytes[..4] != MAGIC || bytes[4] != VERSION || bytes[6..8] != [0, 0] {
            return None;
        }
        let number = |at: usize| u32::from_le_bytes([bytes[at], bytes[at + 1], bytes[at + 2], bytes[at + 3]]);
        let header = Self {
            tag: bytes[5],
            shape: BlobShape {
                width: number(8),
                height: number(12),
                source_width: number(16),
                source_height: number(20),
            },
            payload_len: u64::from(number(24)) | (u64::from(number(28)) << 32),
        };
        let BlobShape { width, height, .. } = header.shape;
        let small = width <= MAX_BLOB_SIDE && height <= MAX_BLOB_SIDE;
        let fits = match header.tag {
            TAG_MASK => small,
            // Both sides are at most `MAX_BLOB_SIDE` where the product is taken.
            TAG_PATCH => small && header.payload_len == u64::from(width) * u64::from(height) * 4,
            TAG_BASE | TAG_PROFILE => true,
            _ => false,
        };
        let length = header.payload_len.checked_add(HEADER_LEN as u64)?;
        (fits && !header.shape.is_empty() && length <= limit(header.tag)).then_some(header)
    }
}

fn limit(tag: u8) -> u64 {
    match tag {
        TAG_MASK => MAX_MASK_BYTES,
        TAG_PATCH => MAX_PATCH_BYTES,
        TAG_PROFILE => MAX_PROFILE_BYTES + HEADER_LEN as u64,
        _ => MAX_BASE_BYTES,
    }
}

/// The header and payload of `blob`, `None` when it has no stored form.
fn encode(blob: &Blob) -> Option<(Header, Cow<'_, [u8]>)> {
    let BlobShape { width, height, .. } = blob.shape;
    if blob.shape.is_empty() || width > MAX_BLOB_SIDE || height > MAX_BLOB_SIDE {
        return None;
    }
    let width = usize::try_from(width).ok()?;
    let area = width.checked_mul(usize::try_from(height).ok()?)?;
    let (tag, payload) = match blob.kind {
        BlobKind::Mask => {
            if blob.pixels.len() != area {
                return None;
            }
            (TAG_MASK, Cow::Owned(encode_rows(&blob.pixels, width)))
        }
        BlobKind::Patch => {
            if blob.pixels.len() != area.checked_mul(4)? {
                return None;
            }
            (TAG_PATCH, Cow::Borrowed(blob.pixels.as_slice()))
        }
    };
    let header = Header {
        tag,
        shape: blob.shape,
        payload_len: payload.len() as u64,
    };
    Some((header, payload))
}

/// `width` is not zero.
fn encode_rows(pixels: &[u8], width: usize) -> Vec<u8> {
    let mut out = Vec::new();
    for row in pixels.chunks_exact(width) {
        let (mut literals, mut at) = (0, 0);
        while at < row.len() {
            let value = row[at];
            let run = row[at..]
                .iter()
                .take(MAX_RUN)
                .take_while(|&&pixel| pixel == value)
                .count();
            if run >= MIN_RUN {
                push_literals(&mut out, &row[literals..at]);
                // At most 255: `run` is at most `MAX_RUN`.
                out.extend_from_slice(&[(MAX_LITERALS + run - MIN_RUN) as u8, value]);
                literals = at + run;
            }
            at += run;
        }
        push_literals(&mut out, &row[literals..]);
    }
    out
}

fn push_literals(out: &mut Vec<u8>, literals: &[u8]) {
    for part in literals.chunks(MAX_LITERALS) {
        // At most 127.
        out.push((part.len() - 1) as u8);
        out.extend_from_slice(part);
    }
}

/// `None` unless `data` holds exactly `height` rows of `width` pixels.
fn decode_rows(mut data: &[u8], width: usize, height: usize) -> Option<Vec<u8>> {
    let area = width.checked_mul(height)?;
    let mut out = Vec::with_capacity(area);
    for row in 1..=height {
        let end = width.checked_mul(row)?;
        while out.len() < end {
            let (&control, rest) = data.split_first()?;
            let control = usize::from(control);
            if control < MAX_LITERALS {
                let (literals, rest) = rest.split_at_checked(control + 1)?;
                out.extend_from_slice(literals);
                data = rest;
            } else {
                let (&value, rest) = rest.split_first()?;
                out.resize(out.len() + (control - MAX_LITERALS + MIN_RUN), value);
                data = rest;
            }
            if out.len() > end {
                return None;
            }
        }
    }
    data.is_empty().then_some(out)
}

fn read_some<R: Read + ?Sized>(reader: &mut R, buffer: &mut [u8]) -> io::Result<usize> {
    loop {
        match reader.read(buffer) {
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            result => return result,
        }
    }
}

pub struct BlobStore {
    file_system: Arc<dyn FileSystem>,
    folder: PathBuf,
}

impl fmt::Debug for BlobStore {
    /// `dyn FileSystem` has no `Debug`.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("BlobStore")
            .field("folder", &self.folder)
            .finish_non_exhaustive()
    }
}

impl BlobStore {
    /// `folder` is [`AppPaths::edit_blobs_dir`](crate::app_paths::AppPaths::edit_blobs_dir); it is created by the
    /// first write.
    pub fn new(file_system: Arc<dyn FileSystem>, folder: PathBuf) -> Self {
        Self { file_system, folder }
    }

    /// The file of `key`.
    pub fn path(&self, key: BlobKey) -> PathBuf {
        self.folder.join(format!("{}.{EXTENSION}", key.to_hex()))
    }

    /// The folder of the files.
    pub fn folder(&self) -> &Path {
        &self.folder
    }

    /// The bytes the stored base pictures take. Only the header of each file is read; one that cannot be read counts as
    /// nothing. It reads files: call it on a worker only.
    pub fn base_bytes(&self) -> u64 {
        let Ok(files) = self
            .file_system
            .enumerate_files(&self.folder, &format!("*.{EXTENSION}"))
        else {
            return 0;
        };
        files
            .iter()
            .filter_map(|path| {
                let mut stream = self.file_system.open_read_shared(path, HEADER_LEN).ok()?;
                let mut head = [0u8; HEADER_LEN];
                stream.read_exact(&mut head).ok()?;
                let header = Header::parse(&head).filter(|header| header.tag == TAG_BASE)?;
                header.payload_len.checked_add(HEADER_LEN as u64)
            })
            .fold(0, u64::saturating_add)
    }

    /// There is a file of `key`; its content is not looked at.
    pub fn exists(&self, key: BlobKey) -> bool {
        self.file_system.file_exists(&self.path(key))
    }

    /// Sets the write time of the file of `key` to now, so that the removal of unused files counts its age from here.
    /// Creates nothing; a failure only leaves the old time.
    pub fn touch(&self, key: BlobKey) {
        let file = std::fs::OpenOptions::new().write(true).open(self.path(key));
        let _ = file.and_then(|file| file.set_modified(std::time::SystemTime::now()));
    }

    /// Whether the file of `key` is there and intact; it is then [touched](Self::touch). It reads the whole file.
    pub(super) fn keep_intact(&self, key: BlobKey) -> bool {
        let intact = self.holds(key);
        if intact {
            self.touch(key);
        }
        intact
    }

    /// Stores a mask or a patch durably and returns its key. A damaged file of that key is replaced; an intact one is
    /// left alone.
    pub fn put(&self, blob: &Blob) -> Result<BlobKey, PutError> {
        let (header, payload) = encode(blob).ok_or(PutError::Invalid)?;
        let mut hasher = Sha256::new();
        hasher.update(&header.encode());
        hasher.update(&payload);
        let key = BlobKey(hasher.finalize());
        if self.keep_intact(key) {
            return Ok(key);
        }
        let mut source: &[u8] = &payload;
        self.write(header, &mut source)
    }

    /// As [`Self::put`] for a base picture: the `length` bytes `source` holds, never all in memory. A `source` that
    /// ends earlier or later stores nothing.
    pub fn put_base(&self, shape: BlobShape, length: u64, source: &mut dyn Read) -> Result<BlobKey, PutError> {
        if shape.is_empty() || length > MAX_BASE_BYTES - HEADER_LEN as u64 {
            return Err(PutError::Invalid);
        }
        let header = Header {
            tag: TAG_BASE,
            shape,
            payload_len: length,
        };
        self.write(header, source)
    }

    /// Stores `blob`, whose key [`Self::put`] gave, again when its file is gone. Call it under the lock of
    /// `edits.json` before a reference to `key` is written.
    pub fn restore(&self, key: BlobKey, blob: &Blob) -> io::Result<()> {
        if self.file_system.file_exists(&self.path(key)) {
            return Ok(());
        }
        same_key(key, self.put(blob))
    }

    /// [`Self::restore`] for a base picture.
    pub fn restore_base(&self, key: BlobKey, shape: BlobShape, length: u64, source: &mut dyn Read) -> io::Result<()> {
        if self.file_system.file_exists(&self.path(key)) {
            return Ok(());
        }
        same_key(key, self.put_base(shape, length, source))
    }

    /// The mask or patch of `key`, checked against it.
    pub fn get(&self, key: BlobKey) -> Result<Blob, GetError> {
        let mut payload = Vec::new();
        let header = self.read_checked(key, |tag| matches!(tag, TAG_MASK | TAG_PATCH), &mut |part| {
            payload.extend_from_slice(part);
            Ok(())
        })?;
        let shape = header.shape;
        let (kind, pixels) = if header.tag == TAG_MASK {
            // Both sides are at most `MAX_BLOB_SIDE`: the header was accepted.
            let pixels = decode_rows(&payload, shape.width as usize, shape.height as usize);
            (BlobKind::Mask, pixels.ok_or(GetError::Unreadable)?)
        } else {
            (BlobKind::Patch, payload)
        };
        Ok(Blob { kind, shape, pixels })
    }

    /// Writes the base picture of `key` to `sink` while reading it once. It is checked only at its end: on an error,
    /// throw away what `sink` received.
    pub fn get_base(&self, key: BlobKey, sink: &mut dyn Write) -> Result<BlobShape, GetError> {
        let header = self.read_checked(key, |tag| tag == TAG_BASE, &mut |part| sink.write_all(part))?;
        Ok(header.shape)
    }

    /// Stores the bytes of a camera profile durably and returns their key.
    pub fn put_profile(&self, bytes: &[u8]) -> Result<BlobKey, PutError> {
        if bytes.is_empty() || bytes.len() as u64 > MAX_PROFILE_BYTES {
            return Err(PutError::Invalid);
        }
        let header = Header {
            tag: TAG_PROFILE,
            shape: BlobShape {
                width: 1,
                height: 1,
                source_width: 1,
                source_height: 1,
            },
            payload_len: bytes.len() as u64,
        };
        let mut source = bytes;
        self.write(header, &mut source)
    }

    /// The bytes of the camera profile of `key`, checked against it.
    pub fn get_profile(&self, key: BlobKey) -> Result<Vec<u8>, GetError> {
        let mut payload = Vec::new();
        self.read_checked(key, |tag| tag == TAG_PROFILE, &mut |part| {
            payload.extend_from_slice(part);
            Ok(())
        })?;
        Ok(payload)
    }

    fn holds(&self, key: BlobKey) -> bool {
        self.verify(key).is_ok()
    }

    fn verify(&self, key: BlobKey) -> Result<(), GetError> {
        self.read_checked(key, |_| true, &mut |_| Ok(())).map(|_| ())
    }

    /// Reads the file of `key` in chunks, handing the payload of an accepted kind to `sink`. Nothing is allocated from
    /// a size the file states.
    fn read_checked(
        &self,
        key: BlobKey,
        accepts: fn(u8) -> bool,
        sink: &mut dyn FnMut(&[u8]) -> io::Result<()>,
    ) -> Result<Header, GetError> {
        let mut stream = match self.file_system.open_read_shared(&self.path(key), CHUNK) {
            Ok(stream) => stream,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Err(GetError::Missing),
            Err(error) => return Err(GetError::Io(error)),
        };
        let mut head = [0u8; HEADER_LEN];
        let mut filled = 0;
        while filled < HEADER_LEN {
            let read = read_some(&mut *stream, &mut head[filled..]).map_err(GetError::Io)?;
            if read == 0 {
                break;
            }
            filled += read;
        }
        let header = Header::parse(&head[..filled]).filter(|header| accepts(header.tag));
        let limit = header.map_or(MAX_BASE_BYTES, |header| limit(header.tag));
        let mut hasher = Sha256::new();
        hasher.update(&head[..filled]);
        let mut total = filled as u64;
        let mut unsent = header.map_or(0, |header| header.payload_len);
        let mut chunk = vec![0u8; CHUNK];
        loop {
            let read = read_some(&mut *stream, &mut chunk).map_err(GetError::Io)?;
            if read == 0 {
                break;
            }
            total = total.saturating_add(read as u64);
            if total > limit {
                return Err(GetError::Damaged);
            }
            hasher.update(&chunk[..read]);
            let part = read.min(usize::try_from(unsent).unwrap_or(usize::MAX));
            if part > 0 {
                sink(&chunk[..part]).map_err(GetError::Io)?;
                unsent -= part as u64;
            }
        }
        if hasher.finalize() != key.0 {
            return Err(GetError::Damaged);
        }
        match header {
            Some(header) if total - HEADER_LEN as u64 == header.payload_len => Ok(header),
            _ => Err(GetError::Unreadable),
        }
    }

    /// Writes a temporary file beside the others and moves it to the name of its content.
    fn write(&self, header: Header, source: &mut dyn Read) -> Result<BlobKey, PutError> {
        self.file_system.create_directory(&self.folder).map_err(PutError::Io)?;
        let temp = self.folder.join(format!("{}.tmp", new_guid_n()));
        let result = self
            .fill(&temp, header, source)
            .and_then(|key| self.publish(&temp, key).map_err(PutError::Io));
        // Gone when it was moved into place. A failure to remove it leaves a file no key names.
        if self.file_system.file_exists(&temp) {
            let _ = self.file_system.delete(&temp);
        }
        result
    }

    /// Creates `temp`, flushed to disk, and returns the key of what it holds.
    fn fill(&self, temp: &Path, header: Header, source: &mut dyn Read) -> Result<BlobKey, PutError> {
        let mut stream = self.file_system.open_append(temp, true).map_err(PutError::Io)?;
        let mut hasher = Sha256::new();
        let head = header.encode();
        hasher.update(&head);
        stream.write_all(&head).map_err(PutError::Io)?;
        let mut left = header.payload_len;
        let mut chunk = vec![0u8; CHUNK];
        while left > 0 {
            let want = usize::try_from(left).map_or(CHUNK, |left| left.min(CHUNK));
            let read = read_some(&mut *source, &mut chunk[..want]).map_err(PutError::Io)?;
            if read == 0 {
                return Err(PutError::Io(io::Error::from(io::ErrorKind::UnexpectedEof)));
            }
            hasher.update(&chunk[..read]);
            stream.write_all(&chunk[..read]).map_err(PutError::Io)?;
            left = left.saturating_sub(read as u64);
        }
        if read_some(&mut *source, &mut chunk[..1]).map_err(PutError::Io)? != 0 {
            return Err(PutError::Invalid);
        }
        stream.flush().map_err(PutError::Io)?;
        if let Some(file) = stream.as_file_mut() {
            file.sync_all().map_err(PutError::Io)?;
        }
        Ok(BlobKey(hasher.finalize()))
    }

    fn publish(&self, temp: &Path, key: BlobKey) -> io::Result<BlobKey> {
        let path = self.path(key);
        let moved = match self.verify(key) {
            Ok(()) => {
                self.touch(key);
                return Ok(key);
            }
            // A move never overwrites.
            Err(GetError::Damaged) => self
                .file_system
                .delete(&path)
                .and_then(|()| self.file_system.move_file(temp, &path)),
            Err(_) => self.file_system.move_file(temp, &path),
        };
        match moved {
            Ok(()) => Ok(key),
            // Another window may have put the same bytes there while this move failed.
            Err(_) if self.holds(key) => Ok(key),
            Err(error) => Err(error),
        }
    }
}

fn same_key(key: BlobKey, stored: Result<BlobKey, PutError>) -> io::Result<()> {
    if stored.map_err(io::Error::other)? == key {
        Ok(())
    } else {
        Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "the content is not that of the key",
        ))
    }
}
