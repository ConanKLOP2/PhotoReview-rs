//! `measure`: load and run times of one model on one device, on synthetic input. `adapters`: the graphics adapters.

use std::fs::File;
use std::io::{BufReader, Read};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use ort::session::Session;
use ort::value::{DynValue, Tensor as OrtTensor, TensorElementType, ValueType};
use pr_ai::manifest::{self, file_digest};
use pr_ai::protocol::{self, Frame, Kind, Tensor, TensorData};
use serde_json::{Value, json};

use crate::session::{self, Device, RUNTIME_FILES, SessionSpec};
use crate::{Args, EXIT_MODEL, EXIT_OUTPUT, EXIT_RUN, EXIT_USAGE, Failure, Log};

/// The first run, then five whose median is reported.
const RUNS: usize = 6;
const MAX_ELEMENTS: usize = 1 << 26;
/// A stuck Windows query must not cost the report its measurements.
const QUERY_LIMIT: Duration = Duration::from_secs(30);

type Shapes = Vec<(String, Vec<i64>)>;

fn parse_shape(text: &str) -> Result<(String, Vec<i64>), Failure> {
    let bad = || Failure::new(EXIT_USAGE, format!("--input expects name=1,3,512,512, not '{text}'"));
    let (name, dims) = text.split_once('=').ok_or_else(bad)?;
    let dims = dims
        .split(',')
        .map(|d| d.trim().parse())
        .collect::<Result<Vec<i64>, _>>()
        .map_err(|_| bad())?;
    Ok((name.to_owned(), dims))
}

fn element_count(dims: &[i64]) -> Option<usize> {
    dims.iter()
        .try_fold(1usize, |n, &d| {
            n.checked_mul(usize::try_from(d).ok().filter(|&d| d > 0)?)
        })
        .filter(|&n| n <= MAX_ELEMENTS)
}

/// Input shapes of the manifest entry, after checking that the model file is the one it describes.
fn manifest_shapes(path: &str, id: &str, model: &Path) -> Result<Shapes, Failure> {
    let fail = |e: String| Failure::new(EXIT_MODEL, e);
    let json = std::fs::read_to_string(path).map_err(|e| fail(format!("cannot read the manifest: {e}")))?;
    let catalog = manifest::parse(&json).map_err(|e| fail(e.to_string()))?;
    let entry = catalog
        .models
        .into_iter()
        .find(|m| m.id == id)
        .ok_or_else(|| fail(format!("no model '{id}' listed")))?;
    let (bytes, digest) = file_digest(model).map_err(|e| fail(format!("cannot read the model: {e}")))?;
    if !entry.matches(bytes, &digest) {
        return Err(fail(format!("the file does not match the manifest of '{id}'")));
    }
    Ok(entry
        .inputs
        .into_iter()
        .map(|i| (i.name, i.shape.into_iter().map(i64::from).collect()))
        .collect())
}

/// The same deterministic pattern on every device, so that outputs can be compared.
fn floats(count: usize) -> Vec<f32> {
    (0..count).map(|k| ((k * 7919) % 1000) as f32 / 1000.0).collect()
}

/// A mask with stripes.
fn bytes(count: usize) -> Vec<u8> {
    (0..count)
        .map(|k| if (k / 97).is_multiple_of(5) { 0 } else { 255 })
        .collect()
}

