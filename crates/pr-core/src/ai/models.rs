//! Rust-only: the model files of the local AI tools. The list compiled into the app, download on request,
//! installation from a file and removal. No network or platform code here: the platform gives [`ModelTransport`]
//! and [`DiskSpace`]. A file is used only when its length and SHA-256 are those of the list.

use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::Deserialize;

use crate::session::store::Sha256;
use crate::sync::{CancelToken, Canceled};
use crate::updates::checker::{HttpBody, HttpError, HttpResponse};

/// The folder of the models under the app's own data folder.
pub const FOLDER_NAME: &str = "ai-models";

/// The only hosts a download asks, for the listed address and for every redirect.
pub const ALLOWED_HOSTS: [&str; 4] = [
    "github.com",
    "media.githubusercontent.com",
    "objects.githubusercontent.com",
    "release-assets.githubusercontent.com",
];

/// Says nothing about the machine, the user or the version.
pub const USER_AGENT: &str = "PhotoReview/model-download";

/// A download that receives nothing for this long has failed; the whole transfer has no limit of its own.
pub const STALL_TIMEOUT: Duration = Duration::from_secs(60);

const MAX_REDIRECTS: u32 = 5;
/// Space left free beyond the file itself.
pub const DISK_MARGIN: u64 = 64 * 1024 * 1024;
const BLOCK: usize = 64 * 1024;
const PART: &str = ".part";
const TAG: &str = ".part.etag";
const COPY: &str = ".copy";
/// How the worker's optimized copy of a model ends: `<sha256>.ort-<runtime>.<device>` and one of these.
const OPTIMIZED: [&str; 3] = [".opt.onnx", ".opt.sha256", ".opt.partial"];
const BUILTIN: &str = include_str!(concat!(env!("CARGO_MANIFEST_DIR"), "/../../assets/ai/models.json"));

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct ModelFile {
    pub id: String,
    pub feature: String,
    pub version: String,
    /// A bare file name inside the model folder.
    pub file: String,
    pub bytes: u64,
    /// 64 hexadecimal digits.
    pub sha256: String,
    /// HTTPS, on one of [`ALLOWED_HOSTS`], without a query. `None` while the file is published nowhere: it can then
    /// only be installed from a file.
    #[serde(default)]
    pub url: Option<String>,
    /// Name of the licence text.
    pub licence: String,
    pub attribution: String,
}

#[derive(Deserialize)]
struct ModelList {
    models: Vec<ModelFile>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ListError {
    Json(String),
    /// The model id and the name of the refused field.
    Field(String, &'static str),
}

impl std::fmt::Display for ListError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Json(e) => write!(f, "model list is not readable: {e}"),
            Self::Field(id, field) => write!(f, "model '{id}' of the list: bad {field}"),
        }
    }
}

impl std::error::Error for ListError {}

/// The list compiled into the app; a development build may have none.
pub fn builtin() -> Result<Vec<ModelFile>, ListError> {
    parse(BUILTIN)
}

pub fn parse(json: &str) -> Result<Vec<ModelFile>, ListError> {
    let list: ModelList = serde_json::from_str(json).map_err(|e| ListError::Json(e.to_string()))?;
    validate(&list.models)?;
    Ok(list.models)
}

fn validate(models: &[ModelFile]) -> Result<(), ListError> {
    for (index, model) in models.iter().enumerate() {
        let bad = |field| Err(ListError::Field(model.id.clone(), field));
        for (value, field) in [
            (&model.id, "id"),
            (&model.feature, "feature"),
            (&model.version, "version"),
            (&model.licence, "licence"),
            (&model.attribution, "attribution"),
        ] {
            if value.trim().is_empty() {
                return bad(field);
            }
        }
        if !bare_file_name(&model.file) {
            return bad("file");
        }
        if model.bytes == 0 {
            return bad("bytes");
        }
        if model.sha256.len() != 64 || !model.sha256.bytes().all(|b| b.is_ascii_hexdigit()) {
            return bad("sha256");
        }
        if model
            .url
            .as_ref()
            .is_some_and(|url| !address_allowed(url) || url.contains('?'))
        {
            return bad("url");
        }
        for other in models.iter().take(index) {
            if other.id == model.id {
                return bad("id");
            }
            if other.file.eq_ignore_ascii_case(&model.file) {
                return bad("file");
            }
        }
    }
    Ok(())
}

