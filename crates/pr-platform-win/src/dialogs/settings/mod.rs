//! Settings UI (Wave 8 B5; port of `PhotoReview.Shell.Win32/Dialogs/SettingsUi`).

// W8-19a..19c: page contract, catalog, context, page builder.
pub mod builder;
pub mod catalog;
pub mod context;
pub mod page_view;
// UI review 2026-12-07: display-only text rules (Rust only).
pub mod presentation;

// W8-19d..19i: the seven Settings pages.
pub mod pages;

// W8-19j..19m: the Settings window (frame, state, apply, layout).
pub mod dialog;