fn synthetic(session: &Session, shapes: &[(String, Vec<i64>)]) -> Result<Vec<(String, DynValue)>, String> {
    let mut inputs = Vec::new();
    for outlet in session.inputs() {
        let name = outlet.name();
        let ValueType::Tensor { ty, shape, .. } = outlet.dtype() else {
            return Err(format!("input '{name}' is not a tensor"));
        };
        let dims: Vec<i64> = match shapes.iter().rev().find(|(n, _)| n == name) {
            Some((_, dims)) => dims.clone(),
            None => shape.iter().copied().collect(),
        };
        let count = element_count(&dims).ok_or_else(|| format!("input '{name}' needs a size: --input {name}=..."))?;
        let value: DynValue = match *ty {
            TensorElementType::Float32 => OrtTensor::from_array((dims, floats(count)))
                .map_err(|e| e.to_string())?
                .into_dyn(),
            TensorElementType::Uint8 => OrtTensor::from_array((dims, bytes(count)))
                .map_err(|e| e.to_string())?
                .into_dyn(),
            TensorElementType::Int64 => OrtTensor::from_array((dims, vec![1i64; count]))
                .map_err(|e| e.to_string())?
                .into_dyn(),
            other => return Err(format!("input '{name}' has the unsupported type {other:?}")),
        };
        inputs.push((name.to_owned(), value));
    }
    Ok(inputs)
}

#[derive(Debug, Default)]
struct Collected {
    names: Vec<String>,
    tensors: Vec<Tensor>,
    skipped: Vec<String>,
}

impl Collected {
    fn add(&mut self, name: &str, shape: &[i64], data: TensorData) {
        match shape.iter().map(|&d| u32::try_from(d)).collect() {
            Ok(shape) => {
                self.names.push(name.to_owned());
                self.tensors.push(Tensor { shape, data });
            }
            Err(_) => self.skipped.push(name.to_owned()),
        }
    }

    fn nonfinite(&self) -> usize {
        self.tensors
            .iter()
            .map(|t| match &t.data {
                TensorData::F32(v) => v.iter().filter(|x| !x.is_finite()).count(),
                TensorData::U8(_) => 0,
            })
            .sum()
    }
}

/// Largest and mean absolute difference over the finite pairs; `None` for another type or length.
fn difference(a: &TensorData, b: &TensorData) -> Option<(f64, f64)> {
    fn over(pairs: impl Iterator<Item = f64>) -> (f64, f64) {
        let (mut max, mut sum, mut count) = (0.0f64, 0.0f64, 0u64);
        for d in pairs.filter(|d| d.is_finite()) {
            max = max.max(d);
            sum += d;
            count += 1;
        }
        (max, if count == 0 { 0.0 } else { sum / count as f64 })
    }
    if a.len() != b.len() {
        return None;
    }
    match (a, b) {
        (TensorData::F32(a), TensorData::F32(b)) => Some(over(
            a.iter().zip(b).map(|(&a, &b)| (f64::from(a) - f64::from(b)).abs()),
        )),
        (TensorData::U8(a), TensorData::U8(b)) => Some(over(a.iter().zip(b).map(|(&a, &b)| f64::from(a.abs_diff(b))))),
        _ => None,
    }
}

fn compare(path: &str, current: &Collected) -> Result<Value, Failure> {
    let fail = |e: std::io::Error| Failure::new(EXIT_OUTPUT, format!("cannot read the reference outputs: {e}"));
    let reference = protocol::read_frame(&mut BufReader::new(File::open(path).map_err(fail)?)).map_err(fail)?;
    let names: Vec<&str> = reference.text.lines().collect();
    let rows = current.names.iter().zip(&current.tensors).map(|(name, tensor)| {
        let found = names
            .iter()
            .zip(&reference.tensors)
            .find(|(n, t)| **n == name.as_str() && t.shape == tensor.shape)
            .and_then(|(_, t)| difference(&tensor.data, &t.data));
        match found {
            Some((max, mean)) => json!({ "output": name, "max_abs": max, "mean_abs": mean }),
            None => json!({ "output": name, "error": "no matching reference output" }),
        }
    });
    Ok(Value::Array(rows.collect()))
}

fn median(values: &[f64]) -> Option<f64> {
    let mut sorted = values.to_vec();
    sorted.sort_by(f64::total_cmp);
    sorted.get(sorted.len() / 2).copied()
}

