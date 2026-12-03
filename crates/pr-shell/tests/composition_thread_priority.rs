//! The composed `PreviewImageService` runs its viewer and original decodes on above-normal threads (C#
//! `PreviewImageService.cs:539` and `:841`) and its preload decodes on normal ones.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use pr_core::model::enums::DecoderBackend;
use pr_core::sync::CancelToken;
use pr_imaging::{
    decode_types::{DecodeRequest, DecodedImageView, ImageInfo},
    decoder_traits::{DecodeError, ImageDecoder, ImageDecoderFactory},
};
use pr_platform_win::thread_priority::current_thread_priority;

// Shared registry fixture has accessors for other composition test binaries as well.
#[allow(dead_code)]
#[path = "common/composition_fixture.rs"]
mod composition_fixture;

/// Records the Win32 priority of every thread that decodes, then fails the decode.
#[derive(Clone, Default)]
struct PriorityProbe(Arc<Mutex<Vec<i32>>>);

impl PriorityProbe {
    fn take(&self) -> Vec<i32> {
        std::mem::take(&mut *self.0.lock().expect("probe lock"))
    }
}

impl ImageDecoder for PriorityProbe {
    fn decode(&self, _request: &DecodeRequest) -> Result<Arc<dyn DecodedImageView>, DecodeError> {
        self.0.lock().expect("probe lock").push(current_thread_priority());
        Err(DecodeError::InvalidData {
            message: "priority probe".to_owned(),
        })
    }
    fn read_info(&self, _path: &str) -> Result<ImageInfo, DecodeError> {
        Err(DecodeError::InvalidData {
            message: "priority probe".to_owned(),
        })
    }
}

impl ImageDecoderFactory for PriorityProbe {
    fn create(&self, _backend: DecoderBackend) -> Arc<dyn ImageDecoder> {
        Arc::new(self.clone())
    }
    fn is_registered(&self, _backend: DecoderBackend) -> bool {
        true
    }
}

#[test]
fn preview_service_raises_viewer_and_original_decode_threads() {
    // new: composition supplies the priority spawner.
    let probe = PriorityProbe::default();
    let factory = probe.clone();
    let (services, root, _log) = composition_fixture::shared_services_with(
        None,
        Some(Arc::new(move |_| {
            Arc::new(factory.clone()) as Arc<dyn ImageDecoderFactory>
        })),
        None,
    );
    let service = services.preview_service().expect("preview service");
    let photo = root.path().join("one.jpg");
    std::fs::write(&photo, []).expect("photo");
    let photo = photo.to_string_lossy().into_owned();
    let key = service.get_current_cache_key(&photo).expect("key");
    let none = CancelToken::none();

    let viewer_result = service.get_viewer_preview(&photo, &key, &none, Duration::ZERO).wait();
    assert!(viewer_result.is_err());
    let viewer = probe.take();
    assert!(
        !viewer.is_empty() && viewer.iter().all(|&p| p == 1),
        "viewer: {viewer:?}"
    );

    assert!(service.decode_original(&photo, &key, &none).wait().is_err());
    let original = probe.take();
    assert!(
        !original.is_empty() && original.iter().all(|&p| p == 1),
        "original: {original:?}"
    );

    assert!(service.get_preview(&photo, &key).wait().is_err());
    let preload = probe.take();
    assert!(
        !preload.is_empty() && preload.iter().all(|&p| p == 0),
        "preload: {preload:?}"
    );
}
