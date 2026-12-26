//! Rust-only: the worker process of the local AI tools. The worker starts inside a job object that ends it with the
//! app and inherits its three pipe handles and nothing else; the serving worker gets a minimal environment. Every
//! wait has a limit.

use std::ffi::{OsStr, c_void};
use std::fs::File;
use std::io::{self, BufReader, Read, Write};
use std::os::windows::ffi::OsStrExt;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use pr_ai::protocol::{self, FailureKind, Frame, Kind, ProtocolError};
use windows::Win32::Foundation::{HANDLE, HANDLE_FLAG_INHERIT, SetHandleInformation, WAIT_OBJECT_0};
use windows::Win32::System::JobObjects::{
    CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
    JobObjectExtendedLimitInformation, SetInformationJobObject, TerminateJobObject,
};
use windows::Win32::System::Pipes::CreatePipe;
use windows::Win32::System::Threading::{
    BELOW_NORMAL_PRIORITY_CLASS, CREATE_NO_WINDOW, CREATE_UNICODE_ENVIRONMENT, CreateProcessW,
    DeleteProcThreadAttributeList, EXTENDED_STARTUPINFO_PRESENT, GetExitCodeProcess, InitializeProcThreadAttributeList,
    LPPROC_THREAD_ATTRIBUTE_LIST, PROC_THREAD_ATTRIBUTE_HANDLE_LIST, PROC_THREAD_ATTRIBUTE_JOB_LIST,
    PROCESS_INFORMATION, STARTF_USESTDHANDLES, STARTUPINFOEXW, STARTUPINFOW, UpdateProcThreadAttribute,
    WaitForSingleObject,
};
use windows::core::{PCWSTR, PWSTR};

/// The worker program; only this name, beside the app, is ever started.
pub const WORKER_EXE: &str = "PhotoReviewAi.exe";
/// How much of the end of the worker's stderr is kept.
pub const STDERR_KEPT: usize = 4096;
/// For a process that is ending or was told to end.
const EXIT_GRACE: Duration = Duration::from_secs(5);
/// How often a waiting request looks whether the process still runs.
const POLL: Duration = Duration::from_millis(50);
/// For what an ended process left in its pipes.
const DRAIN: Duration = Duration::from_secs(1);
/// What the worker gets from the app's environment: what Windows and the graphics drivers need.
const KEPT_VARIABLES: [&str; 7] = [
    "LOCALAPPDATA",
    "ProgramData",
    "SystemDrive",
    "SystemRoot",
    "TEMP",
    "TMP",
    "windir",
];

/// How a request ended. After anything but `Done` the worker is gone.
#[derive(Debug, Clone, PartialEq)]
pub enum Outcome {
    Done(Frame),
    Canceled,
    DeviceLost,
    ModelRefused,
    OutOfMemory,
    /// Another error the worker reported, or an answer that is not one. No file path in the text.
    Failed(String),
    /// The process ended by itself, with this exit code.
    Crashed(u32),
    TimedOut,
}

#[derive(Debug)]
enum Event {
    Reply(Frame),
    Garbage,
    Ended,
    Canceled,
}

/// What a canceller shares with its [`AiProcess`]. Closing the job handle ends every process in it.
#[derive(Debug)]
struct Shared {
    job: OwnedHandle,
    process: OwnedHandle,
    canceled: AtomicBool,
}

impl Shared {
    fn kill(&self) {
        // SAFETY: the job handle is owned by `self` and therefore open.
        // A failure is not reported: the bounded wait that follows, and the closing of the handle, are the backstop.
        let _ = unsafe { TerminateJobObject(handle(&self.job), 1) };
    }

    fn wait(&self, limit: Duration) -> bool {
        // `u32::MAX` would mean no limit.
        let millis = u32::try_from(limit.as_millis()).unwrap_or(u32::MAX).min(u32::MAX - 1);
        // SAFETY: the process handle is owned by `self` and therefore open.
        unsafe { WaitForSingleObject(handle(&self.process), millis) == WAIT_OBJECT_0 }
    }

