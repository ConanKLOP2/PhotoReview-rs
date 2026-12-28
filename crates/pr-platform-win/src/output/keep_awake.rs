//! Rust-only (no C# counterpart): keeping the machine awake during a job.

use std::any::Any;
use std::cell::Cell;
use std::marker::PhantomData;

use pr_app::viewmodels::main::KeepAwake;
use windows::Win32::System::Power::{ES_CONTINUOUS, ES_DISPLAY_REQUIRED, EXECUTION_STATE, SetThreadExecutionState};

thread_local! {
    static HOLDERS: Cell<u32> = const { Cell::new(0) };
}

/// Keeps the display on (and with it the machine) while a guard of [`KeepAwake::hold`] lives.
#[derive(Debug, Clone, Copy, Default)]
pub struct DisplayAwake;

/// The request belongs to the thread that made it, so the guard cannot leave that thread.
struct Hold(PhantomData<*const ()>);

impl KeepAwake for DisplayAwake {
    fn hold(&self) -> Box<dyn Any> {
        HOLDERS.set(HOLDERS.get().saturating_add(1));
        set_state(EXECUTION_STATE(ES_CONTINUOUS.0 | ES_DISPLAY_REQUIRED.0));
        Box::new(Hold(PhantomData))
    }
}

impl Drop for Hold {
    fn drop(&mut self) {
        let left = HOLDERS.get().saturating_sub(1);
        HOLDERS.set(left);
        // The last holder gives the request back.
        if left == 0 {
            set_state(ES_CONTINUOUS);
        }
    }
}

fn set_state(state: EXECUTION_STATE) {
    // SAFETY: takes flags by value and changes only the execution state of the calling thread.
    unsafe {
        SetThreadExecutionState(state);
    }
}
