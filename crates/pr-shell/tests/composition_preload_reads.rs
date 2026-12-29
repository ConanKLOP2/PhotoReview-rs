//! The composed preload reads each photo once, as part of its registered load on the preload worker: there is no
//! separate source prefetch pass and no decode thread per photo (ADR-D-2026-12-25, "Per-photo preload work").

use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use pr_core::abstractions::PhysicalSourceReader;
use pr_core::catalog::types::CatalogEntry;
use pr_imaging::preload::scheduler::CallbackError;

// Shared registry fixture has accessors for other composition test binaries as well.
#[allow(dead_code)]
#[path = "common/composition_fixture.rs"]
mod composition_fixture;

#[test]
fn composed_preload_reads_each_photo_once_inside_its_load_on_the_worker() {
    let (services, root, _log) = composition_fixture::shared_services_with_reader(Arc::new(PhysicalSourceReader));
    // Off by default: the prefetch existed only with the source-bytes cache.
    let store = services.settings_store();
    let mut settings = (*store.current()).clone();
    settings.use_source_bytes_cache = true;
    settings.source_bytes_capacity_bytes = 1024 * 1024;
    // One worker, so that a read outside a load cannot see another photo's load.
    settings.preload_worker_count = 1;
    // The fixture probe reports its load as a percentage.
    settings.preload_memory_load_limit = 100.0;
    store.save(settings).expect("save enabled settings");
    let entries: Arc<[CatalogEntry]> = (0..4)
        .map(|i| {
            let photo = root.path().join(format!("p{i}.jpg"));
            std::fs::write(&photo, [1u8, 2, 3, 4]).expect("photo");
            CatalogEntry::new(photo.to_string_lossy().into_owned()).expect("entry")
        })
        .collect::<Vec<_>>()
        .into();
    let service = services.preview_service().expect("preview service");
    let keys: Vec<_> = entries
        .iter()
        .map(|entry| service.get_current_cache_key(entry.path()).expect("key"))
        .collect();
    let policy = services.source_bytes_policy().expect("policy");
    let cache = policy.cache().expect("source-bytes cache");
    // (thread of the read, whether a load was registered for one of the photos)
    let reads: Arc<Mutex<Vec<(String, bool)>>> = Arc::default();
    let seen = Arc::clone(&reads);
    cache.set_after_read_for_tests(Some(Arc::new(move || {
        let name = std::thread::current().name().unwrap_or_default().to_owned();
        let in_load = keys.iter().any(|key| service.has_inflight_preview(key));
        seen.lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push((name, in_load));
    })));
    let snapshot = Arc::clone(&entries);
    let scheduler = services.preload_scheduler_factory()(
        Arc::new(move || -> Result<_, CallbackError> { Ok(Arc::clone(&snapshot)) }),
        Arc::new(|| Ok::<i32, CallbackError>(0)),
    )
    .expect("scheduler");

    assert!(scheduler.preload_around(0).wait_timeout(Duration::from_secs(30)));

    // The hook holds the service: drop it before the temp root.
    cache.set_after_read_for_tests(None);
    let reads = reads.lock().unwrap_or_else(PoisonError::into_inner).clone();
    assert_eq!(reads, vec![("pr-preload-0".to_owned(), true); 3]);
    assert_eq!(
        cache.whole_file_stats_for_tests(),
        0,
        "the decode reuses the key's identity"
    );
}
