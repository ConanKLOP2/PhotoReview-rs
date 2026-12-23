//! Which sidecar a rating, flag or label of one photo is written to.
//!
//! Rust-only, no C# counterpart (`docs/LIGHTROOM-PLAN.md`, R5a; ADR-D-2026-12-22). A proprietary RAW uses
//! `<base>.xmp`; a JPEG with a same-name RAW on disk writes that RAW's sidecar (also when RAW support is off, so the
//! disk is asked, never the catalog); a lone JPEG and every other format are refused.

use std::io;
use std::path::{Path, PathBuf};

use super::model::{LabelNames, XmpMetadata};
use super::sidecar::read_bytes;
use super::xmp_read::read;
use crate::abstractions::FileSystem;
use crate::catalog::types::{JPEG_EXTENSIONS, extension_in, get_extension, is_supported_with};
use crate::file_actions::companions::is_sidecar_owning_raw;
use crate::text::dotnet_path::{get_directory_name, get_file_name_without_extension};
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
    let raw = is_sidecar_owning_raw(photo);
    if (!raw && !is_jpeg(photo)) || is_dng(photo) {
        return Ok(Err(TargetRefusal::ReadOnlyFormat));
    }
    let base = get_file_name_without_extension(photo);
    let directory = match get_directory_name(photo) {
        Some(directory) if !directory.is_empty() && !base.is_empty() => PathBuf::from(directory),
        _ => {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "the photo path has no folder or no name",
            ));
        }
    };
    let image = if raw {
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
    if (is_sidecar_owning_raw(base) || is_supported_with(base, false, true))
        && !fs.get_stored_file_names(&directory.join(base))?.is_empty()
    {
        return Ok(Err(TargetRefusal::SidecarOfAnotherImage));
    }
    let sidecar: &Path = &directory.join(format!("{base}.xmp"));
    Ok(Ok(SidecarTarget {
        image,
        sidecar: sidecar.to_path_buf(),
    }))
}

/// The values in the sidecar of `photo`, read now. Nothing is set when the photo gets no sidecar, has none or has one
/// the parser refuses. `Err` when the folder or the sidecar cannot be read.
pub fn read_photo_xmp(fs: &dyn FileSystem, photo: &str, names: &LabelNames) -> io::Result<XmpMetadata> {
    let Ok(target) = sidecar_target(fs, photo)? else {
        return Ok(XmpMetadata::default());
    };
    Ok(read_bytes(fs, &target.sidecar)?
        .and_then(|bytes| read(&bytes, names).ok())
        .unwrap_or_default())
}