/// A name that stays inside the folder and cannot be one of the temporary names.
fn bare_file_name(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    !name.is_empty()
        && !name.ends_with(['.', ' '])
        && !name.contains(['/', '\\', ':'])
        && !name.chars().any(char::is_control)
        && ![PART, TAG, COPY].iter().any(|suffix| lower.ends_with(suffix))
}

/// HTTPS, no user name, no port but 443, and a host of [`ALLOWED_HOSTS`].
fn address_allowed(url: &str) -> bool {
    let Some(rest) = url.strip_prefix("https://") else {
        return false;
    };
    if url.chars().any(|c| c.is_control() || matches!(c, ' ' | '\\' | '#')) {
        return false;
    }
    let authority = rest.split(['/', '?']).next().unwrap_or_default();
    let host = authority.strip_suffix(":443").unwrap_or(authority);
    ALLOWED_HOSTS.iter().any(|allowed| host.eq_ignore_ascii_case(allowed))
}

/// The user's agreement to download one model.
#[derive(Debug)]
pub struct DownloadConsent {
    id: String,
}

impl DownloadConsent {
    /// Create it only from the user's answer to the dialog that names the model, its source, size and licence.
    pub fn given(model: &ModelFile) -> Self {
        Self { id: model.id.clone() }
    }
}

/// Continue a download after `offset` bytes, only if the server still has the file of `etag`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Resume {
    pub offset: u64,
    pub etag: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DownloadRequest {
    pub url: String,
    pub user_agent: String,
    pub resume: Option<Resume>,
}

pub trait ModelTransport: Send + Sync {
    /// One GET. A redirect is NOT followed: its response is returned with an absolute `Location`. No cookies.
    /// `stall` bounds each wait for the server.
    fn get(&self, request: &DownloadRequest, stall: Duration, cancel: &CancelToken) -> Result<HttpResponse, HttpError>;
}

pub trait DiskSpace: Send + Sync {
    /// Bytes this user may still write into `folder`, which exists.
    fn available_bytes(&self, folder: &Path) -> io::Result<u64>;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ModelState {
    Missing,
    Installed,
    /// The file is there but is not the listed one: it must not be used.
    Damaged,
}

#[derive(Debug)]
pub enum ModelError {
    UnknownModel,
    /// The list gives no address for the model.
    NoAddress,
    NoConsent,
    /// An address or a redirect outside HTTPS and [`ALLOWED_HOSTS`].
    RefusedAddress,
    TooManyRedirects,
    Status(u16),
    Http(HttpError),
    Canceled,
    DiskFull {
        needed: u64,
        available: u64,
    },
    /// The server ended early; what arrived is kept for a later resume.
    Incomplete {
        got: u64,
        expected: u64,
    },
    TooLarge,
    Damaged,
    NotInstalled,
    /// A link or a folder where the app expects its own file or folder.
    NotPlain(PathBuf),
    Io(io::Error),
}

impl std::fmt::Display for ModelError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::UnknownModel => f.write_str("unknown model"),
            Self::NoAddress => f.write_str("the model has no download address"),
            Self::NoConsent => f.write_str("no consent for this model"),
            Self::RefusedAddress => f.write_str("refused download address"),
            Self::TooManyRedirects => f.write_str("too many redirects"),
            Self::Status(status) => write!(f, "server answered {status}"),
            Self::Http(error) => write!(f, "download failed: {error:?}"),
            Self::Canceled => f.write_str("operation canceled"),
            Self::DiskFull { needed, available } => {
                write!(f, "disk full: {needed} bytes needed, {available} free")
            }
            Self::Incomplete { got, expected } => write!(f, "incomplete: {got} of {expected} bytes"),
            Self::TooLarge => f.write_str("more bytes than the model has"),
            Self::Damaged => f.write_str("damaged model file"),
            Self::NotInstalled => f.write_str("model not installed"),
            Self::NotPlain(path) => write!(f, "not a plain file or folder: {}", path.display()),
            Self::Io(error) => error.fmt(f),
        }
    }
}

impl std::error::Error for ModelError {}

impl From<io::Error> for ModelError {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

impl From<Canceled> for ModelError {
    fn from(_: Canceled) -> Self {
        Self::Canceled
    }
}

impl From<HttpError> for ModelError {
    fn from(error: HttpError) -> Self {
        match error {
            HttpError::Canceled => Self::Canceled,
            other => Self::Http(other),
        }
    }
}

/// The model folder and the list of what may be in it. Every call blocks.
#[derive(Debug)]
pub struct ModelStore {
    folder: PathBuf,
    models: Vec<ModelFile>,
}

impl ModelStore {
    pub fn new(data_folder: &Path, models: Vec<ModelFile>) -> Result<Self, ListError> {
        validate(&models)?;
        Ok(Self {
            folder: data_folder.join(FOLDER_NAME),
            models,
        })
    }

