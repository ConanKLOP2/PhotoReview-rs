#[allow(dead_code)] // The test path-includes the source and uses only part of it.
#[path = "../src/forward_pipe.rs"]
mod forward_pipe;
// The Windows production entrypoint and native backend are not exercised by the fake-only default test cases.
#[allow(dead_code)]
#[path = "../src/forward_server.rs"]
mod forward_server;
#[path = "../src/instance_keys.rs"]
mod instance_keys;

use std::collections::VecDeque;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError, mpsc};
use std::time::{Duration, Instant};

use forward_server::{ForwardPipe, ForwardPipeError, ForwardPipeFactory, InstanceForwardServer};
use pr_core::abstractions::Log;
use pr_core::instance::protocol::MAX_MESSAGE_BYTES;

const TEST_TIMEOUT: Duration = Duration::from_secs(3);

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

#[derive(Default)]
struct RequestData {
    chunks: VecDeque<Vec<u8>>,
    chunk_offset: usize,
    client_closed: bool,
    bytes_read: usize,
    reply: Option<mpsc::Sender<Vec<u8>>>,
}

struct FakeRequest {
    data: Mutex<RequestData>,
    changed: Condvar,
}

impl FakeRequest {
    fn new(chunks: Vec<Vec<u8>>, client_closed: bool) -> (Arc<Self>, mpsc::Receiver<Vec<u8>>) {
        let (reply, receiver) = mpsc::channel();
        (
            Arc::new(Self {
                data: Mutex::new(RequestData {
                    chunks: chunks.into(),
                    client_closed,
                    reply: Some(reply),
                    ..RequestData::default()
                }),
                changed: Condvar::new(),
            }),
            receiver,
        )
    }
}

#[derive(Default)]
struct FactoryData {
    requests: VecDeque<Arc<FakeRequest>>,
    last_accepted: Option<Arc<FakeRequest>>,
    canceled: bool,
    create_failures: usize,
    create_count: usize,
    retry_delays: Vec<Duration>,
    accept_started: Option<mpsc::Sender<()>>,
    /// `(reply was already written, ...)` for every `wait_reply_delivered` call, in order.
    reply_waits: Vec<bool>,
    /// Time left until the deadline handed to every `wait_reply_delivered` call, in order.
    reply_wait_remaining: Vec<Duration>,
}

#[derive(Default)]
struct FakeFactory {
    data: Mutex<FactoryData>,
    changed: Condvar,
}

impl FakeFactory {
    fn with_accept_signal() -> (Arc<Self>, mpsc::Receiver<()>) {
        let (sender, receiver) = mpsc::channel();
        let factory = Arc::new(Self {
            data: Mutex::new(FactoryData {
                accept_started: Some(sender),
                ..FactoryData::default()
            }),
            changed: Condvar::new(),
        });
        (factory, receiver)
    }

    fn submit(&self, bytes: Vec<u8>, client_closed: bool) -> mpsc::Receiver<Vec<u8>> {
        self.submit_chunks(vec![bytes], client_closed)
    }

    fn submit_chunks(&self, chunks: Vec<Vec<u8>>, client_closed: bool) -> mpsc::Receiver<Vec<u8>> {
        let (request, reply) = FakeRequest::new(chunks, client_closed);
        lock(&self.data).requests.push_back(request);
        self.changed.notify_one();
        reply
    }

    fn fail_next_creates(&self, count: usize) {
        lock(&self.data).create_failures = count;
    }

    fn retry_delays(&self) -> Vec<Duration> {
        lock(&self.data).retry_delays.clone()
    }

    fn wait_for_reply_waits(&self, count: usize) -> Vec<bool> {
        let deadline = Instant::now() + TEST_TIMEOUT;
        let mut state = lock(&self.data);
        while state.reply_waits.len() < count {
            let remaining = deadline.saturating_duration_since(Instant::now());
            assert!(!remaining.is_zero(), "timed out waiting for wait_reply_delivered");
            state = self
                .changed
                .wait_timeout(state, remaining)
                .unwrap_or_else(PoisonError::into_inner)
                .0;
        }
        state.reply_waits.clone()
    }

