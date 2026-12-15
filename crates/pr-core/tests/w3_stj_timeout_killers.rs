//! Cursor-loop guards for `settings/app_settings.rs`: a mutated loop never advances, so each input is parsed on its own
//! worker thread and awaited with `recv_timeout`; a stuck loop fails the test instead of hanging the run.
//! The guard is generous (a correct parse takes microseconds). A stuck worker thread is leaked; it dies with the test process.
use pr_core::settings::app_settings::json::{self, JsonValue};
use std::sync::mpsc;
use std::time::Duration;

const GUARD: Duration = Duration::from_secs(10);

/// Runs `work` on a fresh thread; panics (fails the test) when it does not finish within [`GUARD`].
fn bounded<T: Send + 'static>(what: &str, work: impl FnOnce() -> T + Send + 'static) -> T {
    let (tx, rx) = mpsc::channel();
    std::thread::Builder::new()
        .name(format!("stj-{what}"))
        .spawn(move || {
            let _ = tx.send(work());
        })
        .expect("spawn worker");
    match rx.recv_timeout(GUARD) {
        Ok(value) => value,
        Err(error) => {
            panic!("{what}: parser did not finish within {GUARD:?} ({error}); a cursor loop no longer advances")
        }
    }
}

fn parse(text: &'static str) -> JsonValue {
    bounded(text, move || json::parse(text)).unwrap_or_else(|e| panic!("{text:?} must parse: {e:?}"))
}

fn string_to_f64(text: &'static str) -> Option<f64> {
    bounded(text, move || {
        json::to_f64(&json::parse(&format!("\"{text}\"")).expect("string literal"))
    })
}

// skip_plain_ws: leading blanks.
#[test]
fn leading_whitespace_is_skipped_to_the_value() {
    assert_eq!(parse(" true"), JsonValue::Bool(true));
    assert_eq!(parse(" \t\r\n true"), JsonValue::Bool(true));
}

// skip_ws block-comment body.
#[test]
fn block_comment_body_is_scanned_to_its_end() {
    assert_eq!(parse("/*x*/true"), JsonValue::Bool(true));
    assert_eq!(parse("/*xyz*/true"), JsonValue::Bool(true));
}

// parse_number: integer, fraction and exponent digits.
#[test]
fn number_digit_runs_are_consumed_to_the_delimiter() {
    assert_eq!(parse("1"), JsonValue::Number("1".into()));
    assert_eq!(parse("123"), JsonValue::Number("123".into()));
    assert_eq!(parse("0.1"), JsonValue::Number("0.1".into()));
    assert_eq!(parse("0.125"), JsonValue::Number("0.125".into()));
    assert_eq!(parse("0e1"), JsonValue::Number("0e1".into()));
    assert_eq!(parse("1E+25"), JsonValue::Number("1E+25".into()));
}

// is_decimal_literal: integer, fraction and exponent digits, reached through `to_f64` of a string value.
#[test]
fn decimal_string_digit_runs_are_consumed_to_the_end() {
    assert_eq!(string_to_f64("1"), Some(1.0));
    assert_eq!(string_to_f64("12"), Some(12.0));
    assert_eq!(string_to_f64(".1"), Some(0.1));
    assert_eq!(string_to_f64("1.25"), Some(1.25));
    assert_eq!(string_to_f64("0e1"), Some(0.0));
    assert_eq!(string_to_f64("1e2"), Some(100.0));
}
