//! Sidecar files on disk: the document a new one starts from, byte I/O and the backup store.
//!
//! Rust-only, no C# counterpart (`docs/LIGHTROOM-PLAN.md`, R2).

use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};

use crate::abstractions::{FileReplacer, FileSystem, ReadSeek};
use crate::io::physical::new_guid_n;
use crate::session::store::sha256;

use super::xmp_read::MAX_XMP_BYTES;

/// What a new sidecar starts from; the change is then patched into it like into any other document.
pub(super) const TEMPLATE: &str = "<?xpacket begin=\"\u{feff}\" id=\"W5M0MpCehiHzreSzNTczkc9d\"?>\r
<x:xmpmeta xmlns:x=\"adobe:ns:meta/\">\r
 <rdf:RDF xmlns:rdf=\"http://www.w3.org/1999/02/22-rdf-syntax-ns#\">\r
  <rdf:Description rdf:about=\"\"\r
    xmlns:xmp=\"http://ns.adobe.com/xap/1.0/\"\r
    xmlns:xmpDM=\"http://ns.adobe.com/xmp/1.0/DynamicMedia/\"\r
    xmp:MetadataDate=\"1970-01-01T00:00:00Z\">\r
  </rdf:Description>\r
 </rdf:RDF>\r
</x:xmpmeta>\r
<?xpacket end=\"w\"?>";

/// Only `.xmp` files are ever written.
pub fn is_sidecar_path(path: &Path) -> bool {
    path.extension()
        .is_some_and(|extension| extension.eq_ignore_ascii_case("xmp"))
}

/// What `stream` holds, at most one byte more than [`MAX_XMP_BYTES`]: an oversized file is refused by the parser and
/// never loaded whole.
pub(super) fn read_limited(stream: Box<dyn ReadSeek>) -> io::Result<Vec<u8>> {
    read_limited_to(stream, MAX_XMP_BYTES)
}

/// What `stream` holds, at most one byte more than `max`.
fn read_limited_to(stream: Box<dyn ReadSeek>, max: usize) -> io::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    stream.take((max as u64).saturating_add(1)).read_to_end(&mut bytes)?;
    Ok(bytes)
}

/// The bytes of a file, `None` when there is none ([`read_limited`]).
pub(super) fn read_bytes(file_system: &dyn FileSystem, path: &Path) -> io::Result<Option<Vec<u8>>> {
    read_up_to(file_system, path, MAX_XMP_BYTES)
}

/// [`read_bytes`] with another bound: at most one byte more than `max`.
pub(super) fn read_up_to(file_system: &dyn FileSystem, path: &Path, max: usize) -> io::Result<Option<Vec<u8>>> {
    let stream = match file_system.open_read_shared(path, 64 * 1024) {
        Ok(stream) => stream,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };
    read_limited_to(stream, max).map(Some)
}

/// The longest file name NTFS takes, in UTF-16 units.
const MAX_NAME_UNITS: usize = 255;

/// `<path>.<32 hex>.<extension>`: a new name in the same folder. A name too long for that suffix is cut before its
/// last two extensions (`.jpg.xmp`, which say what a kept file holds); the 32 hex keep it unique.
pub(super) fn side_path(path: &Path, extension: &str) -> PathBuf {
    let suffix = format!(".{}.{extension}", new_guid_n());
    let units = |text: &str| text.encode_utf16().count();
    let name = path.file_name().map(|name| name.to_string_lossy()).unwrap_or_default();
    let room = MAX_NAME_UNITS.saturating_sub(suffix.len());
    if units(&name) <= room {
        let mut whole = path.as_os_str().to_owned();
        whole.push(suffix);
        return PathBuf::from(whole);
    }
    let start = name
        .rmatch_indices('.')
        .take(2)
        .map(|(at, _)| at)
        .filter(|&at| at > 0 && units(&name[at..]) < room / 2)
        .last()
        .unwrap_or(name.len());
    let (stem, rest) = name.split_at(start);
    let mut left = room.saturating_sub(units(rest));
    let mut short: String = stem
        .chars()
        .take_while(|c| {
            let fits = c.len_utf16() <= left;
            left = left.saturating_sub(c.len_utf16());
            fits
        })
        .collect();
    short.push_str(rest);
    short.push_str(&suffix);
    path.with_file_name(short)
}

