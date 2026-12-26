//! `ai_process` against a fake worker. This binary has no libtest harness: copied to `PhotoReviewAi.exe` and started
//! with `serve`, it is the worker, and the text of the request says how it behaves.

#[cfg(windows)]
mod windows_tests {
    use std::io::{self, Write};
    use std::path::Path;
    use std::process::{Command, Stdio};
    use std::time::{Duration, Instant};

    use pr_ai::protocol::{self, FailureKind, Frame, Kind, Tensor, TensorData};
    use pr_platform_win::ai_process::{AiProcess, Outcome, STDERR_KEPT, WORKER_EXE};
    use pr_test_support::TempRoot;
    use windows::Win32::Foundation::{CloseHandle, WAIT_OBJECT_0};
    use windows::Win32::System::Threading::{OpenProcess, PROCESS_SYNCHRONIZE, WaitForSingleObject};

    /// Long enough that only a fault reaches it.
    const LIMIT: Duration = Duration::from_secs(60);
    /// A fake that hangs still ends by itself, should the code under test fail to end it.
    const HANG: Duration = Duration::from_secs(120);
    /// Shorter than `HANG`, so that a process that ended by itself does not pass for one that was ended.
    const GONE: Duration = Duration::from_secs(30);

    fn request(text: &str) -> Frame {
        Frame {
            kind: Kind::Run,
            text: text.to_owned(),
            tensors: Vec::new(),
        }
    }

    fn reply(frame: &Frame) {
        let mut out = io::stdout().lock();
        out.write_all(&protocol::encode(frame).unwrap()).unwrap();
        out.flush().unwrap();
    }

    /// A process that holds the output pipes of the worker after it, until the job ends it.
    #[allow(clippy::zombie_processes)]
    fn leave_a_child() -> u32 {
        Command::new(std::env::current_exe().unwrap())
            .arg("linger")
            .stdin(Stdio::null())
            .spawn()
            .unwrap()
            .id()
    }

    /// The `adapters` command. A file named `hang` gets the id of a child, and the command never ends.
    fn fake_adapters(out: &Path) {
        if out.file_stem().is_some_and(|name| name == "hang") {
            let part = out.with_extension("part");
            std::fs::write(&part, leave_a_child().to_string()).unwrap();
            std::fs::rename(part, out).unwrap();
            std::thread::sleep(HANG);
        } else {
            std::fs::write(out, "listed").unwrap();
        }
    }

    /// Whether the process `id` is gone within `GONE`.
    fn ends_by_id(id: u32) -> bool {
        // SAFETY: a plain query by process id; the handle is closed below.
        let Ok(process) = (unsafe { OpenProcess(PROCESS_SYNCHRONIZE, false, id) }) else {
            // Already gone.
            return true;
        };
        // SAFETY: `process` is the handle just opened.
        let waited = unsafe { WaitForSingleObject(process, GONE.as_millis() as u32) };
        // SAFETY: closed once, after its last use.
        let _ = unsafe { CloseHandle(process) };
        waited == WAIT_OBJECT_0
    }

    fn the_adapter_query_runs_and_ends_with_its_children(folder: &Path) {
        // The space tests the quoting of the path.
        let listed = folder.join("listed adapters.json");
        let query = AiProcess::list_adapters(folder, &listed).unwrap();
        assert_eq!(query.exit_code(LIMIT), Some(0));
        assert_eq!(std::fs::read_to_string(&listed).unwrap(), "listed");

        let hang = folder.join("hang.json");
        let query = AiProcess::list_adapters(folder, &hang).unwrap();
        let since = Instant::now();
        while !hang.exists() && since.elapsed() < GONE {
            std::thread::yield_now();
        }
        let child: u32 = std::fs::read_to_string(&hang).unwrap().parse().unwrap();
        assert_eq!(query.exit_code(Duration::ZERO), None);
        drop(query);
        assert!(ends_by_id(child), "the child outlived the query");
    }

