//! Composition and start-up of the shell binary. `composition_root` and `secondary_dialogs` live in this crate because they name both `pr-app` and `pr-platform-win` types.

pub mod composition_root;
pub mod secondary_dialogs;

// Options, the service graph seam, the single-instance gate, the first half of `StartupCoreAsync`, the shared state.
pub mod error;
pub mod graph;
pub mod instance;
pub mod options;
pub mod phase_one;
pub mod state;

// The main window, the forwarded-open target, the overlay view model, journal recovery, smoke, shutdown, and the entry point `ShellStartup::run`.
pub mod forward_target;
pub mod overlay_vm;
pub mod recovery;
pub mod run;
mod second_screen;
pub mod shutdown;
pub mod smoke;
pub mod window;
mod workspace;
