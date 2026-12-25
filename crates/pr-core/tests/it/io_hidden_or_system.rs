//! `PhysicalFileSystem::is_hidden_or_system`, which the library scan asks before it walks into a folder. Rust-only, no
//! C# counterpart.
#![cfg(windows)]

use std::fs::OpenOptions;
use std::os::windows::fs::OpenOptionsExt;

use pr_core::abstractions::FileSystem;
use pr_core::io::physical::PhysicalFileSystem;
use pr_test_support::TempRoot;

#[test]
fn only_the_hidden_and_system_attributes_count() {
    const HIDDEN: u32 = 0x2;
    const SYSTEM: u32 = 0x4;
    const NORMAL: u32 = 0x80;
    let temp = TempRoot::new("hidden-or-system");
    let folder = temp.join("folder");
    std::fs::create_dir(&folder).expect("folder");
    let asked = |path: &std::path::Path| PhysicalFileSystem.is_hidden_or_system(path);

    assert!(!asked(&folder).expect("a plain folder"));
    // A file, as the standard library sets attributes only while it creates one.
    for (name, attributes, expected) in [
        ("plain", NORMAL, false),
        ("hidden", HIDDEN, true),
        ("system", SYSTEM, true),
    ] {
        let path = temp.join(name);
        OpenOptions::new()
            .write(true)
            .create_new(true)
            .attributes(attributes)
            .open(&path)
            .expect("file");
        assert_eq!(asked(&path).expect("attributes"), expected, "{name}");
    }
    assert!(asked(&temp.join("missing")).is_err());
}