    pub fn models(&self) -> &[ModelFile] {
        &self.models
    }

    pub fn folder(&self) -> &Path {
        &self.folder
    }

    /// Reads and hashes the installed file.
    pub fn state(&self, id: &str, cancel: &CancelToken) -> Result<ModelState, ModelError> {
        let model = self.model(id)?;
        if !self.folder_exists()? {
            return Ok(ModelState::Missing);
        }
        let path = self.folder.join(&model.file);
        Ok(match plain_file(&path)? {
            None => ModelState::Missing,
            Some(length) if length == model.bytes && is_model(model, &path, cancel)? => ModelState::Installed,
            Some(_) => ModelState::Damaged,
        })
    }

    /// The path of the model, checked now: call it before each time a worker opens the file.
    pub fn verified_path(&self, id: &str, cancel: &CancelToken) -> Result<PathBuf, ModelError> {
        match self.state(id, cancel)? {
            ModelState::Installed => Ok(self.folder.join(&self.model(id)?.file)),
            ModelState::Missing => Err(ModelError::NotInstalled),
            ModelState::Damaged => Err(ModelError::Damaged),
        }
    }

    /// Downloads one listed model, or finishes an earlier download of it. `progress` gets (bytes there, bytes total).
    pub fn download(
        &self,
        id: &str,
        consent: &DownloadConsent,
        transport: &dyn ModelTransport,
        space: &dyn DiskSpace,
        cancel: &CancelToken,
        progress: &mut dyn FnMut(u64, u64),
    ) -> Result<PathBuf, ModelError> {
        let model = self.model(id)?;
        if consent.id != model.id {
            return Err(ModelError::NoConsent);
        }
        cancel.check()?;
        self.ready_folder()?;
        let target = self.folder.join(&model.file);
        if plain_file(&target)? == Some(model.bytes) && is_model(model, &target, cancel)? {
            return Ok(target);
        }
        let part = self.named(model, PART);
        let tag = self.named(model, TAG);
        let mut have = plain_file(&part)?.unwrap_or(0);
        plain_file(&tag)?;
        if have > model.bytes {
            remove_if_present(&part)?;
            have = 0;
        }
        if have < model.bytes {
            let resume = read_tag(&tag)
                .filter(|_| have > 0)
                .map(|etag| Resume { offset: have, etag });
            let fetched = self.fetch(model, resume, transport, space, cancel, progress);
            if matches!(fetched, Err(ModelError::TooLarge)) {
                remove_if_present(&part)?;
                remove_if_present(&tag)?;
            }
            fetched?;
        }
        let put = put_in_place(model, &part, &target, cancel);
        if matches!(put, Ok(()) | Err(ModelError::Damaged)) {
            remove_if_present(&tag)?;
        }
        put?;
        Ok(target)
    }

    /// Copies a file the user brought and checks it like a download.
    pub fn install_from_file(
        &self,
        id: &str,
        source: &Path,
        space: &dyn DiskSpace,
        cancel: &CancelToken,
        progress: &mut dyn FnMut(u64, u64),
    ) -> Result<PathBuf, ModelError> {
        let model = self.model(id)?;
        cancel.check()?;
        let mut input = File::open(source)?;
        self.ready_folder()?;
        let target = self.folder.join(&model.file);
        let copy = self.named(model, COPY);
        plain_file(&target)?;
        // The leftover copy is removed below: it must not be the file the user picked.
        if plain_file(&copy)?.is_some() && fs::canonicalize(&copy)? == fs::canonicalize(source)? {
            return Err(ModelError::NotPlain(copy));
        }
        remove_if_present(&copy)?;
        self.check_space(space, model.bytes)?;
        let output = OpenOptions::new().write(true).create_new(true).open(&copy)?;
        let mut read = |block: &mut [u8]| input.read(block).map_err(ModelError::Io);
        let result = stream(&mut read, output, 0, model.bytes, cancel, progress)
            .map_err(|error| match error {
                ModelError::Incomplete { .. } | ModelError::TooLarge => ModelError::Damaged,
                other => other,
            })
            .and_then(|()| put_in_place(model, &copy, &target, cancel));
        if let Err(error) = result {
            remove_if_present(&copy)?;
            return Err(error);
        }
        remove_if_present(&self.named(model, PART))?;
        remove_if_present(&self.named(model, TAG))?;
        Ok(target)
    }