    fn reply_wait_remaining(&self) -> Vec<Duration> {
        lock(&self.data).reply_wait_remaining.clone()
    }

    fn counts(&self) -> (usize, usize) {
        let state = lock(&self.data);
        (state.create_count, state.requests.len())
    }

    fn last_accepted_bytes(&self) -> usize {
        let request = lock(&self.data).last_accepted.clone();
        request.map_or(0, |request| lock(&request.data).bytes_read)
    }
}

impl ForwardPipeFactory for FakeFactory {
    fn create(self: Arc<Self>, _pipe_name: &str) -> Result<Box<dyn ForwardPipe>, ForwardPipeError> {
        let mut state = lock(&self.data);
        state.create_count += 1;
        if state.canceled {
            return Err(ForwardPipeError::Canceled);
        }
        if state.create_failures != 0 {
            state.create_failures -= 1;
            return Err(ForwardPipeError::Failed("synthetic create failure".to_owned()));
        }
        drop(state);
        Ok(Box::new(FakePipe {
            factory: self,
            request: None,
        }))
    }

    fn cancel(&self) {
        lock(&self.data).canceled = true;
        self.changed.notify_all();
    }

    fn is_canceled(&self) -> bool {
        lock(&self.data).canceled
    }

    fn wait_retry(&self, delay: Duration) -> bool {
        let mut state = lock(&self.data);
        state.retry_delays.push(delay);
        !state.canceled
    }
}

struct FakePipe {
    factory: Arc<FakeFactory>,
    request: Option<Arc<FakeRequest>>,
}

impl ForwardPipe for FakePipe {
    fn accept(&mut self) -> Result<(), ForwardPipeError> {
        let mut state = lock(&self.factory.data);
        if let Some(sender) = state.accept_started.take() {
            let _ = sender.send(());
        }
        while state.requests.is_empty() && !state.canceled {
            state = self.factory.changed.wait(state).unwrap_or_else(PoisonError::into_inner);
        }
        if state.canceled {
            return Err(ForwardPipeError::Canceled);
        }
        self.request = state.requests.pop_front();
        state.last_accepted = self.request.clone();
        Ok(())
    }

    fn read(&mut self, buffer: &mut [u8], deadline: Instant) -> Result<usize, ForwardPipeError> {
        let request = self.request.as_ref().expect("accept must select a fake request");
        let mut state = lock(&request.data);
        loop {
            while state.chunks.front().is_some_and(Vec::is_empty) {
                state.chunks.pop_front();
                state.chunk_offset = 0;
            }
            if let Some(chunk) = state.chunks.front() {
                let chunk_len = chunk.len();
                let offset = state.chunk_offset;
                let count = (chunk_len - offset).min(buffer.len());
                buffer[..count].copy_from_slice(&chunk[offset..offset + count]);
                state.chunk_offset += count;
                state.bytes_read += count;
                if state.chunk_offset == chunk_len {
                    state.chunks.pop_front();
                    state.chunk_offset = 0;
                }
                return Ok(count);
            }
            if state.client_closed {
                return Ok(0);
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Err(ForwardPipeError::TimedOut);
            }
            let (next, timeout) = request
                .changed
                .wait_timeout(state, remaining)
                .unwrap_or_else(PoisonError::into_inner);
            state = next;
            if timeout.timed_out() && state.chunks.is_empty() {
                return Err(ForwardPipeError::TimedOut);
            }
        }
    }

    fn write_all(&mut self, bytes: &[u8], deadline: Instant) -> Result<(), ForwardPipeError> {
        if Instant::now() >= deadline {
            return Err(ForwardPipeError::TimedOut);
        }
        let request = self.request.as_ref().expect("accept must select a fake request");
        let sender = lock(&request.data).reply.take();
        if let Some(sender) = sender {
            let _ = sender.send(bytes.to_vec());
        }
        Ok(())
    }

