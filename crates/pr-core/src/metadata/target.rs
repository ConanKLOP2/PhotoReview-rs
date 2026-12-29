//! Which sidecar a rating, flag or label of one photo is written to.
//!
//! Rust-only, no C# counterpart (`docs/LIGHTROOM-PLAN.md`, R5a; ADR-D-2026-12-22). A proprietary RAW uses
//! `<base>.xmp`; a JPEG with a same-name RAW on disk writes that RAW's sidecar (also when RAW support is off, so the
//! disk is asked, never the catalog); a lone JPEG and every other image format are refused. A video uses
//! `<name>.<ext>.xmp`, never `<base>.xmp`, which may belong to a photo of the same base name.
//!
//! [`metadata_target`] (R7) also names the JPEG itself, only when its caller asks for embedded XMP.

use std::collections::{HashMap, HashSet};
use std::io::{self, Cursor};
use std::path::{Path, PathBuf};

use super::jpeg_xmp::head_packet;
use super::model::{LabelNames, XmpError, XmpMetadata};
use super::sidecar::{read_bytes, read_limited};
use super::text_fields::{TextField, TextValues};
use super::xmp_read::read;
use super::xmp_text::{EXPORTED, property_name, read_text};
use crate::abstractions::FileSystem;
use crate::catalog::types::{JPEG_EXTENSIONS, extension_in, get_extension, is_video_path};
use crate::file_actions::companions::{is_media_base, is_sidecar_owning_raw};
use crate::text::dotnet_path::{get_directory_name, get_file_name, get_file_name_without_extension};
use crate::text::{eq_ignore_case, ignore_case_key};

/// Why a photo gets no sidecar.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TargetRefusal {
    /// A JPEG without a same-name RAW: XMP inside JPEG files is not written yet (plan PR R7).
    LoneJpeg,
    /// DNG, TIFF, PNG, HEIC and every other format are read-only.
    ReadOnlyFormat,
    /// `<base>` is itself an image, so `<base>.xmp` is that image's sidecar.
    SidecarOfAnotherImage,
}

/// Where a change goes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SidecarTarget {
    /// The RAW that owns the sidecar (no sidecar is written once it is gone).
    pub image: PathBuf,
    pub sidecar: PathBuf,
}

fn is_dng(path: &str) -> bool {
    eq_ignore_case(get_extension(path), ".dng")
}

fn is_jpeg(path: &str) -> bool {
    extension_in(JPEG_EXTENSIONS, get_extension(path))
}

/// A proprietary RAW, a JPEG or a video: the only files a sidecar is written for.
fn may_own_sidecar(photo: &str) -> bool {
    is_video_path(photo) || ((is_sidecar_owning_raw(photo) || is_jpeg(photo)) && !is_dng(photo))
}

/// What the sidecar of `photo`, whose base name is `base`, is named after: a video keeps its extension.
fn sidecar_stem<'a>(photo: &'a str, base: &'a str) -> &'a str {
    if is_video_path(photo) {
        get_file_name(photo)
    } else {
        base
    }
}

/// The folder and base name of `photo`; `None` when it has no folder or no name.
fn folder_and_base(photo: &str) -> Option<(PathBuf, &str)> {
    let base = get_file_name_without_extension(photo);
    match get_directory_name(photo) {
        Some(directory) if !directory.is_empty() && !base.is_empty() => Some((PathBuf::from(directory), base)),
        _ => None,
    }
}

fn sidecar_path(directory: &Path, base: &str) -> PathBuf {
    directory.join(format!("{base}.xmp"))
}

/// The key under which the values of `photo` are remembered: a JPEG and a RAW of one base name share one sidecar, so
/// they share one key; any other file has its own.
pub fn metadata_key(photo: &str) -> String {
    if is_jpeg(photo) || (is_sidecar_owning_raw(photo) && !is_dng(photo)) {
        ignore_case_key(&photo[..photo.len() - get_extension(photo).len()])
    } else {
        ignore_case_key(photo)
    }
}

