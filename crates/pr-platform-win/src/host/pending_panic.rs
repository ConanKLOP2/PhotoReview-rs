//! Rust form of the exception handling of `PhotoReview.Shell.Win32/Hosting/WndProcThunk.cs` (`Capture`/`RethrowPending`, lines 16-38).
//!
//! A panic must never unwind out of an `extern "system"` window procedure (Rust aborts). C# captured the exception in the thunk, returned 0 and rethrew it right after the native call; here a
//! `thread_local!` slot holds the FIRST payload (later panics are dropped, C# `pendingException ??=`) and `rethrow_pending` uses `std::panic::resume_unwind`.
//! The UI thread itself does not catch panics (R0003); this only carries one across the OS frames.

use std::any::Any;
use std::cell::RefCell;
use std::panic::{UnwindSafe, catch_unwind, resume_unwind};

thread_local! {
    /// C# `[ThreadStatic] pendingException`.
    static PENDING: RefCell<Option<Box<dyn Any + Send>>> = const { RefCell::new(None) };
}

/// C# `Capture(exception)`: stores `payload` unless one is already pending on this thread (first wins).
pub fn capture(payload: Box<dyn Any + Send>) {
    // `try_with`: during thread-local teardown the slot is gone; the payload is simply dropped then.
    let rejected = PENDING
        .try_with(|slot| {
            let mut slot = slot.borrow_mut();
            if slot.is_none() {
                *slot = Some(payload);
                None
            } else {
                Some(payload)
            }
        })
        .unwrap_or(None);
    // A dropped payload may run arbitrary `Drop` code: outside the borrow.
    drop(rejected);
}

/// `true` when this thread holds a captured panic.
pub fn has_pending() -> bool {
    PENDING.try_with(|slot| slot.borrow().is_some()).unwrap_or(false)
}

/// C# `RethrowPending()`: takes the payload (the slot is empty afterwards) and `resume_unwind`s it; returns normally when nothing is pending.
///
/// `resume_unwind` does not call the panic hook again: the hook already ran where the panic started (inside the window procedure), so the message
/// is printed once.
pub fn rethrow_pending() {
    let payload = PENDING.try_with(|slot| slot.borrow_mut().take()).unwrap_or(None);
    if let Some(payload) = payload {
        resume_unwind(payload);
    }
}

/// The panic guard of every window procedure: runs `body` under `catch_unwind`; on a panic it `capture`s the payload and returns `on_panic`
/// (C# `catch (Exception) { Capture(ex); return 0; }`). Never unwinds.
pub fn guarded<R>(on_panic: R, body: impl FnOnce() -> R + UnwindSafe) -> R {
    match catch_unwind(body) {
        Ok(value) => value,
        Err(payload) => {
            capture(payload);
            on_panic
        }
    }
}
