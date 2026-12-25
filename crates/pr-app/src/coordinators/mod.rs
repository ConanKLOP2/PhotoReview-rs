//! Coordinator seams and small coordinators.

pub mod autohide;
pub mod batch_files;
pub(crate) mod collection_paths;
pub mod develop;
pub mod duplicate_cleanup;
pub mod export;
pub mod fade_gate;
pub mod file_action_gate;
pub mod file_actions;
pub mod folder_list;
pub mod folder_load;
pub mod histogram;
pub(crate) mod latest_job;
pub mod library_query;
pub mod library_scan;
pub mod metadata;
pub mod metadata_index;
pub mod multi_detail;
pub mod presenter;
pub mod rename;
pub mod sibling_navigator;
pub mod sink_callbacks;
pub mod thumbnail_loader;
pub mod traits;
pub mod transition;
pub mod zoom_detail;