    fn wait_reply_delivered(&mut self, deadline: Instant) -> Result<(), ForwardPipeError> {
        lock(&self.factory.data)
            .reply_wait_remaining
            .push(deadline.saturating_duration_since(Instant::now()));
        let request = self.request.as_ref().expect("accept must select a fake request");
        // `write_all` took the sender, so a missing sender means the reply was written before this call.
        let written = lock(&request.data).reply.is_none();
        lock(&self.factory.data).reply_waits.push(written);
        self.factory.changed.notify_all();
        Ok(())
    }
}

#[derive(Default)]
struct EventLog {
    events: Mutex<Vec<String>>,
    changed: Condvar,
}

impl EventLog {
    fn wait_for(&self, expected: &str) {
        let deadline = Instant::now() + TEST_TIMEOUT;
        let mut events = lock(&self.events);
        while !events.iter().any(|event| event.contains(expected)) {
            let remaining = deadline.saturating_duration_since(Instant::now());
            assert!(
                !remaining.is_zero(),
                "timed out waiting for log event {expected:?}: {events:?}"
            );
            let (next, timeout) = self
                .changed
                .wait_timeout(events, remaining)
                .unwrap_or_else(PoisonError::into_inner);
            events = next;
            assert!(!timeout.timed_out() || events.iter().any(|event| event.contains(expected)));
        }
    }
}

impl Log for EventLog {
    fn enabled(&self) -> bool {
        true
    }
    fn info(&self, message: &str) {
        lock(&self.events).push(message.to_owned());
        self.changed.notify_all();
    }
    fn warn(&self, message: &str) {
        lock(&self.events).push(message.to_owned());
        self.changed.notify_all();
    }
    fn error(&self, message: &str, error: Option<&(dyn std::error::Error + 'static)>) {
        let detail = error.map_or_else(String::new, std::string::ToString::to_string);
        lock(&self.events).push(format!("{message} {detail}"));
        self.changed.notify_all();
    }
}

struct RunningServer {
    server: InstanceForwardServer,
    factory: Arc<FakeFactory>,
}

impl RunningServer {
    fn new(
        callback: impl Fn(&[String]) + Send + Sync + 'static,
        path_exists: impl Fn(&str) -> bool + Send + Sync + 'static,
        read_timeout: Duration,
    ) -> Self {
        let factory = Arc::new(FakeFactory::default());
        Self::with_factory(factory, callback, path_exists, read_timeout)
    }

