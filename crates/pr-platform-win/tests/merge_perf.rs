//! Time and memory of exposure blends and panoramas (Rust only). Prints them beside the estimate of the planner
//! (`pr_imaging::merge::plan`) and asserts nothing about speed or memory. It is here and not in `pr-imaging` because the
//! peak working set is a Win32 counter. Run by hand in release:
//! `cargo test --release -p pr-platform-win --features test-support --test merge_perf -- --ignored --nocapture`.
//! `PHOTOREVIEW_RS_MERGE_PERF_SECONDS=60` starts no further case after that many seconds.
//!
//! Each case runs in a child process of this binary, so that its peak is its own. The pictures are made in memory and go
//! through the stages the app runs after decoding (`pr-shell`, `composition/merger.rs`); decoding and the JPEG are left
//! out.

use std::io::Read;
use std::num::NonZeroUsize;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use pr_core::sync::CancelToken;
use pr_imaging::merge::align::{Homography, align};
use pr_imaging::merge::compose::{Composer, full_canvas_size};
use pr_imaging::merge::features::analyse;
use pr_imaging::merge::fusion::{FuseFrame, FuseOptions, fuse};
use pr_imaging::merge::gain::{measure_overlaps, solve_gains};
use pr_imaging::merge::pano_geometry::{PanoPhoto, arrange, focal_from_35mm, to_cylinder};
use pr_imaging::merge::plan::{MAX_BUDGET_BYTES, MergeMemory, MergeSource, OutputSize, PanoMemory};
use pr_imaging::pixels::{PixelBuffer, PixelLayout};
use pr_platform_win::test_support::process_peak_working_set_bytes;

const CASE_VARIABLE: &str = "PHOTOREVIEW_RS_MERGE_CASE";
const SECONDS_VARIABLE: &str = "PHOTOREVIEW_RS_MERGE_PERF_SECONDS";
const MIB: f64 = 1024.0 * 1024.0;

#[derive(Debug, Clone, Copy)]
enum Case {
    Blend { photos: usize, width: usize, height: usize },
    Panorama { photos: usize },
}

/// Cheapest first, so that a time limit leaves out the longest.
const CASES: [Case; 6] = [
    Case::Blend {
        photos: 3,
        width: 4000,
        height: 3000,
    },
    Case::Panorama { photos: 3 },
    Case::Blend {
        photos: 7,
        width: 4000,
        height: 3000,
    },
    Case::Blend {
        photos: 3,
        width: 6000,
        height: 4000,
    },
    Case::Panorama { photos: 8 },
    Case::Blend {
        photos: 7,
        width: 6000,
        height: 4000,
    },
];

/// Size of one photo of a panorama, and of the reduced picture its layout is found on.
const PANO_SIZE: (usize, usize) = (4000, 3000);
const PANO_ANALYSIS_SIZE: (usize, usize) = (2000, 1500);
const FOCAL_35MM: u16 = 35;
/// Share of a panorama photo that the next one shows again.
const OVERLAP: f64 = 0.3;

#[test]
#[ignore = "slow: time and memory of blends and panoramas, allocates up to about 1 GB"]
fn merge_time_and_memory() {
    let limit = std::env::var(SECONDS_VARIABLE)
        .ok()
        .map(|seconds| Duration::from_secs(seconds.parse().expect("whole seconds")));
    let started = Instant::now();
    for (index, case) in CASES.iter().enumerate() {
        if limit.is_some_and(|limit| started.elapsed() >= limit) {
            println!("{case:?}: skipped, the time limit is reached");
            continue;
        }
        let mut child = Command::new(std::env::current_exe().expect("this test binary"))
            .args(["--ignored", "--exact", "merge_case", "--nocapture"])
            .env(CASE_VARIABLE, index.to_string())
            .stdin(Stdio::piped())
            .spawn()
            .expect("start the case");
        // Held over the wait: the pipe closes when this process dies, and the child then stops itself.
        let pipe = child.stdin.take();
        let status = child.wait().expect("wait for the case");
        drop(pipe);
        assert!(status.success(), "{case:?}: {status}");
    }
    println!("all cases: {:.1} s", started.elapsed().as_secs_f64());
}

