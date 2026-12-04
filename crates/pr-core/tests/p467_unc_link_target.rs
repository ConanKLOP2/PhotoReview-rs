//! P-467 item (2): a symlink whose final target is a UNC path. The OS answers `\\?\UNC\server\share\...`; the resolver
//! must return `\\server\share\...`, never `UNC\server\share\...` made absolute against the current directory. This
//! differs from the .NET source, which cuts four characters too (ADR-D-2026-12-04-unc-link-target, PARITY
//! `X-p467-unc-link-target`). The OS answer is injected through `final_link_target_for_tests`, so no disk, link or
//! share is touched. There is no C# test to mirror.
#![cfg(windows)]

use std::path::PathBuf;

use pr_core::io::physical::final_link_target_for_tests;

/// The resolved target of `link` when the OS canonicalisation answers `canonical`.
fn resolve(link: &str, canonical: &str) -> String {
    final_link_target_for_tests(link, &mut |_| Ok(PathBuf::from(canonical)), &mut |_| {
        panic!("no manual walk for a reachable target")
    })
    .unwrap()
}

#[test]
fn final_link_target_unc_target_returns_the_unc_path() {
    assert_eq!(
        resolve(r"C:\l\link", r"\\?\UNC\server\share\photos"),
        r"\\server\share\photos"
    );
}

#[test]
fn final_link_target_unc_target_of_a_link_on_a_share_returns_the_unc_path() {
    assert_eq!(
        resolve(r"\\host\pics\link", r"\\?\UNC\server\share\a b\x.jpg"),
        r"\\server\share\a b\x.jpg"
    );
}

#[test]
fn final_link_target_extended_link_keeps_the_extended_unc_spelling() {
    assert_eq!(
        resolve(r"\\?\C:\l\link", r"\\?\UNC\server\share\photos"),
        r"\\?\UNC\server\share\photos"
    );
}
