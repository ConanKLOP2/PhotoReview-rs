//! Rust-only (no C# counterpart): how much work follows a change. At most one slider change per frame (step W10) and
//! one refresh per frame for arriving thumbnails: the newest value replaces the older one until the window's frame clock
//! ticks. A painting brush is the exception: a frame takes all its positions. And a pan reads only the panels that show
//! the scroll position again. A drag step refreshes in its own job instead of waiting for the posted one. And a progress bar
//! without a share is on the clock only while it moves.

use std::cell::Cell;
use std::rc::{Rc, Weak};

use pr_app::input::primitives::SizeD;

use crate::host::frame_clock::base::{FrameHandlerId, FrameTick, HostFrameClock};

/// Holds the newest value until the next frame (slider moves, thumbnail arrivals). It is on the clock only while values
/// arrive, so an idle window is not woken.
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

impl<T> DragPacer<Vec<T>> {
    /// As [`DragPacer::push`], but nothing is replaced: the frame hands over every item since the last one, in order.
    pub fn collect(&self, item: T) {
        let mut waiting = self.waiting.take().unwrap_or_default();
        waiting.push(item);
        self.push(waiting);
    }

    /// A move of a drag: over a painted area it is collected, elsewhere it replaces the waiting one.
    pub fn hold(&self, item: T, painted: bool) {
        if painted {
            self.collect(item);
        } else {
            self.push(vec![item]);
        }
    }
}

/// Calls its closure at each frame from [`Self::start`] until the closure answers false.
pub struct Ticker {
    clock: Rc<dyn HostFrameClock>,
    on_frame: Rc<dyn Fn() -> bool>,
    tick: Rc<Cell<Option<FrameHandlerId>>>,
}

impl std::fmt::Debug for Ticker {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Ticker")
            .field("tick", &self.tick.get())
            .finish_non_exhaustive()
    }
}

impl Ticker {
    pub fn new(clock: Rc<dyn HostFrameClock>, on_frame: Rc<dyn Fn() -> bool>) -> Self {
        Self {
            clock,
            on_frame,
            tick: Rc::default(),
        }
    }

    /// Asks for frames; nothing changes while they already come.
    pub fn start(&self) {
        if self.tick.get().is_some() {
            return;
        }
        let on_frame = Rc::clone(&self.on_frame);
        let tick = Rc::clone(&self.tick);
        // Weak: the clock holds the handler.
        let clock: Weak<dyn HostFrameClock> = Rc::downgrade(&self.clock);
        let id = self.clock.subscribe(Box::new(move |_: &FrameTick| {
            if !on_frame()
                && let Some(id) = tick.take()
                && let Some(clock) = clock.upgrade()
            {
                clock.unsubscribe(id);
            }
        }));
        self.tick.set(Some(id));
    }

    /// Leaves the clock now.
    pub fn stop(&self) {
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
    /// A viewport layout that no refresh has taken yet, also one that leaves both sizes alone.
    layout: bool,
    /// Viewport extent and photo size of the last completed full refresh; `None` before it and while one runs.
    done: Option<(SizeD, SizeD)>,
}

impl RefreshNeed {
    pub fn request_full(&mut self) {
        self.full = true;
    }

    /// A viewport layout: a pan leaves both sizes alone, a zoom or a resize does not.
    pub fn request_layout(&mut self, extent: SizeD, photo: SizeD) {
        self.layout = true;
        if self.done != Some((extent, photo)) {
            self.full = true;
        }
    }

