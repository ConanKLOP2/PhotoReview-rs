//! Port of `PhotoReview.Shell.Win32/Program.cs` (16 lines, baseline `d92d6aae`): `Main(string[] args) => ShellStartup.Run(args)` and the `SmokeArgument` constant. Unit W8-20a.
//! Contract: `contracts/W8-20a.md`.
//!
//! The binary's `main` calls `main_entry`. The logic is split so that everything but the last line is testable without starting a window: `args_from_os` (argument decoding),
//! `run_main` (decode, run, return the code; the runner is a parameter), `production_run` (`ShellStartup::run` with the default options), `main_entry` (apartment, run, exit).

use std::ffi::OsString;

use pr_app::misc::app_log::AppLog;
use pr_platform_win::dll_search::remove_current_directory_from_dll_search;
use pr_platform_win::shell_startup::apartment::StaApartment;

use crate::startup::options::ShellStartupOptions;
use crate::startup::run::ShellStartup;

/// C# `Program.SmokeArgument` (`internal const string`, an alias of `ShellLaunch.SmokeArgument`): `--smoke`.
pub use pr_app::startup::launch::SMOKE_ARGUMENT;

/// The command line the way `Main(string[] args)` sees it: everything AFTER the program name, each argument converted with `OsString::to_string_lossy` (an unpaired surrogate becomes U+FFFD,
/// like the CLR's `string`), order kept, empty arguments kept. `args_from_os(std::env::args_os())` is the production call. An iterator that is empty (no program name) gives an empty vector.
pub fn args_from_os<I: IntoIterator<Item = OsString>>(os_args: I) -> Vec<String> {
    os_args
        .into_iter()
        .skip(1)
        .map(|arg| arg.to_string_lossy().into_owned())
        .collect()
}

/// `args_from_os(os_args)`, then `run(&args)`; returns the code of `run` unchanged (no clamping, no mapping: `ShellStartup::run` already returns 0, 1 = `EXIT_STARTUP_FAILED`, 7 =
/// `EXIT_SMOKE_TIMEOUT` or the forced code). Never catches a panic of `run` (`run` never panics by its own contract; a bug must stay visible as exit code 101 after the panic hook logged it).
pub fn run_main<I, F>(os_args: I, run: F) -> i32
where
    I: IntoIterator<Item = OsString>,
    F: FnOnce(&[String]) -> i32,
{
    let args = args_from_os(os_args);
    run(&args)
}

/// The production runner: `ShellStartup::run(args, ShellStartupOptions::default())` (the default options read `PHOTOREVIEW_RS_INSTANCE_PREFIX`, `PHOTOREVIEW_RS_WARP`,
/// `PHOTOREVIEW_RS_NOWARM`, D-W8B6-26).
pub fn production_run(args: &[String]) -> i32 {
    ShellStartup::run(args, ShellStartupOptions::default())
}

/// What `main` does, in this order, and never returns:
///
/// 0. The current directory leaves the DLL search order (`pr_platform_win::dll_search`, Rust-only hardening), before
///    anything can load a library. An `Err` is logged `error_forced("DLL search path", ..)` and the start continues.
/// 1. `StaApartment::enter()` (C# `[STAThread]`). An `Err` is logged `AppLog::global().error_forced("COM apartment", ..)` and the start continues without the guard (drag and drop will not
///    register; everything else works).
/// 2. `code = run_main(std::env::args_os(), production_run)`.
/// 3. The guard is dropped (`CoUninitialize`) AFTER `run` returned, i.e. after the window, the dispatcher and the services are gone.
/// 4. `std::process::exit(code)`: the code is an `i32` (a forced smoke code may exceed `u8`, so `ExitCode` is not used).
pub fn main_entry() -> ! {
    if let Err(error) = remove_current_directory_from_dll_search() {
        AppLog::global().error_forced("DLL search path", &error);
    }
    let apartment = enter_apartment_or_log(StaApartment::enter, |error| {
        AppLog::global().error_forced(APARTMENT_LOG_MESSAGE, error);
    });
    let code = run_main(std::env::args_os(), production_run);
    // `process::exit` does not run destructors of locals: drop the apartment guard explicitly, after `run` has returned.
    drop(apartment);
    std::process::exit(code)
}

/// The message of the forced error-log line written when the COM apartment cannot be entered.
pub const APARTMENT_LOG_MESSAGE: &str = "COM apartment";

/// Step 1 of [`main_entry`] with the apartment call and the log sink as parameters (the seam that makes the error branch testable, `main_entry` itself never returns): `Ok(guard)` gives
/// `Some(guard)` and logs nothing; `Err(error)` calls `log(&error)` exactly once and gives `None` (the start continues without the guard).
pub fn enter_apartment_or_log<G, E, F, L>(enter: F, log: L) -> Option<G>
where
    F: FnOnce() -> Result<G, E>,
    L: FnOnce(&E),
{
    match enter() {
        Ok(guard) => Some(guard),
        Err(error) => {
            log(&error);
            None
        }
    }
}
