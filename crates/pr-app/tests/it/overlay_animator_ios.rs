//! Rust-only (no C# twin): the spring-like ease-out of the iOS themes in `pr_app::overlay::animator`. Pure; no theme is switched here.

use std::collections::BTreeMap;

use pr_app::input::frame_clock::FrameTick;
use pr_app::overlay::animator::{Animator, OpacityStore, ease, ease_spring_out, easing_for_motion};
use pr_app::overlay::contracts::Easing;
use pr_app::theme::MotionKind;

const TICKS_PER_MS: i64 = 10_000;

#[derive(Default)]
struct MapStore(BTreeMap<String, f32>);

impl OpacityStore for MapStore {
    fn opacity(&self, element_id: &str) -> Option<f32> {
        self.0.get(element_id).copied()
    }

    fn set_opacity(&mut self, element_id: &str, opacity: f32) {
        self.0.insert(element_id.to_owned(), opacity);
    }
}

fn tick(timestamp: i64) -> FrameTick {
    FrameTick {
        timestamp,
        rendering_time_ms: 0.0,
        timing: None,
    }
}

#[test]
fn spring_out_hits_both_ends_exactly_and_clamps() {
    assert_eq!(ease_spring_out(0.0), 0.0);
    assert_eq!(ease_spring_out(1.0), 1.0);
    assert_eq!(ease_spring_out(-3.0), 0.0);
    assert_eq!(ease_spring_out(7.0), 1.0);
    assert_eq!(ease_spring_out(f64::NAN), 1.0);
}

#[test]
fn spring_out_is_monotonic_never_overshoots_and_starts_faster_than_linear() {
    let mut last = 0.0;
    for i in 0..=1000 {
        let v = ease_spring_out(f64::from(i) / 1000.0);
        assert!(v >= last, "monotonic at {i}");
        assert!((0.0..=1.0).contains(&v), "within 0..=1 at {i}: {v}");
        last = v;
    }
    assert!(
        ease_spring_out(0.1) > 0.15,
        "ease-out: fast start (linear would be 0.1)"
    );
    assert!(ease_spring_out(0.5) > 0.9, "most of the travel is done by half time");
}

#[test]
fn ease_dispatches_ios_out_and_leaves_the_csharp_curves_alone() {
    assert_eq!(ease(Easing::IosOut, 0.3), ease_spring_out(0.3));
    assert_eq!(ease(Easing::Linear, 0.3), 0.3);
    assert_eq!(ease(Easing::QuadraticOut, 0.5), 0.75);
    assert_eq!(Easing::Linear as i32, 0);
    assert_eq!(Easing::QuadraticOut as i32, 1);
}

#[test]
fn easing_for_motion_keeps_the_classic_easing_and_switches_ios_to_the_spring() {
    for classic in [Easing::Linear, Easing::QuadraticOut] {
        assert_eq!(easing_for_motion(MotionKind::Classic, classic), classic);
        assert_eq!(easing_for_motion(MotionKind::Ios, classic), Easing::IosOut);
    }
}

#[test]
fn a_fade_with_the_spring_easing_ends_exactly_at_the_target_and_stays_in_range() {
    let mut animator = Animator::new(1000).expect("positive frequency");
    let mut store = MapStore::default();
    store.set_opacity("toolbar", 0.0);
    let effect = animator
        .fade_to(&mut store, "toolbar", 1.0, 150 * TICKS_PER_MS, Easing::IosOut)
        .expect("not disposed");
    assert!(effect.request_frame);
    let mut last = 0.0_f32;
    for ms in (0..=150).step_by(10) {
        animator.on_frame(&mut store, &tick(ms));
        let v = store.opacity("toolbar").unwrap_or(f32::NAN);
        assert!((0.0..=1.0).contains(&v) && v >= last, "frame {ms}: {v}");
        last = v;
    }
    assert_eq!(last, 1.0);
    assert!(!animator.is_animating());
}
