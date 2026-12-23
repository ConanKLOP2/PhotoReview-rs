//! Tests (part 4) for `recovery_retry.rs`. Scripted fakes only (no real disk, no Recycle Bin, no sleeps).

use crate::recovery_retry_support;

use recovery_retry_support::*;

// The Debug output of `RecoveryRetryService` is not empty.
#[test]
fn recovery_retry_service_debug_names_the_type_and_reports_which_collaborators_are_set() {
    let rig = Rig::new();
    let bare = format!("{:?}", rig.service());
    assert!(bare.starts_with("RecoveryRetryService"), "{bare}");
    assert!(bare.contains("has_recycle_bin: false"), "{bare}");
    assert!(bare.contains("has_allow_permanent_delete: false"), "{bare}");
    assert!(bare.contains("has_file_action_gate: false"), "{bare}");

    let with_bin = format!("{:?}", rig.service().with_recycle_bin(rig.bin(BinConfig::default())));
    assert!(with_bin.contains("has_recycle_bin: true"), "{with_bin}");
    assert!(with_bin.contains("has_allow_permanent_delete: false"), "{with_bin}");
}

// `size` of the Prepared JournalEntry of retry_core is unobservable: precheck_single only returns the stat when
// `stat.length == failed.size`, so the `..failed.clone()` fallback carries the same size.
