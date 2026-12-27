//! The built `PhotoReviewMcp.exe` over its pipes, with its data root under a `TempRoot`. Every started program is
//! killed by a watcher after a deadline and by its guard.
#![cfg(windows)]

use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStderr, ChildStdin, ChildStdout, Command, ExitStatus, Stdio};
use std::sync::mpsc::{self, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread::JoinHandle;
use std::time::Duration;

use pr_app::coordinators::reduced_picture::is_plain_jpeg;
use pr_imaging::pixels::{PixelBuffer, PixelLayout};
use pr_platform_win::wic::cache_image::encode_jpeg;
use pr_test_support::TempRoot;
use serde_json::{Value, json};

const DEADLINE: Duration = Duration::from_secs(60);

struct Home {
    root: TempRoot,
}

impl Home {
    fn new(label: &str) -> Self {
        let home = Self {
            root: TempRoot::new(label),
        };
        std::fs::create_dir_all(home.data()).expect("data root");
        home
    }

    fn data(&self) -> PathBuf {
        self.root.join("data")
    }

    fn photos(&self) -> PathBuf {
        self.root.join("Photos")
    }

    /// A 400 x 200 grey JPEG `Photos\a.jpg`, visible to the assistant with pictures on.
    fn share_a_photo(&self) {
        let mut pixels = PixelBuffer::allocate(400, 200, PixelLayout::Bgr32).expect("allocate");
        pixels.bytes_mut().expect("bytes").fill(100);
        let mut jpeg = Vec::new();
        encode_jpeg(&pixels, &mut jpeg, 90).expect("encode");
        std::fs::create_dir_all(self.photos()).expect("folder");
        std::fs::write(self.photos().join("a.jpg"), jpeg).expect("photo");
        let settings = json!({"version": 1, "enabled": true, "allowPictures": true, "allowWrites": false,
            "folders": [self.photos().to_string_lossy()]});
        std::fs::write(self.data().join("mcp-settings.json"), settings.to_string()).expect("settings");
    }

    /// Neither the settings of the app nor its log were made.
    fn assert_left_alone(&self) {
        assert!(!self.data().join("config.json").exists());
        assert!(!self.data().join("logs").join("app.log").exists());
        assert!(!self.root.join("local").join("PhotoReviewRs").exists());
    }

    fn start(&self, arguments: &[&str]) -> Program {
        let mut command = Command::new(env!("CARGO_BIN_EXE_PhotoReviewMcp"));
        for (name, _) in std::env::vars_os() {
            if name.to_string_lossy().to_ascii_uppercase().starts_with("PHOTOREVIEW") {
                command.env_remove(&name);
            }
        }
        let mut child = command
            .args(arguments)
            .current_dir(self.root.path())
            .env("PHOTOREVIEW_RS_DATA_ROOT", self.data())
            .env("PHOTOREVIEW_RS_ISOLATE_CONFIG", "1")
            .env("LOCALAPPDATA", self.root.join("local"))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("start PhotoReviewMcp.exe");
        let stdin = child.stdin.take();
        let stdout = Some(BufReader::new(child.stdout.take().expect("stdout")));
        let stderr = child.stderr.take().expect("stderr");
        let child = Arc::new(Mutex::new(child));
        let watched = Arc::clone(&child);
        let (finished, wait) = mpsc::channel::<()>();
        let watcher = std::thread::spawn(move || {
            if wait.recv_timeout(DEADLINE) == Err(RecvTimeoutError::Timeout) {
                let _ = lock(&watched).kill();
            }
        });
        Program {
            child,
            stdin,
            stdout,
            stderr,
            finished: Some(finished),
            watcher: Some(watcher),
        }
    }
}

fn lock(child: &Mutex<Child>) -> MutexGuard<'_, Child> {
    child.lock().unwrap_or_else(PoisonError::into_inner)
}

struct Program {
    child: Arc<Mutex<Child>>,
    stdin: Option<ChildStdin>,
    /// `None` once the test stopped reading.
    stdout: Option<BufReader<ChildStdout>>,
    stderr: ChildStderr,
    finished: Option<Sender<()>>,
    watcher: Option<JoinHandle<()>>,
}