/// One case, in the process [`merge_time_and_memory`] starts for it; does nothing without its variable.
#[test]
#[ignore = "slow: one case of merge_time_and_memory, which starts it"]
fn merge_case() {
    let Ok(index) = std::env::var(CASE_VARIABLE) else {
        return;
    };
    std::thread::spawn(|| {
        let mut byte = [0_u8; 1];
        while matches!(std::io::stdin().read(&mut byte), Ok(read) if read > 0) {}
        std::process::exit(3);
    });
    let case = CASES[index.parse::<usize>().expect("case number")];
    match case {
        Case::Blend { photos, width, height } => blend(photos, width, height),
        Case::Panorama { photos } => panorama(photos),
    }
}

fn peak() -> u64 {
    process_peak_working_set_bytes().expect("process memory counters")
}

fn mib(bytes: u64) -> f64 {
    bytes as f64 / MIB
}

/// The threads the app gives a merge: two processors stay free.
fn threads() -> usize {
    std::thread::available_parallelism()
        .map_or(1, NonZeroUsize::get)
        .saturating_sub(2)
        .max(1)
}

/// Prints how long a stage took and, above `baseline`, the peak read when it ended; `None` for a stage whose end was
/// not seen on its own.
fn stage(name: &str, took: Duration, peak: Option<u64>, baseline: u64) {
    let peak = peak.map_or_else(String::new, |peak| {
        format!("   peak so far {:7.1} MiB", mib(peak.saturating_sub(baseline)))
    });
    println!("    {name:34} {:8.0} ms{peak}", took.as_secs_f64() * 1000.0);
}

/// The estimate of the planner for the phases that ran, beside the `peak` read when they ended.
fn verdict(phases: &str, estimate: u64, peak: u64, baseline: u64) {
    let measured = peak.saturating_sub(baseline);
    println!(
        "    {phases}: estimate {:.1} MiB, measured {:.1} MiB above the {:.1} MiB of the empty process: {}",
        mib(estimate),
        mib(measured),
        mib(baseline),
        if measured <= estimate {
            "within the estimate"
        } else {
            "MEASURED ABOVE THE ESTIMATE"
        }
    );
}

/// The app plans every phase, the ones not run here too, into its budget.
fn budget_warning(estimate: u64) {
    if estimate > MAX_BUDGET_BYTES {
        println!(
            "    the estimate is over the largest budget ({:.0} MiB): the app makes this one smaller",
            mib(MAX_BUDGET_BYTES)
        );
    }
}

/// A value in `0..256` of the cell that holds `(x, y)`.
fn cell(x: f64, y: f64, salt: u64) -> u32 {
    // Negative cells wrap: only the bits matter to the hash.
    let (x, y) = (x.floor() as i64 as u64, y.floor() as i64 as u64);
    let mut z = salt
        .wrapping_add(x.wrapping_mul(0x9E37_79B9_7F4A_7C15))
        .wrapping_add(y.wrapping_mul(0xC2B2_AE3D_27D4_EB4F));
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    ((z ^ (z >> 31)) & 0xFF) as u32
}

/// The grey of the scene: two layers of random cells, the second one tilted, for corners that do not repeat.
fn scene(x: f64, y: f64) -> u8 {
    let large = cell(x / 48.0, y / 48.0, 1);
    let small = cell((x + 0.3 * y) / 29.0, (y - 0.2 * x) / 29.0, 2);
    // 40 to 200, so that the gains leave something to see.
    (40 + (2 * large + small) / 3 * 160 / 255) as u8
}

/// A picture that shows at `(x, y)` the scene at `at(x, y)`, `gain` times as bright.
fn picture((width, height): (usize, usize), gain: f64, at: impl Fn(usize, usize) -> (f64, f64) + Sync) -> PixelBuffer {
    let side = |pixels: usize| i32::try_from(pixels).expect("side");
    let mut pixels = PixelBuffer::allocate(side(width), side(height), PixelLayout::Bgr32).expect("allocate");
    let stride = width * 4;
    let band = height.div_ceil(threads());
    let bytes = pixels.bytes_mut().expect("bytes");
    std::thread::scope(|scope| {
        for (index, part) in bytes.chunks_mut(band * stride).enumerate() {
            let at = &at;
            scope.spawn(move || {
                for (offset, row) in part.chunks_mut(stride).enumerate() {
                    let y = index * band + offset;
                    for (x, pixel) in row.chunks_exact_mut(4).enumerate() {
                        let (u, v) = at(x, y);
                        let grey = scene(u, v);
                        // The cast saturates.
                        let lit = |value: u8| (f64::from(value) * gain) as u8;
                        pixel.copy_from_slice(&[lit(grey), lit(grey + 10), lit(grey - 5), 255]);
                    }
                }
            });
        }
    });
    pixels
}

