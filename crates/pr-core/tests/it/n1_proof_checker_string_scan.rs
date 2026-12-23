//! Run-proof that `self.pos + 4` -> `self.pos * 4` in `Scanner::string` (`checker.rs`, `let end = (self.pos + 4).min(len)`) is equivalent: the two differ
//! only for `pos` 0 or 1, and `string` is entered only after a consumed opening quote that follows the root `{`, so `pos >= 2`.
//! Runs a finite domain through the public `UpdateChecker::interpret`: bodies with every short key / value over ten units (multi-byte characters,
//! backslash, quote, control) against an independent oracle, plus every body of up to 4 characters (each must be `BadResponse`).
//! Meant to PASS with the original code and with the hand-applied mutant (proof of equivalence, not a killer).

use pr_core::updates::checker::UpdateChecker;
use pr_core::updates::version::{AppVersion, UpdateCheckResult, UpdateFailure};

fn current() -> AppVersion {
    AppVersion {
        major: 1,
        minor: 0,
        patch: 0,
        is_prerelease: false,
    }
}

fn all_strings(units: &[&str], max_len: usize) -> Vec<String> {
    let mut out = vec![String::new()];
    let mut frontier = vec![String::new()];
    for _ in 0..max_len {
        let mut next = Vec::new();
        for prefix in &frontier {
            for unit in units {
                next.push(format!("{prefix}{unit}"));
            }
        }
        out.extend(next.iter().cloned());
        frontier = next;
    }
    out
}

#[test]
fn members_with_multibyte_keys_and_values_match_a_serde_json_oracle() {
    let units = [
        "a",
        "\u{e9}",
        "\u{20ac}",
        "\u{1f600}",
        "\\",
        "n",
        "u",
        "0",
        "\"",
        "\u{1}",
    ];
    let base_body = r#"{"tag_name":"v9.9.9"}"#;
    let base = UpdateChecker::interpret(base_body, current());
    assert_ne!(
        base.failure(),
        UpdateFailure::BadResponse,
        "the base body is a valid release"
    );
    let bad = UpdateCheckResult::failed(UpdateFailure::BadResponse);
    let keys_long = all_strings(&units, 3);
    let keys_short = all_strings(&units, 2);
    let values_long = all_strings(&units, 3);
    let values_short = all_strings(&units, 2);
    let mut accepted = 0usize;
    let mut total = 0usize;
    for (keys, values) in [(&keys_long, &values_short), (&keys_short, &values_long)] {
        for k in keys {
            for v in values {
                let body = format!("{{\"tag_name\":\"v9.9.9\",\"k{k}\":\"{v}\"}}");
                let valid = matches!(
                    serde_json::from_str::<serde_json::Value>(&body),
                    Ok(serde_json::Value::Object(_))
                );
                let expected = if valid { &base } else { &bad };
                assert_eq!(&UpdateChecker::interpret(&body, current()), expected, "body {body:?}");
                accepted += usize::from(valid);
                total += 1;
            }
        }
    }
    assert!(total > 200_000, "total {total}");
    assert!(
        accepted > 20_000,
        "valid bodies exist, so the oracle is not vacuous: {accepted}"
    );
}

#[test]
fn bodies_whose_strings_start_at_offsets_0_and_1_are_bad_responses() {
    let units = ["\"", "a", "\u{e9}", "{", "}", ":", "\\", " "];
    let mut checked = 0;
    for body in all_strings(&units, 4) {
        assert_eq!(
            UpdateChecker::interpret(&body, current()).failure(),
            UpdateFailure::BadResponse,
            "body {body:?}"
        );
        checked += 1;
    }
    assert_eq!(checked, 1 + 8 + 64 + 512 + 4096);
}
