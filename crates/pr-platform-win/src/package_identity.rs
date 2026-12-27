//! Rust-only, no C# counterpart: whether this process runs inside an app package (MSIX). What such a process writes
//! under `AppData` can go to a private copy of its package.

use windows::Win32::Foundation::APPMODEL_ERROR_NO_PACKAGE;
use windows::Win32::Storage::Packaging::Appx::GetCurrentPackageFullName;

/// Every answer but "no package" counts as packaged.
pub fn is_packaged() -> bool {
    let mut length = 0_u32;
    // SAFETY: a zero length with no buffer only asks for the length, which is written to the live `length`.
    let answer = unsafe { GetCurrentPackageFullName(&mut length, None) };
    answer != APPMODEL_ERROR_NO_PACKAGE
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_test_run_from_a_plain_shell_is_not_packaged() {
        assert!(!super::is_packaged());
    }
}