/// The first picture is the reference; the others are a few pixels off and exposed differently.
fn blend(photos: usize, width: usize, height: usize) {
    const SHIFTS: [(f64, f64); 7] = [
        (0.0, 0.0),
        (3.0, -2.0),
        (-4.0, 3.0),
        (5.0, 4.0),
        (-6.0, -5.0),
        (7.0, -6.0),
        (-8.0, 7.0),
    ];
    const GAINS: [f64; 7] = [1.0, 0.6, 1.4, 0.45, 1.6, 0.8, 1.2];
    println!("blend of {photos} photos of {width} x {height}, {} threads:", threads());
    let baseline = peak();
    let start = Instant::now();
    let frames: Vec<PixelBuffer> = SHIFTS
        .iter()
        .zip(GAINS)
        .take(photos)
        .map(|(&(dx, dy), gain)| picture((width, height), gain, |x, y| (x as f64 - dx, y as f64 - dy)))
        .collect();
    stage(
        "make the pictures (not the app's)",
        start.elapsed(),
        Some(peak()),
        baseline,
    );

    let all = Instant::now();
    let reference = &frames[0];
    let features = analyse(reference).expect("analyse the reference");
    let mut fuse_frames = vec![FuseFrame {
        pixels: reference,
        homography: Homography::IDENTITY,
    }];
    for frame in &frames[1..] {
        let moving = analyse(frame).expect("analyse");
        let aligned = align(reference, &features, frame, &moving).expect("align");
        fuse_frames.push(FuseFrame {
            pixels: frame,
            homography: aligned.homography,
        });
    }
    stage("alignment", all.elapsed(), Some(peak()), baseline);

    let options = FuseOptions {
        threads: threads(),
        ..FuseOptions::default()
    };
    let start = Instant::now();
    let mut half = Duration::ZERO;
    let mut half_peak = 0;
    let fusion = fuse(&fuse_frames, &options, &CancelToken::new(), &mut |done, total| {
        if done * 2 == total {
            half = start.elapsed();
            half_peak = peak();
        }
    })
    .expect("fuse");
    let fused = start.elapsed();
    let fused_peak = peak();
    stage("weights and low levels (1st pass)", half, Some(half_peak), baseline);
    stage(
        "composition (2nd pass)",
        fused.saturating_sub(half),
        Some(fused_peak),
        baseline,
    );
    println!(
        "    in all {:.0} ms, result {} x {}",
        all.elapsed().as_secs_f64() * 1000.0,
        fusion.pixels.width(),
        fusion.pixels.height()
    );

    let side = |pixels: usize| u32::try_from(pixels).expect("side");
    let sources = vec![MergeSource::default(); photos];
    let estimate = MergeMemory::estimate(side(width), side(height), &sources);
    println!(
        "    planner: decode {:.1}, fusion {:.1}, encode (not run) {:.1} MiB",
        mib(estimate.decode),
        mib(estimate.fusion),
        mib(estimate.encode)
    );
    verdict(
        "decode and fusion",
        estimate.decode.max(estimate.fusion),
        fused_peak,
        baseline,
    );
    budget_warning(estimate.peak());
}