/// What `command` prints, or `None` if it has not closed its output within `limit`. The process is gone on return.
fn output_within(command: &mut Command, limit: Duration) -> Option<Vec<u8>> {
    let mut child = command.stdout(Stdio::piped()).spawn().ok()?;
    let (send, receive) = mpsc::channel();
    if let Some(mut stdout) = child.stdout.take() {
        std::thread::spawn(move || {
            let mut bytes = Vec::new();
            if stdout.read_to_end(&mut bytes).is_ok() {
                let _ = send.send(bytes);
            }
        });
    }
    let bytes = receive.recv_timeout(limit).ok();
    let _ = child.kill();
    let _ = child.wait();
    bytes
}

/// Runs a script in Windows PowerShell (by its full path) and reads the JSON it prints. Its texts are in single quotes.
fn powershell_json(script: &str) -> Option<Value> {
    let root = std::env::var_os("SystemRoot")?;
    let exe = PathBuf::from(root).join(r"System32\WindowsPowerShell\v1.0\powershell.exe");
    let script = format!(
        "$ErrorActionPreference='SilentlyContinue'; [Console]::OutputEncoding=New-Object Text.UTF8Encoding $false; {script}"
    );
    let mut command = Command::new(exe);
    command
        .args(["-NoProfile", "-NonInteractive", "-Command", &script])
        .stdin(Stdio::null())
        .stderr(Stdio::null());
    let output = output_within(&mut command, QUERY_LIMIT)?;
    serde_json::from_slice(output.trim_ascii()).ok()
}

/// What Windows says about this process while the session is still alive. Counter class names are not localised.
fn process_probe(pid: u32) -> Option<Value> {
    powershell_json(&format!(
        "$p=Get-Process -Id {pid}; \
         $m=@($p.Modules | Where-Object {{ $_.ModuleName -eq 'onnxruntime.dll' -or $_.ModuleName -eq 'DirectML.dll' }} \
         | ForEach-Object {{ $_.FileName }}); \
         $g=@(Get-CimInstance Win32_PerfFormattedData_GPUPerformanceCounters_GPUProcessMemory \
         | Where-Object {{ $_.Name -like 'pid_{pid}_*' }}); \
         $n=@(Get-NetTCPConnection -OwningProcess {pid}).Count + @(Get-NetUDPEndpoint -OwningProcess {pid}).Count; \
         ConvertTo-Json -Compress @{{ modules=$m; peak_working_set_bytes=$p.PeakWorkingSet64; \
         peak_private_bytes=$p.PeakPagedMemorySize64; \
         gpu_dedicated_bytes=($g | Measure-Object DedicatedUsage -Sum).Sum; \
         gpu_shared_bytes=($g | Measure-Object SharedUsage -Sum).Sum; network_endpoints=$n }}"
    ))
}

fn lowered(path: &Path) -> String {
    path.to_string_lossy().to_lowercase()
}

/// Whether every runtime DLL the process holds is the one beside the executable.
fn loaded_from(probe: &Value, dir: &Path) -> Option<bool> {
    let modules = probe.get("modules")?.as_array()?;
    let found: Vec<String> = modules
        .iter()
        .filter_map(Value::as_str)
        .map(|m| lowered(Path::new(m)))
        .collect();
    let expected: Vec<String> = RUNTIME_FILES.iter().map(|name| lowered(&dir.join(name))).collect();
    Some(expected.iter().all(|e| found.contains(e)) && found.iter().all(|f| expected.contains(f)))
}

fn write_json(path: &str, value: &Value) -> Result<(), Failure> {
    std::fs::write(path, format!("{value:#}\n"))
        .map_err(|e| Failure::new(EXIT_OUTPUT, format!("cannot write the result: {e}")))
}