    fn exit_code(&self) -> u32 {
        let mut code = 0;
        // SAFETY: the process handle is open and `code` is a live out parameter.
        match unsafe { GetExitCodeProcess(handle(&self.process), &mut code) } {
            Ok(()) => code,
            Err(_) => u32::MAX,
        }
    }
}

fn handle(owned: &OwnedHandle) -> HANDLE {
    HANDLE(owned.as_raw_handle())
}

/// Ends a running request from another thread.
#[derive(Debug, Clone)]
pub struct AiCanceller {
    shared: Arc<Shared>,
    events: Sender<Event>,
}

impl AiCanceller {
    pub fn cancel(&self) {
        self.shared.canceled.store(true, Ordering::SeqCst);
        self.shared.kill();
        // The process may be gone already, with its receiver.
        let _ = self.events.send(Event::Canceled);
    }
}

#[derive(Debug, Default)]
struct Tail {
    bytes: Vec<u8>,
    cut: bool,
}

impl Tail {
    fn push(&mut self, data: &[u8]) {
        self.bytes.extend_from_slice(data);
        let excess = self.bytes.len().saturating_sub(STDERR_KEPT);
        if excess > 0 {
            self.bytes.drain(..excess);
            self.cut = true;
        }
    }

    fn text(&self) -> String {
        let mut bytes = self.bytes.as_slice();
        if self.cut {
            // The first line may have lost the start of a path, which would hide it from the removal.
            bytes = match bytes.iter().position(|&b| b == b'\n') {
                Some(end) => bytes.get(end + 1..).unwrap_or_default(),
                None => &[],
            };
        }
        without_paths(&String::from_utf8_lossy(bytes))
    }
}

/// Where a Windows path (`X:\`, `X:/` or `\\`) begins in `line`.
fn path_start(line: &str) -> Option<usize> {
    let bytes = line.as_bytes();
    (0..bytes.len()).find(|&at| match bytes.get(at..) {
        Some([b'\\', b'\\', ..]) => true,
        Some([drive, b':', b'\\' | b'/', ..]) => {
            drive.is_ascii_alphabetic() && at.checked_sub(1).is_none_or(|i| !bytes[i].is_ascii_alphanumeric())
        }
        _ => false,
    })
}

/// Replaces file paths. A path may hold spaces, so it runs to the closing double quote, else to the end of the line.
fn without_paths(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for line in text.split_inclusive('\n') {
        let mut rest = line;
        while let Some(at) = path_start(rest) {
            let (before, path) = rest.split_at(at);
            out.push_str(before);
            out.push_str("<path>");
            let end = if before.ends_with('"') { path.find('"') } else { None };
            rest = &path[end.unwrap_or_else(|| path.trim_end_matches(['\r', '\n']).len())..];
        }
        out.push_str(rest);
    }
    out
}

/// A running worker. Dropping it ends the process.
#[derive(Debug)]
pub struct AiProcess {
    shared: Arc<Shared>,
    id: u32,
    closed: bool,
    requests: Sender<Vec<u8>>,
    events: Receiver<Event>,
    event_sender: Sender<Event>,
    stderr: Arc<Mutex<Tail>>,
    stderr_ended: Receiver<()>,
}

impl AiProcess {
    /// Starts the worker beside the running executable.
    pub fn start_beside_app() -> io::Result<Self> {
        let exe = std::env::current_exe()?;
        let folder = exe.parent().ok_or_else(|| io::Error::other("no executable folder"))?;
        Self::start(folder)
    }

    /// Starts `PhotoReviewAi.exe serve` of `folder`, which must be absolute.
    pub fn start(folder: &Path) -> io::Result<Self> {
        Self::launch(folder, &[OsStr::new("serve")], Some(environment()))
    }

    /// Starts `PhotoReviewAi.exe adapters --out <out>` of `folder`, which must be absolute. Dropping the value ends
    /// the worker and every program it started. It gets the app's environment, for the Windows queries it runs.
    pub fn list_adapters(folder: &Path, out: &Path) -> io::Result<Self> {
        let args = [OsStr::new("adapters"), OsStr::new("--out"), out.as_os_str()];
        Self::launch(folder, &args, None)
    }