/// Photos of a camera that turns about one point, over a scene painted on the cylinder around it.
fn panorama(photos: usize) {
    const GAINS: [f64; 3] = [1.0, 0.9, 1.1];
    let (width, height) = PANO_SIZE;
    let focal = focal_from_35mm(FOCAL_35MM, width, height).expect("focal length");
    let centre = ((width - 1) as f64 / 2.0, (height - 1) as f64 / 2.0);
    let step = (1.0 - OVERLAP) * 2.0 * to_cylinder(focal, centre.0, 0.0).0;
    // Photo `index` at `1 / reduction` of its size.
    let view = |index: usize, size: (usize, usize), reduction: f64| {
        let shift = index as f64 * step;
        picture(size, GAINS[index % GAINS.len()], |x, y| {
            let full = |side: usize| (side as f64 + 0.5) * reduction - 0.5;
            let (u, v) = to_cylinder(focal, full(x) - centre.0, full(y) - centre.1);
            (u + shift, v)
        })
    };
    println!(
        "panorama of {photos} photos of {width} x {height}, {} threads:",
        threads()
    );
    let baseline = peak();
    let start = Instant::now();
    let reduction = width as f64 / PANO_ANALYSIS_SIZE.0 as f64;
    let small: Vec<PixelBuffer> = (0..photos)
        .map(|index| view(index, PANO_ANALYSIS_SIZE, reduction))
        .collect();
    stage(
        "make the small pictures (not app's)",
        start.elapsed(),
        Some(peak()),
        baseline,
    );

    let start = Instant::now();
    let names = vec!["photo"; photos];
    let pictures: Vec<PanoPhoto<'_>> = names
        .iter()
        .zip(&small)
        .map(|(name, pixels)| PanoPhoto {
            name,
            pixels,
            focal_35mm: Some(FOCAL_35MM),
        })
        .collect();
    let layout = arrange(&pictures).expect("arrange");
    let arranging = start.elapsed();
    stage("alignment (layout)", arranging, Some(peak()), baseline);

    let start = Instant::now();
    let pixels: Vec<&PixelBuffer> = small.iter().collect();
    let overlaps = measure_overlaps(&layout, &pixels).expect("overlaps");
    let gains = solve_gains(photos, &overlaps).expect("gains");
    let analysis_width = layout.sizes()[layout.reference()].0 as f64;
    let scale = width as f64 / analysis_width;
    let canvas = full_canvas_size(&layout, scale).expect("canvas");
    let gaining = start.elapsed();
    stage("brightness gains", gaining, Some(peak()), baseline);
    drop(pictures);
    drop(pixels);
    drop(small);

    let start = Instant::now();
    let mut composer = Composer::new(&layout, &gains, scale).expect("composer");
    let mut composing = start.elapsed();
    let mut making = Duration::ZERO;
    while let Some(index) = composer.next_photo() {
        // One full photo at a time, as the app decodes them.
        let start = Instant::now();
        let frame = view(index, PANO_SIZE, 1.0);
        making += start.elapsed();
        let start = Instant::now();
        composer.add(&frame, &CancelToken::new()).expect("add");
        composing += start.elapsed();
    }
    let composed_peak = peak();
    // Made between the steps of the composer, so it has no peak of its own.
    stage("make the full photos (not app's)", making, None, baseline);
    stage("warp, seams and blend", composing, Some(composed_peak), baseline);

    let start = Instant::now();
    let composed = composer.finish().expect("finish");
    // The app copies the trimmed part while the canvas is still there.
    let view = composed.trimmed_view().expect("view");
    let side = |pixels: usize| i32::try_from(pixels).expect("side");
    let mut trimmed = PixelBuffer::allocate(side(view.width), side(view.height), PixelLayout::Bgr32).expect("allocate");
    let rows = trimmed.bytes_mut().expect("bytes").chunks_exact_mut(view.width * 4);
    for (y, target) in rows.enumerate() {
        target.copy_from_slice(view.row(y).expect("row"));
    }
    let trimming = start.elapsed();
    let trimmed_peak = peak();
    stage("trim", trimming, Some(trimmed_peak), baseline);
    println!(
        "    in all {:.0} ms, canvas {} x {}, result {} x {}",
        (arranging + gaining + composing + trimming).as_secs_f64() * 1000.0,
        composed.pixels.width(),
        composed.pixels.height(),
        trimmed.width(),
        trimmed.height()
    );

    let size = |side: usize| u32::try_from(side).expect("side");
    let sources = vec![MergeSource::default(); photos];
    let estimate = PanoMemory::estimate((size(width), size(height)), canvas, &sources);
    println!(
        "    planner: decode {:.1}, compose {:.1}, encode (JPEG not run) {:.1} MiB",
        mib(estimate.decode),
        mib(estimate.compose),
        mib(estimate.encode)
    );
    let output = OutputSize::default().max_pixels();
    if u64::from(canvas.0) * u64::from(canvas.1) > output {
        println!("    the canvas is over the largest output ({output} pixels): the app makes this one smaller");
    }
    verdict(
        "analysis and composing",
        estimate.decode.max(estimate.compose),
        composed_peak,
        baseline,
    );
    // The counter never falls: trimming shows only where it goes higher than composing did.
    if trimmed_peak > composed_peak {
        verdict("trim, without the JPEG", estimate.encode, trimmed_peak, baseline);
    } else {
        println!("    trim: no higher than composing, so not measured on its own");
    }
    budget_warning(estimate.peak());
}
