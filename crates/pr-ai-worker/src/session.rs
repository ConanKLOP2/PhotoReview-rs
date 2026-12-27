//! The runtime beside the executable, and sessions on the CPU or on DirectML.

use std::path::{Path, PathBuf};
use std::time::Instant;

use ort::environment::Environment;
use ort::ep::{self, directml::PerformancePreference};
use ort::session::{Session, builder::GraphOptimizationLevel};
use pr_ai::manifest::{file_digest, hex};
use pr_core::session::store::sha256;

use crate::{EXIT_MODEL, EXIT_RUNTIME_LOAD, EXIT_RUNTIME_MISSING, Failure, Log};

/// In load order: Windows has its own, older DirectML.dll, which the runtime would otherwise pick up.
pub(crate) const RUNTIME_FILES: [&str; 2] = ["DirectML.dll", "onnxruntime.dll"];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Device {
    Cpu,
    /// A DXGI adapter index, or the adapter Windows ranks as high performance.
    DirectMl(Option<i32>),
}

impl Device {
    pub(crate) fn kind(self) -> String {
        match self {
            Self::Cpu => "cpu".to_owned(),
            Self::DirectMl(None) => "dml".to_owned(),
            Self::DirectMl(Some(index)) => format!("dml{index}"),
        }
    }
}

#[derive(Debug)]
pub(crate) struct SessionSpec<'a> {
    pub(crate) env: &'a Environment,
    pub(crate) model: &'a Path,
    /// SHA-256 of `model`, only from a caller that has just computed it and keeps the file from changing.
    pub(crate) digest: Option<[u8; 32]>,
    pub(crate) device: Device,
    pub(crate) threads: Option<usize>,
    pub(crate) optimized_copy: bool,
    /// Without the memory arena of the runtime, on the processor.
    pub(crate) lean: bool,
}

#[derive(Debug)]
pub(crate) struct Opened {
    pub(crate) session: Session,
    pub(crate) source: &'static str,
    pub(crate) load_seconds: f64,
}

pub(crate) fn check_runtime(dir: &Path) -> Result<(), Failure> {
    match RUNTIME_FILES.iter().find(|name| !dir.join(name).is_file()) {
        Some(name) => Err(Failure::new(EXIT_RUNTIME_MISSING, format!("runtime missing: {name}"))),
        None => Ok(()),
    }
}

/// `dir` is the absolute folder of the executable: PATH and the current folder are never searched.
pub(crate) fn load_runtime(dir: &Path, log: &mut Log) -> Result<Environment, Failure> {
    let failed = |e: String| Failure::new(EXIT_RUNTIME_LOAD, format!("runtime does not load: {e}"));
    let [directml, onnxruntime] = RUNTIME_FILES.map(|name| dir.join(name));
    log.step("load DirectML.dll");
    ort::util::preload_dylib(directml).map_err(|e| failed(e.to_string()))?;
    log.step("load onnxruntime.dll");
    ort::init_from(onnxruntime)
        .map_err(|e| failed(e.to_string()))?
        .with_telemetry(false)
        .build()
        .map_err(|e| failed(e.to_string()))
}

fn text(error: impl std::fmt::Display) -> String {
    error.to_string()
}

fn build(
    spec: &SessionSpec<'_>,
    file: &Path,
    level: GraphOptimizationLevel,
    save_to: Option<&Path>,
) -> Result<Session, String> {
    let mut builder = Session::builder(spec.env)
        .map_err(text)?
        .with_optimization_level(level)
        .map_err(text)?;
    if let Some(threads) = spec.threads {
        builder = builder.with_intra_threads(threads).map_err(text)?;
    }
    if let Device::DirectMl(index) = spec.device {
        // DirectML requires sequential execution without memory patterns.
        builder = builder
            .with_memory_pattern(false)
            .map_err(text)?
            .with_parallel_execution(false)
            .map_err(text)?;
        let provider = match index {
            Some(index) => ep::DirectML::default().with_device_id(index),
            None => ep::DirectML::default().with_performance_preference(PerformancePreference::HighPerformance),
        };
        builder = builder
            .with_execution_providers([provider.build().error_on_failure()])
            .map_err(text)?;
    }
    if spec.lean && spec.device == Device::Cpu {
        // The arena keeps every freed block: 6.3 GB instead of 5.1 for the subject model, 3.4 instead of 2.2 for the sky.
        builder = builder
            .with_execution_providers([ep::CPU::default().with_arena_allocator(false).build()])
            .map_err(text)?;
    }
    if let Some(path) = save_to {
        builder = builder.with_optimized_model_path(path).map_err(text)?;
    }
    builder.commit_from_file(file).map_err(text)
}

fn timed(
    spec: &SessionSpec<'_>,
    file: &Path,
    level: GraphOptimizationLevel,
    save_to: Option<&Path>,
    source: &'static str,
) -> Result<Opened, String> {
    let start = Instant::now();
    let session = build(spec, file, level, save_to)?;
    Ok(Opened {
        session,
        source,
        load_seconds: start.elapsed().as_secs_f64(),
    })
}

