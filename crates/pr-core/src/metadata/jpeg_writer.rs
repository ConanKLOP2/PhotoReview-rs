//! Write one metadata change into the XMP inside a JPEG, with the guarantees of the sidecar writer.
//!
//! Rust-only, no C# counterpart (`docs/LIGHTROOM-PLAN.md`, R7; ADR-D-2026-12-22).
//!
//! The whole file is read, patched ([`patch_jpeg`]) and checked ([`verify_jpeg_patch`]); the old XMP packet is backed
//! up; then the swap, the put-back of another program's save and the recovery are those of `writer.rs`. The photo is
//! only ever replaced as a whole, and a file of another program is never deleted. A process that dies can leave
//! `<name>.jpg.<hex>.tmp` (the photo is untouched) or `<name>.jpg.<hex>.old` (the whole old photo).

use std::io::{self, Cursor};
use std::path::Path;

use crate::abstractions::FileStat;
use crate::catalog::types::{JPEG_EXTENSIONS, extension_in, get_extension};
use crate::edit::store::{Fingerprint, identify};

use super::jpeg_xmp::{JpegXmpError, jpeg_packet, patch_jpeg, verify_jpeg_patch};
use super::model::{LabelNames, XmpChange};
use super::sidecar::read_up_to;
use super::text_fields::TextValues;
use super::writer::{
    ATTEMPTS, Kind, LockedWriter, Replaced, SidecarError, SidecarWriter, WriteOutcome, held, permitted, restoring,
};
use super::xmp_text::read_text;

/// Larger files, old or new, are refused: the whole file is held in memory.
pub const MAX_JPEG_FILE_BYTES: usize = 256 * 1024 * 1024;

/// The stat of a photo before and after a write that changed it, for whoever keyed something by the old one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Restamp {
    pub before: FileStat,
    pub after: FileStat,
}

/// The fingerprint `edits.json` knows the picture in `bytes` by.
fn picture_of(bytes: &[u8]) -> io::Result<Fingerprint> {
    identify(&mut Cursor::new(bytes)).map(|identity| identity.fingerprint)
}

impl SidecarWriter {
    /// [`write_replacing`](Self::write_replacing) for the XMP inside the JPEG `image`. The outcome is `Unchanged` or
    /// `Updated`, never `Created`: a file without XMP gets a segment.
    pub fn write_jpeg_replacing(
        &self,
        image: &Path,
        change: &XmpChange,
        names: &LabelNames,
        expected: Option<&XmpChange>,
    ) -> Result<(WriteOutcome, Replaced), SidecarError> {
        self.write_jpeg_stamped(image, change, names, expected)
            .map(|(outcome, replaced, _)| (outcome, replaced))
    }

    /// [`write_jpeg_replacing`](Self::write_jpeg_replacing) that also says what the file's size and write time were and
    /// are. The [`Restamp`] is `None` when nothing was written or the new stat could not be read.
    pub fn write_jpeg_stamped(
        &self,
        image: &Path,
        change: &XmpChange,
        names: &LabelNames,
        expected: Option<&XmpChange>,
    ) -> Result<(WriteOutcome, Replaced, Option<Restamp>), SidecarError> {
        self.locked()?.write_jpeg_stamped(image, change, names, expected)
    }

    fn jpeg_held(
        &self,
        image: &Path,
        change: &XmpChange,
        names: &LabelNames,
        expected: Option<&XmpChange>,
    ) -> Result<(WriteOutcome, Replaced, Option<Restamp>), SidecarError> {
        if !extension_in(JPEG_EXTENSIONS, get_extension(&image.to_string_lossy())) {
            return Err(JpegXmpError::NotJpeg.into());
        }
        let kind = Kind::Jpeg {
            max_bytes: self.max_jpeg_bytes,
        };
        let file_system = self.file_system.as_ref();
        for _ in 0..ATTEMPTS {
            if !file_system.file_exists(image) {
                return Err(SidecarError::ImageMissing);
            }
            let target = self.stored_path(image)?;
            let Some(before) = file_system.get_file_stat(&target) else {
                return Err(SidecarError::ImageMissing);
            };
            let Some(old) = read_up_to(file_system, &target, self.max_jpeg_bytes)? else {
                return Err(SidecarError::ImageMissing);
            };
            // Saved while it was read: the stat does not describe these bytes.
            if file_system.get_file_stat(&target) != Some(before) {
                continue;
            }
            if old.len() > self.max_jpeg_bytes {
                return Err(JpegXmpError::FileTooLarge.into());
            }
            let packet = jpeg_packet(&old)?;
            let (change, held_back) = permitted(change, || match packet {
                Some(packet) => read_text(packet),
                None => Ok(TextValues::default()),
            })?;
            let before_value = held(packet, &change)?;
            if let Some(expected) = expected
                && (packet.is_none() || !before_value.is(expected, names))
            {
                return Err(SidecarError::NotExpected);
            }
            if self.replacer.is_read_only(&target)? {
                return Err(SidecarError::ReadOnly);
            }
            let date = self.clock.utc_now().to_json();
            let Some(new) = patch_jpeg(&old, &change, names, &date)? else {
                if held_back {
                    return Err(SidecarError::HeldBack);
                }
                return Ok((WriteOutcome::Unchanged, Replaced::Nothing, None));
            };
            // A file over the limit could not be read back, and no later change or undo would take it.
            if new.len() > self.max_jpeg_bytes {
                return Err(JpegXmpError::FileTooLarge.into());
            }
            verify_jpeg_patch(&old, &new)?;
            // An edit of the photo is found again by its image data; a packet behind its start would lose it.
            if picture_of(&old)? != picture_of(&new)? {
                return Err(JpegXmpError::WouldChangePicture.into());
            }
            let new_value = match jpeg_packet(&new)? {
                Some(packet) => held(Some(packet), &change)?,
                None => return Err(JpegXmpError::Unverified.into()),
            };
            if !new_value.is(&change, names) {
                return Err(JpegXmpError::Unverified.into());
            }
            // Only the packet: the rest of the file is the same before and after, and a photo would not fit the cap.
            if let Some(packet) = packet {
                self.backups
                    .save(self.replacer.as_ref(), &target, packet)
                    .map_err(SidecarError::Backup)?;
            }
            let length = u64::try_from(new.len()).unwrap_or(u64::MAX);
            if self.commit(kind, image, &target, &old, new)?.is_some() {
                let restamp = file_system
                    .get_file_stat(&target)
                    .filter(|after| after.length == length)
                    .map(|after| Restamp { before, after });
                return Ok((WriteOutcome::Updated, restoring(&change, &before_value, names), restamp));
            }
        }
        Err(SidecarError::Changed)
    }
}

impl LockedWriter<'_> {
    /// [`SidecarWriter::write_jpeg_stamped`] under the lock already held.
    pub fn write_jpeg_stamped(
        &self,
        image: &Path,
        change: &XmpChange,
        names: &LabelNames,
        expected: Option<&XmpChange>,
    ) -> Result<(WriteOutcome, Replaced, Option<Restamp>), SidecarError> {
        self.writer.jpeg_held(image, change, names, expected)
    }
}
