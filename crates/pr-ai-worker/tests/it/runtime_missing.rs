use std::process::Command;

/// CI builds the worker without any DLL beside it.
#[test]
fn the_built_worker_answers_runtime_missing_cleanly() {
    let exe = std::path::Path::new(env!("CARGO_BIN_EXE_PhotoReviewAi"));
    // A developer may have put a runtime beside the build; then there is nothing to check here.
    if exe.parent().is_some_and(|dir| dir.join("onnxruntime.dll").is_file()) {
        return;
    }
    let output = Command::new(exe)
        .args(["measure", "--model", "m.onnx", "--out", "o.json"])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(10));
    assert!(String::from_utf8_lossy(&output.stderr).starts_with("runtime missing"));
}