    fn launch(folder: &Path, args: &[&OsStr], environment: Option<Vec<u16>>) -> io::Result<Self> {
        if !folder.is_absolute() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "the worker folder must be absolute",
            ));
        }
        let started = spawn(folder, args, environment.as_deref())?;
        let shared = Arc::new(Shared {
            job: started.job,
            process: started.process,
            canceled: AtomicBool::new(false),
        });
        let (requests, to_write) = mpsc::channel::<Vec<u8>>();
        let (event_sender, events) = mpsc::channel();
        let (ended, stderr_ended) = mpsc::channel();
        let stderr = Arc::new(Mutex::new(Tail::default()));

        // Each pipe has its own thread, so that no read or write can hold the caller past its limit. They end with
        // the pipes: a program that the app starts while the worker starts can inherit the worker's ends and hold
        // them open for as long as it runs.
        let mut stdin = File::from(started.stdin);
        std::thread::spawn(move || {
            for bytes in to_write {
                if stdin.write_all(&bytes).is_err() {
                    break;
                }
            }
        });
        let replies = event_sender.clone();
        let stdout = File::from(started.stdout);
        std::thread::spawn(move || read_replies(BufReader::new(stdout), &replies));
        let mut errors = File::from(started.stderr);
        let tail = Arc::clone(&stderr);
        std::thread::spawn(move || {
            let mut block = [0u8; 1024];
            while let Ok(read @ 1..) = errors.read(&mut block) {
                if let Ok(mut tail) = tail.lock() {
                    tail.push(&block[..read]);
                }
            }
            // Nobody waits once the process is dropped.
            let _ = ended.send(());
        });

        Ok(Self {
            shared,
            id: started.id,
            closed: false,
            requests,
            events,
            event_sender,
            stderr,
            stderr_ended,
        })
    }

    pub fn id(&self) -> u32 {
        self.id
    }

    pub fn canceller(&self) -> AiCanceller {
        AiCanceller {
            shared: Arc::clone(&self.shared),
            events: self.event_sender.clone(),
        }
    }

    /// Sends one request and waits for its answer, at most `limit`.
    pub fn run(&mut self, request: &Frame, limit: Duration) -> Outcome {
        if self.shared.canceled.load(Ordering::SeqCst) {
            self.close();
            return Outcome::Canceled;
        }
        if self.closed {
            return Outcome::Failed("the worker is closed".to_owned());
        }
        let bytes = match protocol::encode(request) {
            Ok(bytes) => bytes,
            Err(e) => return Outcome::Failed(e.to_string()),
        };
        // A writer that has stopped means a broken pipe, which the answer or the limit reports.
        let _ = self.requests.send(bytes);
        let event = self.next_event(limit);
        let outcome = if self.shared.canceled.load(Ordering::SeqCst) {
            Outcome::Canceled
        } else {
            match event {
                Ok(Event::Reply(reply)) => outcome_of(reply, request.kind),
                Ok(Event::Garbage) => Outcome::Failed("the worker sent data that is not a frame".to_owned()),
                Ok(Event::Ended) | Err(RecvTimeoutError::Disconnected) => {
                    if self.shared.wait(EXIT_GRACE) {
                        Outcome::Crashed(self.shared.exit_code())
                    } else {
                        Outcome::Failed("the worker closed its output".to_owned())
                    }
                }
                Ok(Event::Canceled) => Outcome::Canceled,
                Err(RecvTimeoutError::Timeout) => Outcome::TimedOut,
            }
        };
        if !matches!(outcome, Outcome::Done(_)) {
            self.close();
        }
        outcome
    }

    /// The next event, at most `limit` away. The end of the process counts even when its output does not end.
    fn next_event(&self, limit: Duration) -> Result<Event, RecvTimeoutError> {
        let started = Instant::now();
        loop {
            let left = limit.saturating_sub(started.elapsed());
            match self.events.recv_timeout(left.min(POLL)) {
                Err(RecvTimeoutError::Timeout) if self.shared.wait(Duration::ZERO) => {
                    // An answer may still be on its way.
                    return match self.events.recv_timeout(DRAIN) {
                        Err(RecvTimeoutError::Timeout) => Ok(Event::Ended),
                        other => other,
                    };
                }
                Err(RecvTimeoutError::Timeout) if left > POLL => {}
                other => return other,
            }
        }
    }

    /// Ends the process and collects the rest of its stderr.
    pub fn close(&mut self) {
        if !self.closed {
            self.closed = true;
            self.shared.kill();
            self.shared.wait(EXIT_GRACE);
            // Gives up after the limit; the tail then lacks its last bytes.
            let _ = self.stderr_ended.recv_timeout(DRAIN);
        }
    }

    /// Whether the process has ended, waiting at most `limit`.
    pub fn wait_exit(&self, limit: Duration) -> bool {
        self.shared.wait(limit)
    }

    /// The exit code of a process that ends within `limit`.
    pub fn exit_code(&self, limit: Duration) -> Option<u32> {
        self.shared.wait(limit).then(|| self.shared.exit_code())
    }

    /// The end of the worker's stderr without file paths, fit for a log.
    pub fn stderr_tail(&self) -> String {
        self.stderr.lock().map(|tail| tail.text()).unwrap_or_default()
    }
}

