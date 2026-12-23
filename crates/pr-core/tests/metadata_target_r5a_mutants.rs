//! Mutation-killing tests for `metadata::target` (R5a): a path without a folder or without a base name is an error.

use std::io::ErrorKind;

use pr_core::metadata::sidecar_target;
use pr_test_support::FakeFileSystem;

fn error_kind(photo: &str) -> Option<ErrorKind> {
    sidecar_target(&FakeFileSystem::new(), photo).err().map(|e| e.kind())
}

#[test]
fn a_raw_path_without_a_folder_is_invalid_input() {
    assert_eq!(error_kind("a.cr3"), Some(ErrorKind::InvalidInput));
    assert_eq!(error_kind("a.jpg"), Some(ErrorKind::InvalidInput));
}

#[test]
fn a_raw_path_without_a_base_name_is_invalid_input() {
    assert_eq!(error_kind(r"C:\photos\.cr3"), Some(ErrorKind::InvalidInput));
    assert_eq!(error_kind(r"C:\photos\.jpg"), Some(ErrorKind::InvalidInput));
}

#[test]
fn a_named_raw_in_a_folder_is_not_an_error() {
    assert_eq!(error_kind(r"C:\photos\a.cr3"), None);
}
