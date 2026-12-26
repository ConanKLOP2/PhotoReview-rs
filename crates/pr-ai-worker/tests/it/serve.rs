use std::io::Write;
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::time::Duration;

use pr_ai::protocol::{self, FailureKind, Frame, Kind, RunRequest};

const LIMIT: Duration = Duration::from_secs(60);

fn frame(kind: Kind, text: String) -> Vec<u8> {
    protocol::encode(&Frame {
        kind,
        text,
        tensors: Vec::new(),
    })
    .unwrap()
}

/// No runtime is needed: the model is refused before anything is loaded.
#[test]
fn serve_greets_refuses_another_file_and_ends_with_its_pipe() {
    let exe = env!("CARGO_BIN_EXE_PhotoReviewAi");
    let mut child = Command::new(exe)
        .arg("serve")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    let mut stdout = child.stdout.take().unwrap();
    let (send, receive) = mpsc::channel();
    std::thread::spawn(move || {
        loop {
            let read = protocol::read_frame(&mut stdout);
            let ended = read.is_err();
            if send.send(read.ok()).is_err() || ended {
                break;
            }
        }
    });

    stdin.write_all(&frame(Kind::Hello, String::new())).unwrap();
    assert_eq!(receive.recv_timeout(LIMIT).unwrap().map(|f| f.kind), Some(Kind::Hello));

    // The worker's own executable stands for a model with the wrong SHA-256.
    let request = RunRequest {
        model: exe.to_owned(),
        sha256: "0".repeat(64),
        cpu: true,
        adapter: None,
        threads: None,
        inputs: Vec::new(),
        ones: Vec::new(),
        optimized: false,
        lean: false,
    };
    stdin
        .write_all(&frame(Kind::Run, serde_json::to_string(&request).unwrap()))
        .unwrap();
    let reply = receive.recv_timeout(LIMIT).unwrap().unwrap();
    assert_eq!(reply.kind, Kind::Failed);
    assert_eq!(protocol::failure(&reply.text).0, FailureKind::ModelRefused);

    // A file that cannot be read has not been compared: the app must not delete it as damaged.
    let unread = RunRequest {
        model: format!("{exe}.absent"),
        ..request
    };
    stdin
        .write_all(&frame(Kind::Run, serde_json::to_string(&unread).unwrap()))
        .unwrap();
    let reply = receive.recv_timeout(LIMIT).unwrap().unwrap();
    assert_eq!(reply.kind, Kind::Failed);
    assert_eq!(protocol::failure(&reply.text).0, FailureKind::Other);

    drop(stdin);
    // The end of stdout means the process is gone.
    assert_eq!(receive.recv_timeout(LIMIT).unwrap(), None);
    assert_eq!(child.wait().unwrap().code(), Some(0));
}