impl Drop for AiProcess {
    fn drop(&mut self) {
        self.close();
    }
}

fn read_replies(mut stdout: impl Read, events: &Sender<Event>) {
    loop {
        let event = match protocol::read_frame(&mut stdout) {
            Ok(reply) => Event::Reply(reply),
            Err(e) => {
                // A frame cut short is what a dying process leaves.
                let cut = e.get_ref().and_then(|inner| inner.downcast_ref::<ProtocolError>())
                    == Some(&ProtocolError::Truncated);
                if e.kind() == io::ErrorKind::InvalidData && !cut {
                    Event::Garbage
                } else {
                    Event::Ended
                }
            }
        };
        let last = !matches!(event, Event::Reply(_));
        if events.send(event).is_err() || last {
            return;
        }
    }
}

fn outcome_of(reply: Frame, asked: Kind) -> Outcome {
    match reply.kind {
        Kind::Output => Outcome::Done(reply),
        Kind::Hello if asked == Kind::Hello => Outcome::Done(reply),
        Kind::Failed => match protocol::failure(&reply.text) {
            (FailureKind::DeviceLost, _) => Outcome::DeviceLost,
            (FailureKind::ModelRefused, _) => Outcome::ModelRefused,
            (FailureKind::OutOfMemory, _) => Outcome::OutOfMemory,
            (FailureKind::Other, message) => Outcome::Failed(without_paths(message)),
        },
        Kind::Hello | Kind::Run | Kind::Cancel => Outcome::Failed("unexpected frame from the worker".to_owned()),
    }
}

/// The new process and the app's ends of its pipes.
struct Started {
    job: OwnedHandle,
    process: OwnedHandle,
    id: u32,
    stdin: OwnedHandle,
    stdout: OwnedHandle,
    stderr: OwnedHandle,
}

/// Read end and write end, neither inheritable.
fn pipe() -> io::Result<(OwnedHandle, OwnedHandle)> {
    let mut read = HANDLE::default();
    let mut write = HANDLE::default();
    // SAFETY: both arguments are live out parameters.
    unsafe { CreatePipe(&mut read, &mut write, None, 0) }.map_err(io::Error::other)?;
    // SAFETY: both handles were just created and nothing else owns them.
    Ok(unsafe {
        (
            OwnedHandle::from_raw_handle(read.0),
            OwnedHandle::from_raw_handle(write.0),
        )
    })
}

fn inheritable(end: &OwnedHandle) -> io::Result<()> {
    // SAFETY: the handle is owned by the caller and therefore open.
    unsafe { SetHandleInformation(handle(end), HANDLE_FLAG_INHERIT.0, HANDLE_FLAG_INHERIT) }.map_err(io::Error::other)
}

