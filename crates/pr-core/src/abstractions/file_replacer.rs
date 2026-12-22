//! Rust-only, no C# counterpart (`docs/LIGHTROOM-PLAN.md`, R2): replace a file while keeping what Windows knows
//! about it (ACL, creation time, alternate streams). The Windows implementation is in `pr-platform-win`.

use std::io;
use std::path::Path;

pub trait FileReplacer: Send + Sync {
    /// Whether the existing file is marked read-only.
    fn is_read_only(&self, path: &Path) -> io::Result<bool>;

    /// Put the content of `replacement` under the name of the existing `target`, which keeps its metadata, and leave
    /// the old file as `displaced`. All three are in one folder; `displaced` does not exist.
    ///
    /// On `Err` the old content is still readable, normally as `target`; in one failure mode of Windows
    /// (`ERROR_UNABLE_TO_MOVE_REPLACEMENT_2`) it is only under `displaced`, so the caller must check.
    fn replace(&self, target: &Path, replacement: &Path, displaced: &Path) -> io::Result<()>;
}
