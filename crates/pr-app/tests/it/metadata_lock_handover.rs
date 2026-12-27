//! Rust-only: the write worker steps back from the write lock between two writes that rewrite photos. A queued runner
//! and a scripted writer: no thread, no file and no wall-clock time.

use std::sync::{Arc, Mutex};

use pr_app::coordinators::metadata::{
    BatchChange, MetadataCoordinator, MetadataFailure, MetadataWriter, Rewritten, WriteReport, WriteRequest,
};
use pr_app::coordinators::zoom_detail::{BackgroundJob, BackgroundRunner};
use pr_core::abstractions::FileStat;
use pr_core::metadata::{Rating, Replaced, XmpChange};
use pr_core::time::DateTimeUtc;

#[derive(Default)]
struct QueuedRunner {
    jobs: Mutex<Vec<BackgroundJob>>,
}

impl BackgroundRunner for QueuedRunner {
    fn run(&self, _name: &'static str, job: BackgroundJob) {
        self.jobs.lock().expect("jobs").push(job);
    }
}

/// Records each write as its photo and each step back as `-`. A photo named `.jpg` is rewritten.
#[derive(Default)]
struct Writer {
    log: Mutex<Vec<String>>,
}

impl MetadataWriter for Writer {
    fn write(
        &self,
        _photo: &str,
        _change: &XmpChange,
        _expected: Option<&XmpChange>,
    ) -> Result<Replaced, MetadataFailure> {
        Ok(Replaced::Nothing)
    }

    fn write_places(&self, photo: &str, _request: &WriteRequest<'_>) -> WriteReport {
        self.log.lock().expect("log").push(photo.to_owned());
        let stat = FileStat {
            length: 1,
            last_write_utc: DateTimeUtc::MIN,
        };
        WriteReport {
            sidecar: Some(Ok(Replaced::Nothing)),
            jpeg: None,
            rewritten: photo.ends_with(".jpg").then(|| Rewritten {
                path: photo.to_owned(),
                before: stat,
                after: stat,
            }),
        }
    }

    fn give_way(&self) {
        self.log.lock().expect("log").push("-".to_owned());
    }
}

#[test]
fn the_worker_gives_way_only_after_a_rewrite_with_another_write_waiting() {
    let runner = Arc::new(QueuedRunner::default());
    let writer = Arc::new(Writer::default());
    let mut coordinator = MetadataCoordinator::new(writer.clone(), runner.clone(), |_| {});
    let photos: Vec<BatchChange> = ["C:/album/1.jpg", "C:/album/2.cr3", "C:/album/3.jpg"]
        .into_iter()
        .map(|photo| BatchChange {
            photo: photo.to_owned(),
            jpeg: None,
        })
        .collect();
    let stars = XmpChange::Rating(Rating::new(4).expect("stars"));
    coordinator.submit_batch(&photos, &stars, 1);
    let job = runner.jobs.lock().expect("jobs").remove(0);
    job();
    assert_eq!(
        *writer.log.lock().expect("log"),
        ["C:/album/1.jpg", "-", "C:/album/2.cr3", "C:/album/3.jpg"]
    );
}