fn kill_on_close_job() -> io::Result<OwnedHandle> {
    // SAFETY: no security attributes and no name are passed.
    let job = unsafe { CreateJobObjectW(None, PCWSTR::null()) }.map_err(io::Error::other)?;
    // SAFETY: the handle was just created and nothing else owns it.
    let job = unsafe { OwnedHandle::from_raw_handle(job.0) };
    let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
    limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
    // SAFETY: the job is open, and the pointer and the length describe `limits`, the structure of this class.
    unsafe {
        SetInformationJobObject(
            handle(&job),
            JobObjectExtendedLimitInformation,
            (&raw const limits).cast::<c_void>(),
            size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
        )
    }
    .map_err(io::Error::other)?;
    Ok(job)
}

/// An initialised process attribute list.
struct Attributes {
    memory: Vec<usize>,
}

impl Attributes {
    fn new(count: u32) -> io::Result<Self> {
        let mut size = 0;
        // SAFETY: without a list the call only writes the needed size (and reports that as an error).
        let _ = unsafe { InitializeProcThreadAttributeList(None, count, None, &mut size) };
        let mut memory = vec![0usize; size.div_ceil(size_of::<usize>())];
        let list = LPPROC_THREAD_ATTRIBUTE_LIST(memory.as_mut_ptr().cast());
        // SAFETY: `memory` holds at least `size` writable, pointer-aligned bytes.
        unsafe { InitializeProcThreadAttributeList(Some(list), count, None, &mut size) }.map_err(io::Error::other)?;
        Ok(Self { memory })
    }

    fn list(&mut self) -> LPPROC_THREAD_ATTRIBUTE_LIST {
        LPPROC_THREAD_ATTRIBUTE_LIST(self.memory.as_mut_ptr().cast())
    }

    /// `handles` must stay alive and unmoved until the process is created.
    fn set(&mut self, attribute: u32, handles: &[HANDLE]) -> io::Result<()> {
        // SAFETY: the list is initialised, and the pointer and the length describe `handles`, which the caller keeps
        // alive as the list only stores the pointer.
        unsafe {
            UpdateProcThreadAttribute(
                self.list(),
                0,
                attribute as usize,
                Some(handles.as_ptr().cast::<c_void>()),
                size_of_val(handles),
                None,
                None,
            )
        }
        .map_err(io::Error::other)
    }
}

impl Drop for Attributes {
    fn drop(&mut self) {
        // SAFETY: `new` returns only an initialised list, deleted only here.
        unsafe { DeleteProcThreadAttributeList(self.list()) }
    }
}

fn wide(text: &OsStr) -> Vec<u16> {
    text.encode_wide().chain([0]).collect()
}

/// `name=value` entries in name order, each ended by a NUL, and one more NUL.
fn environment() -> Vec<u16> {
    let mut entries: Vec<_> = KEPT_VARIABLES
        .into_iter()
        .filter_map(|name| std::env::var_os(name).map(|value| (name, value)))
        .collect();
    entries.push(("ORT_DISABLE_TELEMETRY", "1".into()));
    entries.sort_by_key(|(name, _)| name.to_ascii_uppercase());
    let mut block = Vec::new();
    for (name, value) in entries {
        block.extend(name.encode_utf16());
        block.push(u16::from(b'='));
        block.extend(value.encode_wide());
        block.push(0);
    }
    block.push(0);
    block
}

