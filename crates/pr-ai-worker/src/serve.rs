//! `serve`: answers the app's requests from stdin on stdout. Nothing is written to disk.

use std::fs::{File, OpenOptions};
use std::io::{self, Write};
use std::path::Path;
use std::sync::mpsc::{self, Sender};
use std::time::Instant;

use ort::environment::Environment;
use ort::session::Session;
use ort::value::{DynValue, Tensor as OrtTensor};
use pr_ai::manifest::{file_digest, hex};
use pr_ai::protocol::{self, FailureKind, Frame, Kind, RunRequest, Tensor, TensorData, WorkerTimes};

use crate::session::{self, Device, SessionSpec};
use crate::{EXIT_OUTPUT, EXIT_USAGE, Failure, Log};

type Refusal = (FailureKind, String);

/// More than any mask of ones needs.
const MAX_ONES: usize = 1 << 20;

#[derive(PartialEq, Eq)]
struct Key {
    sha256: String,
    device: Device,
    threads: Option<usize>,
}

struct Worker<'a> {
    exe_dir: &'a Path,
    env: Option<Environment>,
    /// One model at a time; kept for the next tile.
    loaded: Option<(Key, Session)>,
}

/// Ends the process as soon as the app closes the pipe or cancels, also while the main thread is inside a run.
fn read_requests(requests: &Sender<Frame>) -> ! {
    let mut input = io::stdin().lock();
    loop {
        match protocol::read_frame(&mut input) {
            Ok(frame) if frame.kind != Kind::Cancel => {
                if requests.send(frame).is_err() {
                    std::process::exit(0);
                }
            }
            Ok(_) => std::process::exit(0),
            Err(e) if e.kind() == io::ErrorKind::InvalidData => std::process::exit(i32::from(EXIT_USAGE)),
            Err(_) => std::process::exit(0),
        }
    }
}

fn other(error: impl std::fmt::Display) -> Refusal {
    (FailureKind::Other, error.to_string())
}

/// What the runtime and DirectML say, by their Windows codes and words.
fn classify(message: &str) -> FailureKind {
    const LOST: [&str; 7] = [
        "887a0005",
        "887a0006",
        "887a0007",
        "887a0020",
        "device removed",
        "device has been removed",
        "device hung",
    ];
    const MEMORY: [&str; 5] = [
        "8007000e",
        "out of memory",
        "not enough memory",
        "failed to allocate memory",
        "bad allocation",
    ];
    let lower = message.to_ascii_lowercase();
    if LOST.iter().any(|word| lower.contains(word)) {
        FailureKind::DeviceLost
    } else if MEMORY.iter().any(|word| lower.contains(word)) {
        FailureKind::OutOfMemory
    } else {
        FailureKind::Other
    }
}

/// The open file cannot be written or replaced, so what is hashed is what the runtime then loads.
fn open_unchanging(path: &Path) -> io::Result<File> {
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        const FILE_SHARE_READ: u32 = 1;
        options.share_mode(FILE_SHARE_READ);
    }
    options.open(path)
}

fn value(tensor: Tensor) -> Result<DynValue, Refusal> {
    let dims: Vec<i64> = tensor.shape.iter().map(|&d| i64::from(d)).collect();
    Ok(match tensor.data {
        TensorData::F32(data) => OrtTensor::from_array((dims, data)).map_err(other)?.into_dyn(),
        TensorData::U8(data) => OrtTensor::from_array((dims, data)).map_err(other)?.into_dyn(),
    })
}

fn ones(shape: &[u32]) -> Result<DynValue, Refusal> {
    let count = shape
        .iter()
        .try_fold(1usize, |n, &d| n.checked_mul(usize::try_from(d).ok()?))
        .filter(|&n| n > 0 && n <= MAX_ONES)
        .ok_or_else(|| other("an input of ones has a bad shape"))?;
    let dims: Vec<i64> = shape.iter().map(|&d| i64::from(d)).collect();
    Ok(OrtTensor::from_array((dims, vec![1i64; count]))
        .map_err(other)?
        .into_dyn())
}

fn tensor(shape: &[i64], data: TensorData) -> Result<Tensor, Refusal> {
    let shape = shape
        .iter()
        .map(|&d| u32::try_from(d))
        .collect::<Result<Vec<u32>, _>>()
        .map_err(other)?;
    Ok(Tensor { shape, data })
}

