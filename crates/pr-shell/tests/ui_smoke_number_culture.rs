//! P-489: the production start publishes the ambient number culture (C# `CultureInfo.CurrentCulture`) before anything formats a number. NEW tests (C# has no twin: the CLR
//! sets the culture itself). Whole shell through `ui_smoke_fixture::UiSmokeRun`; each test runs in its own child process, because the culture is process-global.
//!
//! Native: every test is `#[ignore = "native: needs desktop"]` (a window, WARP, a message loop).
#![cfg(windows)]
use std::sync::Mutex;
static SERIAL: Mutex<()> = Mutex::new(());

#[path = "common/ui_smoke_fixture.rs"]
mod ui_smoke_fixture;

use pr_l10n::localizer::number_culture;
use pr_l10n::template::NumberCulture;
use pr_platform_win::shell_startup::locale::user_number_culture;
use ui_smoke_fixture::{SmokeConfig, UiSmokeRun, isolated_test};

/// With the seam empty (the real run) the shell publishes the number format of the Windows user locale. On an en-US machine this differs from the invariant default only in the
/// infinity symbols; the seam test below is the one that does not depend on the locale.
#[test]
#[ignore = "native: needs desktop"]
fn startup_publishes_the_windows_user_number_culture() {
    // new: no C# twin (P-489)
    let _serial = SERIAL.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    isolated_test("startup_publishes_the_windows_user_number_culture", || {
        let run = UiSmokeRun::start(SmokeConfig {
            configure: Some(Box::new(|options| options.number_culture = None)),
            ..Default::default()
        })
        .unwrap();
        run.wait_first_image().unwrap();
        assert_eq!(*number_culture(), user_number_culture(), "{}", run.diagnostics());
        assert_eq!(run.close_and_wait(), Ok(0));
    });
}

/// A comma-decimal culture given to the start reaches the text on screen: the status line shows the size of the 19257-byte fixture as `18,81`.
#[test]
#[ignore = "native: needs desktop"]
fn startup_number_culture_reaches_the_displayed_text() {
    // new: no C# twin (P-489)
    let _serial = SERIAL.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    isolated_test("startup_number_culture_reaches_the_displayed_text", || {
        let run = UiSmokeRun::start(SmokeConfig {
            configure: Some(Box::new(|options| {
                options.number_culture = Some(NumberCulture {
                    decimal_separator: ",".to_owned(),
                    ..NumberCulture::invariant()
                });
            })),
            ..Default::default()
        })
        .unwrap();
        // `status.ready` / `status.withDimensions` are the status lines that carry both the file name and the size.
        let snapshot = run
            .wait_until("status of the first photo", |s| {
                s.first_image_presented && s.status_text.contains("s00.jpg") && s.status_text.contains(" KB")
            })
            .unwrap();
        assert!(snapshot.status_text.contains(" 18,81 KB"), "{}", run.diagnostics());
        assert_eq!(run.close_and_wait(), Ok(0));
    });
}
