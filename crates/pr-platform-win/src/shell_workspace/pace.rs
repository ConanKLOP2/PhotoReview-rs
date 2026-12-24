//! Rust-only (no C# counterpart): at most one slider change per frame (step W10). Pointer moves are kept, the newest
//! replacing the older, until the window's frame clock ticks.

use std::cell::Cell;
use std::rc::Rc;

use crate::host::frame_clock::base::{FrameHandlerId, FrameTick, HostFrameClock};

/// Holds the newest value until the next frame. It is on the clock only while values arrive, so an idle window is not
/// woken.
pub struct DragPacer<T> {
    clock: Rc<dyn HostFrameClock>,
    /// Runs at each frame; it calls [`Self::frame`].
    on_frame: Rc<dyn Fn()>,
    waiting: Cell<Option<T>>,
    tick: Cell<Option<FrameHandlerId>>,
}

impl<T> std::fmt::Debug for DragPacer<T> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DragPacer")
            .field("tick", &self.tick.get())
            .finish_non_exhaustive()
    }
}

impl<T> DragPacer<T> {
    pub fn new(clock: Rc<dyn HostFrameClock>, on_frame: Rc<dyn Fn()>) -> Self {
        Self {
            clock,
            on_frame,
            waiting: Cell::new(None),
            tick: Cell::new(None),
        }
    }

    /// Replaces the waiting value and asks for frames.
    pub fn push(&self, value: T) {
        self.waiting.set(Some(value));
        if self.tick.get().is_none() {
            let on_frame = Rc::clone(&self.on_frame);
            let id = self.clock.subscribe(Box::new(move |_: &FrameTick| on_frame()));
            self.tick.set(Some(id));
        }
    }

    /// The value of this frame. A frame without one leaves the clock.
    pub fn frame(&self) -> Option<T> {
        let value = self.waiting.take();
        if value.is_none() {
            self.leave();
        }
        value
    }

    /// The waiting value now (the drag ends), and leaves the clock.
    pub fn flush(&self) -> Option<T> {
        self.leave();
        self.waiting.take()
    }

    fn leave(&self) {
        if let Some(id) = self.tick.take() {
            self.clock.unsubscribe(id);
        }
    }
}