impl Worker<'_> {
    fn open(&mut self, request: &RunRequest, key: &Key) -> Result<(Session, WorkerTimes), Refusal> {
        let model = Path::new(&request.model);
        // Not a refusal: the app deletes a refused model, and nothing has been compared yet.
        let unreadable = |e: io::Error| other(format!("cannot read the model: {e}"));
        let _unchanged = open_unchanging(model).map_err(unreadable)?;
        let mut times = WorkerTimes::default();
        let started = Instant::now();
        let (_, digest) = file_digest(model).map_err(unreadable)?;
        times.hash = WorkerTimes::millis(started.elapsed());
        if !hex(&digest).eq_ignore_ascii_case(&request.sha256) {
            return Err((
                FailureKind::ModelRefused,
                "the model file does not have the expected SHA-256".to_owned(),
            ));
        }
        session::check_runtime(self.exe_dir).map_err(|f| other(f.message))?;
        let mut log = Log::stderr();
        let started = Instant::now();
        if self.env.is_none() {
            self.env = Some(session::load_runtime(self.exe_dir, &mut log).map_err(|f| other(f.message))?);
        }
        times.runtime = WorkerTimes::millis(started.elapsed());
        let Some(env) = &self.env else {
            return Err(other("the runtime is not loaded"));
        };
        let spec = SessionSpec {
            env,
            model,
            digest: Some(digest),
            device: key.device,
            threads: key.threads,
            optimized_copy: request.optimized,
            lean: request.lean,
        };
        let started = Instant::now();
        let opened = session::open(&spec, &mut log).map_err(|f| (classify(&f.message), f.message))?;
        times.session = WorkerTimes::millis(started.elapsed());
        Ok((opened.session, times))
    }

    fn answer(&mut self, frame: Frame) -> Result<Frame, Refusal> {
        let request: RunRequest = serde_json::from_str(&frame.text).map_err(other)?;
        if request.inputs.len() != frame.tensors.len() {
            return Err(other("the input names do not match the tensors"));
        }
        let key = Key {
            sha256: request.sha256.to_ascii_lowercase(),
            device: if request.cpu {
                Device::Cpu
            } else {
                Device::DirectMl(request.adapter)
            },
            threads: request.threads.map(usize::from),
        };
        let mut times = WorkerTimes::default();
        let mut session = match self.loaded.take() {
            Some((loaded, session)) if loaded == key => session,
            previous => {
                drop(previous);
                let (session, loading) = self.open(&request, &key)?;
                times = loading;
                session
            }
        };
        let mut inputs = Vec::with_capacity(frame.tensors.len());
        for (name, input) in request.inputs.iter().zip(frame.tensors) {
            inputs.push((name.as_str(), value(input)?));
        }
        for input in &request.ones {
            inputs.push((input.name.as_str(), ones(&input.shape)?));
        }
        let mut names = Vec::new();
        let mut tensors = Vec::new();
        {
            let feed: Vec<_> = inputs.iter().map(|(name, value)| (*name, value)).collect();
            let started = Instant::now();
            let outputs = session.run(feed).map_err(|e| {
                let text = e.to_string();
                (classify(&text), text)
            })?;
            times.run = WorkerTimes::millis(started.elapsed());
            for (name, output) in outputs.iter() {
                let found = if let Ok((shape, data)) = output.try_extract_tensor::<f32>() {
                    tensor(shape, TensorData::F32(data.to_vec()))?
                } else if let Ok((shape, data)) = output.try_extract_tensor::<u8>() {
                    tensor(shape, TensorData::U8(data.to_vec()))?
                } else {
                    return Err(other(format!("output '{name}' has an unsupported type")));
                };
                names.push(name.to_owned());
                tensors.push(found);
            }
        }
        // Only a session that just ran is kept.
        self.loaded = Some((key, session));
        names.push(times.line());
        Ok(Frame {
            kind: Kind::Output,
            text: names.join("\n"),
            tensors,
        })
    }
}

fn send(out: &mut impl Write, reply: &Frame) -> Result<(), Failure> {
    let bytes = protocol::encode(reply)
        .or_else(|e| protocol::encode(&protocol::failed(FailureKind::Other, &e.to_string())))
        .map_err(|e| Failure::new(EXIT_OUTPUT, e))?;
    out.write_all(&bytes)
        .and_then(|()| out.flush())
        .map_err(|e| Failure::new(EXIT_OUTPUT, format!("cannot answer: {e}")))
}

pub(crate) fn run(exe_dir: &Path) -> Result<(), Failure> {
    let (requests, received) = mpsc::channel();
    std::thread::spawn(move || read_requests(&requests));
    let mut worker = Worker {
        exe_dir,
        env: None,
        loaded: None,
    };
    let mut out = io::stdout().lock();
    for frame in received {
        let reply = match frame.kind {
            Kind::Hello => Frame {
                kind: Kind::Hello,
                text: env!("CARGO_PKG_VERSION").to_owned(),
                tensors: Vec::new(),
            },
            Kind::Run => worker
                .answer(frame)
                .unwrap_or_else(|(kind, message)| protocol::failed(kind, &message)),
            Kind::Output | Kind::Failed | Kind::Cancel => protocol::failed(FailureKind::Other, "unexpected frame"),
        };
        send(&mut out, &reply)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use pr_ai::protocol::FailureKind;

    use super::classify;

    #[test]
    fn a_lost_device_and_a_full_memory_are_told_apart() {
        for lost in ["HRESULT 887A0005", "The GPU device instance: Device Removed"] {
            assert_eq!(classify(lost), FailureKind::DeviceLost, "{lost}");
        }
        for full in ["HRESULT 8007000E", "Failed to allocate memory for requested buffer"] {
            assert_eq!(classify(full), FailureKind::OutOfMemory, "{full}");
        }
        assert_eq!(classify("invalid input shape"), FailureKind::Other);
    }
}
