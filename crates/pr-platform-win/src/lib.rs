//! Port targets: `PhotoReview.Platform.Windows` (Explorer order, Recycle Bin, `WindowsMemoryProbe`, `WindowsNaturalComparer`,
//! `WindowsDarkTitleBar`, `WindowsLiveOperationRegistry`).

// Rust-only: the worker process of the local AI tools.
#[cfg(windows)]
pub mod ai_process;

#[cfg(windows)]
pub(crate) mod explorer_com_interop;

#[cfg(windows)]
pub(crate) mod explorer_native_view;

#[cfg(windows)]
pub(crate) mod explorer_window_selector;

#[cfg(windows)]
pub(crate) mod instance_keys;

#[cfg(windows)]
pub(crate) mod forward_pipe;

#[cfg(windows)]
pub mod forward_server;

#[cfg(windows)]
pub mod forward_client;

#[cfg(windows)]
pub mod http;

// Rust-only: the key of the photo analysis (Credential Manager or environment), read only.
#[cfg(windows)]
pub mod credentials;

#[cfg(windows)]
pub mod instance_scope;

#[cfg(windows)]
pub mod recycle_bin;

#[cfg(windows)]
mod recycle_candidate;

#[cfg(windows)]
mod recycle_bin_shell;

#[cfg(windows)]
pub mod restore_verb;

#[cfg(windows)]
pub mod recycle_restore;

#[cfg(windows)]
pub mod recycle_bin_settings;

#[cfg(windows)]
pub mod recycle_bin_capacity;

#[cfg(windows)]
pub mod recycle_eligibility;

#[cfg(windows)]
pub(crate) mod explorer_order_service;

#[cfg(windows)]
pub mod wic;

#[cfg(windows)]
pub mod dark_title_bar;

// Rust-only: DLL search hardening applied by the exe at start-up.
#[cfg(windows)]
pub mod dll_search;

// Rust-only: the appearance (theme) option on Windows.
#[cfg(windows)]
pub mod appearance;

#[cfg(windows)]
pub mod live_operation_registry;

#[cfg(windows)]
pub mod memory_probe;

#[cfg(windows)]
pub mod file_mode;

// Rust-only: whether the process runs inside an app package.
#[cfg(windows)]
pub mod package_identity;

// Rust-only (P-473): a copy that knows which file it created, and removes only that one.
#[cfg(windows)]
pub mod owned_copy;

// Rust-only: let the file system match `<name>.*` listings (sidecar lookups).
#[cfg(windows)]
pub mod filtered_listing;

/// Production adapters the shared service graph needs.
#[cfg(windows)]
pub mod cng_sha256;
#[cfg(windows)]
pub mod culture;
#[cfg(windows)]
pub mod explorer_order_provider;
#[cfg(windows)]
pub mod physical_memory;
#[cfg(windows)]
pub mod shell_integration;
/// Above-normal priority for the viewer / original decode threads and the navigation stat thread (C# `ThreadPriority.AboveNormal`).
#[cfg(windows)]
pub mod thread_priority;

#[cfg(windows)]
pub mod natural_comparer;

#[cfg(windows)]
pub(crate) mod vblank_driver;

#[cfg(windows)]
pub mod display_clock;

/// Graphics interop helpers over `windows-rs` (D3D11, DXGI, Direct2D, DirectWrite).
#[cfg(windows)]
pub mod gfx;

#[cfg(windows)]
pub mod render;

/// Phase 0 UI spike (R0001): Win32 window + Direct2D/DirectWrite host and a WIC JPEG writer for synthetic fixtures.
#[cfg(all(windows, feature = "ui-spike"))]
pub mod spike_ui;

/// Test-only Win32 process memory metrics used by native decoder parity tests.
#[cfg(all(windows, feature = "test-support"))]
pub mod test_support;

/// Viewing adapters.
pub mod shell_viewing;

/// Win32 foundation: constants, struct layouts and thin wrappers that replace `PhotoReview.Shell.Interop`.
#[cfg(windows)]
pub mod win32;

#[cfg(windows)]
pub mod host;

#[cfg(windows)]
pub mod shell_input;

#[cfg(windows)]
pub mod dialogs;

#[cfg(windows)]
pub mod shell_menus;

/// Overlay Win32 parts: host, message handler, tooltips, `ShellOverlay` (layout, hit test, input, paint), main window glue.
#[cfg(windows)]
pub mod shell_overlay;

/// The workspace layout frame and the layout switch button: see `shell_workspace/mod.rs`.
#[cfg(windows)]
pub mod shell_workspace;

/// Native start-up parts (DPI, placement and cloak, warm-ups): see `shell_startup/mod.rs`.
#[cfg(windows)]
pub mod shell_startup;

/// Test drivers: a reader of the resources of a built exe and a poster of input messages to a window of the SAME machine. Only
/// `pr-shell`'s integration tests use them (`features = ["test-support"]` in its dev-dependencies); the unsafe code stays in this crate (AGENTS.md).
#[cfg(all(windows, feature = "test-support"))]
pub mod exe_resources;
#[cfg(all(windows, feature = "test-support"))]
pub mod ui_driver;

// Rust-only: the colour profile of a display.
#[cfg(windows)]
pub mod display_profile;

// Rust-only: printing and what long output jobs need.
#[cfg(windows)]
pub mod output;

// Rust-only: the window of the second screen.
#[cfg(windows)]
pub mod shell_second;

// Rust-only: video through Media Foundation.
#[cfg(windows)]
pub mod video;

// Rust-only: replace a file keeping its NTFS metadata (XMP sidecars).
#[cfg(windows)]
pub mod file_replacer;
