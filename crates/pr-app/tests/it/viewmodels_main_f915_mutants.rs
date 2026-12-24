//! Mutation tests for the fix of #915 ("a queued or typed command never reaches another photo; export the member on
//! screen"): what the router is told about the view model, and the commands and keys held for a photo or a folder.
//! Rust-only, no C# counterpart.

use crate::support;

use pr_app::coordinators::metadata::{MetadataFailure, MetadataWriter};
use pr_core::metadata::{Replaced, XmpChange};
use std::sync::Arc;
use support::main_env::MainEnv;

/// A writer that never gets a call in these tests: only its presence matters.
struct IdleWriter;

impl MetadataWriter for IdleWriter {
    fn write(
        &self,
        _photo: &str,
        _change: &XmpChange,
        _expected: Option<&XmpChange>,
    ) -> Result<Replaced, MetadataFailure> {
        Err(MetadataFailure::SwitchedOff)
    }
}

// ---- route_state ----------------------------------------------------------------------------------------------------------

#[test]
fn route_state_says_whether_rating_and_collections_are_on() {
    let mut env = MainEnv::new();
    let (folder, _) = env.images("album", &["1.jpg", "2.jpg"]);
    env.open(&folder);
    let off = env.vm.route_state();
    assert!(!off.rating_enabled && !off.collections_enabled);

    env.vm.set_metadata_writer(Arc::new(IdleWriter), true);
    let file = env.root.join("data").join("collections.json");
    let store = Arc::new(pr_core::library::collections::CollectionStore::new(
        Arc::new(pr_core::io::physical::PhysicalFileSystem),
        file,
    ));
    env.vm.set_collection_store(store);

    let on = env.vm.route_state();
    assert!(on.rating_enabled, "rating is on");
    assert!(on.collections_enabled, "collections are on");
}
