//! Tests for `pr_imaging::merge::plan` (Rust only). The expected sizes repeat the formula of the module in Python.

use pr_imaging::memory_headroom::MemoryInfo;
use pr_imaging::merge::plan::{
    MAX_BUDGET_BYTES, MIN_BUDGET_BYTES, MIN_OUTPUT_LONG_EDGE, MergeMemory, MergePlan, MergePlanError, MergeRequest,
    MergeSource, OutputSize, PanoMemory, PanoPlan, PanoRequest, RESERVE_BYTES, UNKNOWN_MEMORY_BUDGET_BYTES,
    merge_budget, plan_panorama, plan_scale,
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
fn three_24_mp_photos_are_blended_at_nearly_full_size() {
    let sources = [jpeg(6_000_000); 3];
    let planned = plan(6000, 4000, &sources, OutputSize::default(), &plenty()).expect("a plan");
    assert_eq!((planned.width, planned.height), (5973, 3982));
    assert!((planned.scale - 0.9955).abs() < 1e-9, "{}", planned.scale);
    assert_eq!(planned.memory, MergeMemory::estimate(5973, 3982, &sources));
    assert!(planned.memory.peak() <= MAX_BUDGET_BYTES);
}

#[test]
fn five_24_mp_photos_are_reduced() {
    let sources = [jpeg(6_000_000); 5];
    let planned = plan(6000, 4000, &sources, OutputSize::default(), &plenty()).expect("a plan");
    assert_eq!((planned.width, planned.height), (4955, 3303));
    assert!((planned.scale - 4955.0 / 6000.0).abs() < 1e-9, "{}", planned.scale);
    assert!(planned.memory.peak() <= MAX_BUDGET_BYTES);
    assert!(MergeMemory::estimate(4956, 3304, &sources).peak() > MAX_BUDGET_BYTES);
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
    // Frame 600 x 400 x 4 = 960 000 bytes; the strip is as high as the picture: 240 000 x (31 + 4); low levels 600 x 400 x 3 / 16 = 45 000.
    let expected = MergeMemory {
        decode: 2_886_900,
        fusion: 12_291_000,
        encode: 2_406_000,
    };
    assert_eq!(MergeMemory::estimate(600, 400, &sources), expected);
    assert_eq!(expected.peak(), 12_291_000);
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
    assert_eq!(size(preview), (5586, 3724));
}

#[test]
fn the_output_choice_limits_the_pixels() {
    assert_eq!(OutputSize::default(), OutputSize::Megapixels40);
    assert_eq!(OutputSize::Megapixels40.max_pixels(), 40_000_000);
    assert_eq!(OutputSize::Megapixels16.max_pixels(), 16_000_000);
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
    assert_eq!(size(planned), (3890, 2593));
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
    assert_eq!(last, 4955);
}

#[test]
fn a_picture_reduced_below_the_floor_is_refused() {
    assert_eq!(MIN_OUTPUT_LONG_EDGE, 1600);
    let memory = free(GIB + 200 * MIB);
    let raw = |full_decode_bytes| {
        [MergeSource {
            held_bytes: 3_200_000,
            full_decode_bytes,
        }; 3]
    };
    let at_floor = plan(6000, 4000, &raw(179_628_800), OutputSize::default(), &memory);
    assert_eq!(size(at_floor), (1600, 1067));
    let below = plan(6000, 4000, &raw(179_628_801), OutputSize::default(), &memory);
    assert_eq!(below, Err(MergePlanError::NotEnoughMemory));
    // The long edge counts, so an upright picture may be narrower than the floor.
    let upright = plan(4000, 6000, &raw(179_000_000), OutputSize::default(), &memory);
    assert_eq!(size(upright), (1082, 1623));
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
    assert_eq!(size(reduced), (5781, 5781));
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

fn pano(
    (width, height): (u32, u32),
    (canvas_width, canvas_height): (u32, u32),
    sources: &[MergeSource],
    output: OutputSize,
    memory: &(impl Fn() -> MemoryInfo + Send + Sync),
) -> Result<PanoPlan, MergePlanError> {
    let request = PanoRequest {
        width,
        height,
        canvas_width,
        canvas_height,
        sources,
        output,
    };
    plan_panorama(&request, memory)
}

fn sizes(result: Result<PanoPlan, MergePlanError>) -> ((u32, u32), (u32, u32)) {
    let plan = result.expect("a plan");
    ((plan.width, plan.height), (plan.canvas_width, plan.canvas_height))
}

#[test]
fn each_panorama_phase_counts_its_own_buffers() {
    let sources = [
        MergeSource {
            held_bytes: 1000,
            full_decode_bytes: 500,
        },
        MergeSource {
            held_bytes: 2000,
            full_decode_bytes: 900,
        },
    ];
    let expected = PanoMemory {
        decode: 3_483_900,
        compose: 6_846_360,
        encode: 6_312_843,
    };
    assert_eq!(PanoMemory::estimate((600, 400), (1500, 420), &sources), expected);
    assert_eq!(expected.peak(), 6_846_360);
}

#[test]
fn the_output_choice_limits_the_panorama_canvas() {
    let sources = [jpeg(6_000_000); 6];
    let large = plan_of_row(&sources, OutputSize::Megapixels40);
    assert_eq!((large.width, large.height), (3779, 2519));
    assert_eq!((large.canvas_width, large.canvas_height), (15116, 2646));
    assert!((large.scale - 3779.0 / 6000.0).abs() < 1e-9, "{}", large.scale);
    assert_eq!(
        large.memory,
        PanoMemory::estimate((3779, 2519), (15116, 2646), &sources)
    );
    let small = plan_of_row(&sources, OutputSize::Megapixels16);
    assert_eq!((small.width, small.height), (2390, 1593));
    assert_eq!((small.canvas_width, small.canvas_height), (9560, 1673));
}

/// Six 24 MP photos in a row.
fn plan_of_row(sources: &[MergeSource], output: OutputSize) -> PanoPlan {
    pano((6000, 4000), (24_000, 4200), sources, output, &plenty()).expect("a plan")
}

#[test]
fn panorama_memory_and_side_limits_reduce_or_refuse() {
    let memory = free(GIB + 256 * MIB);
    let reduced = pano(
        (6000, 4000),
        (13_000, 4000),
        &[jpeg(6_000_000); 3],
        OutputSize::default(),
        &memory,
    );
    assert_eq!(sizes(reduced), ((3954, 2636), (8567, 2636)));
    // A canvas side stays within 65535.
    let long = pano(
        (6000, 100),
        (200_000, 100),
        &[jpeg(6_000_000); 2],
        OutputSize::default(),
        &plenty(),
    );
    assert_eq!(sizes(long), ((1966, 33), (65_534, 33)));
    // A small row is not enlarged, and not refused for being small.
    let tiny = pano(
        (600, 400),
        (1500, 420),
        &[jpeg(6_000_000); 2],
        OutputSize::default(),
        &plenty(),
    );
    assert_eq!(sizes(tiny), ((600, 400), (1500, 420)));
    let raw = MergeSource {
        held_bytes: 6_000_000,
        full_decode_bytes: 120 * 1024 * 1024,
    };
    let refused = pano(
        (6000, 4000),
        (13_000, 4000),
        &[raw; 3],
        OutputSize::default(),
        &free(GIB + 128 * MIB),
    );
    assert_eq!(refused, Err(MergePlanError::NotEnoughMemory));
    let one = pano((600, 400), (900, 400), &[jpeg(0)], OutputSize::default(), &plenty());
    assert_eq!(one, Err(MergePlanError::TooFewPhotos));
    let empty = pano((600, 400), (0, 400), &[jpeg(0); 2], OutputSize::default(), &plenty());
    assert_eq!(empty, Err(MergePlanError::EmptySize));
}
