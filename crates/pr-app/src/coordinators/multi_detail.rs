//! Rust-only (no C# source): the full-resolution decodes of the cells of a multi-photo view (docs/LIGHTROOM-PLAN.md, C4),
//! the counterpart of [`ZoomDetailLoader`](super::zoom_detail::ZoomDetailLoader) for several photos. UI-thread only.
//!
//! The caller says which paths need their original, most wanted first; one decode runs at a time. Held originals stay
//! until [`MultiDetailLoader::reset`], which also cancels the decode that has not started and drops the outcome of one
//! that has. A failure is remembered until the reset: the preview stays and the file is not decoded again.

use std::sync::Arc;
use std::time::Duration;

use pr_core::sync::CancelToken;
use pr_core::text::eq_ignore_case;
use pr_imaging::decode_types::DecodedImage;
use pr_imaging::service::{PreviewError, PreviewImageService, PreviewResult};

use super::presenter::compare_pair::decoded_image_of;
use super::zoom_detail::{BackgroundRunner, CompletionInbox, WakeFn, catch_job};
use crate::misc::app_log::AppLog;

/// The most originals held at once: one per cell of the largest layout (four).
pub const MAX_HELD_ORIGINALS: usize = 4;

struct Done {
    id: u64,
    result: PreviewResult,
}

struct Load {
    id: u64,
    path: String,
    cancel: CancelToken,
}

/// See the module documentation.
pub struct MultiDetailLoader {
    service: Arc<PreviewImageService>,
    runner: Arc<dyn BackgroundRunner>,
    inbox: CompletionInbox<Done>,
    held: Vec<(String, Arc<DecodedImage>)>,
    failed: Vec<String>,
    load: Option<Load>,
    next_id: u64,
}

impl std::fmt::Debug for MultiDetailLoader {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MultiDetailLoader")
            .field("held", &self.held.len())
            .field("loading", &self.load.is_some())
            .finish_non_exhaustive()
    }
}

impl MultiDetailLoader {
    /// Starts nothing. `wake` is called after every completion.
    pub fn new(service: Arc<PreviewImageService>, runner: Arc<dyn BackgroundRunner>, wake: WakeFn) -> Self {
        Self {
            service,
            runner,
            inbox: CompletionInbox::new(wake),
            held: Vec::new(),
            failed: Vec::new(),
            load: None,
            next_id: 0,
        }
    }

    /// The held original of `path`.
    pub fn original(&self, path: &str) -> Option<&Arc<DecodedImage>> {
        self.held.iter().find(|(held, _)| held == path).map(|(_, image)| image)
    }

    /// Whether the decode of `path` failed since the last reset.
    pub fn has_failed(&self, path: &str) -> bool {
        self.failed.iter().any(|failed| failed == path)
    }

    /// A decode is in flight (its outcome has not been pumped yet).
    pub fn pending_load(&self) -> bool {
        self.load.is_some()
    }

    /// Number of completions waiting for [`Self::pump`].
    pub fn queued_events(&self) -> usize {
        self.inbox.len()
    }

    /// Hang guard for tests.
    pub fn wait_for_event(&self, timeout: Duration) -> bool {
        self.inbox.wait_ready(timeout)
    }

    /// Starts the decode of the first path of `wanted` that is neither held nor failed, unless one is already running
    /// (which is never interrupted: the next call after it ends follows the then current order).
    pub fn request(&mut self, wanted: &[&str]) {
        if self.load.is_some() {
            return;
        }
        let Some(&path) = wanted
            .iter()
            .find(|path| self.original(path).is_none() && !self.has_failed(path))
        else {
            return;
        };
        self.next_id = self.next_id.wrapping_add(1);
        let id = self.next_id;
        let cancel = CancelToken::new();
        self.load = Some(Load {
            id,
            path: path.to_owned(),
            cancel: cancel.clone(),
        });
        let service = Arc::clone(&self.service);
        let inbox = self.inbox.clone();
        let path = path.to_owned();
        self.runner.run(
            "compare-original-decode",
            Box::new(move || {
                // The key is built here: it stats the file, which must not happen on the UI thread.
                let result = catch_job(
                    || {
                        let key = service.get_current_cache_key(&path).map_err(PreviewError::Key)?;
                        service.decode_original(&path, &key, &cancel).wait()
                    },
                    |text| Err(PreviewError::Panicked(text)),
                );
                inbox.send(Done { id, result });
            }),
        );
    }

    /// Takes the finished decodes; true when the current one ended (a result of a reset load is ignored).
    pub fn pump(&mut self) -> bool {
        let mut ended = false;
        for done in self.inbox.drain() {
            let Some(load) = self.load.take_if(|load| load.id == done.id) else {
                continue;
            };
            ended = true;
            match done.result {
                // A RAW whose full decode fell back to the embedded JPEG is still only a preview.
                Ok(original) if original.embedded_preview_size().is_some_and(|(width, _)| width > 0) => {
                    self.failed.push(load.path);
                }
                Ok(original) => match decoded_image_of(original.as_ref()) {
                    Ok(image) => {
                        if self.held.len() >= MAX_HELD_ORIGINALS {
                            self.held.remove(0);
                        }
                        self.held.push((load.path, image));
                    }
                    Err(error) => self.note_failure(load.path, &error),
                },
                Err(error) if error.is_canceled() => {}
                Err(error) => self.note_failure(load.path, &error),
            }
        }
        ended
    }

    /// Rust-only (R7b): the file at `path` was rewritten with the same pixels. A held original stays; a failure or a
    /// running decode that met the write is dropped, so the next [`Self::request`] decodes it again.
    pub fn restat(&mut self, path: &str) {
        self.failed.retain(|failed| !eq_ignore_case(failed, path));
        if let Some(load) = self.load.take_if(|load| eq_ignore_case(&load.path, path)) {
            load.cancel.cancel();
        }
    }

    /// Leaving the view or showing other photos: cancels the decode and releases every original.
    pub fn reset(&mut self) {
        if let Some(load) = self.load.take() {
            load.cancel.cancel();
        }
        self.held.clear();
        self.failed.clear();
    }

    fn note_failure(&mut self, path: String, error: &PreviewError) {
        AppLog::global().error(&format!("Compare original decode failed path={path}"), Some(error));
        self.failed.push(path);
    }
}
