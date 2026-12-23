//! Write one metadata change into the XMP inside a JPEG, with the guarantees of the sidecar writer.
//!
//! Rust-only, no C# counterpart (`docs/LIGHTROOM-PLAN.md`, R7; ADR-D-2026-12-22).
//!
//! The whole file is read, patched ([`patch_jpeg`]) and checked ([`verify_jpeg_patch`]); the old XMP packet is backed
//! up; then the swap, the put-back of another program's save and the recovery are those of `writer.rs`. The photo is
//! only ever replaced as a whole, and a file of another program is never deleted. A process that dies can leave
//! `<name>.jpg.<hex>.tmp` (the photo is untouched) or `<name>.jpg.<hex>.old` (the whole old photo).

use std::path::Path;

use crate::catalog::types::{JPEG_EXTENSIONS, extension_in, get_extension};

use super::jpeg_xmp::{JpegXmpError, jpeg_packet, patch_jpeg, verify_jpeg_patch};
use super::model::{LabelNames, XmpChange};
use super::sidecar::read_up_to;
use super::writer::{
    ATTEMPTS, Kind, Replaced, SidecarError, SidecarWriter, WriteOutcome, current_text, restoring, written_text,
};

/// Larger files, old or new, are refused: the whole file is held in memory.
pub const MAX_JPEG_FILE_BYTES: usize = 256 * 1024 * 1024;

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
            let Some(old) = read_up_to(file_system, &target, self.max_jpeg_bytes)? else {
                return Err(SidecarError::ImageMissing);
            };
            if old.len() > self.max_jpeg_bytes {
                return Err(JpegXmpError::FileTooLarge.into());
            }
            let packet = jpeg_packet(&old)?;
            let old_text = match packet {
                Some(packet) => current_text(packet, change)?,
                None => None,
            };
            if let Some(expected) = expected
                && (packet.is_none() || old_text != written_text(expected, names))
            {
                return Err(SidecarError::NotExpected);
            }
            if self.replacer.is_read_only(&target)? {
                return Err(SidecarError::ReadOnly);
            }
            let date = self.clock.utc_now().to_json();
            let Some(new) = patch_jpeg(&old, change, names, &date)? else {
                return Ok((WriteOutcome::Unchanged, Replaced::Nothing));
            };
            // A file over the limit could not be read back, and no later change or undo would take it.
            if new.len() > self.max_jpeg_bytes {
                return Err(JpegXmpError::FileTooLarge.into());
            }
            verify_jpeg_patch(&old, &new)?;
            let new_text = match jpeg_packet(&new)? {
                Some(packet) => current_text(packet, change)?,
                None => return Err(JpegXmpError::Unverified.into()),
            };
            if new_text != written_text(change, names) {
                return Err(JpegXmpError::Unverified.into());
            }
            // Only the packet: the rest of the file is the same before and after, and a photo would not fit the cap.
            if let Some(packet) = packet {
                self.backups
                    .save(self.replacer.as_ref(), &target, packet)
                    .map_err(SidecarError::Backup)?;
            }
            if self.commit(kind, image, &target, &old, new)?.is_some() {
                return Ok((WriteOutcome::Updated, restoring(change, old_text.as_deref(), names)));
            }
        }
        Err(SidecarError::Changed)
    }
}