/// The given SHA-256 of the model, else the one `read` answers; `read` runs only without a given one.
fn model_digest(given: Option<[u8; 32]>, read: impl FnOnce() -> Option<[u8; 32]>) -> Option<[u8; 32]> {
    given.or_else(read)
}

fn read_digest(model: &Path) -> Option<[u8; 32]> {
    file_digest(model).ok().map(|(_, digest)| digest)
}

/// Named by the original, the runtime build and the device kind, so a change of any of them makes a new copy.
fn copy_name(digest: &[u8; 32], runtime: &str, device: Device) -> String {
    format!("{}.ort-{runtime}.{}.opt.onnx", hex(digest), device.kind())
}

fn copy_path(spec: &SessionSpec<'_>) -> Option<PathBuf> {
    let digest = model_digest(spec.digest, || read_digest(spec.model))?;
    let runtime = hex(&sha256(ort::info().as_bytes())[..4]);
    Some(spec.model.with_file_name(copy_name(&digest, &runtime, spec.device)))
}

/// The stamp beside the copy holds its digest, so a damaged copy is never handed to the runtime.
fn stamp_matches(copy: &Path, stamp: &Path) -> bool {
    match (std::fs::read_to_string(stamp), file_digest(copy)) {
        (Ok(expected), Ok((_, digest))) => expected.trim() == hex(&digest),
        _ => false,
    }
}

fn open_copy(spec: &SessionSpec<'_>, copy: &Path, log: &mut Log) -> Option<Opened> {
    let stamp = copy.with_extension("sha256");
    if stamp_matches(copy, &stamp) {
        log.step("load the optimized copy");
        match timed(spec, copy, GraphOptimizationLevel::Disable, None, "optimized copy") {
            Ok(opened) => return Some(opened),
            Err(e) => log.step(&format!("the optimized copy is refused: {e}")),
        }
    }
    let partial = copy.with_extension("partial");
    for stale in [copy, &stamp, &partial] {
        // Usually absent.
        let _ = std::fs::remove_file(stale);
    }
    log.step("load the model and write the optimized copy");
    match timed(
        spec,
        spec.model,
        GraphOptimizationLevel::Level3,
        Some(&partial),
        "original, copy written",
    ) {
        Ok(mut opened) => {
            let written = std::fs::rename(&partial, copy)
                .and_then(|()| file_digest(copy))
                .and_then(|(_, digest)| std::fs::write(&stamp, hex(&digest)));
            if let Err(e) = written {
                log.step(&format!("the optimized copy is not kept: {e}"));
                opened.source = "original, copy not written";
            }
            Some(opened)
        }
        Err(e) => {
            // A provider that compiles nodes cannot save its graph; the plain load below still works.
            log.step(&format!("no optimized copy: {e}"));
            let _ = std::fs::remove_file(&partial);
            None
        }
    }
}

pub(crate) fn open(spec: &SessionSpec<'_>, log: &mut Log) -> Result<Opened, Failure> {
    if spec.optimized_copy
        && let Some(copy) = copy_path(spec)
        && let Some(opened) = open_copy(spec, &copy, log)
    {
        return Ok(opened);
    }
    log.step("load the model");
    timed(spec, spec.model, GraphOptimizationLevel::Level3, None, "original")
        .map_err(|e| Failure::new(EXIT_MODEL, format!("the model does not load: {e}")))
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;
    use std::path::PathBuf;

    use pr_ai::manifest::file_digest;

    use super::{Device, copy_name, model_digest, read_digest};

    #[test]
    fn the_model_is_read_only_without_a_given_digest() {
        let reads = Cell::new(0);
        let read = || {
            reads.set(reads.get() + 1);
            Some([9; 32])
        };
        assert_eq!(model_digest(Some([7; 32]), read), Some([7; 32]));
        assert_eq!(reads.get(), 0);
        assert_eq!(model_digest(None, read), Some([9; 32]));
        assert_eq!(reads.get(), 1);
    }

    #[test]
    fn the_read_digest_is_that_of_the_model_file() {
        // The test program stands for a model: a file that is there and that nothing writes.
        let model = std::env::current_exe().unwrap();
        let (_, expected) = file_digest(&model).unwrap();
        assert_eq!(read_digest(&model), Some(expected));

        let mut absent = model.into_os_string();
        absent.push(".absent");
        assert_eq!(read_digest(&PathBuf::from(absent)), None);
    }

    #[test]
    fn the_copy_is_named_by_digest_runtime_and_device() {
        let digest = [0x0f; 32];
        let hex = "0f".repeat(32);
        for (device, kind) in [
            (Device::Cpu, "cpu"),
            (Device::DirectMl(None), "dml"),
            (Device::DirectMl(Some(1)), "dml1"),
        ] {
            assert_eq!(
                copy_name(&digest, "01234567", device),
                format!("{hex}.ort-01234567.{kind}.opt.onnx")
            );
        }
    }
}