/// Delete a file this module created; one retry, then it is left behind.
pub(super) fn discard(file_system: &dyn FileSystem, path: &Path) {
    if file_system.delete(path).is_err() {
        let _ = file_system.delete(path);
    }
}

/// Create `path` (which must not exist) with `bytes`, flushed to disk. Nothing is left behind on failure.
pub(super) fn write_new(file_system: &dyn FileSystem, path: &Path, bytes: &[u8]) -> io::Result<()> {
    let result = (|| {
        let mut stream = file_system.open_append(path, true)?;
        stream.write_all(bytes)?;
        stream.flush()?;
        if let Some(file) = stream.as_file_mut() {
            file.sync_all()?;
        }
        Ok(())
    })();
    if result.is_err() {
        discard(file_system, path);
    }
    result
}

/// Longest part of the sidecar name kept in a backup name (in characters).
const BACKUP_STEM_CHARS: usize = 80;

/// With a [`BackupUsage`] the folder is listed again after this many saves, to see what others put there.
const RELIST_EVERY: u32 = 64;

/// What the backup folder held at its last listing plus what was saved since, shared by the stores of one folder.
#[derive(Debug, Default)]
pub struct BackupUsage(Mutex<Usage>);

#[derive(Debug, Default)]
struct Usage {
    /// `None`: not known, the next save lists the folder.
    total: Option<u64>,
    saves: u32,
}

/// Copies of sidecars as they were before a change, one per content hash and sidecar name:
/// `<32 hex of SHA-256>-<name>.xmp`, with `<same>.path` listing where that content came from.
pub struct BackupStore {
    file_system: Arc<dyn FileSystem>,
    directory: PathBuf,
    cap_bytes: u64,
    usage: Option<Arc<BackupUsage>>,
}

impl std::fmt::Debug for BackupStore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("BackupStore")
            .field("directory", &self.directory)
            .field("cap_bytes", &self.cap_bytes)
            .finish_non_exhaustive()
    }
}

impl BackupStore {
    pub fn new(file_system: Arc<dyn FileSystem>, directory: PathBuf, cap_bytes: u64) -> Self {
        Self {
            file_system,
            directory,
            cap_bytes,
            usage: None,
        }
    }

    /// List the folder only when the cap may be reached (and after every 64 saves), then trim it to 5 % under
    /// the cap. Without this, every save lists it and trims it to the cap.
    #[must_use]
    pub fn with_usage(mut self, usage: Arc<BackupUsage>) -> Self {
        self.usage = Some(usage);
        self
    }

    /// Store `bytes`, the content of `original`, then drop the oldest backups above the cap (never this one).
    pub fn save(&self, replacer: &dyn FileReplacer, original: &Path, bytes: &[u8]) -> io::Result<PathBuf> {
        let file_system = self.file_system.as_ref();
        file_system.create_directory(&self.directory)?;
        let hash: String = sha256(bytes).iter().take(16).map(|b| format!("{b:02x}")).collect();
        let stem: String = original
            .file_stem()
            .map(|stem| stem.to_string_lossy().chars().take(BACKUP_STEM_CHARS).collect())
            .unwrap_or_default();
        let backup = self.directory.join(format!("{hash}-{stem}.xmp"));

        // Written again when it exists, so that its age is that of the latest edit. An existing copy is swapped, never
        // deleted first: it may be the only old content of another sidecar.
        let temp = side_path(&backup, "tmp");
        write_new(file_system, &temp, bytes)?;
        let moved = if file_system.file_exists(&backup) {
            let displaced = side_path(&backup, "old");
            let swapped = replacer.replace(&backup, &temp, &displaced);
            if swapped.is_ok() {
                discard(file_system, &displaced);
            } else if !file_system.file_exists(&backup) {
                // On failure it stays under `displaced`, which is not deleted.
                let _ = file_system.move_file(&displaced, &backup);
            }
            swapped
        } else {
            file_system.move_file(&temp, &backup)
        };
        if let Err(error) = moved {
            discard(file_system, &temp);
            // The same content is stored already (an earlier edit, or another process).
            if read_bytes(file_system, &backup)?.as_deref() != Some(bytes) {
                return Err(error);
            }
        }

        self.note_origin(&backup, original)?;
        // A full folder that cannot be pruned must not stop an edit whose backup is already safe.
        self.trim(&backup, bytes.len() as u64);
        Ok(backup)
    }

