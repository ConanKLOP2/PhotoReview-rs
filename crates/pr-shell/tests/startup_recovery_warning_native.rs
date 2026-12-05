//! P-492 (RV-A14): when the operation journal cannot be read, Recovery TELLS the user, through the PRODUCTION start-up (no warning sink is injected).
//! C# source: `Win32SecondaryWindowPort.ShowRecovery` (baseline `506dbeb0`): `_warnings ?? TaskDialogWarningSink.Instance`.
//!
//! The whole shell on a temp data root. The journal is made unreadable by a handle of this test that shares nothing. The real task dialog is found by its
//! owner and closed with OK; every wait of the rig is bounded, and the isolated child process is the last guard against a box that stays open.
#![cfg(windows)]
#[path = "common/ui_smoke_fixture.rs"]
mod rig;
use pr_l10n::localizer::built_in_english_localizer;
use pr_platform_win::{ui_driver, win32::dialog_native::user32::get_window_text};
use rig::{BOUND, SmokeConfig, UiSmokeRun, isolated_test};
use std::os::windows::fs::OpenOptionsExt;

// C#: RecoveryDialogDataSafetyTests.Port_ShowRecovery_WithAnUnreadableJournal_TellsTheUser_AndOpensNothing (that test injects a fake sink and also
// checks the message; this one runs the production sink and checks the task dialog title only).
#[test]
#[ignore = "native: needs desktop and the journal warning task dialog"]
fn shell_recovery_over_an_unreadable_journal_shows_the_warning_box_and_no_recovery_window() {
    isolated_test(
        "shell_recovery_over_an_unreadable_journal_shows_the_warning_box_and_no_recovery_window",
        || {
            let run = UiSmokeRun::start(SmokeConfig {
                config_json: Some(r#"{"UiLanguage":"en"}"#.into()),
                task_dialogs: true,
                ..Default::default()
            })
            .unwrap();
            run.wait_first_image().unwrap();
            let journal = run.root().join("data").join("operations.jsonl");
            std::fs::write(&journal, b"").unwrap();
            let lock = std::fs::OpenOptions::new()
                .read(true)
                .share_mode(0)
                .open(&journal)
                .unwrap();

            let done = run.post_on_ui(|p| p.view_model.borrow().show_recovery()).unwrap();

            let warning = run.wait_for_owned_window("journal read warning").unwrap();
            assert_eq!(
                get_window_text(warning),
                built_in_english_localizer().get("recovery.title")
            );
            let owner = run.on_ui(|p| p.hwnd).unwrap();
            assert!(!ui_driver::is_window_enabled(owner), "the warning is modal");
            assert!(ui_driver::post_task_dialog_button(warning, 1), "IDOK");
            done.recv_timeout(BOUND).unwrap().unwrap();
            // Only the warning: the Recovery window does not open behind it.
            run.wait_no_owned_window().unwrap();
            drop(lock);
            assert_eq!(run.close_and_wait(), Ok(0));
        },
    );
}