impl Program {
    fn send(&mut self, messages: &[Value]) {
        let stdin = self.stdin.as_mut().expect("stdin open");
        for message in messages {
            writeln!(stdin, "{message}").expect("write");
        }
        stdin.flush().expect("flush");
    }

    fn close_stdin(&mut self) {
        self.stdin = None;
    }

    /// Reads both outputs to their ends, then waits for the exit. Does not close stdin.
    fn finish(&mut self) -> (ExitStatus, Vec<Value>, String) {
        let mut output = String::new();
        let stdout = self.stdout.as_mut().expect("stdout open");
        stdout.read_to_string(&mut output).expect("stdout");
        let (status, errors) = self.wait();
        let answers = output
            .lines()
            .map(|line| serde_json::from_str(line).expect("one JSON value per line"))
            .collect();
        (status, answers, errors)
    }

    /// Reads stderr to its end, then waits for the exit.
    fn wait(&mut self) -> (ExitStatus, String) {
        let mut errors = String::new();
        self.stderr.read_to_string(&mut errors).expect("stderr");
        let mut child = lock(&self.child);
        let status = child.wait().expect("wait");
        assert!(child.try_wait().expect("state").is_some(), "the program is still there");
        (status, errors)
    }
}

impl Drop for Program {
    fn drop(&mut self) {
        {
            let mut child = lock(&self.child);
            let _ = child.kill();
            let _ = child.wait();
        }
        drop(self.finished.take());
        if let Some(watcher) = self.watcher.take() {
            let _ = watcher.join();
        }
    }
}

fn initialize() -> Value {
    json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {"protocolVersion": "2025-11-25"}})
}

fn initialized() -> Value {
    json!({"jsonrpc": "2.0", "method": "notifications/initialized"})
}

fn call(id: u32, name: &str, arguments: Value) -> Value {
    json!({"jsonrpc": "2.0", "id": id, "method": "tools/call",
        "params": {"name": name, "arguments": arguments}})
}

fn decoded(text: &str) -> Vec<u8> {
    let (mut bits, mut held, mut bytes) = (0_u32, 0_u32, Vec::new());
    for character in text.bytes().filter(|&character| character != b'=') {
        let value = match character {
            b'A'..=b'Z' => character - b'A',
            b'a'..=b'z' => character - b'a' + 26,
            b'0'..=b'9' => character - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            other => panic!("not base64: {other}"),
        };
        bits = (bits << 6) | u32::from(value);
        held += 6;
        if held >= 8 {
            held -= 8;
            bytes.push(u8::try_from(bits >> held).expect("one byte"));
            bits &= (1 << held) - 1;
        }
    }
    bytes
}

fn files(folder: &Path, root: &Path, into: &mut Vec<String>) {
    for entry in std::fs::read_dir(folder).expect("folder") {
        let path = entry.expect("entry").path();
        if path.is_dir() {
            files(&path, root, into);
        } else {
            let relative = path.strip_prefix(root).expect("below the root");
            into.push(relative.to_string_lossy().replace('\\', "/"));
        }
    }
}

#[test]
fn a_closed_input_ends_the_server_with_nothing_said() {
    let home = Home::new("mcp-exe-eof");
    let mut program = home.start(&[]);
    program.close_stdin();
    let (status, answers, _) = program.finish();
    assert_eq!(status.code(), Some(0));
    assert!(answers.is_empty(), "{answers:?}");
}

#[test]
fn a_client_that_stops_reading_ends_the_server_with_success() {
    let home = Home::new("mcp-exe-gone");
    let mut program = home.start(&[]);
    program.stdout = None;
    // The input stays open: only the failed answer can end the program.
    program.send(&[initialize()]);
    let (status, errors) = program.wait();
    assert_eq!(status.code(), Some(0), "{errors}");
    assert!(errors.is_empty(), "{errors}");
}

