//! Finds the `.xmp` and `.acr` files that sit beside one photo (Rust-only: no C# counterpart, `docs/LIGHTROOM-PLAN.md` R3).
//!
//! The folder is read when the action runs, never taken from the catalog. Ownership of the base-named files
//! (`<base>.xmp`, `<base>.acr`):
//!
//! - a RAW owns them; a JPEG or other image with a same-name RAW in the folder never carries them;
//! - a RAW the app cannot open (`OTHER_RAW_EXTENSIONS`) owns them just the same; when no RAW of that name can be opened,
//!   the image reports them as left behind, as nothing on screen would explain why they stayed;
//! - with no RAW, the images with that base name own them: one image carries them, two or more share them;
//! - two RAWs with one base name share them;
//! - except `<base>.ori` beside `<base>.orf` (Olympus high-res shot: the source frame of the ORF), which owns nothing.
//!
//! `<file>.<ext>.xmp` (for example `IMG_1.CR2.xmp`) belongs to that one photo, and is never the base-named sidecar of an image
//! whose base name is `IMG_1.CR2` while the RAW `IMG_1.CR2` exists. A shared companion is reported with
//! `shared = true` and is never carried.
//!
//! A video carries `<name>.<ext>.xmp` only: the base-named files beside it belong to a photo or to nothing. A video is
//! also a media base: `clip.mp4.xmp` is never the base-named sidecar of `clip.mp4.jpg` while `clip.mp4` exists.

use std::io;
use std::path::Path;

use crate::abstractions::FileSystem;
use crate::catalog::types::{
    JPEG_EXTENSIONS, extension_in, get_extension, is_raw_path, is_supported_with, is_video_path,
};
use crate::text::dotnet_path::{get_directory_name, get_file_name, get_file_name_without_extension};
use crate::text::eq_ignore_case;

use super::types::{Companion, CompanionKind, PhotoCompanions};

/// RAW formats the app does not open (not in `RAW_EXTENSIONS`, which mirrors C#) whose settings Lightroom and other
/// converters also write to `<base>.xmp`. Only used to decide who owns a sidecar.
const OTHER_RAW_EXTENSIONS: &[&str] = &[
    ".3fr", ".ari", ".arq", ".bay", ".cap", ".crw", ".cs1", ".dcr", ".dcs", ".drf", ".erf", ".fff", ".gpr", ".iiq",
    ".k25", ".kdc", ".mdc", ".mef", ".mos", ".mrw", ".nrw", ".ori", ".pef", ".ptx", ".pxn", ".raw", ".rwl", ".rwz",
    ".sr2", ".srf", ".srw", ".x3f",
];

/// A RAW of any known format, whether or not the app can open it.
pub(crate) fn is_sidecar_owning_raw(path: &str) -> bool {
    is_raw_path(path) || extension_in(OTHER_RAW_EXTENSIONS, get_extension(path))
}

/// Whether `path` is the source frame an Olympus high-res shot keeps beside its `.orf`: a by-product of the ORF, so
/// it is no owner of its own while the ORF of the same base name is there.
fn is_orf_by_product(path: &str) -> bool {
    eq_ignore_case(get_extension(path), ".ori")
}

fn is_orf(path: &str) -> bool {
    eq_ignore_case(get_extension(path), ".orf")
}

/// Whether `<base>.xmp` is the sidecar of a file called `base` when that file exists.
pub(crate) fn is_media_base(base: &str) -> bool {
    is_sidecar_owning_raw(base) || is_supported_with(base, false, true) || is_video_path(base)
}

/// Whether a new picture at `target` would be tied to files already in its folder that are not its own: a RAW of the
/// same base name (capture grouping files the two together), a `<base>.xmp` or `<base>.acr` (read as the picture's own),
/// or an orphaned `<target name>.xmp`. `false` for a name that is no picture. Rust-only; asked of the disk.
pub fn stem_is_claimed(file_system: &dyn FileSystem, target: &Path) -> io::Result<bool> {
    let (Some(folder), Some(name)) = (target.parent(), target.file_name().and_then(|name| name.to_str())) else {
        return Ok(false);
    };
    if !is_media_base(name) {
        return Ok(false);
    }
    let stem = get_file_name_without_extension(name);
    let qualified = format!("{name}.xmp");
    Ok(file_system
        .enumerate_files(folder, &format!("{stem}.*"))?
        .iter()
        .filter_map(|entry| entry.file_name().and_then(|entry| entry.to_str()))
        .any(|entry| {
            eq_ignore_case(entry, &qualified)
                || ((is_sidecar_owning_raw(entry) || is_companion_path(entry))
                    && eq_ignore_case(get_file_name_without_extension(entry), stem))
        }))
}