/// `args` hold no quote and do not end in a backslash. Without `environment` the app's own is inherited.
fn spawn(folder: &Path, args: &[&OsStr], environment: Option<&[u16]>) -> io::Result<Started> {
    let program = folder.join(WORKER_EXE);
    let (child_stdin, stdin) = pipe()?;
    let (stdout, child_stdout) = pipe()?;
    let (stderr, child_stderr) = pipe()?;
    let job = kill_on_close_job()?;

    let inherited = [handle(&child_stdin), handle(&child_stdout), handle(&child_stderr)];
    let jobs = [handle(&job)];
    let mut attributes = Attributes::new(2)?;
    attributes.set(PROC_THREAD_ATTRIBUTE_HANDLE_LIST, &inherited)?;
    // The process is born in the job: no moment in which it could outlive the app.
    attributes.set(PROC_THREAD_ATTRIBUTE_JOB_LIST, &jobs)?;

    let mut startup = STARTUPINFOEXW::default();
    startup.StartupInfo.cb = size_of::<STARTUPINFOEXW>() as u32;
    startup.StartupInfo.dwFlags = STARTF_USESTDHANDLES;
    startup.StartupInfo.hStdInput = handle(&child_stdin);
    startup.StartupInfo.hStdOutput = handle(&child_stdout);
    startup.StartupInfo.hStdError = handle(&child_stderr);
    startup.lpAttributeList = attributes.list();

    let application = wide(program.as_os_str());
    // A file name cannot hold a quote, so quoting the path is enough.
    let mut command = vec![u16::from(b'"')];
    command.extend(program.as_os_str().encode_wide());
    command.push(u16::from(b'"'));
    for arg in args {
        command.extend(" \"".encode_utf16());
        command.extend(arg.encode_wide());
        command.push(u16::from(b'"'));
    }
    command.push(0);
    let directory = wide(folder.as_os_str());
    let mut info = PROCESS_INFORMATION::default();
    // As late as possible: until they close, any program started with inherited handles gets them too.
    for end in [&child_stdin, &child_stdout, &child_stderr] {
        inheritable(end)?;
    }
    // SAFETY: every string and the environment block are NUL-terminated and alive across the call, as are the
    // startup structure (whose `cb` and flag announce the attribute list), the arrays the list points to and the
    // handles in them; `info` is a live out parameter.
    unsafe {
        CreateProcessW(
            PCWSTR(application.as_ptr()),
            Some(PWSTR(command.as_mut_ptr())),
            None,
            None,
            true,
            CREATE_NO_WINDOW | BELOW_NORMAL_PRIORITY_CLASS | CREATE_UNICODE_ENVIRONMENT | EXTENDED_STARTUPINFO_PRESENT,
            environment.map(|block| block.as_ptr().cast::<c_void>()),
            PCWSTR(directory.as_ptr()),
            (&raw const startup).cast::<STARTUPINFOW>(),
            &mut info,
        )
    }
    .map_err(io::Error::other)?;
    // SAFETY: a successful call returns two open handles that the caller owns.
    let (process, _thread) = unsafe {
        (
            OwnedHandle::from_raw_handle(info.hProcess.0),
            OwnedHandle::from_raw_handle(info.hThread.0),
        )
    };
    // The child's ends close here, so that its exit ends the pipes.
    Ok(Started {
        job,
        process,
        id: info.dwProcessId,
        stdin,
        stdout,
        stderr,
    })
}

#[cfg(test)]
mod tests {
    use super::{STDERR_KEPT, Tail, without_paths};

    #[test]
    fn paths_are_removed_from_what_is_logged() {
        assert_eq!(
            without_paths("open C:\\Users\\A B\\x.onnx failed\nnext line\n"),
            "open <path>\nnext line\n"
        );
        assert_eq!(
            without_paths("load \"d:/m o/x.onnx\": denied"),
            "load \"<path>\": denied"
        );
        assert_eq!(without_paths("at \\\\server\\share\\x\r\n"), "at <path>\r\n");
        for kept in ["https://example.org", "HRESULT: 887A0005", "a ratio of 4:3"] {
            assert_eq!(without_paths(kept), kept);
        }
    }

    #[test]
    fn a_cut_tail_loses_its_first_partial_line() {
        let mut tail = Tail::default();
        tail.push(b"C:\\secret\\");
        tail.push(&[b'x'; STDERR_KEPT]);
        tail.push(b"\nlast\n");
        assert_eq!(tail.bytes.len(), STDERR_KEPT);
        assert_eq!(tail.text(), "last\n");
    }
}
