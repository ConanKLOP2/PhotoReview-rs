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

/// Named by the original, the runtime build and the device kind, so a change of any of them makes a new copy.
fn copy_path(spec: &SessionSpec<'_>) -> Option<PathBuf> {
    let (_, digest) = file_digest(spec.model).ok()?;
    let runtime = hex(&sha256(ort::info().as_bytes())[..4]);
    Some(spec.model.with_file_name(format!(
        "{}.ort-{runtime}.{}.opt.onnx",
        hex(&digest),
        spec.device.kind()
    )))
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
