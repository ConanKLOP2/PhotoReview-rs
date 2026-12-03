//! Settings UI (Wave 8 B5; port of `PhotoReview.Shell.Win32/Dialogs/SettingsUi`).

// W8-19a..19c: page contract, catalog, context, page builder.
pub mod builder;
pub mod catalog;
pub mod context;
pub mod page_view;

// W8-19d..19i: the seven Settings pages.
pub mod pages;

// W8-19j..19m: the Settings window (frame, state, apply, layout).
pub mod dialog;
