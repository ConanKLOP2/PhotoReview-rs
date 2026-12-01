//! Rust-only: the appearance start-up step is on by default (the real run) and a test can turn it off.

use pr_shell::startup::options::ShellStartupOptions;

#[test]
fn apply_appearance_defaults_to_true() {
    assert!(ShellStartupOptions::default().apply_appearance);
}
