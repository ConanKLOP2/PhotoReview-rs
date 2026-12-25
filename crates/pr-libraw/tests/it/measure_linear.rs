//! Hand-run measurement of the 8-bit full decode, the 16-bit linear decode and `make_base` (time and peak working set)
//! on synthetic DNGs of 12, 24 and 45 MP, and optionally on real RAW files. It asserts no number. Rust only.
//!
//! Needs `libraw.dll` next to the test exe (`target/release/deps`) and `python` on PATH:
//!
//! ```text
//! PHOTOREVIEW_RS_MEASURE_RAW=1 cargo test -p pr-libraw --release --locked --test it -- measure_linear:: --ignored --nocapture
//! ```
//!
//! `PHOTOREVIEW_RS_MEASURE_RAW_DIR=<folder>` adds up to [`USER_FILE_LIMIT`] RAW files of that folder (read only; printed
//! by number and extension, not by name). Each row runs in a process of its own, because the peak working set of a
//! process never goes down. Without the first variable the test does nothing, also under `--include-ignored`.

#![cfg(windows)]

use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::time::Instant;

use pr_core::sync::CancelToken;
use pr_imaging::decode_types::DecodeRequest;
use pr_imaging::decoder_traits::ImageDecoder;
use pr_imaging::develop::raw_base::{RawRecipe, make_base};
use pr_imaging::memory_headroom::{MemoryInfo, MemoryInfoSource};
use pr_imaging::pixel_memory::PixelBufferImageCodec;
use pr_imaging::raw_linear::{HighlightMode, LinearRawDecoder};
use pr_libraw::decoder::{LibRawDecoder, MAX_QUEUED_PRELOAD_DECODES, NativeLibRaw};
use pr_libraw::full_decode_gate::FullDecodeGate;
use pr_libraw::memory_guard::{RawBufferFamily, estimate_linear_peak_bytes, estimate_peak_bytes};
use pr_platform_win::test_support::process_peak_working_set_bytes;
use pr_test_support::TempRoot;

const GENERATOR: &str = include_str!("../../../../tools/dev/make-synthetic-raw.py");
/// Writes one plain DNG (no preview) per size. The generator's own command line would also encode full-size JPEGs in
/// pure Python, which takes far too long at these sizes.
const WRITE_DNGS: &str = "\
import runpy, sys
build = runpy.run_path(sys.argv[1])['build_dng']
for size in sys.argv[3:]:
    width, height = map(int, size.split('x'))
    with open(sys.argv[2] + '/' + size + '.dng', 'wb') as out:
        out.write(build(width, height)[0])
";
/// 12, 24 and 45 MP.
const SIZES: [&str; 3] = ["4000x3000", "6000x4000", "8192x5464"];
const MODES: [&str; 3] = ["8-bit", "linear-clip", "linear-blend"];
const RAW_EXTENSIONS: [&str; 11] = [
    "arw", "cr2", "cr3", "dng", "nef", "nrw", "orf", "pef", "raf", "rw2", "srw",
];
const USER_FILE_LIMIT: usize = 10;

const RUN_VAR: &str = "PHOTOREVIEW_RS_MEASURE_RAW";
const DIR_VAR: &str = "PHOTOREVIEW_RS_MEASURE_RAW_DIR";
/// Set by the parent run for its child processes.
const MODE_VAR: &str = "PHOTOREVIEW_RS_MEASURE_RAW_MODE";
const FILE_VAR: &str = "PHOTOREVIEW_RS_MEASURE_RAW_FILE";
const TEST_NAME: &str = "measure_linear::measure_linear_raw_decode";
const ROW_MARK: &str = "ROW ";

#[test]
#[ignore = "manual: measurement run by hand, needs libraw.dll and python"]
fn measure_linear_raw_decode() {
    if let (Ok(mode), Some(file)) = (std::env::var(MODE_VAR), std::env::var_os(FILE_VAR)) {
        println!("{ROW_MARK}{}", measure(&mode, Path::new(&file)));
        return;
    }
    if std::env::var_os(RUN_VAR).is_none() {
        eprintln!("skipped: set {RUN_VAR}=1 to run the measurement");
        return;
    }
    let outcome = pr_libraw::availability::probe();
    assert!(outcome.available, "libraw.dll is needed: {:?}", outcome.reason);

    let root = TempRoot::new("measure-linear-raw");
    let mut files = synthetic_files(&root);
    if let Some(dir) = std::env::var_os(DIR_VAR) {
        files.extend(user_files(Path::new(&dir)));
    }

    println!("\n| file | MP | decode | decode s | make_base s | peak MB | at start MB | admission estimate MB |");
    println!("| --- | ---: | --- | ---: | ---: | ---: | ---: | ---: |");
    for (label, path) in &files {
        // Into the OS file cache first: otherwise only the first mode's time would include the read from the disk. An
        // unreadable file shows up as failed rows.
        let _ = std::fs::read(path);
        for mode in MODES {
            println!("| {label} | {}", run_child(mode, path));
        }
    }
}

