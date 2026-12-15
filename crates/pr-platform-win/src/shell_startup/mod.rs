//! Native start-up parts: DPI awareness, the placement before the first show, the DWM start-up cloak, the warm-ups and the user-locale services. Port of `PhotoReview.Shell.Win32/Startup/*`.
//! The window-free logic is `pr_app::startup`; the composition root is `pr_shell::startup`.

pub mod cloak;
pub mod dpi;
pub mod locale;
pub mod placement;
pub mod warmup;

// The real `MonitorProbe` of the early-decode prediction and the local time of the perf CSV name.
pub mod local_time;
pub mod monitor_probe;

// The STA apartment of the process's main thread (C# `[STAThread]`), entered by `pr_shell::entry` before `ShellStartup::run`.
pub mod apartment;
