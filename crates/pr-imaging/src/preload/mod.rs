//! Background preload: port of `PhotoReview.Imaging/Preload/{IPreloadTarget, PreloadScheduler}.cs` (PARITY I-11).
//! Sibling helpers: `crate::preload_order`, `crate::navigation_pace`, `crate::preload_backoff`, `crate::ram_budget`.

pub mod policy;
pub mod queue;
pub mod scheduler;
pub mod target;
pub mod timer;
mod worker;

pub use policy::{PreloadOutcome, Shape, WHOLE_FOLDER_CACHE_FILL_LIMIT};
pub use scheduler::{PreloadScheduler, PreloadSchedulerDeps, RunHandle, ThresholdOptions};
pub use target::{DelegateMemoryProbe, KeyError, PreloadTarget};
pub use timer::{OneShotTimer, OneShotTimerFactory, ThreadTimerFactory};
