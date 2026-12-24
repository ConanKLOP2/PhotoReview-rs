//! Rust-only (workspace plan W13): the histogram of the image on screen, computed on a worker. UI-thread object: the
//! worker only calls `report`, and the UI thread hands the event back to [`HistogramCoordinator::complete`]. No job
//! starts unless [`HistogramCoordinator::want`] asks for one (the caller asks only while the section is visible).

use std::sync::Arc;

use pr_imaging::decode_types::PlatformImage;
use pr_imaging::histogram::{Histogram, compute_histogram};
use pr_imaging::pixels::PixelBuffer;

use crate::coordinators::latest_job::LatestJob;
use crate::coordinators::zoom_detail::{BackgroundRunner, catch_job};
use crate::misc::app_log::AppLog;

/// The answer of one job.
#[derive(Debug)]
pub struct HistogramEvent {
    ticket: u64,
    result: Option<Arc<Histogram>>,
}

#[derive(Debug)]
pub struct HistogramCoordinator {
    jobs: LatestJob<Arc<PixelBuffer>>,
    /// `PixelBuffer::id` of the image asked for and the ticket of its job. An edited or cropped picture is a new buffer
    /// with a new id.
    wanted: Option<(i64, u64)>,
    /// The id of the image the histogram was made from, and the histogram.
    current: Option<(i64, Arc<Histogram>)>,
}

impl HistogramCoordinator {
    /// `report` is called on the worker thread.
    pub fn new(runner: Arc<dyn BackgroundRunner>, report: impl Fn(HistogramEvent) + Send + Sync + 'static) -> Self {
        Self {
            jobs: LatestJob::new(
                "PhotoReviewRs.Histogram",
                runner,
                move |pixels: Arc<PixelBuffer>, ticket, cancel| {
                    let result = catch_job(
                        || compute_histogram(&pixels, cancel).ok().map(Arc::new),
                        |text| {
                            AppLog::global().error(&format!("Histogram failed: {text}"), None);
                            None
                        },
                    );
                    drop(pixels);
                    report(HistogramEvent { ticket, result });
                },
            ),
            wanted: None,
            current: None,
        }
    }

    /// The image on screen; call only while the section is visible. `None`, or an image without pixels, clears. The same
    /// image is not computed twice, also after a failure. The histogram of the previous image stays until the new one
    /// arrives. True when the shown histogram was dropped.
    pub fn want(&mut self, image: Option<&PlatformImage>) -> bool {
        let Some(pixels) = image.and_then(PlatformImage::as_pixels) else {
            return self.clear();
        };
        let id = pixels.id();
        if self.wanted.is_some_and(|(wanted, _)| wanted == id) {
            return false;
        }
        let ticket = self.jobs.submit(Arc::clone(pixels));
        self.wanted = Some((id, ticket));
        false
    }

    /// Takes the answer of a job; a stale one is ignored. True when [`current`](Self::current) changed.
    pub fn complete(&mut self, event: HistogramEvent) -> bool {
        let Some((id, ticket)) = self.wanted else {
            return false;
        };
        if event.ticket != ticket {
            return false;
        }
        match event.result {
            Some(histogram) => {
                self.current = Some((id, histogram));
                true
            }
            // `wanted` stays, so the failed image is not tried again and again.
            None => self.current.take().is_some(),
        }
    }

    /// The histogram to draw.
    pub fn current(&self) -> Option<&Arc<Histogram>> {
        self.current.as_ref().map(|(_, histogram)| histogram)
    }

    /// True when [`current`](Self::current) belongs to the image asked for last.
    pub fn is_current(&self) -> bool {
        match (&self.current, self.wanted) {
            (Some((shown, _)), Some((wanted, _))) => *shown == wanted,
            _ => false,
        }
    }

    /// The section was hidden: cancels the job and drops the histogram. True when one was shown.
    pub fn clear(&mut self) -> bool {
        self.jobs.clear();
        self.wanted = None;
        self.current.take().is_some()
    }
}
