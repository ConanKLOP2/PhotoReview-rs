//! Composition: explicit builders and plain functions, no DI container.

pub mod contracts;
pub mod decoders;
pub mod exporter;
/// The pictures faces are searched in.
pub mod face_pictures;
pub mod factories;
/// The connections of the features of the view model to the services.
pub mod features;

// The shared service graph (`registry`, `main_view_model`), the production text/format adapters, the OS seams and the glue to the shell start-up (`graph`).
pub mod adapters;
/// The engine of the local AI tools (the worker process is Windows only).
#[cfg(windows)]
pub mod ai;
/// The production parts of the photo analysis by a hosted model (its transport and key store are Windows only).
#[cfg(windows)]
pub mod analysis;
/// Whether a file is only in the cloud (Windows file attributes).
pub mod cloud_files;
/// The production `GraphBuilder` (needs the shell host services, so Windows only like `startup`).
#[cfg(windows)]
pub mod graph;
pub mod main_view_model;
pub mod merger;
/// The pictures of printed pages.
pub mod page_source;
pub mod platform;
pub mod reduced_picture;
pub mod registry;
pub mod texts;
#[cfg(windows)]
pub mod update_http;
pub mod workspace_thumbnails;