pub(crate) fn adapters(args: &Args) -> Result<(), Failure> {
    let out = args.require("out")?;
    let list = powershell_json(
        "$mem=@{}; \
         Get-ItemProperty 'HKLM:\\SYSTEM\\CurrentControlSet\\Control\\Class\\{4d36e968-e325-11ce-bfc1-08002be10318}\\0*' \
         | ForEach-Object { if($_.'HardwareInformation.qwMemorySize'){ \
         $mem[$_.DriverDesc]=[uint64]$_.'HardwareInformation.qwMemorySize' } }; \
         $a=@(Get-CimInstance Win32_VideoController | ForEach-Object { $b=$mem[$_.Name]; \
         if(-not $b){ $b=[uint64]$_.AdapterRAM }; \
         [pscustomobject]@{ name=$_.Name; vendor=$_.AdapterCompatibility; driver_version=$_.DriverVersion; \
         dedicated_bytes=$b } } | Sort-Object dedicated_bytes -Descending); \
         ConvertTo-Json -Compress -InputObject $a",
    )
    .ok_or_else(|| Failure::new(EXIT_RUN, "Windows did not list the adapters"))?;
    write_json(
        out,
        &json!({ "adapters": list, "order": "dedicated memory, not the DirectML adapter index" }),
    )
}