    /// Deletes the files of one listed model, the worker's optimized copies of it, and nothing else; a link under one
    /// of the model's own names is left alone and reported.
    pub fn remove(&self, id: &str) -> Result<(), ModelError> {
        let model = self.model(id)?;
        if !self.folder_exists()? {
            return Ok(());
        }
        for suffix in ["", PART, TAG, COPY] {
            let path = self.named(model, suffix);
            if plain_file(&path)?.is_some() {
                remove_if_present(&path)?;
            }
        }
        let prefix = format!("{}.ort-", model.sha256.to_ascii_lowercase());
        for entry in fs::read_dir(&self.folder)? {
            let entry = entry?;
            let name = entry.file_name().to_string_lossy().to_ascii_lowercase();
            if name.starts_with(&prefix)
                && OPTIMIZED.iter().any(|end| name.ends_with(end))
                && entry.file_type()?.is_file()
            {
                remove_if_present(&entry.path())?;
            }
        }
        Ok(())
    }

    fn model(&self, id: &str) -> Result<&ModelFile, ModelError> {
        self.models.iter().find(|m| m.id == id).ok_or(ModelError::UnknownModel)
    }

    fn named(&self, model: &ModelFile, suffix: &str) -> PathBuf {
        self.folder.join(format!("{}{suffix}", model.file))
    }

    fn folder_exists(&self) -> Result<bool, ModelError> {
        match fs::symlink_metadata(&self.folder) {
            Ok(found) if found.is_dir() => Ok(true),
            Ok(_) => Err(ModelError::NotPlain(self.folder.clone())),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
            Err(error) => Err(error.into()),
        }
    }

    fn ready_folder(&self) -> Result<(), ModelError> {
        if !self.folder_exists()? {
            fs::create_dir_all(&self.folder)?;
        }
        Ok(())
    }

    fn check_space(&self, space: &dyn DiskSpace, bytes: u64) -> Result<(), ModelError> {
        let needed = bytes.saturating_add(DISK_MARGIN);
        let available = space.available_bytes(&self.folder)?;
        if available < needed {
            return Err(ModelError::DiskFull { needed, available });
        }
        Ok(())
    }

