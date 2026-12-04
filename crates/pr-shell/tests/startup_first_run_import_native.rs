//! P-490 (Rust-only, R0002): the first run imports the C# `config.json`, read-only, through the PRODUCTION start-up.
//!
//! The process tests start the real exe with `LOCALAPPDATA` pointing into a `TempRoot`, so the "C#" folder and the Rust folder are
//! both temporary; they run `--smoke` (no question, no lock). The shell tests run `ShellStartup::run` with temp paths and a temp C#
//! file and answer the real consent box. Nothing reads or writes the user's profile, starts a program or touches the Recycle Bin;
//! the external editor path does not exist and the network destination is only text.
#![cfg(windows)]
#[path = "common/ui_smoke_fixture.rs"]
mod rig;
use pr_platform_win::ui_driver;
use pr_shell::startup::graph::{GraphOverrides, production_graph_builder_with};
use pr_test_support::TempRoot;
use rig::{SmokeConfig, UiSmokeRun, isolated_test};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex, mpsc};
use std::time::Duration;

/// Valid current-shape values (no repairs: a repair box would hold a smoke run), one external editor and one network folder.
const CSHARP: &str = r#"{"ConfigVersion":3,"UiLanguage":"en","ClickZoomPercent":250,
"ExternalEditors":[{"Id":"a","Name":"Tool","Path":"C:\\PhotoReviewRsTests\\missing-editor.exe","Arguments":"\"{file}\""}],
"DefaultExternalEditorId":"a","LastMoveToFolder":"\\\\server.invalid\\share"}"#;

fn write_csharp(local: &Path) -> PathBuf {
    let dir = local.join("PhotoReview");
    std::fs::create_dir_all(&dir).unwrap();
    let file = dir.join("config.json");
    std::fs::write(&file, CSHARP).unwrap();
    file
}

fn assert_csharp_folder_untouched(csharp: &Path) {
    assert_eq!(std::fs::read(csharp).unwrap(), CSHARP.as_bytes());
    let entries: Vec<_> = std::fs::read_dir(csharp.parent().unwrap())
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .collect();
    assert_eq!(entries, vec![csharp.to_path_buf()]);
}

/// Runs `PhotoReviewRs.exe --smoke` with `local` as `LOCALAPPDATA`; `isolated` = the data root of an isolated configuration.
fn smoke(local: &Path, isolated: Option<&Path>) {
    let mut command = Command::new(env!("CARGO_BIN_EXE_PhotoReviewRs"));
    command
        .arg("--smoke")
        .env("LOCALAPPDATA", local)
        .env_remove("PHOTOREVIEW_RS_DATA_ROOT")
        .env_remove("PHOTOREVIEW_RS_ISOLATE_CONFIG")
        .env(
            "PHOTOREVIEW_RS_INSTANCE_PREFIX",
            format!(
                "PhotoReviewRsTest{}",
                local.parent().unwrap().file_name().unwrap().to_string_lossy()
            ),
        )
        .env("PHOTOREVIEW_RS_WARP", "1")
        .env("PHOTOREVIEW_RS_NOWARM", "1")
        .env_remove("PHOTOREVIEW_RS_PERF_TRACE")
        .env_remove("PHOTOREVIEW_RS_FRAME_LOG")
        .env_remove("PHOTOREVIEW_RS_DIAG_FORCE_LOG")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    if let Some(root) = isolated {
        command
            .env("PHOTOREVIEW_RS_DATA_ROOT", root)
            .env("PHOTOREVIEW_RS_ISOLATE_CONFIG", "1");
    }
    let mut child = command.spawn().expect("start real PhotoReviewRs.exe");
    let pid = child.id();
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let _ = tx.send(child.wait());
    });
    match rx.recv_timeout(Duration::from_secs(60)) {
        Ok(status) => assert_eq!(status.unwrap().code(), Some(0)),
        Err(error) => {
            // Only the exact child PID started above.
            let _ = Command::new("taskkill").args(["/PID", &pid.to_string(), "/F"]).status();
            let _ = rx.recv_timeout(Duration::from_secs(10));
            panic!("smoke run did not exit: {error}");
        }
    }
}