/// Whether a new RAW or DNG at `target` would be paired with a JPEG of the same base name that is already in its folder
/// (capture grouping files one JPEG and one RAW of a name as one photo). Rust-only; asked of the disk.
pub fn jpeg_claims_stem(file_system: &dyn FileSystem, target: &Path) -> io::Result<bool> {
    let (Some(folder), Some(name)) = (target.parent(), target.file_name().and_then(|name| name.to_str())) else {
        return Ok(false);
    };
    if !is_raw_path(name) {
        return Ok(false);
    }
    let stem = get_file_name_without_extension(name);
    Ok(file_system
        .enumerate_files(folder, &format!("{stem}.*"))?
        .iter()
        .filter_map(|entry| entry.file_name().and_then(|entry| entry.to_str()))
        .any(|entry| {
            extension_in(JPEG_EXTENSIONS, get_extension(entry))
                && eq_ignore_case(get_file_name_without_extension(entry), stem)
        }))
}

/// Whether the path has a companion extension (`.xmp` or `.acr`, any letter case). No image has one.
pub fn is_companion_path(path: &str) -> bool {
    let extension = get_extension(path);
    eq_ignore_case(extension, ".xmp") || eq_ignore_case(extension, ".acr")
}

/// What one directory entry is, relative to the photo.
enum Role {
    /// `<base>.xmp` or `<base>.acr`.
    Base(CompanionKind),
    /// `<file>.<ext>.xmp` of the photo itself.
    Qualified,
    /// A RAW with the same base name.
    Raw,
    /// Another supported image with the same base name.
    Image,
}

/// The `.xmp` and `.acr` companions of `photo`, probed on `fs` now. `Err` when the folder cannot be listed (the caller must then
/// not move the photo alone: it cannot tell what would be left behind).
pub fn find_companions(fs: &dyn FileSystem, photo: &str) -> io::Result<PhotoCompanions> {
    find_companions_with_other_raw(fs, photo).map(|(found, _)| found)
}

/// [`find_companions`] and, from the same listing, whether a RAW with the base name of `photo`, other than `photo`
/// itself, is in its folder (`photo` need not be there yet).
pub(crate) fn find_companions_with_other_raw(fs: &dyn FileSystem, photo: &str) -> io::Result<(PhotoCompanions, bool)> {
    let directory = match get_directory_name(photo) {
        Some(directory) if !directory.is_empty() => directory,
        _ => {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "the photo path has no folder",
            ));
        }
    };
    let file_name = get_file_name(photo);
    let base = get_file_name_without_extension(photo);
    if file_name.is_empty() || base.is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "the photo path has no file name",
        ));
    }

    let listing = fs.enumerate_files(Path::new(&directory), &format!("{base}.*"))?;
    let mut result = PhotoCompanions {
        photo: photo.to_owned(),
        ..PhotoCompanions::default()
    };

    let mut base_xmp = Vec::new();
    let mut base_acr = Vec::new();
    let mut qualified = Vec::new();
    // Distinct files that could own the base-named companions; the photo counts even if it is gone from the listing.
    let mut raws: Vec<String> = Vec::new();
    let mut images: Vec<String> = Vec::new();
    let mut own_seen = false;
    let mut other_raw = false;

    for entry in &listing {
        let Some(path) = entry.to_str() else {
            result.unresolved.push(entry.to_string_lossy().into_owned());
            continue;
        };
        let Some(role) = classify(path, base, file_name) else {
            continue;
        };
        match role {
            Role::Base(CompanionKind::Xmp) => base_xmp.push(path.to_owned()),
            Role::Base(CompanionKind::Acr) => base_acr.push(path.to_owned()),
            Role::Qualified => qualified.push(path.to_owned()),
            Role::Raw => {
                let own = eq_ignore_case(get_file_name(path), file_name);
                own_seen |= own;
                other_raw |= !own && !(is_orf(photo) && is_orf_by_product(path));
                raws.push(path.to_owned());
            }
            Role::Image => {
                own_seen |= eq_ignore_case(get_file_name(path), file_name);
                images.push(path.to_owned());
            }
        }
    }
    // `<file>.<ext>.xmp` of ANOTHER image is not our `<base>.xmp`: with a photo `IMG_1.cr2.jpg` the file `IMG_1.cr2.xmp` is the
    // sidecar of the image `IMG_1.cr2` when that image exists. The answer comes from a folder listing of that exact name, never
    // from a stat: `PhysicalFileSystem::try_get_file_stat` answers `Ok(None)` for a file it cannot inspect (access denied), and
    // "not there" would carry the sidecar of another photo. A listing that fails is `Err`.
    // Only `.xmp` has a `<file>.<ext>` form; `IMG_1.cr2.acr` is the `<base>.acr` of `IMG_1.cr2.jpg` and nothing else.
    if is_media_base(base) && !fs.get_stored_file_names(&Path::new(&directory).join(base))?.is_empty() {
        base_xmp.clear();
    }
    if !own_seen {
        if is_sidecar_owning_raw(photo) {
            raws.push(photo.to_owned());
        } else if is_supported_with(photo, false, true) {
            images.push(photo.to_owned());
        }
    }

    let orf_owns = raws.iter().any(|raw| is_orf(raw));
    if orf_owns {
        raws.retain(|raw| !is_orf_by_product(raw));
    }

    // Who owns the base-named files: every RAW of that name, else every other image of that name.
    let (carries_base, shared) = if is_video_path(photo) {
        (false, false)
    } else if is_sidecar_owning_raw(photo) {
        (!(orf_owns && is_orf_by_product(photo)), raws.len() > 1)
    } else if raws.is_empty() {
        (is_supported_with(photo, false, true), images.len() > 1)
    } else if raws.iter().any(|raw| is_raw_path(raw)) {
        (false, false)
    } else {
        // Listed as shared, so never carried and always reported.
        (true, true)
    };

    if carries_base {
        push_resolved(&mut result, base_xmp, CompanionKind::Xmp, shared, photo);
        push_resolved(&mut result, base_acr, CompanionKind::Acr, shared, photo);
    }
    push_resolved(&mut result, qualified, CompanionKind::Xmp, false, photo);
    Ok((result, other_raw))
}

