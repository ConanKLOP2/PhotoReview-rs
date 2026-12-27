//! Port target: `PhotoReview.Core` (catalog, settings, session, file actions, journal, abstractions).
//! Must not depend on any UI crate.

pub mod abstractions;
pub mod ai;
pub mod analysis;
pub mod app_paths;
pub mod caching;
pub mod camera_profile;
pub mod catalog;
pub mod diagnostics;
pub mod display;
pub mod edit;
pub mod faces;
pub mod file_actions;
pub mod identity;
pub mod instance;
pub mod io;
pub mod lens;
pub mod library;
pub mod metadata;
pub mod model;
pub mod output;
pub mod places;
pub mod session;
pub mod settings;
pub mod sync;
pub mod text;
pub mod time;
pub mod updates;