    fn with_factory(
        factory: Arc<FakeFactory>,
        callback: impl Fn(&[String]) + Send + Sync + 'static,
        path_exists: impl Fn(&str) -> bool + Send + Sync + 'static,
        read_timeout: Duration,
    ) -> Self {
        let server = InstanceForwardServer::with_factory(
            "PhotoReview.Test.fake",
            callback,
            None,
            path_exists,
            Some(read_timeout),
            factory.clone(),
        );
        server.start().expect("fake server thread starts");
        Self { server, factory }
    }
}

impl Drop for RunningServer {
    fn drop(&mut self) {
        self.server.dispose();
    }
}

fn valid_message(path: &str) -> Vec<u8> {
    format!("PHOTOREVIEW-OPEN 1\n{path}\n\n").into_bytes()
}

fn receive_reply(receiver: mpsc::Receiver<Vec<u8>>) -> String {
    String::from_utf8(
        receiver
            .recv_timeout(TEST_TIMEOUT)
            .expect("server replies within the test bound"),
    )
    .expect("server reply is ASCII")
}

#[test]
fn server_malformed_oversized_and_invalid_utf8_are_refused_and_listener_survives() {
    // C# twin: InstanceForwardPipeTests.Server_MalformedAndOversizedInput_IsRefusedAndSurvives.
    let received = Arc::new(Mutex::new(Vec::<Vec<String>>::new()));
    let received_for_callback = Arc::clone(&received);
    let server = RunningServer::new(
        move |paths| lock(&received_for_callback).push(paths.to_vec()),
        |path| path == r"C:\ok.jpg",
        Duration::from_secs(1),
    );

    assert_eq!(
        receive_reply(server.factory.submit(b"not the protocol\n\n".to_vec(), true)),
        "ERR\n"
    );
    let oversized = server.factory.submit(vec![b'x'; MAX_MESSAGE_BYTES + 4096], true);
    assert_eq!(receive_reply(oversized), "ERR\n");
    assert_eq!(
        receive_reply(server.factory.submit(vec![0xFF, 0xFE, b'\n', b'\n'], true)),
        "ERR\n"
    );
    assert_eq!(
        receive_reply(server.factory.submit(valid_message(r"C:\ok.jpg"), true)),
        "OK\n"
    );
    assert_eq!(lock(&received).as_slice(), &[vec![r"C:\ok.jpg".to_owned()]]);
}

#[test]
fn server_oversized_read_is_bounded_to_max_message_plus_one() {
    // C# twin: InstanceForwardPipeTests.Server_MalformedAndOversizedInput_IsRefusedAndSurvives.
    let server = RunningServer::new(
        |_| panic!("oversized request reached callback"),
        |_| true,
        Duration::from_secs(1),
    );
    let oversized = server.factory.submit(vec![b'x'; MAX_MESSAGE_BYTES + 4096], true);
    assert_eq!(receive_reply(oversized), "ERR\n");
    assert_eq!(server.factory.last_accepted_bytes(), MAX_MESSAGE_BYTES + 1);
}

#[test]
fn server_stalled_client_times_out_and_does_not_block_next_request() {
    // C# twin: InstanceForwardPipeTests.Server_StalledClient_TimesOut.
    let (factory, accepting) = FakeFactory::with_accept_signal();
    let log = Arc::new(EventLog::default());
    let callback_count = Arc::new(AtomicUsize::new(0));
    let callback_counter = Arc::clone(&callback_count);
    let server = InstanceForwardServer::with_factory(
        "PhotoReview.Test.fake",
        move |_| {
            callback_counter.fetch_add(1, Ordering::SeqCst);
        },
        Some(log.clone()),
        |_| true,
        // Long enough that a scheduler stall does not time out the valid request after it.
        Some(Duration::from_secs(1)),
        factory.clone(),
    );
    server.start().expect("fake server thread starts");
    accepting.recv_timeout(TEST_TIMEOUT).expect("listener entered accept");
    let stalled_reply = factory.submit_chunks(Vec::new(), false);
    log.wait_for("request timed out");
    assert!(stalled_reply.try_recv().is_err(), "timeout must close without a reply");
    assert_eq!(receive_reply(factory.submit(valid_message(r"C:\ok.jpg"), true)), "OK\n");
    assert_eq!(callback_count.load(Ordering::SeqCst), 1);
    server.dispose();
}

#[test]
fn server_path_existence_failure_replies_err_without_callback() {
    // C# twin: InstanceForwardPipeTests.Forward_NonExistentPath_IsRejected.
    let count = Arc::new(AtomicUsize::new(0));
    let count_for_callback = Arc::clone(&count);
    let server = RunningServer::new(
        move |_| {
            count_for_callback.fetch_add(1, Ordering::SeqCst);
        },
        |_| false,
        Duration::from_secs(1),
    );
    assert_eq!(
        receive_reply(server.factory.submit(valid_message(r"C:\missing.jpg"), true)),
        "ERR\n"
    );
    assert_eq!(count.load(Ordering::SeqCst), 0);
}

#[test]
fn server_callback_failure_rejects_one_request_and_keeps_listening() {
    // C# twin: InstanceForwardPipeTests.Server_MalformedAndOversizedInput_IsRefusedAndSurvives.
    let log = Arc::new(EventLog::default());
    let calls = Arc::new(AtomicUsize::new(0));
    let calls_for_callback = Arc::clone(&calls);
    let factory = Arc::new(FakeFactory::default());
    let server = InstanceForwardServer::with_factory(
        "PhotoReview.Test.fake",
        move |_| {
            if calls_for_callback.fetch_add(1, Ordering::SeqCst) == 0 {
                panic!("synthetic handler failure");
            }
        },
        Some(log.clone()),
        |_| true,
        Some(Duration::from_secs(1)),
        factory.clone(),
    );
    server.start().expect("fake server thread starts");
    assert_eq!(
        receive_reply(factory.submit(valid_message(r"C:\first.jpg"), true)),
        "ERR\n"
    );
    // The logged error text names the panic.
    log.wait_for("handler failed instance forward callback panicked");
    assert_eq!(
        receive_reply(factory.submit(valid_message(r"C:\second.jpg"), true)),
        "OK\n"
    );
    assert_eq!(calls.load(Ordering::SeqCst), 2);
    server.dispose();
}

#[test]
fn server_retries_creation_failure_after_base_delay_and_then_accepts() {
    // C# twin: InstanceForwardPipeTests.Server_MalformedAndOversizedInput_IsRefusedAndSurvives (listener recovers).
    let factory = Arc::new(FakeFactory::default());
    factory.fail_next_creates(1);
    let server = RunningServer::with_factory(factory.clone(), |_| {}, |_| true, Duration::from_secs(1));
    assert_eq!(
        receive_reply(factory.submit(valid_message(r"C:\retry.jpg"), true)),
        "OK\n"
    );
    assert_eq!(factory.retry_delays().first(), Some(&Duration::from_millis(500)));
    server.server.dispose();
}

#[test]
fn dispose_stops_waiting_accept_and_is_idempotent() {
    // C# twin: InstanceForwardPipeTests.Dispose_StopsListening.
    let (factory, accepting) = FakeFactory::with_accept_signal();
    let server =
        InstanceForwardServer::with_factory("PhotoReview.Test.fake", |_| {}, None, |_| true, None, factory.clone());
    server.start().expect("fake server thread starts");
    accepting.recv_timeout(TEST_TIMEOUT).expect("listener entered accept");
    server.dispose();
    server.dispose();
    assert!(matches!(server.start(), Err(ForwardPipeError::Failed(_))));
    let _ignored = factory.submit(valid_message(r"C:\after-dispose.jpg"), true);
    assert_eq!(
        factory.counts().1,
        1,
        "disposed listener must not accept another request"
    );
}

#[test]
fn server_handles_fragmented_frame_and_incomplete_closed_frame() {
    // C# twin: InstanceForwardPipeTests.Server_MalformedAndOversizedInput_IsRefusedAndSurvives.
    let calls = Arc::new(AtomicUsize::new(0));
    let calls_for_callback = Arc::clone(&calls);
    let server = RunningServer::new(
        move |_| {
            calls_for_callback.fetch_add(1, Ordering::SeqCst);
        },
        |_| true,
        Duration::from_secs(1),
    );
    assert_eq!(
        receive_reply(server.factory.submit_chunks(
            vec![b"PHOTOREVIEW-".to_vec(), b"OPEN 1\nC:\\part.jpg\n\n".to_vec()],
            true
        )),
        "OK\n"
    );
    assert_eq!(
        receive_reply(
            server
                .factory
                .submit(b"PHOTOREVIEW-OPEN 1\nC:\\partial.jpg\n".to_vec(), true)
        ),
        "ERR\n"
    );
    assert_eq!(calls.load(Ordering::SeqCst), 1);
}

#[cfg(windows)]
mod native {
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::Instant;