/// The sidecar of `photo`, asked of the disk now. `Err` when the folder cannot be listed.
pub fn sidecar_target(fs: &dyn FileSystem, photo: &str) -> io::Result<Result<SidecarTarget, TargetRefusal>> {
    if !may_own_sidecar(photo) {
        return Ok(Err(TargetRefusal::ReadOnlyFormat));
    }
    let Some((directory, base)) = folder_and_base(photo) else {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "the photo path has no folder or no name",
        ));
    };
    if is_video_path(photo) {
        return Ok(Ok(SidecarTarget {
            image: PathBuf::from(photo),
            sidecar: sidecar_path(&directory, sidecar_stem(photo, base)),
        }));
    }
    let image = if is_sidecar_owning_raw(photo) {
        PathBuf::from(photo)
    } else {
        let mut raws: Vec<PathBuf> = fs
            .enumerate_files(&directory, &format!("{base}.*"))?
            .into_iter()
            .filter(|entry| {
                entry.to_str().is_some_and(|path| {
                    is_sidecar_owning_raw(path) && eq_ignore_case(get_file_name_without_extension(path), base)
                })
            })
            .collect();
        raws.sort();
        let found_any = !raws.is_empty();
        match raws.into_iter().find(|path| !path.to_str().is_some_and(is_dng)) {
            Some(raw) => raw,
            None if found_any => return Ok(Err(TargetRefusal::ReadOnlyFormat)),
            None => return Ok(Err(TargetRefusal::LoneJpeg)),
        }
    };
    if is_media_base(base) && !fs.get_stored_file_names(&directory.join(base))?.is_empty() {
        return Ok(Err(TargetRefusal::SidecarOfAnotherImage));
    }
    Ok(Ok(SidecarTarget {
        image,
        sidecar: sidecar_path(&directory, base),
    }))
}

/// Why a photo gets no develop settings.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SettingsRefusal {
    /// Not a proprietary RAW: settings are written for those only.
    NotARaw,
    /// Another RAW of the same base name uses the same sidecar.
    SharedSidecar,
    /// `<base>` is itself an image, so `<base>.xmp` is that image's sidecar.
    SidecarOfAnotherImage,
}

/// A proprietary RAW: the only photo develop settings are written for.
pub fn takes_settings(photo: &str) -> bool {
    is_sidecar_owning_raw(photo) && !is_dng(photo)
}

/// The sidecar that takes the develop settings of `photo`, asked of the disk now. Never that of the RAW beside a JPEG.
/// `Err` when the folder cannot be listed.
pub fn settings_target(fs: &dyn FileSystem, photo: &str) -> io::Result<Result<SidecarTarget, SettingsRefusal>> {
    if !takes_settings(photo) {
        return Ok(Err(SettingsRefusal::NotARaw));
    }
    let target = match sidecar_target(fs, photo)? {
        Ok(target) => target,
        Err(TargetRefusal::SidecarOfAnotherImage) => return Ok(Err(SettingsRefusal::SidecarOfAnotherImage)),
        Err(TargetRefusal::LoneJpeg | TargetRefusal::ReadOnlyFormat) => return Ok(Err(SettingsRefusal::NotARaw)),
    };
    if let Some((directory, base)) = folder_and_base(photo) {
        let raws = fs
            .enumerate_files(&directory, &format!("{base}.*"))?
            .into_iter()
            .filter(|entry| {
                entry.to_str().is_some_and(|path| {
                    takes_settings(path) && eq_ignore_case(get_file_name_without_extension(path), base)
                })
            })
            .count();
        if raws > 1 {
            return Ok(Err(SettingsRefusal::SharedSidecar));
        }
    }
    Ok(Ok(target))
}

/// Where a change goes when XMP inside JPEG files may be asked for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MetadataTarget {
    Sidecar(SidecarTarget),
    /// Into the JPEG's own bytes: it has no sidecar it may write.
    Embedded(PathBuf),
    /// A JPEG whose RAW takes the sidecar: both are written.
    Both {
        image: PathBuf,
        sidecar: SidecarTarget,
    },
}

/// [`sidecar_target`], or with `embed_in_jpeg` the JPEG itself as well (beside its RAW's sidecar) or instead (when it
/// gets none: its own bytes are writable whatever the reason). Without it, and for every other file, the answer is
/// that of [`sidecar_target`].
pub fn metadata_target(
    fs: &dyn FileSystem,
    photo: &str,
    embed_in_jpeg: bool,
) -> io::Result<Result<MetadataTarget, TargetRefusal>> {
    let sidecar = sidecar_target(fs, photo)?;
    if !embed_in_jpeg || !is_jpeg(photo) {
        return Ok(sidecar.map(MetadataTarget::Sidecar));
    }
    let image = PathBuf::from(photo);
    Ok(Ok(match sidecar {
        Ok(sidecar) => MetadataTarget::Both { image, sidecar },
        Err(_) => MetadataTarget::Embedded(image),
    }))
}