pub(crate) fn run(args: &Args, exe_dir: &Path) -> Result<(), Failure> {
    session::check_runtime(exe_dir)?;
    let model = Path::new(args.require("model")?);
    let out = args.require("out")?;
    let number = |name: &str| {
        args.get(name)
            .map(|v| v.parse::<u16>())
            .transpose()
            .map_err(|_| Failure::new(EXIT_USAGE, format!("--{name} needs a small number")))
    };
    let device = if args.get("cpu").is_some() {
        Device::Cpu
    } else {
        Device::DirectMl(number("adapter")?.map(i32::from))
    };
    let threads = number("threads")?.map(usize::from);
    let mut log = Log::create(
        &args
            .get("log")
            .map_or_else(|| Path::new(out).with_extension("log"), PathBuf::from),
    )?;

    let mut shapes = match args.get("manifest") {
        Some(path) => manifest_shapes(path, args.require("id")?, model)?,
        None => Shapes::new(),
    };
    for text in args.all("input") {
        shapes.push(parse_shape(text)?);
    }

    let env = session::load_runtime(exe_dir, &mut log)?;
    let spec = SessionSpec {
        env: &env,
        model,
        digest: None,
        device,
        threads,
        optimized_copy: args.get("optimized").is_some(),
        lean: args.get("lean").is_some(),
    };
    let opened = session::open(&spec, &mut log)?;
    let mut session = opened.session;
    let inputs = synthetic(&session, &shapes).map_err(|e| Failure::new(EXIT_USAGE, e))?;

    let mut times = Vec::with_capacity(RUNS);
    let mut collected = Collected::default();
    for index in 0..RUNS {
        log.step(&format!("run {index}"));
        let feed: Vec<_> = inputs.iter().map(|(name, value)| (name.as_str(), value)).collect();
        let start = Instant::now();
        let outputs = session
            .run(feed)
            .map_err(|e| Failure::new(EXIT_RUN, format!("the run failed: {e}")))?;
        times.push(start.elapsed().as_secs_f64());
        if index == 0 {
            for (name, value) in outputs.iter() {
                if let Ok((shape, data)) = value.try_extract_tensor::<f32>() {
                    collected.add(name, shape, TensorData::F32(data.to_vec()));
                } else if let Ok((shape, data)) = value.try_extract_tensor::<u8>() {
                    collected.add(name, shape, TensorData::U8(data.to_vec()));
                } else {
                    collected.skipped.push(name.to_owned());
                }
            }
        }
    }

    log.step("read the process counters");
    let probe = process_probe(std::process::id());
    let beside = probe.as_ref().and_then(|p| loaded_from(p, exe_dir));
    let difference = args.get("compare").map(|path| compare(path, &collected)).transpose()?;
    let nonfinite = collected.nonfinite();
    let report = json!({
        "model": model.file_name().map(|n| n.to_string_lossy().into_owned()),
        "device": device.kind(),
        "threads": threads,
        "runtime": ort::info(),
        "input": "synthetic",
        "input_shapes": shapes,
        "loaded": opened.source,
        "load_seconds": opened.load_seconds,
        "first_run_seconds": times.first(),
        "later_run_seconds": times.get(1..).and_then(median),
        "outputs": collected.names,
        "skipped_outputs": collected.skipped,
        "nonfinite_values": nonfinite,
        "difference_from_reference": difference,
        "process": probe,
        "runtime_loaded_from_beside_exe": beside,
    });
    if let Some(path) = args.get("dump") {
        let frame = Frame {
            kind: Kind::Output,
            text: collected.names.join("\n"),
            tensors: collected.tensors,
        };
        let encoded = protocol::encode(&frame).map_err(|e| Failure::new(EXIT_OUTPUT, e))?;
        std::fs::write(path, encoded).map_err(|e| Failure::new(EXIT_OUTPUT, format!("cannot write outputs: {e}")))?;
    }
    write_json(out, &report)?;
    log.step("done");
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use pr_ai::protocol::TensorData;
    use serde_json::json;

    use super::{MAX_ELEMENTS, difference, element_count, loaded_from, median, parse_shape};

    #[test]
    fn median_is_the_middle_of_five() {
        assert_eq!(median(&[5.0, 1.0, 4.0, 2.0, 3.0]), Some(3.0));
        assert_eq!(median(&[]), None);
    }

    #[test]
    fn differences_skip_what_is_not_finite() {
        let a = TensorData::F32(vec![1.0, 2.0, f32::NAN]);
        let b = TensorData::F32(vec![1.5, 1.0, 0.0]);
        assert_eq!(difference(&a, &b), Some((1.0, 0.75)));
        assert_eq!(
            difference(&TensorData::U8(vec![0, 10]), &TensorData::U8(vec![4, 10])),
            Some((4.0, 2.0))
        );
        assert_eq!(difference(&a, &TensorData::U8(vec![0, 0, 0])), None);
        assert_eq!(difference(&a, &TensorData::F32(vec![0.0])), None);
    }

    #[test]
    fn shapes_are_bounded() {
        assert_eq!(
            parse_shape("image=1,3,4,4").unwrap(),
            ("image".to_owned(), vec![1, 3, 4, 4])
        );
        assert!(parse_shape("image").is_err());
        assert!(parse_shape("image=1,x").is_err());
        assert_eq!(element_count(&[1, 3, 4, 4]), Some(48));
        assert_eq!(element_count(&[1, -1]), None);
        assert_eq!(element_count(&[0]), None);
        assert_eq!(element_count(&[MAX_ELEMENTS as i64, 2]), None);
    }

    #[cfg(windows)]
    #[test]
    fn a_query_that_does_not_end_is_given_up() {
        use std::process::Command;
        use std::time::{Duration, Instant};

        let mut echo = Command::new("cmd");
        echo.args(["/d", "/c", "echo", "ok"]);
        let printed = super::output_within(&mut echo, Duration::from_secs(60));
        assert_eq!(printed.as_deref().map(<[u8]>::trim_ascii), Some(&b"ok"[..]));

        // Runs about ten minutes unless killed, whatever `wait` does to its pipes. Not through `cmd`, so that the kill
        // reaches it.
        let mut stuck = Command::new("ping");
        stuck.args(["-n", "600", "127.0.0.1"]);
        let started = Instant::now();
        assert_eq!(super::output_within(&mut stuck, Duration::ZERO), None);
        assert!(
            started.elapsed() < Duration::from_secs(300),
            "the process was waited for, not killed"
        );
    }

    #[test]
    fn a_runtime_dll_from_another_folder_is_noticed() {
        let dir = Path::new("app");
        let beside = |name: &str| dir.join(name).to_string_lossy().into_owned();
        let ours = json!({ "modules": [beside("directml.dll"), beside("onnxruntime.dll")] });
        assert_eq!(loaded_from(&ours, dir), Some(true));
        let other = json!({ "modules": [beside("DirectML.dll"), beside("onnxruntime.dll"), "system/DirectML.dll"] });
        assert_eq!(loaded_from(&other, dir), Some(false));
        assert_eq!(
            loaded_from(&json!({ "modules": [beside("onnxruntime.dll")] }), dir),
            Some(false)
        );
    }
}