/// Rust-only (R4c): whether `<base>.xmp` / `<base>.acr` of `photo`, a name about to be taken, would be that photo's
/// alone. `leaving` are the photos that give up their names in the same action. The ownership rules are those of
/// [`find_companions`].
pub fn would_own_base(fs: &dyn FileSystem, photo: &str, leaving: &[String]) -> io::Result<bool> {
    let directory = get_directory_name(photo).unwrap_or_default();
    let file_name = get_file_name(photo);
    let base = get_file_name_without_extension(photo);
    // `<base>` is itself an image or a video: `<base>.xmp` is its sidecar.
    if is_media_base(base) && !fs.get_stored_file_names(&Path::new(&directory).join(base))?.is_empty() {
        return Ok(false);
    }
    let photo_is_raw = is_sidecar_owning_raw(photo);
    for entry in fs.enumerate_files(Path::new(&directory), &format!("{base}.*"))? {
        let Some(path) = entry.to_str() else {
            return Ok(false);
        };
        if leaving
            .iter()
            .any(|old| eq_ignore_case(get_file_name(old), get_file_name(path)))
        {
            continue;
        }
        match classify(path, base, file_name) {
            Some(Role::Raw) if is_orf(photo) && is_orf_by_product(path) => {}
            Some(Role::Raw) => return Ok(false),
            Some(Role::Image) if !photo_is_raw => return Ok(false),
            _ => {}
        }
    }
    Ok(true)
}

/// Adds the one file of a kind; two spellings of the same name are ambiguous and go to `unresolved`.
fn push_resolved(result: &mut PhotoCompanions, paths: Vec<String>, kind: CompanionKind, shared: bool, photo: &str) {
    let mut paths: Vec<String> = paths.into_iter().filter(|path| !eq_ignore_case(path, photo)).collect();
    match paths.len() {
        0 => {}
        1 => result.companions.push(Companion {
            path: paths.remove(0),
            kind,
            shared,
        }),
        _ => result.unresolved.append(&mut paths),
    }
}

fn classify(path: &str, base: &str, file_name: &str) -> Option<Role> {
    let name = get_file_name(path);
    let stem = get_file_name_without_extension(path);
    let extension = get_extension(path);
    let kind = if eq_ignore_case(extension, ".xmp") {
        Some(CompanionKind::Xmp)
    } else if eq_ignore_case(extension, ".acr") {
        Some(CompanionKind::Acr)
    } else {
        None
    };
    match kind {
        Some(kind) if eq_ignore_case(stem, base) => Some(Role::Base(kind)),
        Some(CompanionKind::Xmp) if eq_ignore_case(stem, file_name) => Some(Role::Qualified),
        Some(_) => None,
        None if !eq_ignore_case(stem, base) => None,
        None if is_sidecar_owning_raw(name) => Some(Role::Raw),
        None if is_supported_with(name, false, true) => Some(Role::Image),
        None => None,
    }
}

