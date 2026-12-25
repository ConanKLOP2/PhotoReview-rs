//! `pr_platform_win::thread_priority`: the priorities C# sets with `Thread.CurrentThread.Priority = AboveNormal`,
//! read back with `GetThreadPriority` inside the job.
#![cfg(windows)]

use std::sync::mpsc;
use std::time::Duration;

use pr_app::coordinators::zoom_detail::BackgroundRunner;
use pr_core::sync::CancelToken;
use pr_imaging::service::{DecodeThreadKind, DecodeThreadSpawner};
use pr_platform_win::thread_priority::{
    LowPriorityRunner, PriorityThreadSpawner, current_thread_priority, navigation_stat_worker,
};

/// Hang guard only; a healthy run never gets near it.
const DEADLINE: Duration = Duration::from_secs(30);
const NORMAL: i32 = 0;
const ABOVE_NORMAL: i32 = 1;
const BELOW_NORMAL: i32 = -1;

fn priority_and_name_inside_a_job(kind: DecodeThreadKind) -> (i32, Option<String>) {
    let (send, receive) = mpsc::channel();
    PriorityThreadSpawner
        .spawn(
            kind,
            Box::new(move || {
                let name = std::thread::current().name().map(str::to_owned);
                let _ = send.send((current_thread_priority(), name));
            }),
        )
        .expect("spawn");
    receive.recv_timeout(DEADLINE).expect("the job ran")
}

#[test]
fn spawn_viewer_and_original_jobs_run_above_normal() {
    // C#: PreviewImageService.cs:539 (viewer) and :841 (original).
    assert_eq!(
        priority_and_name_inside_a_job(DecodeThreadKind::Viewer),
        (ABOVE_NORMAL, Some("PhotoReviewRs.ViewerDecode".to_owned()))
    );
    assert_eq!(
        priority_and_name_inside_a_job(DecodeThreadKind::Original),
        (ABOVE_NORMAL, Some("PhotoReviewRs.OriginalDecode".to_owned()))
    );
}

#[test]
fn spawn_other_jobs_stay_at_normal_priority() {
    // C#: preload decodes are thread-pool work at normal priority.
    for kind in [
        DecodeThreadKind::Preview,
        DecodeThreadKind::PersistWorker,
        DecodeThreadKind::StartupCleanup,
    ] {
        assert_eq!(priority_and_name_inside_a_job(kind).0, NORMAL, "{kind:?}");
    }
}

#[test]
fn navigation_stat_worker_runs_above_normal() {
    // C#: NavigationStatWorker.cs:74.
    let task = navigation_stat_worker().run(current_thread_priority, &CancelToken::none());
    assert!(task.wait_timeout(DEADLINE));
    assert_eq!(task.wait(), Ok(ABOVE_NORMAL));
}

#[test]
fn low_priority_runner_jobs_run_below_normal_and_leave_the_caller_alone() {
    let (send, receive) = mpsc::channel();
    LowPriorityRunner.run(
        "library-scan",
        Box::new(move || {
            let name = std::thread::current().name().map(str::to_owned);
            let _ = send.send((current_thread_priority(), name));
        }),
    );
    assert_eq!(
        receive.recv_timeout(DEADLINE).expect("the job ran"),
        (BELOW_NORMAL, Some("library-scan".to_owned()))
    );
    assert_eq!(current_thread_priority(), NORMAL);
}