    use super::TEST_TIMEOUT;
    use crate::forward_server::{ForwardPipeError, InstanceForwardServer, native_factory_for_tests};
    use windows::Win32::Foundation::{CloseHandle, HANDLE, INVALID_HANDLE_VALUE};
    use windows::Win32::Storage::FileSystem::PIPE_ACCESS_DUPLEX;
    use windows::Win32::System::Pipes::{CreateNamedPipeW, PIPE_TYPE_BYTE, PIPE_UNLIMITED_INSTANCES, WaitNamedPipeW};
    use windows::core::HSTRING;

    static NEXT_PIPE: AtomicU64 = AtomicU64::new(1);

    #[test]
    #[ignore = "native: starts and disposes a uniquely named test pipe; WaitNamedPipe is bounded to 5 seconds"]
    fn dispose_stops_native_accept_loop() {
        // C# twin: InstanceForwardPipeTests.Dispose_StopsListening.
        let name = format!(
            "PhotoReview.Test.{}.{}",
            std::process::id(),
            NEXT_PIPE.fetch_add(1, Ordering::Relaxed)
        );
        let server = InstanceForwardServer::new(name.clone(), |_| {}, None, None, None)
            .expect("create server with current-user-only security");
        server.start().expect("start listener");
        let full_name = HSTRING::from(format!(r"\\.\pipe\{name}"));
        // `start` returns before the listener thread has created the pipe, and WaitNamedPipe fails at once while the
        // name does not exist yet, so readiness is awaited with a bounded loop (5 s deadline, no fixed sleep).
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        let mut pipe_ready = false;
        while !pipe_ready && std::time::Instant::now() < deadline {
            // SAFETY: the test owns this unique server pipe name; each OS wait is bounded to 100 ms.
            pipe_ready = unsafe { WaitNamedPipeW(&full_name, 100) }.as_bool();
            if !pipe_ready {
                std::thread::yield_now();
            }
        }
        assert!(pipe_ready, "server pipe was not created");
        server.dispose();
        // C# Dispose_StopsListening: after dispose no instance of the pipe remains.
        // SAFETY: same unique name; the wait is bounded to 100 ms.
        let still_there = unsafe { WaitNamedPipeW(&full_name, 100) }.as_bool();
        assert!(!still_there, "pipe name must be freed by dispose");
        assert!(server.start().is_err(), "disposed listener must reject restart");
    }

