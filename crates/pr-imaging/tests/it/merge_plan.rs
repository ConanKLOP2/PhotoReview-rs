//! Tests for `pr_imaging::merge::plan` (Rust only). The expected sizes repeat the formula of the module in Python.

use pr_imaging::memory_headroom::MemoryInfo;
use pr_imaging::merge::plan::{
    MAX_BUDGET_BYTES, MIN_BUDGET_BYTES, MergeMemory, MergePlan, MergePlanError, MergeRequest, MergeSource, OutputSize,
    RESERVE_BYTES, UNKNOWN_MEMORY_BUDGET_BYTES, merge_budget, plan_scale,
};

const MIB: i64 = 1024 * 1024;
const GIB: i64 = 1024 * MIB;

fn jpeg(held_bytes: u64) -> MergeSource {
    MergeSource {
        held_bytes,
        full_decode_bytes: 0,
    }
}

/// A machine with `free` bytes still unused.
fn free(free: i64) -> impl Fn() -> MemoryInfo + Send + Sync {
    move || MemoryInfo {
        total_available: 32 * GIB,
        load: 32 * GIB - free,
    }
}

fn plenty() -> impl Fn() -> MemoryInfo + Send + Sync {
    free(16 * GIB)
}

fn plan(
    width: u32,
    height: u32,
    sources: &[MergeSource],
    output: OutputSize,
    memory: &(impl Fn() -> MemoryInfo + Send + Sync),
) -> Result<MergePlan, MergePlanError> {
    let request = MergeRequest {
        width,
        height,
        sources,
        output,
    };
    plan_scale(&request, memory)
}

fn size(result: Result<MergePlan, MergePlanError>) -> (u32, u32) {
    let plan = result.expect("a plan");
    (plan.width, plan.height)
}

#[test]
fn three_24_mp_photos_are_blended_near_full_size() {
    let sources = [jpeg(6_000_000); 3];
    let planned = plan(6000, 4000, &sources, OutputSize::default(), &plenty()).expect("a plan");
    assert_eq!((planned.width, planned.height), (5802, 3868));
    assert!((planned.scale - 0.967).abs() < 1e-9, "{}", planned.scale);
    assert_eq!(planned.memory, MergeMemory::estimate(5802, 3868, &sources));
    assert!(planned.memory.peak() <= MAX_BUDGET_BYTES);
    assert!(MergeMemory::estimate(5803, 3869, &sources).peak() > MAX_BUDGET_BYTES);
}

#[test]
fn five_24_mp_photos_are_reduced() {
    let sources = [jpeg(6_000_000); 5];
    let planned = plan(6000, 4000, &sources, OutputSize::default(), &plenty());
    assert_eq!(size(planned), (4700, 3133));
}

#[test]
fn each_phase_counts_its_own_buffers() {
    let sources = [
        MergeSource {
            held_bytes: 1000,
            full_decode_bytes: 500,
        },
        MergeSource {
            held_bytes: 2000,
            full_decode_bytes: 900,
        },
        jpeg(3000),
    ];
    // Frame 600 x 400 x 4 = 960 000 bytes; the strip is as high as the picture: 240 000 x (31 + 3 x 4).
    let expected = MergeMemory {
        decode: 2_886_900,
        fusion: 14_166_000,
        encode: 2_406_000,
    };
    assert_eq!(MergeMemory::estimate(600, 400, &sources), expected);
    assert_eq!(expected.peak(), 14_166_000);
}

#[test]
fn a_full_raw_decode_is_counted_and_reduces_the_picture() {
    let raw = MergeSource {
        held_bytes: 25_000_000,
        full_decode_bytes: 408_997_120,
    };
    let full = plan(6000, 4000, &[raw; 3], OutputSize::default(), &plenty());
    assert_eq!(size(full), (2570, 1713));
    let preview = plan(6000, 4000, &[jpeg(25_000_000); 3], OutputSize::default(), &plenty());
    assert_eq!(size(preview), (5415, 3610));
}