#[cfg(test)]
mod tests {
    use pr_test_support::TempRoot;

    use super::*;
    use crate::io::physical::PhysicalFileSystem;

    /// The rule of the former separate `has_other_raw`, which listed the folder a second time.
    fn other_raw_by_its_own_listing(fs: &dyn FileSystem, photo: &str) -> bool {
        let directory = get_directory_name(photo).unwrap_or_default();
        let file_name = get_file_name(photo);
        let base = get_file_name_without_extension(photo);
        let listing = fs.enumerate_files(Path::new(&directory), &format!("{base}.*")).unwrap();
        listing.iter().filter_map(|entry| entry.to_str()).any(|path| {
            matches!(classify(path, base, file_name), Some(Role::Raw))
                && !eq_ignore_case(get_file_name(path), file_name)
                && !(is_orf(photo) && is_orf_by_product(path))
        })
    }

    #[test]
    fn find_companions_with_other_raw_answers_as_the_two_separate_listings_did() {
        let cases: &[(&[&str], &str, bool)] = &[
            (&["a.jpg", "a.xmp"], "a.jpg", false),
            (&["a.cr2", "a.xmp"], "a.cr2", false),
            (&["a.cr2", "a.jpg", "a.xmp"], "a.jpg", true),
            (&["a.cr2", "a.jpg", "a.xmp"], "a.cr2", false),
            (&["a.orf", "a.ori", "a.xmp"], "a.orf", false),
            (&["a.orf", "a.ori", "a.xmp"], "a.ori", true),
            (&["a.orf", "a.ori", "a.cr2", "a.xmp"], "a.orf", true),
            (&["a.cr2", "a.dng", "a.jpg", "a.xmp", "a.acr"], "a.cr2", true),
            (&["a.jpg", "a.jpg.xmp", "a.nef"], "a.jpg", true),
            (&["a.pef", "a.jpg", "a.xmp"], "a.jpg", true),
            (&["a.nef"], "a.jpg", true),
            (&["a.xmp"], "a.cr2", false),
            (&["A.CR2"], "a.cr2", false),
            (&["a.ori"], "a.orf", false),
            (&["a.ori"], "a.jpg", true),
            (&["ab.cr2", "a.b.cr2"], "a.jpg", false),
        ];
        for &(files, photo, expected) in cases {
            let root = TempRoot::new("companions-other-raw");
            for file in files {
                std::fs::write(root.path().join(file), b"x").unwrap();
            }
            let photo = root.path().join(photo).to_string_lossy().into_owned();

            let (found, other_raw) = find_companions_with_other_raw(&PhysicalFileSystem, &photo).unwrap();

            assert_eq!(other_raw, expected, "{files:?} {photo}");
            assert_eq!(
                other_raw,
                other_raw_by_its_own_listing(&PhysicalFileSystem, &photo),
                "{files:?} {photo}"
            );
            assert_eq!(found, find_companions(&PhysicalFileSystem, &photo).unwrap());
        }
    }

    // A case-sensitive folder can hold `a.xmp` and `A.XMP`; the in-memory file system cannot, so the resolver is tested directly.
    #[test]
    fn push_resolved_two_spellings_are_unresolved_not_carried() {
        let mut result = PhotoCompanions::default();
        let paths = vec![r"C:\f\a.xmp".to_owned(), r"C:\f\A.XMP".to_owned()];
        push_resolved(&mut result, paths, CompanionKind::Xmp, false, r"C:\f\a.cr2");
        assert!(result.companions.is_empty());
        assert_eq!(result.unresolved, [r"C:\f\a.xmp", r"C:\f\A.XMP"]);
    }

    #[test]
    fn push_resolved_one_path_is_kept_and_the_photo_itself_is_dropped() {
        let mut result = PhotoCompanions::default();
        push_resolved(
            &mut result,
            vec![r"C:\f\a.xmp".to_owned()],
            CompanionKind::Xmp,
            true,
            r"C:\f\a.cr2",
        );
        assert_eq!(result.companions.len(), 1);
        assert!(result.companions[0].shared);
        let mut own = PhotoCompanions::default();
        push_resolved(
            &mut own,
            vec![r"C:\f\A.CR2".to_owned()],
            CompanionKind::Xmp,
            false,
            r"C:\f\a.cr2",
        );
        assert!(own.companions.is_empty());
    }
}
