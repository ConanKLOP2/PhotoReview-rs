//! Rust-only, no C# counterpart: which files would be downloaded by opening them. The app and the assistant server ask
//! before they open a photo only to judge a text.

use std::path::Path;

/// `FILE_ATTRIBUTE_OFFLINE`, `FILE_ATTRIBUTE_RECALL_ON_OPEN` and `FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS`.
const CLOUD_ONLY: u32 = 0x1000 | 0x0004_0000 | 0x0040_0000;

/// Reads the attributes only, which does not download the file.
#[must_use]
pub fn cloud_only(path: &Path) -> bool {
    std::fs::symlink_metadata(path).is_ok_and(|metadata| is_cloud_only(attributes(&metadata)))
}

#[cfg(windows)]
fn attributes(metadata: &std::fs::Metadata) -> u32 {
    std::os::windows::fs::MetadataExt::file_attributes(metadata)
}

#[cfg(not(windows))]
fn attributes(_metadata: &std::fs::Metadata) -> u32 {
    0
}

fn is_cloud_only(attributes: u32) -> bool {
    attributes & CLOUD_ONLY != 0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_cloud_attribute_marks_a_file_and_ordinary_ones_do_not() {
        for attribute in [0x1000, 0x0004_0000, 0x0040_0000] {
            assert!(is_cloud_only(attribute | 0x20), "{attribute:#x}");
        }
        // Read-only, hidden, system, archive, normal, reparse point.
        assert!(!is_cloud_only(0x1 | 0x2 | 0x4 | 0x20 | 0x80 | 0x400));
    }
}