#[test]
fn the_output_choice_limits_the_pixels() {
    assert_eq!(OutputSize::default(), OutputSize::Megapixels40);
    let sources = [jpeg(6_000_000); 3];
    let small = plan(6000, 4000, &sources, OutputSize::Megapixels16, &plenty());
    assert_eq!(size(small), (4898, 3265));
    // A small photo is never enlarged.
    let tiny = plan(600, 400, &sources, OutputSize::Megapixels40, &plenty()).expect("a plan");
    assert_eq!((tiny.width, tiny.height), (600, 400));
    assert!((tiny.scale - 1.0).abs() < f64::EPSILON);
}

#[test]
fn unknown_memory_uses_the_fixed_budget() {
    let unknown = || MemoryInfo {
        total_available: 0,
        load: 7,
    };
    assert_eq!(merge_budget(&unknown), Some(UNKNOWN_MEMORY_BUDGET_BYTES));
    let planned = plan(6000, 4000, &[jpeg(6_000_000); 3], OutputSize::default(), &unknown);
    assert_eq!(size(planned), (3724, 2483));
}

#[test]
fn the_budget_keeps_a_reserve_and_has_a_floor_and_a_ceiling() {
    let reserve = i64::try_from(RESERVE_BYTES).expect("fits");
    let floor = i64::try_from(MIN_BUDGET_BYTES).expect("fits");
    assert_eq!(merge_budget(&free(16 * GIB)), Some(MAX_BUDGET_BYTES));
    assert_eq!(merge_budget(&free(reserve + 300 * MIB)), Some(300 * 1024 * 1024));
    assert_eq!(merge_budget(&free(reserve + floor)), Some(MIN_BUDGET_BYTES));
    assert_eq!(merge_budget(&free(reserve + floor - 1)), None);
    assert_eq!(merge_budget(&free(-GIB)), None);
    let refused = plan(600, 400, &[jpeg(0); 2], OutputSize::default(), &free(reserve));
    assert_eq!(refused, Err(MergePlanError::NotEnoughMemory));
}

#[test]
fn a_larger_budget_never_gives_a_smaller_picture() {
    let sources = [jpeg(6_000_000); 5];
    let mut last = 0;
    for megabytes in (128..=640).step_by(16) {
        let memory = free(GIB + megabytes * MIB);
        let (width, _) = size(plan(6000, 4000, &sources, OutputSize::default(), &memory));
        assert!(width >= last, "{megabytes} MiB gave {width} after {last}");
        last = width;
    }
    assert_eq!(last, 4700);
}

#[test]
fn huge_inputs_saturate_instead_of_wrapping() {
    let most = MergeSource {
        held_bytes: u64::MAX,
        full_decode_bytes: u64::MAX,
    };
    let estimate = MergeMemory::estimate(u32::MAX, u32::MAX, &[most; 3]);
    assert_eq!(estimate.decode, u64::MAX);
    assert_eq!(estimate.fusion, u64::MAX);
    assert_eq!(estimate.encode, u64::MAX);

    let refused = plan(u32::MAX, u32::MAX, &[most; 2], OutputSize::default(), &plenty());
    assert_eq!(refused, Err(MergePlanError::NotEnoughMemory));
    let reduced = plan(u32::MAX, u32::MAX, &[jpeg(0); 2], OutputSize::default(), &plenty());
    assert_eq!(size(reduced), (5729, 5729));
}

#[test]
fn one_photo_or_an_empty_size_has_no_plan() {
    let one = plan(600, 400, &[jpeg(0)], OutputSize::default(), &plenty());
    assert_eq!(one, Err(MergePlanError::TooFewPhotos));
    for (width, height) in [(0, 400), (600, 0)] {
        let empty = plan(width, height, &[jpeg(0); 2], OutputSize::default(), &plenty());
        assert_eq!(empty, Err(MergePlanError::EmptySize));
    }
}