    fn unique_name(tag: &str) -> String {
        format!(
            "PhotoReview.Test.{}.{tag}.{}",
            std::process::id(),
            NEXT_PIPE.fetch_add(1, Ordering::Relaxed)
        )
    }

    fn open_client(name: &str) -> std::fs::File {
        std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(format!(r"\\.\pipe\{name}"))
            .expect("connect to the listening pipe instance")
    }

    struct SquatterPipe(HANDLE);

    impl Drop for SquatterPipe {
        fn drop(&mut self) {
            // SAFETY: this wrapper owns the handle returned by CreateNamedPipeW and closes it once.
            let _ = unsafe { CloseHandle(self.0) };
        }
    }

    /// A pipe somebody else created first, willing to accept further instances. Default security lets this user add one,
    /// which stands in for another user's DACL that grants the victim `FILE_CREATE_PIPE_INSTANCE`.
    fn squat(name: &str) -> SquatterPipe {
        let full_name = HSTRING::from(format!(r"\\.\pipe\{name}"));
        // SAFETY: the name is live for the synchronous call; null security attributes; the handle is owned by the wrapper.
        let handle = unsafe {
            CreateNamedPipeW(
                &full_name,
                PIPE_ACCESS_DUPLEX,
                PIPE_TYPE_BYTE,
                PIPE_UNLIMITED_INSTANCES,
                0,
                0,
                0,
                None,
            )
        };
        assert_ne!(handle, INVALID_HANDLE_VALUE, "CreateNamedPipeW failed");
        SquatterPipe(handle)
    }

    #[test]
    #[ignore = "native: creates uniquely named test pipes"]
    fn server_refuses_to_add_an_instance_to_a_pipe_created_by_someone_else() {
        let name = unique_name("squatted");
        let squatter = squat(&name);
        let factory = native_factory_for_tests().expect("native factory");
        let refused = factory.clone().create(&name);
        assert!(
            matches!(refused, Err(ForwardPipeError::Failed(_))),
            "the server must not join a pipe it did not create"
        );
        drop(refused);
        // Once the name is free again the listener's next retry succeeds.
        drop(squatter);
        assert!(factory.create(&name).is_ok(), "a freed name must be claimable");
    }

    #[test]
    #[ignore = "native: creates uniquely named test pipes"]
    fn accept_of_a_client_that_already_hung_up_is_an_empty_request() {
        // The client comes and goes between CreateNamedPipeW and ConnectNamedPipe (ERROR_NO_DATA).
        let name = unique_name("hung-up");
        let factory = native_factory_for_tests().expect("native factory");
        let mut pipe = factory.clone().create(&name).expect("instance");
        drop(open_client(&name));
        pipe.accept().expect("a client that hung up is not a listener failure");
        let mut buffer = [0u8; 16];
        let read = pipe
            .read(&mut buffer, Instant::now() + TEST_TIMEOUT)
            .expect("reading a hung up client");
        assert_eq!(read, 0);
    }

