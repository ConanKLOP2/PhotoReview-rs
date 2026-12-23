//! Run support for the `presenters/benchmark.rs` survivors (390:51, 832:14, 833:59, 833:17). Hand-written, no golden file, no sleep.
//! None of these mutants can be closed by a run: the tests pin the behaviour that stays equal under them.

use pr_app::presenters::benchmark::{BenchmarkPresenter, BenchmarkScanError, enumerate_image_files};
use pr_core::sync::CancelToken;
use pr_test_support::TempRoot;

/// benchmark.rs:390:51 `files.len() > limit` -> `>=`. The branches differ only when `files.len() == limit`, where `files[..limit]` IS
/// the whole slice, so the copy is the same list either way. Run for every length `1..=3000` with the limit EQUAL to the length,
/// and for the neighbours `limit = len - 1` and `len + 1`, on distinct strings (a swap or a drop would show).
/// RUN-SUPPORTED, not a closure: the domain is every length up to `i32::MAX`; only a bounded part can be allocated and run.
#[test]
fn a_limit_equal_to_the_list_length_returns_the_whole_list() {
    for len in 1..=3000usize {
        let files: Vec<String> = (0..len).map(|i| format!("folder/img-{i:05}.jpg")).collect();
        let limit = i32::try_from(len).expect("small");
        assert_eq!(
            BenchmarkPresenter::apply_image_limit(&files, limit),
            files,
            "limit == len == {len}"
        );
        assert_eq!(
            BenchmarkPresenter::apply_image_limit(&files, limit + 1),
            files,
            "limit == len + 1, len {len}"
        );
        assert_eq!(
            BenchmarkPresenter::apply_image_limit(&files, limit - 1),
            if len == 1 {
                files.clone()
            } else {
                files[..len - 1].to_vec()
            },
            "limit == len - 1 (a zero limit means no limit), len {len}"
        );
    }
}

/// Poll-pattern mutants of the cancel loop only change how often the token is polled; a canceled token stays canceled (no reset), so the result is the same.
/// An entry I/O error after cancellation cannot be provoked from a test, so this stays OPEN. Pins a token canceled before the call, never canceled, and flag stickiness.
#[test]
fn a_canceled_token_stays_canceled_and_decides_the_result_of_a_scan() {
    let token = CancelToken::new();
    assert!(token.check().is_ok());
    token.cancel();
    for _ in 0..1000 {
        assert!(token.check().is_err(), "a canceled token must stay canceled");
    }
    let root = TempRoot::new("mut3-enumerate");
    let folder = root.join("photos");
    std::fs::create_dir(&folder).expect("folder");
    for i in 0..600 {
        std::fs::write(folder.join(format!("p{i}.jpg")), b"x").expect("file");
    }
    let text = folder.to_string_lossy().into_owned();
    assert_eq!(
        enumerate_image_files(&text, 0, &token),
        Err(BenchmarkScanError::Canceled)
    );
    let listed = enumerate_image_files(&text, 0, &CancelToken::new()).expect("not canceled");
    assert_eq!(listed.len(), 600);
}

/// Reference: the C# rule as the old Rust code wrote it (`limit > 0 && len > limit => first limit, else a copy`).
fn apply_image_limit_reference(files: &[String], limit: i32) -> Vec<String> {
    match usize::try_from(limit) {
        Ok(limit) if limit > 0 && files.len() > limit => files[..limit].to_vec(),
        _ => files.to_vec(),
    }
}

/// `apply_image_limit` (`files.get(..limit)` form) equals the old comparison form for every length 0..=70 and every limit in
/// -3..=75 plus `i32::MIN`, `-1`, `0`, `i32::MAX` (len == limit, len == limit +- 1, limit <= 0 and limit far above len included).
#[test]
fn apply_image_limit_matches_the_comparison_form_on_every_boundary() {
    for len in 0..=70usize {
        let files: Vec<String> = (0..len).map(|i| format!("d/f{i:03}.jpg")).collect();
        let limits = (-3..=75i32).chain([i32::MIN, i32::MIN + 1, i32::MAX - 1, i32::MAX]);
        for limit in limits {
            assert_eq!(
                BenchmarkPresenter::apply_image_limit(&files, limit),
                apply_image_limit_reference(&files, limit),
                "len {len} limit {limit}"
            );
        }
    }
    assert!(BenchmarkPresenter::apply_image_limit(&[], 0).is_empty());
}