    fn fake_worker() {
        loop {
            // Also without a request, or after the pipe broke, only the app's job ends this process.
            let Ok(frame) = protocol::read_frame(&mut io::stdin().lock()) else {
                break;
            };
            match frame.text.as_str() {
                "echo" => reply(&Frame {
                    kind: Kind::Output,
                    text: String::new(),
                    tensors: frame.tensors.clone(),
                }),
                // Answers, then reads nothing more.
                "deaf" => {
                    reply(&Frame {
                        kind: Kind::Output,
                        text: String::new(),
                        tensors: Vec::new(),
                    });
                    break;
                }
                "environment" => {
                    let names: Vec<String> = std::env::vars_os()
                        .map(|(name, _)| name.to_string_lossy().to_uppercase())
                        .collect();
                    reply(&Frame {
                        kind: Kind::Output,
                        text: names.join("\n"),
                        tensors: Vec::new(),
                    });
                }
                "crash" => std::process::exit(7),
                "orphan" => {
                    leave_a_child();
                    std::process::exit(7);
                }
                // Tells the test that the request arrived, and never answers.
                "marked" => {
                    std::fs::write("received", []).unwrap();
                    break;
                }
                "garbage" => {
                    let mut out = io::stdout().lock();
                    out.write_all(b"this is not a frame of the protocol").unwrap();
                    out.flush().unwrap();
                    break;
                }
                "flood" => {
                    let mut errors = io::stderr().lock();
                    for line in 0..20_000 {
                        writeln!(errors, "line {line} at C:\\Users\\someone\\a picture.jpg").unwrap();
                    }
                    writeln!(errors, "end of the flood").unwrap();
                    reply(&Frame {
                        kind: Kind::Output,
                        text: String::new(),
                        tensors: Vec::new(),
                    });
                }
                "lost" => reply(&protocol::failed(FailureKind::DeviceLost, "gone")),
                "refused" => reply(&protocol::failed(FailureKind::ModelRefused, "hash")),
                "memory" => reply(&protocol::failed(FailureKind::OutOfMemory, "full")),
                "error" => reply(&protocol::failed(FailureKind::Other, "bad C:\\x\\y.onnx")),
                _ => break,
            }
        }
        std::thread::sleep(HANG);
    }

    /// Stands for an app that ends without dropping its worker.
    fn abandon(folder: &Path) {
        let process = AiProcess::start(folder).unwrap();
        println!("{}", process.id());
        std::process::exit(0);
    }

    /// A folder whose `PhotoReviewAi.exe` is a copy of this binary.
    fn worker_folder() -> TempRoot {
        let root = TempRoot::new("ai-process");
        std::fs::copy(std::env::current_exe().unwrap(), root.join(WORKER_EXE)).unwrap();
        root
    }

    /// Runs one request that must end the worker.
    fn ends(folder: &Path, text: &str, limit: Duration) -> Outcome {
        let mut process = AiProcess::start(folder).unwrap();
        let outcome = process.run(&request(text), limit);
        assert!(process.wait_exit(Duration::ZERO), "{text}: the process remains");
        outcome
    }

    fn answers_several_requests_and_ends_when_dropped(folder: &Path) {
        let mut process = AiProcess::start(folder).unwrap();
        let mut sent = request("echo");
        sent.tensors.push(Tensor {
            shape: vec![1 << 20],
            data: TensorData::F32(vec![0.5; 1 << 20]),
        });
        for _ in 0..2 {
            let Outcome::Done(answer) = process.run(&sent, LIMIT) else {
                panic!("no answer");
            };
            assert_eq!(answer.tensors, sent.tensors);
        }
        assert!(!process.wait_exit(Duration::ZERO));
        let canceller = process.canceller();
        drop(process);
        // Nothing left to end.
        canceller.cancel();
    }

    fn the_environment_is_minimal(folder: &Path) {
        let mut process = AiProcess::start(folder).unwrap();
        let Outcome::Done(answer) = process.run(&request("environment"), LIMIT) else {
            panic!("no answer");
        };
        let names: Vec<&str> = answer.text.lines().collect();
        assert!(names.contains(&"ORT_DISABLE_TELEMETRY"), "{names:?}");
        assert!(names.contains(&"SYSTEMROOT"), "{names:?}");
        assert!(!names.contains(&"PATH"), "{names:?}");
        assert!(!names.contains(&"USERPROFILE"), "{names:?}");
    }

    fn each_failure_has_its_outcome(folder: &Path) {
        assert_eq!(ends(folder, "crash", LIMIT), Outcome::Crashed(7));
        assert_eq!(ends(folder, "lost", LIMIT), Outcome::DeviceLost);
        assert_eq!(ends(folder, "refused", LIMIT), Outcome::ModelRefused);
        assert_eq!(ends(folder, "memory", LIMIT), Outcome::OutOfMemory);
        assert_eq!(ends(folder, "error", LIMIT), Outcome::Failed("bad <path>".to_owned()));
        assert_eq!(
            ends(folder, "garbage", LIMIT),
            Outcome::Failed("the worker sent data that is not a frame".to_owned())
        );
        assert_eq!(ends(folder, "hang", Duration::from_millis(500)), Outcome::TimedOut);
    }

    /// A crash is told from a hang although the output of the worker never ends.
    fn a_crash_is_seen_while_the_pipes_stay_open(folder: &Path) {
        let since = Instant::now();
        assert_eq!(ends(folder, "orphan", LIMIT), Outcome::Crashed(7));
        assert!(since.elapsed() < GONE, "waited for the end of the output");
    }