    /// Brings the temporary file to the full length.
    fn fetch(
        &self,
        model: &ModelFile,
        mut resume: Option<Resume>,
        transport: &dyn ModelTransport,
        space: &dyn DiskSpace,
        cancel: &CancelToken,
        progress: &mut dyn FnMut(u64, u64),
    ) -> Result<(), ModelError> {
        let part = self.named(model, PART);
        let tag = self.named(model, TAG);
        let (mut response, offset) = loop {
            let have = resume.as_ref().map_or(0, |r| r.offset);
            self.check_space(space, model.bytes.saturating_sub(have))?;
            let response = ask(model, resume.as_ref(), transport, cancel)?;
            match (response.status, resume.take()) {
                (200, _) => break (response, 0),
                (206, Some(asked)) if confirms(&response, &asked, model.bytes) => break (response, asked.offset),
                // Not the same file any more: start again, once, from the first byte.
                (206 | 416, Some(_)) => {
                    remove_if_present(&part)?;
                    remove_if_present(&tag)?;
                }
                (status, _) => return Err(ModelError::Status(status)),
            }
        };
        let output = if offset == 0 {
            remove_if_present(&tag)?;
            remove_if_present(&part)?;
            let output = OpenOptions::new().write(true).create_new(true).open(&part)?;
            if let Some(etag) = response.header_values("ETag").first()
                && usable_tag(etag)
            {
                fs::write(&tag, etag)?;
            }
            output
        } else {
            OpenOptions::new().append(true).open(&part)?
        };
        let mut read = |block: &mut [u8]| HttpBody::read(response.body.as_mut(), block).map_err(ModelError::from);
        stream(&mut read, output, offset, model.bytes, cancel, progress)
    }
}

/// Follows the redirects of the listed address, each one checked before it is asked.
fn ask(
    model: &ModelFile,
    resume: Option<&Resume>,
    transport: &dyn ModelTransport,
    cancel: &CancelToken,
) -> Result<HttpResponse, ModelError> {
    let Some(mut url) = model.url.clone() else {
        return Err(ModelError::NoAddress);
    };
    for _ in 0..=MAX_REDIRECTS {
        cancel.check()?;
        if !address_allowed(&url) {
            return Err(ModelError::RefusedAddress);
        }
        let request = DownloadRequest {
            url,
            user_agent: USER_AGENT.to_owned(),
            resume: resume.cloned(),
        };
        let response = transport.get(&request, STALL_TIMEOUT, cancel)?;
        if !matches!(response.status, 301 | 302 | 303 | 307 | 308) {
            return Ok(response);
        }
        url = match response.header_values("Location").first() {
            Some(location) => (*location).to_owned(),
            None => return Err(ModelError::Status(response.status)),
        };
    }
    Err(ModelError::TooManyRedirects)
}

fn confirms(response: &HttpResponse, asked: &Resume, total: u64) -> bool {
    let range = format!("bytes {}-{}/{total}", asked.offset, total.saturating_sub(1));
    response.header_values("Content-Range").first() == Some(&range.as_str())
        && response.header_values("ETag").first() == Some(&asked.etag.as_str())
}

/// A strong entity tag that can be sent back in a header line.
fn usable_tag(tag: &str) -> bool {
    (2..=200).contains(&tag.len())
        && tag.starts_with('"')
        && tag.ends_with('"')
        && tag.bytes().all(|b| b.is_ascii_graphic())
}

fn read_tag(path: &Path) -> Option<String> {
    fs::read_to_string(path).ok().filter(|tag| usable_tag(tag))
}

/// Writes what `read` gives after the `start` bytes already in `output`, up to exactly `total`.
fn stream(
    read: &mut dyn FnMut(&mut [u8]) -> Result<usize, ModelError>,
    mut output: File,
    start: u64,
    total: u64,
    cancel: &CancelToken,
    progress: &mut dyn FnMut(u64, u64),
) -> Result<(), ModelError> {
    let mut block = vec![0u8; BLOCK];
    let mut got = start;
    loop {
        cancel.check()?;
        let count = read(&mut block)?;
        if count == 0 {
            break;
        }
        got = got.saturating_add(count as u64);
        if got > total {
            return Err(ModelError::TooLarge);
        }
        output.write_all(&block[..count])?;
        progress(got, total);
    }
    if got < total {
        return Err(ModelError::Incomplete { got, expected: total });
    }
    Ok(())
}

/// Flushes the checked temporary file to disk and gives it its final name; a wrong one is deleted.
fn put_in_place(model: &ModelFile, temporary: &Path, target: &Path, cancel: &CancelToken) -> Result<(), ModelError> {
    if !is_model(model, temporary, cancel)? {
        remove_if_present(temporary)?;
        return Err(ModelError::Damaged);
    }
    // Here and not after the writing: a full temporary file left by an earlier call may never have been flushed.
    // Windows needs write access to flush.
    OpenOptions::new().write(true).open(temporary)?.sync_all()?;
    plain_file(target)?;
    fs::rename(temporary, target)?;
    Ok(())
}

/// Whether the content of `path` is the listed model, read once in blocks.
fn is_model(model: &ModelFile, path: &Path, cancel: &CancelToken) -> Result<bool, ModelError> {
    let mut file = File::open(path)?;
    let mut hasher = Sha256::new();
    let mut block = vec![0u8; BLOCK];
    let mut total = 0u64;
    loop {
        cancel.check()?;
        let count = file.read(&mut block)?;
        if count == 0 {
            break;
        }
        hasher.update(&block[..count]);
        total = total.saturating_add(count as u64);
    }
    let digest: String = hasher.finalize().iter().map(|b| format!("{b:02x}")).collect();
    Ok(total == model.bytes && model.sha256.eq_ignore_ascii_case(&digest))
}

/// The length of the file, `None` when nothing is there; a link or a folder is refused.
fn plain_file(path: &Path) -> Result<Option<u64>, ModelError> {
    match fs::symlink_metadata(path) {
        Ok(found) if found.is_file() => Ok(Some(found.len())),
        Ok(_) => Err(ModelError::NotPlain(path.to_path_buf())),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error.into()),
    }
}

fn remove_if_present(path: &Path) -> io::Result<()> {
    match fs::remove_file(path) {
        Err(error) if error.kind() != io::ErrorKind::NotFound => Err(error),
        _ => Ok(()),
    }
}