    /// The refresh that starts now.
    pub fn take(&mut self) -> Refresh {
        self.layout = false;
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

    /// A full refresh completed and nothing was asked for since: a posted job that is left over has nothing to read.
    pub fn is_idle(&self) -> bool {
        !self.full && !self.layout && self.done.is_some()
    }
}

/// A drag step, then its refresh in the same job: the posted one runs only after the frame clock, which may draw the
/// step with the old panels. `pending` is asked after the step; nothing asked for, nothing read.
pub fn step_then_refresh(step: impl FnOnce(), pending: impl FnOnce() -> bool, refresh: impl FnOnce()) {
    step();
    if pending() {
        refresh();
    }
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;

    use super::*;
    use crate::host::error::HostError;
    use crate::host::frame_clock::base::FrameHandler;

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

    #[test]
    fn idle_only_after_a_completed_full_refresh_with_no_wish_since() {
        assert!(!RefreshNeed::default().is_idle());
        assert!(refreshed().is_idle());

        let mut need = refreshed();
        need.request_full();
        assert!(!need.is_idle());

        let wider = SizeD {
            width: EXTENT.width + 1.0,
            ..EXTENT
        };
        for extent in [EXTENT, wider] {
            let mut need = refreshed();
            need.request_layout(extent, PHOTO);
            assert!(!need.is_idle(), "{extent:?}");
        }

        let mut need = refreshed();
        need.begin_full();
        assert!(!need.is_idle());
    }

    #[test]
    fn a_pan_after_an_idle_check_reads_the_viewport_only_and_is_idle_again() {
        let mut need = refreshed();
        assert!(need.is_idle());
        need.request_layout(EXTENT, PHOTO);
        assert!(!need.is_idle());
        assert_eq!(need.take(), Refresh::ViewportOnly);
        assert!(need.is_idle());
    }

    #[test]
    fn a_drag_step_refreshes_at_once_only_what_it_asked_for() {
        for (asks, expected) in [(true, &["step", "refresh"][..]), (false, &["step"][..])] {
            let pending = Cell::new(false);
            let calls = RefCell::new(Vec::new());
            step_then_refresh(
                || {
                    calls.borrow_mut().push("step");
                    pending.set(asks);
                },
                || pending.get(),
                || calls.borrow_mut().push("refresh"),
            );
            assert_eq!(*calls.borrow(), expected, "asks {asks}");
        }
    }

    type Handler = Rc<RefCell<FrameHandler>>;

    #[derive(Default)]
    struct Clock {
        next: Cell<FrameHandlerId>,
        handlers: RefCell<Vec<(FrameHandlerId, Handler)>>,
    }

    impl Clock {
        fn subscribers(&self) -> usize {
            self.handlers.borrow().len()
        }

        fn tick(&self) {
            let tick = FrameTick {
                timestamp: 0,
                rendering_time_ms: 0.0,
                timing: None,
            };
            let handlers: Vec<Handler> = self.handlers.borrow().iter().map(|(_, h)| Rc::clone(h)).collect();
            for handler in handlers {
                (handler.borrow_mut())(&tick);
            }
        }
    }

    impl HostFrameClock for Clock {
        fn subscribe(&self, handler: FrameHandler) -> FrameHandlerId {
            self.next.set(self.next.get() + 1);
            let id = self.next.get();
            self.handlers.borrow_mut().push((id, Rc::new(RefCell::new(handler))));
            id
        }
        fn unsubscribe(&self, id: FrameHandlerId) {
            self.handlers.borrow_mut().retain(|(other, _)| *other != id);
        }
        fn request_frame(&self) {}
        fn is_armed(&self) -> bool {
            false
        }
        fn tick_count(&self) -> i64 {
            0
        }
        fn wait_handle(&self) -> isize {
            0
        }
        fn deadline_timestamp(&self) -> i64 {
            0
        }
        fn ticks_until_deadline(&self) -> i64 {
            i64::MAX
        }
        fn on_signaled(&self) -> Result<bool, HostError> {
            Ok(false)
        }
        fn on_deadline(&self) -> Result<bool, HostError> {
            Ok(false)
        }
        fn dispose(&self) {}
    }

    struct Arrivals {
        clock: Rc<Clock>,
        pacer: Rc<DragPacer<()>>,
        /// Frames that delivered an arrival.
        delivered: Rc<Cell<u32>>,
        /// How many of the next such frames push again.
        again: Rc<Cell<u32>>,
    }

    fn arrivals() -> Arrivals {
        let clock = Rc::new(Clock::default());
        let delivered = Rc::new(Cell::new(0));
        let again = Rc::new(Cell::new(0));
        let pacer = Rc::new_cyclic(|weak: &Weak<DragPacer<()>>| {
            let weak = weak.clone();
            let delivered = Rc::clone(&delivered);
            let again = Rc::clone(&again);
            let on_frame: Rc<dyn Fn()> = Rc::new(move || {
                if let Some(pacer) = weak.upgrade()
                    && pacer.frame().is_some()
                {
                    delivered.set(delivered.get() + 1);
                    if again.get() > 0 {
                        again.set(again.get() - 1);
                        pacer.push(());
                    }
                }
            });
            DragPacer::new(Rc::clone(&clock) as Rc<dyn HostFrameClock>, on_frame)
        });
        Arrivals {
            clock,
            pacer,
            delivered,
            again,
        }
    }

    #[test]
    fn ten_arrivals_in_a_frame_are_delivered_once_and_an_empty_frame_leaves_the_clock() {
        let Arrivals {
            clock,
            pacer,
            delivered,
            ..
        } = arrivals();
        for _ in 0..10 {
            pacer.push(());
        }
        assert_eq!((clock.subscribers(), delivered.get()), (1, 0));

        clock.tick();
        assert_eq!((clock.subscribers(), delivered.get()), (1, 1));

        clock.tick();
        assert_eq!((clock.subscribers(), delivered.get()), (0, 1));
    }

    #[test]
    fn all_points_of_a_frame_arrive_together_and_in_order() {
        let clock = Rc::new(Clock::default());
        let taken = Rc::new(RefCell::new(Vec::new()));
        let pacer = Rc::new_cyclic(|weak: &Weak<DragPacer<Vec<u32>>>| {
            let weak = weak.clone();
            let taken = Rc::clone(&taken);
            let on_frame: Rc<dyn Fn()> = Rc::new(move || {
                if let Some(points) = weak.upgrade().and_then(|pacer| pacer.frame()) {
                    taken.borrow_mut().push(points);
                }
            });
            DragPacer::new(Rc::clone(&clock) as Rc<dyn HostFrameClock>, on_frame)
        });
        for point in 1..=3 {
            pacer.collect(point);
        }
        clock.tick();
        pacer.collect(4);
        pacer.collect(5);

        assert_eq!(pacer.flush(), Some(vec![4, 5]));
        assert_eq!(*taken.borrow(), [vec![1, 2, 3]]);
        assert_eq!(clock.subscribers(), 0);
    }

    #[test]
    fn a_painted_area_keeps_every_move_and_anything_else_the_newest() {
        let clock = Rc::new(Clock::default());
        let pacer: DragPacer<Vec<u32>> = DragPacer::new(clock as Rc<dyn HostFrameClock>, Rc::new(|| {}));
        pacer.hold(1, true);
        pacer.hold(2, true);
        assert_eq!(pacer.flush(), Some(vec![1, 2]));
        pacer.hold(3, false);
        pacer.hold(4, false);
        assert_eq!(pacer.flush(), Some(vec![4]));
    }

    #[test]
    fn a_flush_drops_the_waiting_arrival_and_leaves_the_clock() {
        let Arrivals {
            clock,
            pacer,
            delivered,
            ..
        } = arrivals();
        pacer.push(());

        assert_eq!(pacer.flush(), Some(()));

        assert_eq!(clock.subscribers(), 0);
        clock.tick();
        assert_eq!(delivered.get(), 0);
    }

    #[test]
    fn a_ticker_subscribes_once_and_leaves_when_nothing_moves() {
        let clock = Rc::new(Clock::default());
        let (frames, moving) = (Rc::new(Cell::new(0)), Rc::new(Cell::new(true)));
        let ticker = {
            let (frames, moving) = (Rc::clone(&frames), Rc::clone(&moving));
            Ticker::new(
                Rc::clone(&clock) as Rc<dyn HostFrameClock>,
                Rc::new(move || {
                    frames.set(frames.get() + 1);
                    moving.get()
                }),
            )
        };
        assert_eq!(clock.subscribers(), 0, "idle");
        ticker.start();
        ticker.start();
        assert_eq!(clock.subscribers(), 1);
        clock.tick();
        assert_eq!((clock.subscribers(), frames.get()), (1, 1));

        moving.set(false);
        clock.tick();
        assert_eq!((clock.subscribers(), frames.get()), (0, 2));
        clock.tick();
        assert_eq!(frames.get(), 2);

        moving.set(true);
        ticker.start();
        assert_eq!(clock.subscribers(), 1, "again after it left");
        ticker.stop();
        assert_eq!(clock.subscribers(), 0);
    }

    #[test]
    fn an_arrival_during_a_frame_is_delivered_by_the_next_one() {
        let Arrivals {
            clock,
            pacer,
            delivered,
            again,
        } = arrivals();
        again.set(1);
        pacer.push(());

        clock.tick();
        assert_eq!((clock.subscribers(), delivered.get()), (1, 1));
        clock.tick();
        assert_eq!(delivered.get(), 2);
        clock.tick();
        assert_eq!((clock.subscribers(), delivered.get()), (0, 2));
    }
}
