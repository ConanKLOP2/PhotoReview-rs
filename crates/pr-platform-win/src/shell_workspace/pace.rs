//! Rust-only (no C# counterpart): how much work follows a change. At most one slider change per frame (step W10):
//! pointer moves are kept, the newest replacing the older, until the window's frame clock ticks. And a pan reads only
//! the panels that show the scroll position again.

use std::cell::Cell;
use std::rc::Rc;

use pr_app::input::primitives::SizeD;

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

/// What the next panel refresh has to read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Refresh {
    Full,
    /// Only the scroll position of the photo moved.
    ViewportOnly,
}

/// Decides between the two. A wish for a full refresh wins over a layout one and holds until a full refresh completed.
#[derive(Debug, Default)]
pub struct RefreshNeed {
    full: bool,
    /// Viewport extent and photo size of the last completed full refresh; `None` before it and while one runs.
    done: Option<(SizeD, SizeD)>,
}

impl RefreshNeed {
    pub fn request_full(&mut self) {
        self.full = true;
    }

    /// A viewport layout: a pan leaves both sizes alone, a zoom or a resize does not.
    pub fn request_layout(&mut self, extent: SizeD, photo: SizeD) {
        if self.done != Some((extent, photo)) {
            self.full = true;
        }
    }

    /// The refresh that starts now.
    pub fn take(&mut self) -> Refresh {
        if self.full || self.done.is_none() {
            self.begin_full();
            Refresh::Full
        } else {
            Refresh::ViewportOnly
        }
    }

    /// A full refresh starts: until [`Self::full_done`] every other one is full too. A wish made while it runs stays.
    pub fn begin_full(&mut self) {
        self.full = false;
        self.done = None;
    }

    pub fn full_done(&mut self, extent: SizeD, photo: SizeD) {
        self.done = Some((extent, photo));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const EXTENT: SizeD = SizeD {
        width: 800.0,
        height: 600.0,
    };
    const PHOTO: SizeD = SizeD {
        width: 1600.0,
        height: 1200.0,
    };

    fn refreshed() -> RefreshNeed {
        let mut need = RefreshNeed::default();
        need.request_full();
        assert_eq!(need.take(), Refresh::Full);
        need.full_done(EXTENT, PHOTO);
        need
    }

    #[test]
    fn the_first_refresh_is_full() {
        let mut need = RefreshNeed::default();
        need.request_layout(EXTENT, PHOTO);
        assert_eq!(need.take(), Refresh::Full);
    }

    #[test]
    fn a_pan_reads_the_viewport_only() {
        let mut need = refreshed();
        need.request_layout(EXTENT, PHOTO);
        assert_eq!(need.take(), Refresh::ViewportOnly);
        need.request_layout(EXTENT, PHOTO);
        assert_eq!(need.take(), Refresh::ViewportOnly);
    }

    #[test]
    fn a_zoom_a_resize_or_another_photo_size_is_full() {
        let wider = |size: SizeD| SizeD {
            width: size.width + 1.0,
            ..size
        };
        let higher = |size: SizeD| SizeD {
            height: size.height + 1.0,
            ..size
        };
        for (extent, photo) in [
            (wider(EXTENT), PHOTO),
            (higher(EXTENT), PHOTO),
            (EXTENT, wider(PHOTO)),
            (EXTENT, higher(PHOTO)),
        ] {
            let mut need = refreshed();
            need.request_layout(extent, photo);
            assert_eq!(need.take(), Refresh::Full, "{extent:?} {photo:?}");
        }
    }

    #[test]
    fn full_wins_over_a_pan_in_either_order() {
        let mut need = refreshed();
        need.request_full();
        need.request_layout(EXTENT, PHOTO);
        assert_eq!(need.take(), Refresh::Full);

        let mut need = refreshed();
        need.request_layout(EXTENT, PHOTO);
        need.request_full();
        assert_eq!(need.take(), Refresh::Full);
    }

    #[test]
    fn a_full_refresh_that_did_not_complete_stays_full() {
        let mut need = refreshed();
        need.request_full();
        assert_eq!(need.take(), Refresh::Full);
        assert_eq!(need.take(), Refresh::Full);
        need.request_layout(EXTENT, PHOTO);
        assert_eq!(need.take(), Refresh::Full);
    }

    #[test]
    fn a_wish_made_during_a_full_refresh_outlives_it() {
        let mut need = refreshed();
        need.request_full();
        assert_eq!(need.take(), Refresh::Full);
        need.request_full();
        need.full_done(EXTENT, PHOTO);
        need.request_layout(EXTENT, PHOTO);
        assert_eq!(need.take(), Refresh::Full);
    }
}