/// The values in the XMP inside the JPEG `photo`, reading only the head of the file. Nothing is set for another kind
/// of file (it is not opened), a JPEG without XMP or one the parser refuses. `Err` when the file cannot be read.
pub fn read_jpeg_xmp(fs: &dyn FileSystem, photo: &str, names: &LabelNames) -> io::Result<XmpMetadata> {
    if !is_jpeg(photo) {
        return Ok(XmpMetadata::default());
    }
    let mut stream = fs.open_read_shared(Path::new(photo), 4096)?;
    Ok(head_packet(stream.as_mut())?
        .and_then(|packet| read(&packet, names).ok())
        .unwrap_or_default())
}

/// [`read_jpeg_xmp`] for values that are stored: XMP the parser refuses is an `Err` too, not "nothing set".
pub fn try_read_jpeg_xmp(fs: &dyn FileSystem, photo: &str, names: &LabelNames) -> io::Result<XmpMetadata> {
    if !is_jpeg(photo) {
        return Ok(XmpMetadata::default());
    }
    let mut stream = fs.open_read_shared(Path::new(photo), 4096)?;
    match head_packet(stream.as_mut())? {
        Some(packet) => read(&packet, names)
            .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, format!("XMP refused: {error:?}"))),
        None => Ok(XmpMetadata::default()),
    }
}

/// Which sidecar each photo of one folder shows, decided as [`read_photo_sidecar`] decides it but from the file names
/// of the folder alone, so a listing needs no further disk access.
#[derive(Debug)]
pub struct FolderSidecars<'a> {
    /// Every file, by `ignore_case_key`.
    files: HashMap<String, &'a str>,
    /// Base names that have a RAW other than DNG.
    raw_bases: HashSet<String>,
}

impl<'a> FolderSidecars<'a> {
    /// `names`: the names, without the folder, of ALL files of the folder, not of the photos alone.
    pub fn new(names: impl IntoIterator<Item = &'a str>) -> Self {
        let mut files = HashMap::new();
        let mut raw_bases = HashSet::new();
        for name in names {
            if is_sidecar_owning_raw(name) && !is_dng(name) {
                raw_bases.insert(ignore_case_key(get_file_name_without_extension(name)));
            }
            files.insert(ignore_case_key(name), name);
        }
        Self { files, raw_bases }
    }

    /// The listed name of the sidecar that the photo `name` takes its values from.
    pub fn sidecar_of(&self, name: &str) -> Option<&'a str> {
        let base = get_file_name_without_extension(name);
        if base.is_empty() || !may_own_sidecar(name) {
            return None;
        }
        let sidecar = *self
            .files
            .get(&ignore_case_key(&format!("{}.xmp", sidecar_stem(name, base))))?;
        if is_video_path(name) {
            return Some(sidecar);
        }
        if is_jpeg(name) && !self.raw_bases.contains(&ignore_case_key(base)) {
            return None;
        }
        let of_another_image = is_media_base(base) && self.files.contains_key(&ignore_case_key(base));
        (!of_another_image).then_some(sidecar)
    }
}

/// The bytes of the sidecar `photo` shows; `None` when it shows nothing (it has none or gets none). The sidecar is
/// opened first: without one, the folder is never listed. `Err` when the folder or the sidecar cannot be read.
pub fn read_photo_sidecar(fs: &dyn FileSystem, photo: &str) -> io::Result<Option<Vec<u8>>> {
    let mut opened = None;
    if may_own_sidecar(photo)
        && let Some((directory, base)) = folder_and_base(photo)
    {
        match fs.open_read_shared(&sidecar_path(&directory, sidecar_stem(photo, base)), 64 * 1024) {
            Ok(stream) => opened = Some(stream),
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            // Opened again below, once the target is known: a refused photo shows nothing whatever this error says.
            Err(_) => {}
        }
    }
    let Ok(target) = sidecar_target(fs, photo)? else {
        return Ok(None);
    };
    match opened {
        Some(stream) => read_limited(stream).map(Some),
        None => read_bytes(fs, &target.sidecar),
    }
}

/// The bytes of the sidecar a listing named ([`FolderSidecars::sidecar_of`]); the disk is asked nothing else. `Err`
/// when it cannot be read, also when it is gone since the listing: a vanished drive must not pass for "no sidecar".
pub fn read_listed_sidecar(fs: &dyn FileSystem, sidecar: &Path) -> io::Result<Vec<u8>> {
    read_limited(fs.open_read_shared(sidecar, 64 * 1024)?)
}