#[test]
fn a_session_with_access_off_answers_each_request_and_logs_no_path() {
    let home = Home::new("mcp-exe-off");
    let mut program = home.start(&[]);
    program.send(&[
        initialize(),
        initialized(),
        json!({"jsonrpc": "2.0", "id": 2, "method": "tools/list"}),
        call(3, "photoreview_status", json!({})),
    ]);
    program.close_stdin();
    let (status, answers, errors) = program.finish();

    assert_eq!(status.code(), Some(0), "{errors}");
    assert_eq!(answers.len(), 3, "{answers:?}");
    assert_eq!(answers[2]["result"]["structuredContent"]["enabled"], false);
    // A test run has no package, so the real program may change things.
    assert_eq!(
        answers[2]["result"]["structuredContent"].get("changes_blocked"),
        None,
        "{answers:?}"
    );
    assert_eq!(errors.lines().count(), 1, "{errors}");
    assert!(errors.starts_with("photoreview_status ok "), "{errors}");
    let folder = home.root.path().file_name().expect("name").to_string_lossy();
    assert!(!errors.contains(folder.as_ref()), "{errors}");
    home.assert_left_alone();
}

#[test]
fn a_shared_photo_is_listed_and_previewed_as_a_plain_jpeg() {
    let home = Home::new("mcp-exe-photo");
    home.share_a_photo();
    let photos = home.photos();
    let mut program = home.start(&[]);
    program.send(&[
        initialize(),
        initialized(),
        call(2, "list_photos", json!({"folder": photos.to_string_lossy()})),
        call(
            3,
            "get_photo_preview",
            json!({"path": photos.join("a.jpg").to_string_lossy()}),
        ),
    ]);
    program.close_stdin();
    let (status, answers, errors) = program.finish();

    assert_eq!(status.code(), Some(0), "{errors}");
    assert_eq!(answers.len(), 3, "{answers:?}");
    assert_eq!(answers[1]["result"]["structuredContent"]["photos"][0]["name"], "a.jpg");
    let preview = &answers[2]["result"];
    assert_eq!(
        preview["structuredContent"],
        json!({"width": 400, "height": 200, "edited": false}),
        "{preview}"
    );
    let jpeg = decoded(preview["content"][0]["data"].as_str().expect("picture"));
    assert!(is_plain_jpeg(&jpeg));
    assert_eq!(errors.lines().count(), 2, "{errors}");
    assert!(!errors.contains("a.jpg"), "{errors}");
    home.assert_left_alone();
}

#[test]
fn check_ends_without_reading_its_input() {
    let home = Home::new("mcp-exe-check");
    // The input stays open: a program that read it would be killed by the watcher.
    let mut program = home.start(&["check"]);
    let (status, answers, errors) = program.finish();
    assert_eq!(status.code(), Some(0), "{errors}");
    assert!(answers.is_empty(), "{answers:?}");
    assert_eq!(errors, format!("PhotoReviewMcp {}: ok\n", env!("CARGO_PKG_VERSION")));
    home.assert_left_alone();
}

#[test]
fn an_unknown_argument_is_refused_with_the_usage_line() {
    let home = Home::new("mcp-exe-usage");
    let mut program = home.start(&["--help"]);
    let (status, answers, errors) = program.finish();
    assert_eq!(status.code(), Some(2), "{errors}");
    assert!(answers.is_empty(), "{answers:?}");
    assert_eq!(errors, "usage: PhotoReviewMcp [check]\n");
}

#[test]
fn a_killed_server_leaves_no_file_of_its_own() {
    let home = Home::new("mcp-exe-kill");
    home.share_a_photo();
    let mut program = home.start(&[]);
    program.send(&[initialize()]);
    let mut answer = String::new();
    let stdout = program.stdout.as_mut().expect("stdout open");
    stdout.read_line(&mut answer).expect("answer");
    assert!(answer.contains("protocolVersion"), "{answer}");
    drop(program);

    let mut left = Vec::new();
    files(home.root.path(), home.root.path(), &mut left);
    left.sort();
    assert_eq!(left, ["Photos/a.jpg", "data/mcp-settings.json"]);
}