    fn a_request_that_is_not_read_times_out(folder: &Path) {
        let mut process = AiProcess::start(folder).unwrap();
        assert!(matches!(process.run(&request("deaf"), LIMIT), Outcome::Done(_)));
        // Far more than a pipe holds, so the write itself cannot finish.
        let mut large = request("echo");
        large.tensors.push(Tensor {
            shape: vec![1 << 24],
            data: TensorData::U8(vec![0; 1 << 24]),
        });
        assert_eq!(process.run(&large, Duration::from_millis(500)), Outcome::TimedOut);
        assert!(process.wait_exit(Duration::ZERO));
        // Closed: the next request is not sent anywhere.
        assert!(matches!(process.run(&request("echo"), LIMIT), Outcome::Failed(_)));
    }

    fn cancel_ends_the_request_and_the_process(folder: &Path) {
        let mut process = AiProcess::start(folder).unwrap();
        let canceller = process.canceller();
        // The worker runs in `folder`.
        let marker = folder.join("received");
        let other = std::thread::spawn(move || {
            let since = Instant::now();
            while !marker.exists() && since.elapsed() < GONE {
                std::thread::yield_now();
            }
            canceller.cancel();
        });
        let since = Instant::now();
        assert_eq!(process.run(&request("marked"), LIMIT), Outcome::Canceled);
        assert!(since.elapsed() < GONE, "cancel did not end the wait");
        assert!(process.wait_exit(GONE));
        other.join().unwrap();
    }

    fn stderr_is_bounded_and_without_paths(folder: &Path) {
        let mut process = AiProcess::start(folder).unwrap();
        assert!(matches!(process.run(&request("flood"), LIMIT), Outcome::Done(_)));
        process.close();
        let tail = process.stderr_tail();
        assert!(tail.ends_with("end of the flood\n"), "{tail}");
        // `<path>` is shorter than the path it replaces.
        assert!(tail.len() <= STDERR_KEPT, "{}", tail.len());
        assert!(tail.contains("<path>"), "{tail}");
        assert!(!tail.contains("someone"), "{tail}");
    }

    fn a_relative_or_empty_folder_starts_nothing(folder: &Path) {
        assert!(AiProcess::start(Path::new("relative")).is_err());
        assert!(AiProcess::start(&folder.join("empty")).is_err());
    }

    /// The app is gone without ending its worker: the closing of its job handle must.
    type Case = (&'static str, fn(&Path));

    fn the_worker_ends_with_the_app(folder: &Path) {
        let output = Command::new(std::env::current_exe().unwrap())
            .arg("abandon")
            .arg(folder)
            .stdin(Stdio::null())
            .output()
            .unwrap();
        assert!(output.status.success());
        let id: u32 = String::from_utf8(output.stdout).unwrap().trim().parse().unwrap();
        assert!(ends_by_id(id), "the worker outlived the app");
    }

    pub(crate) fn main() {
        let arguments: Vec<String> = std::env::args().skip(1).collect();
        match arguments.first().map(String::as_str) {
            Some("serve") => return fake_worker(),
            Some("linger") => return std::thread::sleep(HANG),
            Some("abandon") => return abandon(Path::new(&arguments[1])),
            Some("adapters") => return fake_adapters(Path::new(&arguments[2])),
            _ => {}
        }
        // What `cargo test` may pass: nothing here is ignored, and a name filters.
        if arguments.iter().any(|a| a == "--list" || a == "--ignored") {
            return;
        }
        let filter = arguments.iter().find(|a| !a.starts_with('-'));
        let root = worker_folder();
        let tests: [Case; 10] = [
            (
                "answers_several_requests_and_ends_when_dropped",
                answers_several_requests_and_ends_when_dropped,
            ),
            ("the_environment_is_minimal", the_environment_is_minimal),
            ("each_failure_has_its_outcome", each_failure_has_its_outcome),
            (
                "a_crash_is_seen_while_the_pipes_stay_open",
                a_crash_is_seen_while_the_pipes_stay_open,
            ),
            (
                "a_request_that_is_not_read_times_out",
                a_request_that_is_not_read_times_out,
            ),
            (
                "cancel_ends_the_request_and_the_process",
                cancel_ends_the_request_and_the_process,
            ),
            (
                "stderr_is_bounded_and_without_paths",
                stderr_is_bounded_and_without_paths,
            ),
            (
                "a_relative_or_empty_folder_starts_nothing",
                a_relative_or_empty_folder_starts_nothing,
            ),
            ("the_worker_ends_with_the_app", the_worker_ends_with_the_app),
            (
                "the_adapter_query_runs_and_ends_with_its_children",
                the_adapter_query_runs_and_ends_with_its_children,
            ),
        ];
        for (name, test) in tests {
            if filter.is_none_or(|f| name.contains(f.as_str())) {
                println!("test {name}");
                test(root.path());
            }
        }
    }
}

fn main() {
    #[cfg(windows)]
    windows_tests::main();
}