fn synthetic_files(root: &TempRoot) -> Vec<(String, PathBuf)> {
    let script = root.join("make-synthetic-raw.py");
    std::fs::write(&script, GENERATOR).expect("write the generator into the temp root");
    let out = root.join("dng");
    std::fs::create_dir_all(&out).expect("create the DNG folder");
    eprintln!("writing the synthetic DNGs (a few minutes)");
    let status = Command::new("python")
        .args(["-I", "-c", WRITE_DNGS])
        .arg(&script)
        .arg(&out)
        .args(SIZES)
        .status()
        .expect("python on PATH");
    assert!(status.success(), "the generator failed: {status}");
    SIZES
        .iter()
        .map(|size| (format!("synthetic {size}"), out.join(format!("{size}.dng"))))
        .collect()
}

fn user_files(dir: &Path) -> Vec<(String, PathBuf)> {
    let mut paths: Vec<PathBuf> = std::fs::read_dir(dir)
        .expect("read the RAW folder")
        .map(|entry| entry.expect("entry of the RAW folder").path())
        .filter(|path| path.is_file() && raw_extension(path).is_some())
        .collect();
    paths.sort();
    if paths.len() > USER_FILE_LIMIT {
        eprintln!(
            "measuring the first {USER_FILE_LIMIT} of {} RAW files of the folder",
            paths.len()
        );
    }
    paths
        .into_iter()
        .take(USER_FILE_LIMIT)
        .enumerate()
        .map(|(index, path)| {
            let extension = raw_extension(&path).unwrap_or_default();
            (format!("own {} .{extension}", index + 1), path)
        })
        .collect()
}

fn raw_extension(path: &Path) -> Option<String> {
    let extension = path.extension().and_then(OsStr::to_str)?.to_ascii_lowercase();
    RAW_EXTENSIONS.contains(&extension.as_str()).then_some(extension)
}

/// The cells after the file name, from a new process that does only this decode. A failure is a row, not the end of
/// the run.
fn run_child(mode: &str, path: &Path) -> String {
    let output = Command::new(std::env::current_exe().expect("test exe"))
        .args(["--exact", TEST_NAME, "--ignored", "--nocapture", "--test-threads=1"])
        .env(MODE_VAR, mode)
        .env(FILE_VAR, path)
        .output()
        .expect("start the measuring process");
    let stdout = String::from_utf8_lossy(&output.stdout);
    let row = stdout
        .lines()
        .find_map(|line| line.split_once(ROW_MARK).map(|(_, row)| row.to_owned()));
    row.unwrap_or_else(|| {
        eprintln!("{stdout}{}", String::from_utf8_lossy(&output.stderr));
        format!("- | {mode} | failed ({}) | - | - | - | - |", output.status)
    })
}

/// One decode in this process, as the table cells after the file name.
fn measure(mode: &str, path: &Path) -> String {
    let at_start = peak_bytes();
    // Admission is not what is measured: the estimate is printed beside the real peak instead.
    let memory: Arc<dyn MemoryInfoSource> = Arc::new(|| MemoryInfo {
        total_available: 64 << 30,
        load: 0,
    });
    // As the application builds it: the file is read into memory and stays there during the decode.
    let decoder = LibRawDecoder::new(PixelBufferImageCodec::shared(), Arc::new(NativeLibRaw), memory)
        .with_gate(FullDecodeGate::new(MAX_QUEUED_PRELOAD_DECODES))
        .with_shared_file_read();
    let request = DecodeRequest::new(path, 0);

    let started = Instant::now();
    let (width, height, decode_seconds, base_seconds) = if mode == MODES[0] {
        let image = decoder.decode(&request).expect("8-bit decode");
        let seconds = started.elapsed().as_secs_f64();
        (image.pixel_width(), image.pixel_height(), seconds, None)
    } else {
        let highlight = if mode == MODES[1] {
            HighlightMode::Clip
        } else {
            HighlightMode::Blend
        };
        let linear = decoder
            .decode_linear(&request, highlight, &CancelToken::new())
            .expect("linear decode");
        let seconds = started.elapsed().as_secs_f64();
        let recipe = RawRecipe {
            source: 1,
            recovery: 50,
            ..RawRecipe::default()
        };
        let base_started = Instant::now();
        // The full-size base, the largest one that can be asked for; the samples are still alive beside it.
        let base = make_base(&linear, &recipe, i64::MAX).expect("8-bit base");
        let base_seconds = base_started.elapsed().as_secs_f64();
        std::hint::black_box(&base);
        (linear.width, linear.height, seconds, Some(base_seconds))
    };
    let peak = peak_bytes();

    let family = RawBufferFamily::Bayer;
    let estimate = if mode == MODES[0] {
        estimate_peak_bytes(width, height, width, height, 0, 0, family)
    } else {
        estimate_linear_peak_bytes(width, height, 0, 0, family)
    };
    let megapixels = f64::from(width) * f64::from(height) / 1e6;
    let base_cell = base_seconds.map_or_else(|| "-".to_owned(), |seconds| format!("{seconds:.2}"));
    format!(
        "{megapixels:.1} | {mode} | {decode_seconds:.2} | {base_cell} | {:.0} | {:.0} | {:.0} |",
        mib(peak),
        mib(at_start),
        mib(u64::try_from(estimate).unwrap_or(0)),
    )
}

fn peak_bytes() -> u64 {
    process_peak_working_set_bytes().expect("peak working set")
}

fn mib(bytes: u64) -> f64 {
    bytes as f64 / f64::from(1 << 20)
}