    #[test]
    #[ignore = "native: creates uniquely named test pipes"]
    fn server_recreates_its_pipe_while_the_previous_client_still_holds_its_handle() {
        // First-instance flag: a lingering client must not block the next accept.
        let name = unique_name("lingering");
        let factory = native_factory_for_tests().expect("native factory");
        let mut first = factory.clone().create(&name).expect("first instance");
        let lingering = open_client(&name);
        first.accept().expect("accept the connected client");
        drop(first);
        let second = factory
            .create(&name)
            .expect("next instance while the old client is still open");
        let next = open_client(&name);
        drop((next, second, lingering));
    }
}

#[test]
fn server_waits_for_reply_delivery_after_writing_ok_and_err_but_not_after_a_timeout() {
    // the native pipe is disconnected on drop, which discards an unread reply; the loop must give the client time to read it first.
    let server = RunningServer::new(|_| {}, |path| path == r"C:\ok.jpg", Duration::from_secs(1));
    assert_eq!(
        receive_reply(server.factory.submit(valid_message(r"C:\ok.jpg"), true)),
        "OK\n"
    );
    assert_eq!(
        server.factory.wait_for_reply_waits(1),
        vec![true],
        "wait comes after the OK reply"
    );
    assert_eq!(
        receive_reply(server.factory.submit(valid_message(r"C:\missing.jpg"), true)),
        "ERR\n"
    );
    assert_eq!(
        server.factory.wait_for_reply_waits(2),
        vec![true, true],
        "wait comes after the ERR reply"
    );

    // A stalled request times out without any reply, so there is nothing to wait for.
    let stalled = server.factory.submit_chunks(Vec::new(), false);
    assert!(stalled.recv_timeout(Duration::from_millis(1500)).is_err());
    assert_eq!(
        receive_reply(server.factory.submit(valid_message(r"C:\ok.jpg"), true)),
        "OK\n"
    );
    assert_eq!(
        server.factory.wait_for_reply_waits(3),
        vec![true, true, true],
        "exactly one wait per written reply"
    );
}

#[test]
fn server_reply_delivery_wait_is_bounded_by_a_deadline_in_the_future() {
    // The delivery deadline lies one second ahead; the wait must not give up at once.
    let server = RunningServer::new(|_| {}, |_| true, Duration::from_secs(2));
    assert_eq!(
        receive_reply(server.factory.submit(valid_message(r"C:\ok.jpg"), true)),
        "OK\n"
    );
    server.factory.wait_for_reply_waits(1);
    let remaining = server.factory.reply_wait_remaining();
    assert_eq!(remaining.len(), 1);
    assert!(remaining[0] > Duration::from_millis(500), "{:?}", remaining[0]);
    assert!(remaining[0] <= Duration::from_secs(1), "{:?}", remaining[0]);
}

#[test]
fn server_logs_a_listener_failure_with_its_error_and_the_consecutive_count() {
    // The first failure (count 1, a power of two) is logged.
    let log = Arc::new(EventLog::default());
    let factory = Arc::new(FakeFactory::default());
    factory.fail_next_creates(1);
    let server = InstanceForwardServer::with_factory(
        "PhotoReview.Test.fake",
        |_| {},
        Some(log.clone()),
        |_| true,
        Some(Duration::from_secs(1)),
        factory,
    );
    server.start().expect("fake server thread starts");
    log.wait_for("Instance forward listener error: synthetic create failure (consecutive failures: 1)");
    server.dispose();
}

#[test]
fn dropping_a_started_server_cancels_its_factory() {
    // A dropped server stops its listener.
    let (factory, accepting) = FakeFactory::with_accept_signal();
    let server =
        InstanceForwardServer::with_factory("PhotoReview.Test.fake", |_| {}, None, |_| true, None, factory.clone());
    server.start().expect("fake server thread starts");
    accepting.recv_timeout(TEST_TIMEOUT).expect("listener entered accept");
    drop(server);
    assert!(factory.is_canceled(), "drop must dispose the server");
}
