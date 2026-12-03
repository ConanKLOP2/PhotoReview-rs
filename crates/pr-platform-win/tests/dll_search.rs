//! `pr_platform_win::dll_search`: after the start-up hardening a DLL in the current directory is not found by its bare
//! name, while absolute-path loads (the vendored decoders) and system COM codecs keep working.
//!
//! Exactly ONE test lives in this binary: it changes process-wide state (current directory, loader search path).

#![cfg(windows)]

use std::path::Path;

use pr_platform_win::dll_search::remove_current_directory_from_dll_search;
use pr_platform_win::wic::availability::native::enumerate_decoders;
use pr_test_support::TempRoot;
use windows::Win32::Foundation::FreeLibrary;
use windows::Win32::System::LibraryLoader::{LOAD_LIBRARY_FLAGS, LoadLibraryExW};
use windows::core::HSTRING;

/// `LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR | LOAD_LIBRARY_SEARCH_DEFAULT_DIRS`, the flags of `pr-libraw` and `pr-turbojpeg`.
const APP_FOLDER_LOAD_FLAGS: u32 = 0x0000_1100;

/// Loads and at once frees `name`; `true` when the loader found it.
fn loads(name: &Path, flags: u32) -> bool {
    let name = HSTRING::from(name.as_os_str());
    // SAFETY: `name` is a NUL-terminated string that outlives the call; the DLL is a copy of the system `version.dll`.
    let Ok(module) = (unsafe { LoadLibraryExW(&name, None, LOAD_LIBRARY_FLAGS(flags)) }) else {
        return false;
    };
    // SAFETY: `module` was returned just above and is freed exactly once.
    unsafe { FreeLibrary(module) }.expect("free");
    true
}

#[test]
fn hardening_drops_the_current_directory_and_keeps_absolute_and_com_loads() {
    let temp = TempRoot::new("dll-search");
    let system_root = std::env::var_os("SystemRoot").expect("SystemRoot");
    let source = Path::new(&system_root).join("System32").join("version.dll");
    let pid = std::process::id();
    // Distinct names: a module already loaded under a name would be returned without any search.
    let before = format!("pr_cwd_before_{pid}.dll");
    let after = format!("pr_cwd_after_{pid}.dll");
    for name in [&before, &after] {
        std::fs::copy(&source, temp.path().join(name)).expect("copy");
    }
    let previous = std::env::current_dir().expect("cwd");
    std::env::set_current_dir(temp.path()).expect("enter temp");

    let found_before = loads(Path::new(&before), 0);
    let hardened = remove_current_directory_from_dll_search().and_then(|()| remove_current_directory_from_dll_search());
    let found_after = loads(Path::new(&after), 0);
    let absolute = loads(&temp.path().join(&after), APP_FOLDER_LOAD_FLAGS);
    let system = loads(Path::new("dwmapi.dll"), 0);
    let codecs = enumerate_decoders();
    std::env::set_current_dir(previous).expect("restore cwd");

    hardened.expect("hardening");
    assert!(
        found_before,
        "control: the default search order includes the current directory"
    );
    assert!(!found_after, "the current directory must no longer be searched");
    assert!(absolute, "absolute-path loads with the decoder flags keep working");
    assert!(system, "system DLLs by bare name keep working");
    assert!(!codecs.expect("WIC enumeration").is_empty());
}