    fn note_origin(&self, backup: &Path, original: &Path) -> io::Result<()> {
        let list = backup.with_extension("path");
        let original = original.to_string_lossy();
        let mut text = match self.file_system.read_all_text(&list) {
            Ok(text) => text,
            Err(error) if error.kind() == io::ErrorKind::NotFound => String::new(),
            Err(error) => return Err(error),
        };
        if text.lines().any(|line| line == original) {
            return Ok(());
        }
        text.push_str(&original);
        text.push('\n');
        self.file_system.write_all_text_atomic(&list, &text, true)
    }

    /// [`prune`](Self::prune) after a save of `added` bytes, when it is due.
    fn trim(&self, keep: &Path, added: u64) {
        let Some(usage) = &self.usage else {
            let _ = self.prune(keep, self.cap_bytes);
            return;
        };
        let mut usage = usage.0.lock().unwrap_or_else(PoisonError::into_inner);
        // A backup written again is counted twice, which only brings the next listing forward.
        usage.total = usage.total.map(|total| total.saturating_add(added));
        usage.saves = usage.saves.saturating_add(1);
        if usage.saves < RELIST_EVERY && usage.total.is_some_and(|total| total <= self.cap_bytes) {
            return;
        }
        usage.total = self.prune(keep, self.cap_bytes - self.cap_bytes / 20).ok();
        usage.saves = 0;
    }

    /// When the folder holds more than the cap, delete the oldest backups down to `target` bytes, never `keep`.
    /// Returns what is left.
    fn prune(&self, keep: &Path, target: u64) -> io::Result<u64> {
        let mut backups =
            self.file_system
                .enumerate_files_with_stat(&self.directory, &|path| is_sidecar_path(path), &mut |_| {})?;
        let length = |stat: &Option<crate::abstractions::FileStat>| stat.map_or(0, |stat| stat.length);
        let mut total = backups
            .iter()
            .fold(0u64, |total, (_, stat)| total.saturating_add(length(stat)));
        if total <= self.cap_bytes {
            return Ok(total);
        }
        backups.sort_by(|a, b| (a.1.map(|s| s.last_write_utc), &a.0).cmp(&(b.1.map(|s| s.last_write_utc), &b.0)));
        for (path, stat) in backups {
            if total <= target {
                break;
            }
            if path.file_name() == keep.file_name() {
                continue;
            }
            self.file_system.delete(&path)?;
            self.file_system.delete(&path.with_extension("path"))?;
            total = total.saturating_sub(length(&stat));
        }
        Ok(total)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pr_test_support::TempRoot;

    #[test]
    fn side_path_of_a_name_at_the_limit_can_be_created() {
        let root = TempRoot::new("side");
        // 251 UTF-16 units, a surrogate pair among them: valid on NTFS, with no room for a suffix.
        let name = format!("{}\u{1F4F7}{}.jpg.xmp", "a".repeat(120), "b".repeat(121));
        assert_eq!(name.encode_utf16().count(), 251);
        let target = root.path().join(&name);
        std::fs::write(&target, b"x").expect("the name itself is valid");

        let (first, second) = (side_path(&target, "tmp"), side_path(&target, "old"));

        for side in [&first, &second] {
            std::fs::write(side, b"y").expect("side file");
            assert_eq!(side.parent(), target.parent());
        }
        // The extensions of the target stay: a kept JPEG is recognised by them.
        assert!(first.to_string_lossy().contains(".xmp."), "{first:?}");
        assert_ne!(side_path(&target, "tmp"), first);
    }
}
