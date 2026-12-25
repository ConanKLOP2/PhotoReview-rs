//! Above-normal priority for the threads the C# app raises (`Thread.CurrentThread.Priority = ThreadPriority.AboveNormal`):
//! the viewer decode (`PreviewImageService.cs:539`), the full-resolution original decode (`PreviewImageService.cs:841`)
//! and the navigation stat thread (`NavigationStatWorker.cs:74`). The current image then wins the CPU against the
//! normal-priority preload decodes.
//!
//! Rust-only: [`LowPriorityRunner`] runs background work, such as the library scan, below normal priority.

use std::io;
use std::sync::OnceLock;

use pr_app::coordinators::zoom_detail::{BackgroundJob, BackgroundRunner, ThreadRunner};
use pr_core::io::navigation_stat::NavigationStatWorker;
use pr_imaging::service::{DecodeThreadKind, DecodeThreadSpawner, StdThreadSpawner};
use windows::Win32::System::Threading::{
    GetCurrentThread, GetThreadPriority, SetThreadPriority, THREAD_PRIORITY_ABOVE_NORMAL, THREAD_PRIORITY_BELOW_NORMAL,
};

/// Raises the calling thread to `THREAD_PRIORITY_ABOVE_NORMAL`.
pub fn set_current_thread_above_normal() -> windows::core::Result<()> {
    // SAFETY: GetCurrentThread returns the calling thread's pseudo-handle, which needs no close.
    let thread = unsafe { GetCurrentThread() };
    // SAFETY: `thread` is the current-thread pseudo-handle and the priority is a documented constant.
    unsafe { SetThreadPriority(thread, THREAD_PRIORITY_ABOVE_NORMAL) }
}

/// The Win32 priority of the calling thread (`GetThreadPriority`: 0 = normal, 1 = above normal).
pub fn current_thread_priority() -> i32 {
    // SAFETY: GetCurrentThread returns the calling thread's pseudo-handle, which needs no close.
    let thread = unsafe { GetCurrentThread() };
    // SAFETY: `thread` is the current-thread pseudo-handle; GetThreadPriority only reads it.
    unsafe { GetThreadPriority(thread) }
}

/// Best effort: a refused priority change leaves the thread at normal priority and the work still runs.
fn raise_current_thread() {
    let _ = set_current_thread_above_normal();
}

/// Best effort, as [`raise_current_thread`].
fn lower_current_thread() {
    // SAFETY: GetCurrentThread returns the calling thread's pseudo-handle, which needs no close.
    let thread = unsafe { GetCurrentThread() };
    // SAFETY: `thread` is the current-thread pseudo-handle and the priority is a documented constant.
    let _ = unsafe { SetThreadPriority(thread, THREAD_PRIORITY_BELOW_NORMAL) };
}

/// [`ThreadRunner`] whose threads run at `THREAD_PRIORITY_BELOW_NORMAL`.
#[derive(Debug, Default, Clone, Copy)]
pub struct LowPriorityRunner;

impl BackgroundRunner for LowPriorityRunner {
    fn run(&self, name: &'static str, job: BackgroundJob) {
        let caller = std::thread::current().id();
        ThreadRunner.run(
            name,
            Box::new(move || {
                // `ThreadRunner` runs the job on the caller when it cannot spawn: the UI thread keeps its priority.
                if std::thread::current().id() != caller {
                    lower_current_thread();
                }
                job();
            }),
        );
    }
}

/// The production [`DecodeThreadSpawner`]: [`StdThreadSpawner`] (same threads, same names), with `Viewer` and
/// `Original` jobs running at above-normal priority. Every other kind stays at normal priority.
#[derive(Debug, Default, Clone, Copy)]
pub struct PriorityThreadSpawner;

impl DecodeThreadSpawner for PriorityThreadSpawner {
    fn spawn(&self, kind: DecodeThreadKind, job: Box<dyn FnOnce() + Send + 'static>) -> io::Result<()> {
        match kind {
            DecodeThreadKind::Viewer | DecodeThreadKind::Original => StdThreadSpawner.spawn(
                kind,
                Box::new(move || {
                    raise_current_thread();
                    job();
                }),
            ),
            DecodeThreadKind::Preview | DecodeThreadKind::PersistWorker | DecodeThreadKind::StartupCleanup => {
                StdThreadSpawner.spawn(kind, job)
            }
        }
    }
}

/// The process-wide navigation stat worker of the application (C# `NavigationStatWorker.Shared`), whose thread runs at
/// above-normal priority.
pub fn navigation_stat_worker() -> &'static NavigationStatWorker {
    static WORKER: OnceLock<NavigationStatWorker> = OnceLock::new();
    WORKER.get_or_init(|| NavigationStatWorker::with_thread_start(raise_current_thread))
}