/// The values in the sidecar of `photo`, read now. Nothing is set when the photo gets no sidecar, has none or has one
/// the parser refuses. `Err` when the folder or the sidecar cannot be read.
pub fn read_photo_xmp(fs: &dyn FileSystem, photo: &str, names: &LabelNames) -> io::Result<XmpMetadata> {
    Ok(read_photo_sidecar(fs, photo)?
        .and_then(|bytes| read(&bytes, names).ok())
        .unwrap_or_default())
}

fn refused_text(error: XmpError) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, error)
}

/// The texts of the sidecar `photo` shows, the first half of [`export_text`]; `None` when it shows none. An export reads
/// them before anything slow, so that a file command cannot take the sidecar away in between.
pub fn export_sidecar_text(fs: &dyn FileSystem, photo: &str) -> io::Result<Option<TextValues>> {
    Ok(export_sidecar(fs, photo)?.map(|(texts, _)| texts))
}

/// [`export_sidecar_text`] with the bytes of the sidecar, for [`export_marks`].
pub fn export_sidecar(fs: &dyn FileSystem, photo: &str) -> io::Result<Option<(TextValues, Vec<u8>)>> {
    let Some(bytes) = read_photo_sidecar(fs, photo)? else {
        return Ok(None);
    };
    let sidecar = read_text(&bytes).map_err(refused_text)?;
    for field in [TextField::Creator, TextField::Copyright, TextField::UsageTerms] {
        if sidecar.is_refused(field) {
            return Err(refused_text(XmpError::UnsupportedValue(property_name(field))));
        }
    }
    Ok(Some((sidecar, bytes)))
}

/// The rating, label and keywords an export of `photo`, whose file holds `source`, can keep: those of the sidecar the
/// photo shows, and only for a photo without one those inside a JPEG. A value removed in the sidecar therefore does not
/// come back from the JPEG. Only `rating`, `label` and `keywords` of the answer are meant to be used.
///
/// `Err` when the sidecar cannot be parsed, or when the keywords of the sidecar or JPEG are in a shape that is not
/// understood: an export that was asked to keep them must not lose them silently. XMP of a JPEG that is refused as a
/// whole gives nothing.
pub fn export_marks(photo: &str, sidecar: Option<&[u8]>, source: &[u8]) -> io::Result<XmpMetadata> {
    // The default names give a label back as the text it was.
    let names = LabelNames::default();
    let values = match sidecar {
        Some(bytes) => read(bytes, &names).map_err(refused_text)?,
        None if is_jpeg(photo) => head_packet(&mut Cursor::new(source))?
            .and_then(|packet| read(&packet, &names).ok())
            .unwrap_or_default(),
        None => XmpMetadata::default(),
    };
    if values.keywords_refused {
        return Err(refused_text(XmpError::UnsupportedValue("dc:subject")));
    }
    Ok(values)
}

/// `sidecar` ([`export_sidecar_text`]) over the XMP in the head of the JPEG `photo`, whose file holds `source`.
pub fn merge_export_text(photo: &str, sidecar: &TextValues, source: &[u8]) -> io::Result<TextValues> {
    let embedded = if is_jpeg(photo) {
        head_packet(&mut Cursor::new(source))?
            .and_then(|packet| read_text(&packet).ok())
            .unwrap_or_default()
    } else {
        TextValues::default()
    };
    let mut texts = TextValues::default();
    for field in EXPORTED {
        if sidecar.is_refused(field) {
            continue;
        }
        let own = sidecar.get(field);
        let values = if own.is_empty() { embedded.get(field) } else { own };
        texts.values[field.index()] = values.to_vec();
    }
    Ok(texts)
}

/// The texts an export of `photo`, whose file holds `source`, keeps: for each field the value of the sidecar the photo
/// shows, and where that has none, the XMP in the head of a JPEG (whatever the JPEG switch says: a star alone makes a
/// sidecar without the texts of the JPEG). City and country are never set.
///
/// `Err` when there is a sidecar that cannot be read or parsed, or whose creator, copyright or usage terms are refused:
/// an export must not lose them silently. A refused title or caption, and XMP of a JPEG that is refused, give nothing.
pub fn export_text(fs: &dyn FileSystem, photo: &str, source: &[u8]) -> io::Result<TextValues> {
    let sidecar = export_sidecar_text(fs, photo)?.unwrap_or_default();
    merge_export_text(photo, &sidecar, source)
}