#[test]
#[ignore = "native: real exe, needs desktop"]
fn exe_first_run_imports_the_csharp_config_read_only_without_risky_entries() {
    let root = TempRoot::new("p490-exe-import");
    let local = root.path().join("local");
    let csharp = write_csharp(&local);
    smoke(&local, None);
    let own = std::fs::read_to_string(local.join("PhotoReviewRs").join("config.json")).unwrap();
    assert!(own.contains("\"ClickZoomPercent\": 250"), "{own}");
    assert!(!own.contains("missing-editor.exe"), "an editor needs consent: {own}");
    assert!(!own.contains("server.invalid"), "a network folder needs consent: {own}");
    assert_csharp_folder_untouched(&csharp);
}

#[test]
#[ignore = "native: real exe, needs desktop"]
fn exe_with_an_isolated_config_never_imports_the_csharp_config() {
    let root = TempRoot::new("p490-exe-isolated");
    let local = root.path().join("local");
    let data = root.path().join("data");
    std::fs::create_dir_all(&data).unwrap();
    let csharp = write_csharp(&local);
    smoke(&local, Some(&data));
    let own = std::fs::read_to_string(data.join("config.json")).unwrap();
    assert!(!own.contains("\"ClickZoomPercent\": 250"), "{own}");
    assert!(!local.join("PhotoReviewRs").join("config.json").exists());
    assert_csharp_folder_untouched(&csharp);
}

/// A whole shell on temp paths with no own config yet and a temp C# file; answers the consent box with `button` (6 = Yes, 7 = No).
fn first_run_shell(button: u16, accepted: bool) {
    let files = Arc::new(Mutex::new(None::<(PathBuf, PathBuf)>));
    let seen = files.clone();
    let source = TempRoot::new("p490-shell-source");
    let csharp = write_csharp(source.path());
    let import = csharp.clone();
    let run = UiSmokeRun::start(SmokeConfig {
        task_dialogs: true,
        graph: rig::GraphChoice::Custom(Box::new(move |rig_paths| {
            let mut paths = rig_paths.paths.clone();
            // The rig writes a config file; a first run needs one that does not exist yet.
            paths.config_file = paths.config_file.with_file_name("first-run").join("config.json");
            *seen.lock().unwrap() = Some((paths.config_file.clone(), import.clone()));
            production_graph_builder_with(GraphOverrides {
                paths: Some(paths),
                recycle_bin: Some(rig_paths.bin.clone()),
                log: Some(Arc::new(pr_core::abstractions::NullLog)),
                csharp_config: Some(import),
                ..Default::default()
            })
        })),
        ..Default::default()
    })
    .unwrap();
    let question = run.wait_for_owned_window("first-run import question").unwrap();
    assert_eq!(
        pr_platform_win::win32::dialog_native::user32::get_window_text(question),
        "Confirm import"
    );
    let own_file = files.lock().unwrap().clone().unwrap().0;
    let before = std::fs::read_to_string(&own_file).unwrap();
    assert!(before.contains("\"ClickZoomPercent\": 250"), "{before}");
    assert!(
        !before.contains("missing-editor.exe"),
        "nothing is added before the answer: {before}"
    );
    assert!(ui_driver::post_task_dialog_button(question, button));
    run.wait_no_owned_window().unwrap();
    run.wait_first_image().unwrap();
    let editors = run
        .on_ui(|probe| probe.view_model.borrow().settings().external_editors.len())
        .unwrap();
    assert_eq!(editors, usize::from(accepted));
    let after = std::fs::read_to_string(&own_file).unwrap();
    assert_eq!(after.contains("missing-editor.exe"), accepted, "{after}");
    assert_eq!(after.contains("server.invalid"), accepted, "{after}");
    assert_eq!(run.close_and_wait(), Ok(0));
    assert_csharp_folder_untouched(&csharp);
}

#[test]
#[ignore = "native: needs desktop and the first-run consent box"]
fn shell_first_run_adds_the_held_back_entries_after_yes() {
    isolated_test("shell_first_run_adds_the_held_back_entries_after_yes", || {
        first_run_shell(6, true);
    });
}

#[test]
#[ignore = "native: needs desktop and the first-run consent box"]
fn shell_first_run_leaves_the_held_back_entries_out_after_no() {
    isolated_test("shell_first_run_leaves_the_held_back_entries_out_after_no", || {
        first_run_shell(7, false);
    });
}
