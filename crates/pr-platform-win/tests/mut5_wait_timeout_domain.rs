//! `host/message_loop.rs::wait_timeout_ms`: the `unwrap_or(INFINITE - 1)` arm is dead code. For `1 <= until < i64::MAX` the value `ms.min(0xFFFF_FFFE)` is always in `[1, 0xFFFF_FFFE]`,
//! so `u32::try_from` never fails; `until == i64::MAX` and `until <= 0` return before it. The test runs the real function at the extremes of that class (`ms` is monotonic in `until`
//! and `frequency`) against an `i128` reference. This is an extremal run plus the argument above, not a run over all of `i64 x i64`.
#![cfg(windows)]

use pr_platform_win::host::message_loop::wait_timeout_ms;

const INFINITE: u32 = 0xFFFF_FFFF;
const CAP: i128 = 0xFFFF_FFFE;

fn ms(until: i64, frequency: i64) -> i128 {
    let f = i128::from(frequency.max(1));
    (i128::from(until) * 1000 + f - 1) / f
}

#[test]
fn class_c_never_reaches_the_unwrap_or_arm_at_the_extremes() {
    let untils = [
        1i64,
        2,
        999,
        1000,
        1001,
        i64::MAX / 1000,
        i64::MAX / 1000 + 1,
        i64::MAX - 2,
        i64::MAX - 1,
    ];
    let frequencies = [
        i64::MIN,
        -1,
        0,
        1,
        2,
        999,
        1000,
        10_000_000,
        i64::MAX / 1000,
        i64::MAX - 1,
        i64::MAX,
    ];
    for &until in &untils {
        for &frequency in &frequencies {
            let wide = ms(until, frequency);
            assert!(wide >= 1, "until {until} frequency {frequency}: ms {wide} < 1");
            let capped = wide.min(CAP);
            assert!(
                u32::try_from(capped).is_ok(),
                "until {until} frequency {frequency}: the try_from argument {capped} does not fit u32"
            );
            assert_eq!(
                i128::from(wait_timeout_ms(until, frequency)),
                capped,
                "until {until} frequency {frequency}"
            );
        }
    }
    // The cap boundary: ms just below, at and above 0xFFFF_FFFE with frequency 1000 (ms == until).
    for ms_value in [0xFFFF_FFFDi64, 0xFFFF_FFFE, 0xFFFF_FFFF, 0x1_0000_0000, 0x1_0000_0001] {
        assert_eq!(
            i128::from(wait_timeout_ms(ms_value, 1000)),
            i128::from(ms_value).min(CAP),
            "ms {ms_value}"
        );
    }
    // Classes A and B never reach the expression.
    assert_eq!(wait_timeout_ms(i64::MAX, 1), INFINITE);
    assert_eq!(wait_timeout_ms(0, 1), 0);
    assert_eq!(wait_timeout_ms(i64::MIN, i64::MAX), 0);
}
