//! UI review capture of the MAIN WINDOW of the whole shell (AGENTS.md "UI changes and UI review"): screenshots plus a geometry audit.
//!
//! The `ui_review_main_*` tests are `#[ignore = "native: needs desktop"]` and return at once unless `UI_REVIEW_OUT` names a folder. They never fail on a visual defect: a defect is written to
//! `<out>/main/violations.json` as `[{shot, rule, detail}]` and what could not be done to `<out>/main/manifest.json` (`notPossible`). Pictures go to `<out>/main/<surface>__<theme>__<lang>__<scale>__<size>.png`.
//!
//! How: the real shell on the rig of `ui_smoke_fixture` (temp data root, isolated config, WARP, no activation). The window is shown without activation by the shell, parked far outside
//! every monitor, resized to a client size in DIP with `ui_driver::set_window_client_size_for_dpi`, and photographed by reading back the frame the window's own render surface drew
//! (`D2dRenderSurface::arm_frame_capture`, test support). The picture is the client area only (no title bar or frame). Themes go through
//! `pr_platform_win::appearance::apply_and_save` (the Settings combo path), languages through `Localizer::set_current`, scales 150 / 200 % through a synthetic `WM_DPICHANGED`
//! (`ui_driver::send_dpi_changed`: the shell lays out and renders at the new scale while the OS keeps 96 dpi). Geometry is read from the overlay (`MainWindowOverlay`): every visible element must
//! lie inside the client area.
//! Why not `PrintWindow`: DWM does not compose a parked window, so it answered an OLDER frame (or a blank one) and a picture lagged behind its file name. `capture_shows_the_current_scene`
//! (runs without `UI_REVIEW_OUT`, in `native-nightly.yml`) checks the pixels of alternating themes and sizes.
//! Run: `UI_REVIEW_OUT=<dir> cargo test -p pr-shell --locked --test ui_review_main_shots -- --include-ignored --test-threads=1`.
#![cfg(windows)]
#![allow(clippy::too_many_lines, clippy::type_complexity)]

use pr_app::overlay::center_message::CenterMessagePanel;
use pr_app::overlay::element::{ElementBase, ElementNode};
use pr_app::theme::{Theme, ThemeChoice};
use pr_l10n::catalog::LanguageCatalog;
use pr_l10n::localizer::Localizer;
use pr_platform_win::host::contracts::ShellWindowApi;
use pr_platform_win::shell_overlay::main_window::MainWindowOverlay;
use pr_platform_win::shell_overlay::overlay::state::OverlayButton;
use pr_platform_win::ui_driver;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::{Arc, Mutex};

#[path = "../../pr-platform-win/tests/common/mut3_png.rs"]
mod png;
#[path = "common/ui_smoke_fixture.rs"]
mod ui_smoke_fixture;

use ui_smoke_fixture::{OpenTarget, SmokeConfig, UiProbe, UiSmokeRun, isolated_test, vk};

static SERIAL: Mutex<()> = Mutex::new(());

/// A file-name prefix of more than 90 characters (hostile data): the photos are `<prefix>00.jpg`, `<prefix>01.jpg`, ...
const LONG_PREFIX: &str =
    "a-very-long-photo-file-name-prefix-that-keeps-going-and-going-to-stress-the-status-line-and-the-title-bar-";
/// A long status message that needs attention (hostile data).
const LONG_STATUS: &str = "Could not decode IMG_20261207_0042_with_a_really_long_name_that_does_not_fit_in_the_status_line_of_a_small_window.CR3: the file is damaged or truncated";
/// Where the window is parked: far outside every monitor, so nothing flashes on the user's desktop and nothing takes the focus.
const PARK: (i32, i32) = (-20000, -20000);

/// One part of the review. `isolated_test` kills a child that runs longer than 300 s, so the matrix is split into parts that each stay far below it; every part appends its
/// pictures, violations and gaps to `<out>/main/_parts/*.ndjson` and rebuilds `manifest.json` and `violations.json` from all parts written so far. The first part (alphabetically)
/// clears `_parts`, so run the whole binary (`--include-ignored`), not a single part, to get a consistent manifest.
fn part(name: &'static str, run_part: fn(&mut Rec)) {
    let Some(out) = std::env::var_os("UI_REVIEW_OUT")
        .filter(|v| !v.is_empty())
        .map(|v| PathBuf::from(v).join("main"))
    else {
        return;
    };
    let _serial = SERIAL.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    isolated_test(name, move || body(&out, name, run_part));
}

#[test]
#[ignore = "native: needs desktop"]
fn ui_review_main_a_single_view() {
    part("ui_review_main_a_single_view", part_single_view);
}

#[test]
#[ignore = "native: needs desktop"]
fn ui_review_main_b_toolbar_and_scales() {
    part("ui_review_main_b_toolbar_and_scales", part_toolbar_and_scales);
}

#[test]
#[ignore = "native: needs desktop"]
fn ui_review_main_c_compare_and_fullscreen() {
    part("ui_review_main_c_compare_and_fullscreen", part_compare_and_fullscreen);
}

#[test]
#[ignore = "native: needs desktop"]
fn ui_review_main_d_empty_and_failed() {
    part("ui_review_main_d_empty_and_failed", empty_runs);
}

#[test]
#[ignore = "native: needs desktop"]
fn ui_review_main_e_warning_and_disabled() {
    part("ui_review_main_e_warning_and_disabled", part_warning_and_disabled);
}

#[test]
#[ignore = "native: needs desktop"]
fn ui_review_main_f_errors() {
    part("ui_review_main_f_errors", part_errors);
}

#[test]
#[ignore = "native: needs desktop"]
fn ui_review_main_g_compare_skipped() {
    part("ui_review_main_g_compare_skipped", part_compare_skipped);
}

#[test]
#[ignore = "native: needs desktop"]
fn ui_review_main_h_journal_warning() {
    part("ui_review_main_h_journal_warning", part_journal_warning);
}

/// The capture shows the scene that was just set up: alternating themes and sizes, the canvas corner and the toolbar pill have exactly the colours of the current theme and the picture
/// exactly the current client size. A capture that lags one scene behind (the `PrintWindow` defect) fails on the first switch.
#[test]
#[ignore = "native: needs desktop"]
fn capture_shows_the_current_scene() {
    let _serial = SERIAL.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    isolated_test("capture_shows_the_current_scene", || {
        let run = UiSmokeRun::start(SmokeConfig {
            photo_count: 0,
            open: OpenTarget::Nothing,
            ..Default::default()
        })
        .expect("start the shell");
        run.wait_until("window drawn", |s| s.frames >= 1).expect("first frame");
        let hwnd = run.on_ui(|p| p.hwnd).expect("hwnd");
        ui_driver::move_window_to(hwnd, PARK.0, PARK.1);
        let previous_language = Localizer::current();
        let scenes = [
            (ThemeChoice::ClassicDark, Theme::ClassicDark, (800, 600)),
            (ThemeChoice::IosLight, Theme::IosLight, (640, 480)),
            (ThemeChoice::ClassicDark, Theme::ClassicDark, (640, 480)),
            (ThemeChoice::IosLight, Theme::IosLight, (800, 600)),
        ];
        for (choice, theme, size) in scenes {
            let combo = Combo {
                choice,
                theme: "check",
                lang: "en",
            };
            look(&run, combo);
            place(&run, size, 100);
            let (width, height, bgra) = capture_frame(&run).expect("a captured frame");
            let (client, toolbar, scale) = run
                .on_ui(|p| {
                    let overlay = overlay(p);
                    let toolbar = overlay.with_toolbar(|t| t.base().bounds());
                    (p.main_window.window().client_size_pixels(), toolbar, overlay.last_dpi())
                })
                .expect("geometry");
            assert_eq!(
                (width as i32, height as i32),
                client,
                "{theme:?} {size:?}: picture size"
            );
            let pixel = |x: u32, y: u32| {
                let i = (y as usize * width as usize + x as usize) * 4;
                [bgra[i + 2], bgra[i + 1], bgra[i]]
            };
            let argb = |key: &str| pr_app::theme::tables::argb(theme, key).expect(key);
            let channels = |v: u32| [(v >> 16) as u8, (v >> 8) as u8, v as u8];
            assert_eq!(pixel(2, 2), channels(argb("Dark.Canvas")), "{theme:?} {size:?}: canvas");
            // A point of the toolbar pill left of its first button: the translucent panel colour over the canvas.
            let probe = pixel(
                ((toolbar.x + 3.0) * scale).round() as u32,
                ((toolbar.y + toolbar.height / 2.0) * scale).round() as u32,
            );
            let panel = argb("Dark.Overlay");
            let alpha = f64::from(panel >> 24) / 255.0;
            let (top, bottom) = (channels(panel), channels(argb("Dark.Canvas")));
            for c in 0..3 {
                let want = f64::from(top[c]) * alpha + f64::from(bottom[c]) * (1.0 - alpha);
                assert!(
                    (f64::from(probe[c]) - want).abs() <= 3.0,
                    "{theme:?} {size:?}: toolbar pixel {probe:?}, channel {c} wants {want:.0}"
                );
            }
        }
        Localizer::set_current(previous_language);
        let _ = run.close_and_wait();
    });
}

// ---- the matrix -----------------------------------------------------------------------------------------------------------------------------------------

#[derive(Clone, Copy)]
struct Combo {
    choice: ThemeChoice,
    theme: &'static str,
    lang: &'static str,
}

const THEMES: [(ThemeChoice, &str); 4] = [
    (ThemeChoice::IosAuto, "iosAuto"),
    (ThemeChoice::IosLight, "iosLight"),
    (ThemeChoice::IosDark, "iosDark"),
    (ThemeChoice::ClassicDark, "classicDark"),
];
const LANGS: [&str; 2] = ["en", "vi"];
/// The two themes of the size / mode sweeps: the light iOS look and the original dark palette.
const TWO_THEMES: [(ThemeChoice, &str); 2] = [
    (ThemeChoice::IosLight, "iosLight"),
    (ThemeChoice::ClassicDark, "classicDark"),
];
const MIN: (i32, i32) = (320, 240);
const MIDDLE: (i32, i32) = (800, 600);
const LARGE: (i32, i32) = (1400, 740);
const SCALED: (i32, i32) = (640, 480);
const SIZES: [(i32, i32); 3] = [MIN, MIDDLE, LARGE];

/// The three palettes of the error states, both languages.
fn error_combos() -> Vec<Combo> {
    all_combos().into_iter().filter(|c| c.theme != "iosAuto").collect()
}
fn all_combos() -> Vec<Combo> {
    THEMES
        .iter()
        .flat_map(|&(choice, theme)| LANGS.iter().map(move |&lang| Combo { choice, theme, lang }))
        .collect()
}
fn two_theme_combos() -> Vec<Combo> {
    TWO_THEMES
        .iter()
        .flat_map(|&(choice, theme)| LANGS.iter().map(move |&lang| Combo { choice, theme, lang }))
        .collect()
}

fn body(out: &Path, name: &str, run_part: fn(&mut Rec)) {
    std::fs::create_dir_all(out.join("_parts")).expect("create the output folder");
    if name.starts_with("ui_review_main_a_") {
        let _ = std::fs::remove_dir_all(out.join("_parts"));
        let _ = std::fs::create_dir_all(out.join("_parts"));
        for entry in std::fs::read_dir(out).into_iter().flatten().flatten() {
            if entry.path().extension().is_some_and(|e| e == "png") {
                let _ = std::fs::remove_file(entry.path());
            }
        }
    }
    let mut rec = Rec::new(out);
    let previous_language = Localizer::current();
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| run_part(&mut rec)));
    Localizer::set_current(previous_language);
    if let Err(payload) = &result {
        rec.not_possible(&format!(
            "{name} stopped early: {}",
            pr_core::abstractions::panic_message(&**payload)
        ));
    }
    rec.flush(name);
    println!(
        "ui review main {name}: {} pictures, {} violations",
        rec.shots.len(),
        rec.violations.len()
    );
}

/// Starts the shell on three photos of 100+ character names and parks its window.
fn start_photos() -> (UiSmokeRun, isize) {
    let run = UiSmokeRun::start(SmokeConfig {
        photo_count: 3,
        name_prefix: LONG_PREFIX,
        fixture: "parity-640x480.jpg",
        ..Default::default()
    })
    .expect("start the shell");
    run.wait_first_image().expect("first image");
    let hwnd = run.on_ui(|p| p.hwnd).expect("hwnd");
    ui_driver::move_window_to(hwnd, PARK.0, PARK.1);
    (run, hwnd)
}

/// Single view, Fit and 100 %, and the status message.
fn part_single_view(rec: &mut Rec) {
    let (run, _) = start_photos();
    // 1. Single view, Fit: every theme x both languages at the middle size.
    for combo in all_combos() {
        look(&run, combo);
        place(&run, MIDDLE, 100);
        shoot(
            rec,
            &run,
            "single-fit",
            combo,
            100,
            MIDDLE,
            "Fit, file names of 100+ characters",
        );
    }
    // 2. Single view, Fit, minimum and large size with two themes.
    for combo in two_theme_combos() {
        look(&run, combo);
        for size in [MIN, LARGE] {
            place(&run, size, 100);
            shoot(
                rec,
                &run,
                "single-fit",
                combo,
                100,
                size,
                "Fit, file names of 100+ characters",
            );
        }
    }
    // 3. Single view at 100 % zoom.
    run.key(vk::D1).expect("zoom 100 %");
    run.wait_until("zoom 100 %", |s| !s.is_fit).expect("100 % zoom reached");
    for combo in two_theme_combos() {
        look(&run, combo);
        for size in SIZES {
            place(&run, size, 100);
            shoot(rec, &run, "single-zoom100", combo, 100, size, "100 % zoom (key 1)");
        }
    }
    run.key(vk::F).expect("fit");
    run.wait_until("fit", |s| s.is_fit).expect("fit reached");

    // 4. Status message that needs attention (long text).
    run.on_ui(|p| {
        p.main_window.update_view_model(|vm| vm.set_status_text(LONG_STATUS));
    })
    .expect("status text");
    for combo in two_theme_combos() {
        look(&run, combo);
        for size in SIZES {
            place(&run, size, 100);
            shoot(
                rec,
                &run,
                "status-attention",
                combo,
                100,
                size,
                "event status text of 150 characters",
            );
        }
    }

    let _ = run.close_and_wait();
}

/// A success whose journal line could not be saved: the warning follows the success sentence and stays (only navigation clears it), so
/// one latch covers every scene of its layout: single view, Compare, full screen and the centred message of a folder without photos.
fn part_journal_warning(rec: &mut Rec) {
    let (run, _) = start_photos();
    place(&run, MIDDLE, 100);
    latch_journal_warning(rec, &run, "journal-warning");
    journal_shots(rec, &run, "journal-warning", "single view", &|_| true);

    for combo in error_combos() {
        look(&run, combo);
        place(&run, MIDDLE, 100);
        run.key(0x7A).expect("F11");
        if wait_for(&run, 10, |p| {
            p.view_model.borrow().viewer().borrow().is_fullscreen()
                && p.main_window.fullscreen().is_some_and(|f| f.is_active())
        }) {
            shoot(
                rec,
                &run,
                "journal-warning-fullscreen",
                combo,
                100,
                (0, 0),
                "the journal-not-saved warning in full screen",
            );
        } else {
            rec.not_possible("journal-warning-fullscreen: full screen could not be entered with F11");
        }
        run.key(0x7A).expect("F11 off");
        wait_for(&run, 10, |p| !p.view_model.borrow().viewer().borrow().is_fullscreen());
        settle(&run);
    }

    let first = run.photos()[0].clone();
    let second = first.with_file_name(format!(
        "{} (1).jpg",
        first.file_stem().expect("stem").to_string_lossy()
    ));
    std::fs::copy(&first, &second).expect("copy the pair member");
    open_at(&run, &first);
    let _ = run.wait_until("the folder with the pair", |s| s.total_files == 4);
    if !run
        .on_ui(|p| p.view_model.borrow().compare().is_visible())
        .unwrap_or(false)
    {
        let _ = run.on_ui(|p| p.main_window.update_view_model(|vm| vm.toggle_compare()));
    }
    if wait_for(&run, 20, |p| {
        let vm = p.view_model.borrow();
        vm.compare().is_visible() && vm.compare().left_image().is_some() && vm.compare().right_image().is_some()
    }) {
        latch_journal_warning(rec, &run, "journal-warning-compare");
        journal_shots(rec, &run, "journal-warning-compare", "Compare", &|_| true);
        let _ = run.on_ui(|p| p.main_window.update_view_model(|vm| vm.toggle_compare()));
        wait_for(&run, 10, |p| !p.view_model.borrow().compare().is_visible());
    } else {
        rec.not_possible("journal-warning-compare: Compare never showed two images within the bound");
    }

    let empty = run.root().join("a-folder-without-photos");
    std::fs::create_dir_all(&empty).expect("create the empty folder");
    latch_journal_warning(rec, &run, "journal-warning-empty-folder");
    // The "no photos" sentence is built when the folder opens, so every theme and language reopens it AFTER `look` (through the photo
    // folder, so that the wait cannot be satisfied by the previous message). The latched warning survives both opens.
    journal_shots(
        rec,
        &run,
        "journal-warning-empty-folder",
        "the centred message of a folder without photos",
        &|run| {
            // Only from the empty folder, and wait for it: a second open issued while the first one is still pending is dropped.
            if run.on_ui(|p| p.view_model.borrow().total_files() == 0).unwrap_or(false) {
                open_at(run, &first);
            }
            let photos = wait_for(run, 20, |p| p.view_model.borrow().total_files() > 0);
            let folder = empty.to_string_lossy().into_owned();
            let _ = run.on_ui(move |p| {
                p.main_window
                    .update_view_model(|vm| vm.open_folder(&folder, None).unwrap_or_default());
            });
            photos
                && wait_for(run, 20, |p| {
                    let vm = p.view_model.borrow();
                    vm.total_files() == 0 && vm.overlay_model().status_is_error
                })
        },
    );
    let _ = run.close_and_wait();
}

/// A success sentence, then the "journal not saved" call a file action makes.
fn latch_journal_warning(rec: &mut Rec, run: &UiSmokeRun, surface: &str) {
    let shown = run.on_ui(|p| {
        p.main_window.update_view_model(|vm| {
            let mut changes = vm.set_status_text("Copied IMG_0001.JPG to Selected.");
            changes.merge(vm.replay_sink_calls_for_tests(|sink| {
                pr_app::coordinators::traits::IFileActionSink::note_journal_not_saved(sink);
            }));
            changes
        });
        p.view_model.borrow().overlay_model().status_is_error
    });
    if !shown.unwrap_or(false) {
        rec.not_possible(&format!("{surface}: the journal warning was not latched"));
    }
}

/// Three palettes and both languages at every size, then 150 / 200 % at the minimum and the scaled size. `prepare` runs after each
/// change of theme and language and says whether the scene is there.
fn journal_shots(rec: &mut Rec, run: &UiSmokeRun, surface: &str, layout: &str, prepare: &dyn Fn(&UiSmokeRun) -> bool) {
    let note = format!("the journal-not-saved warning, {layout}");
    for scale in [100, 150, 200] {
        let sizes: &[(i32, i32)] = if scale == 100 { &SIZES } else { &[MIN, SCALED] };
        for combo in error_combos() {
            look(run, combo);
            if !prepare(run) {
                rec.not_possible(&format!("{surface}: the scene did not show within the bound"));
                continue;
            }
            for &size in sizes {
                place(run, size, scale);
                shoot(rec, run, surface, combo, scale, size, &note);
            }
        }
    }
    place(run, MIDDLE, 100);
}

/// Error states, with and without the skipped-files row: a folder that cannot be opened while a photo stays on screen (the status panel), and a damaged photo
/// (the centred message). The error sentence is built when the failure happens, so each theme and language creates its failure AFTER `look`.
fn part_errors(rec: &mut Rec) {
    let (run, _) = start_photos();
    place(&run, MIDDLE, 100);
    let first = run.photos()[0].clone();
    let damaged = first.with_file_name("zz-damaged.jpg");
    std::fs::write(&damaged, b"this is not a JPEG").expect("write the damaged photo");
    error_states(rec, &run, &first, &damaged, "");
    // The same with one skipped file: it is held open without sharing while the folder is scanned.
    let blocked = first.with_file_name("zz-held-open-by-another-program.jpg");
    std::fs::copy(&first, &blocked).expect("copy the blocked photo");
    let held = hold(&blocked);
    error_states(rec, &run, &first, &damaged, "-skipped");
    drop(held);
    let _ = run.close_and_wait();
}

/// `action-failed<suffix>`, `status-error<suffix>` and `decode-error<suffix>` in three themes, both languages, every size.
fn error_states(rec: &mut Rec, run: &UiSmokeRun, good: &Path, damaged: &Path, suffix: &str) {
    let missing = run
        .root()
        .join("a-folder-that-does-not-exist-and-has-a-rather-long-name-to-wrap-the-line")
        .to_string_lossy()
        .into_owned();
    for combo in error_combos() {
        look(run, combo);
        let name = format!("status-error{suffix}");
        if !show_photo(run, good) {
            rec.not_possible(&format!("{name}: the good photo did not come back within the bound"));
            continue;
        }
        let _ = run.on_ui(|p| {
            p.main_window.update_view_model(|vm| {
                vm.set_failure_status("Could not move IMG_0001.JPG: access to the path is denied.")
            });
        });
        shoot_sizes(
            rec,
            run,
            &format!("action-failed{suffix}"),
            combo,
            "the status text of a failed action",
        );
        let path = missing.clone();
        let _ = run.on_ui(move |p| {
            p.main_window.update_view_model(|vm| {
                let mut changes = vm.set_status_text("");
                changes.merge(vm.show_launch_path_missing(&path));
                changes
            });
        });
        shoot_sizes(rec, run, &name, combo, "a failure line over a photo");

        let name = format!("decode-error{suffix}");
        open_at(run, damaged);
        // The error of THIS photo: the failure line of the scene before also sets `status_is_error` until the open finishes.
        let bad = file_name(damaged);
        if wait_for(run, 20, move |p| {
            let model = p.view_model.borrow().overlay_model();
            model.status_is_error && model.status_text.contains(&bad)
        }) {
            shoot_sizes(rec, run, &name, combo, "a damaged photo");
        } else {
            rec.not_possible(&format!(
                "{name}: the damaged photo did not give an image error within the bound"
            ));
        }
    }
}

/// Opens the folder of `photo` at `photo`.
fn open_at(run: &UiSmokeRun, photo: &Path) {
    let (folder, current) = (
        photo.parent().expect("folder").to_string_lossy().into_owned(),
        photo.to_string_lossy().into_owned(),
    );
    let _ = run.on_ui(move |p| {
        p.main_window
            .update_view_model(|vm| vm.open_folder(&folder, Some(&current)).unwrap_or_default());
    });
}

/// Opens `photo` and waits until it is on screen with its own status line: while the folder is still loading, a failure shown now would be overwritten.
/// A photo already shown is not opened again: the open is asynchronous, so the old state would satisfy the wait and the reload would then clear the scene.
fn show_photo(run: &UiSmokeRun, photo: &Path) -> bool {
    let name = file_name(photo);
    let shown = move |p: &UiProbe| {
        let vm = p.view_model.borrow();
        let model = vm.overlay_model();
        vm.current_image().is_some() && !model.status_is_error && model.status_text.contains(&name)
    };
    if run.on_ui(shown.clone()).unwrap_or(false) {
        return true;
    }
    open_at(run, photo);
    wait_for(run, 20, shown)
}

fn file_name(path: &Path) -> String {
    path.file_name().expect("file name").to_string_lossy().into_owned()
}

/// Holds `path` open without sharing, so a folder scan reports it as skipped.
fn hold(path: &Path) -> std::fs::File {
    use std::os::windows::fs::OpenOptionsExt;
    std::fs::OpenOptions::new()
        .read(true)
        .share_mode(0)
        .open(path)
        .expect("hold the copy open")
}

fn shoot_sizes(rec: &mut Rec, run: &UiSmokeRun, surface: &str, combo: Combo, note: &str) {
    for size in SIZES {
        place(run, size, 100);
        shoot(rec, run, surface, combo, 100, size, note);
    }
}

/// Toolbar hover and pressed, then the scales 150 % and 200 %.
fn part_toolbar_and_scales(rec: &mut Rec) {
    let (run, _) = start_photos();
    for combo in two_theme_combos() {
        look(&run, combo);
        place(&run, MIDDLE, 100);
        toolbar_states(rec, &run, combo);
    }
    // A synthetic WM_DPICHANGED. 640x480 DIP is the largest size that still fits the 1080 px high monitor at 200 %.
    for scale in [150, 200] {
        for combo in two_theme_combos() {
            look(&run, combo);
            place(&run, SCALED, scale);
            shoot(
                rec,
                &run,
                "single-fit",
                combo,
                scale,
                SCALED,
                "synthetic WM_DPICHANGED, OS dpi stays 96",
            );
        }
        let combo = Combo {
            choice: ThemeChoice::IosLight,
            theme: "iosLight",
            lang: "vi",
        };
        look(&run, combo);
        place(&run, MIN, scale);
        shoot(
            rec,
            &run,
            "single-fit",
            combo,
            scale,
            MIN,
            "minimum size, synthetic WM_DPICHANGED",
        );
    }
    place(&run, MIDDLE, 100);
    let _ = run.close_and_wait();
}

/// The skipped-files warning of the status panel and a disabled toolbar button. The warning is real: one photo is held open without sharing while the
/// folder is scanned. The overlay never disables a button itself, so the disabled state comes from its test seam.
fn part_warning_and_disabled(rec: &mut Rec) {
    let (run, _) = start_photos();
    place(&run, MIDDLE, 100);
    let first = run.photos()[0].clone();
    let blocked = first.with_file_name("zz-held-open-by-another-program.jpg");
    std::fs::copy(&first, &blocked).expect("copy the blocked photo");
    let held = hold(&blocked);
    open_at(&run, &first);
    if wait_for(&run, 20, |p| p.view_model.borrow().has_skipped_entries()) {
        for combo in two_theme_combos() {
            look(&run, combo);
            for size in SIZES {
                place(&run, size, 100);
                // After `look`: a theme change rebuilds the toolbar with every button enabled.
                let _ = run.on_ui(|p| overlay(p).set_button_enabled_for_tests(OverlayButton::Fit, false));
                shoot(
                    rec,
                    &run,
                    "warning-and-disabled",
                    combo,
                    100,
                    size,
                    "one skipped file; the Fit button disabled through the test seam",
                );
            }
        }
    } else {
        rec.not_possible("the skipped-files warning did not appear for a photo held open without sharing");
    }
    drop(held);
    let _ = run.close_and_wait();
}

/// Compare and full screen.
fn part_compare_and_fullscreen(rec: &mut Rec) {
    let (run, _) = start_photos();
    place(&run, MIDDLE, 100);
    // Compare needs a numbered pair `X.jpg` + `X (1).jpg` (or a JPEG + RAW capture group): add the second member and reopen the folder.
    let first = run.photos()[0].clone();
    let second = first.with_file_name(format!(
        "{} (1).jpg",
        first.file_stem().expect("stem").to_string_lossy()
    ));
    std::fs::copy(&first, &second).expect("copy the pair member");
    let (folder, current) = (
        first.parent().expect("folder").to_string_lossy().into_owned(),
        first.to_string_lossy().into_owned(),
    );
    let _ = run.on_ui(move |p| {
        p.main_window
            .update_view_model(|vm| vm.open_folder(&folder, Some(&current)).unwrap_or_default());
    });
    let _ = run.wait_until("the folder with the pair", |s| {
        s.total_files == 4 && s.first_image_presented
    });
    run.key(0x43).expect("Compare key");
    let compare_ready = |p: &UiProbe| {
        let vm = p.view_model.borrow();
        vm.compare().is_visible() && vm.compare().left_image().is_some() && vm.compare().right_image().is_some()
    };
    let mut ready = wait_for(&run, 6, compare_ready);
    if !ready {
        // The key did not toggle it (see the note below): the same command the key runs, through the view model.
        let visible = run
            .on_ui(|p| p.view_model.borrow().compare().is_visible())
            .unwrap_or(false);
        if !visible {
            rec.not_possible("Compare: the key C posted to the window did not toggle Compare; the picture uses the view-model command `toggle_compare` instead");
            let _ = run.on_ui(|p| p.main_window.update_view_model(|vm| vm.toggle_compare()));
        }
        ready = wait_for(&run, 20, compare_ready);
    }
    if ready {
        for combo in two_theme_combos() {
            look(&run, combo);
            for size in SIZES {
                place(&run, size, 100);
                shoot(
                    rec,
                    &run,
                    "compare",
                    combo,
                    100,
                    size,
                    "Compare of the first two photos",
                );
            }
        }
        // No status panel at all: the compare panel keeps only its normal margin below.
        let _ = run.on_ui(|p| p.main_window.update_view_model(|vm| vm.toggle_info_overlay()));
        for combo in two_theme_combos() {
            look(&run, combo);
            shoot_sizes(
                rec,
                &run,
                "compare-no-status",
                combo,
                "Compare with the info panels turned off",
            );
        }
        let _ = run.on_ui(|p| p.main_window.update_view_model(|vm| vm.toggle_info_overlay()));
        let _ = run.on_ui(|p| p.main_window.update_view_model(|vm| vm.toggle_compare()));
        wait_for(&run, 10, |p| !p.view_model.borrow().compare().is_visible());
    } else {
        let state = run
            .on_ui(|p| {
                let vm = p.view_model.borrow();
                let c = vm.compare();
                format!(
                    "visible={} left={:?} right={:?} left_image={} right_image={} index={} total={}",
                    c.is_visible(),
                    c.left_path(),
                    c.right_path(),
                    c.left_image().is_some(),
                    c.right_image().is_some(),
                    vm.current_index(),
                    vm.total_files()
                )
            })
            .unwrap_or_default();
        rec.not_possible(&format!("Compare never showed two images within the bound ({state})"));
    }
    place(&run, MIDDLE, 100);
    for combo in two_theme_combos() {
        look(&run, combo);
        run.key(0x7A).expect("F11");
        let entered = wait_for(&run, 10, |p| {
            p.view_model.borrow().viewer().borrow().is_fullscreen()
                && p.main_window.fullscreen().is_some_and(|f| f.is_active())
        });
        if entered {
            shoot(
                rec,
                &run,
                "fullscreen",
                combo,
                100,
                (0, 0),
                "F11 full screen on the monitor of the parked window",
            );
        } else {
            rec.not_possible("full screen could not be entered with F11");
        }
        run.key(0x7A).expect("F11 off");
        wait_for(&run, 10, |p| !p.view_model.borrow().viewer().borrow().is_fullscreen());
        settle(&run);
    }
    rec.not_possible("context menu and Tools menu: native TrackPopupMenu windows are separate top-level windows that PrintWindow of the main window never contains; no seam exposes them");
    let _ = run.close_and_wait();
}

/// Compare with a status panel of two rows (the skipped warning), at every size and at 150 / 200 %.
fn part_compare_skipped(rec: &mut Rec) {
    let (run, _) = start_photos();
    place(&run, MIDDLE, 100);
    let first = run.photos()[0].clone();
    let second = first.with_file_name(format!(
        "{} (1).jpg",
        first.file_stem().expect("stem").to_string_lossy()
    ));
    std::fs::copy(&first, &second).expect("copy the pair member");
    let blocked = first.with_file_name("zz-held-open-by-another-program.jpg");
    std::fs::copy(&first, &blocked).expect("copy the blocked photo");
    let held = hold(&blocked);
    open_at(&run, &first);
    // The folder opens at a numbered pair, so Compare may already be on (then no single image): toggle only when it is not.
    let opened = wait_for(&run, 20, |p| {
        let vm = p.view_model.borrow();
        vm.has_skipped_entries() && (vm.compare().is_visible() || vm.current_image().is_some())
    });
    if !run
        .on_ui(|p| p.view_model.borrow().compare().is_visible())
        .unwrap_or(false)
    {
        let _ = run.on_ui(|p| p.main_window.update_view_model(|vm| vm.toggle_compare()));
    }
    let ready = wait_for(&run, 20, |p| {
        let vm = p.view_model.borrow();
        vm.compare().is_visible() && vm.compare().left_image().is_some() && vm.compare().right_image().is_some()
    });
    if opened && ready {
        for combo in error_combos() {
            look(&run, combo);
            shoot_sizes(rec, &run, "compare-skipped", combo, "Compare with one skipped file");
        }
        for scale in [150, 200] {
            for combo in two_theme_combos() {
                look(&run, combo);
                place(&run, SCALED, scale);
                shoot(
                    rec,
                    &run,
                    "compare-skipped",
                    combo,
                    scale,
                    SCALED,
                    "Compare with one skipped file, synthetic WM_DPICHANGED",
                );
            }
        }
        place(&run, MIDDLE, 100);
    } else {
        rec.not_possible(&format!(
            "Compare with a skipped file did not show within the bound (opened={opened} ready={ready})"
        ));
    }
    drop(held);
    let _ = run.close_and_wait();
}

/// What an `empty_runs` window shows.
enum EmptyState {
    NoArgument,
    Folder(String),
    Missing(String),
}

/// The empty window (no argument), an existing folder without photos and a folder that does not exist.
fn empty_runs(rec: &mut Rec) {
    let empty_dir = std::env::temp_dir().join(format!("ui-review-empty-{}", std::process::id()));
    let _ = std::fs::create_dir_all(&empty_dir);
    let missing = std::env::temp_dir().join(format!(
        "ui-review-missing-{}-folder-with-a-rather-long-name",
        std::process::id()
    ));
    // The messages are built when the folder is opened, so each theme and language triggers its own AFTER `look` (a command line argument would build it once,
    // in the start-up language).
    for (surface, state, note) in [
        ("empty-no-argument", EmptyState::NoArgument, "no command line argument"),
        (
            "empty-folder-no-photos",
            EmptyState::Folder(empty_dir.to_string_lossy().into_owned()),
            "an existing folder with no photos",
        ),
        (
            "failed-folder-missing",
            EmptyState::Missing(missing.to_string_lossy().into_owned()),
            "a folder that does not exist (the launch-path failure)",
        ),
    ] {
        let run = match UiSmokeRun::start(SmokeConfig {
            photo_count: 0,
            open: OpenTarget::Nothing,
            ..Default::default()
        }) {
            Ok(run) => run,
            Err(error) => {
                rec.not_possible(&format!("{surface}: could not start: {error}"));
                continue;
            }
        };
        if let Err(error) = run.wait_until("window drawn", |s| s.frames >= 1) {
            rec.not_possible(&format!("{surface}: no frames: {error}"));
            continue;
        }
        let Ok(hwnd) = run.on_ui(|p| p.hwnd) else {
            rec.not_possible(&format!("{surface}: no window"));
            continue;
        };
        ui_driver::move_window_to(hwnd, PARK.0, PARK.1);
        if ui_driver::first_window_owned_by(hwnd).is_some() {
            rec.not_possible(&format!(
                "{surface}: a modal box opened over the main window; its picture is not taken"
            ));
        }
        let combos = match state {
            EmptyState::Missing(_) => error_combos(),
            EmptyState::NoArgument => all_combos(),
            EmptyState::Folder(_) => two_theme_combos(),
        };
        for combo in combos {
            look(&run, combo);
            match &state {
                EmptyState::NoArgument => {}
                EmptyState::Folder(folder) => {
                    let folder = folder.clone();
                    let _ = run.on_ui(move |p| {
                        p.main_window
                            .update_view_model(|vm| vm.open_folder(&folder, None).unwrap_or_default());
                    });
                    if !wait_for(&run, 20, |p| p.view_model.borrow().status_needs_attention()) {
                        rec.not_possible(&format!("{surface}: no message within the bound"));
                    }
                }
                EmptyState::Missing(path) => {
                    let path = path.clone();
                    let _ = run.on_ui(move |p| {
                        p.main_window.update_view_model(|vm| vm.show_launch_path_missing(&path));
                    });
                }
            }
            shoot_sizes(rec, &run, surface, combo, note);
        }
        if matches!(state, EmptyState::NoArgument) {
            for scale in [150, 200] {
                for combo in two_theme_combos() {
                    look(&run, combo);
                    place(&run, SCALED, scale);
                    shoot(
                        rec,
                        &run,
                        surface,
                        combo,
                        scale,
                        SCALED,
                        "no argument, synthetic WM_DPICHANGED",
                    );
                }
            }
            place(&run, MIDDLE, 100);
        }
        let _ = run.close_and_wait();
    }
    let _ = std::fs::remove_dir_all(&empty_dir);
}

/// Hover and pressed state of the Fit button (the pressed button is released outside it, so no command runs).
fn toolbar_states(rec: &mut Rec, run: &UiSmokeRun, combo: Combo) {
    let Ok((cx, cy)) = run.on_ui(|p| {
        let overlay = overlay(p);
        let scale = overlay.last_dpi();
        overlay.with_toolbar(|t| {
            let b = t.fit().base().bounds();
            (
                ((b.x + b.width / 2.0) * scale).round() as i32,
                ((b.y + b.height / 2.0) * scale).round() as i32,
            )
        })
    }) else {
        rec.not_possible("toolbar button position unavailable");
        return;
    };
    let (far_x, far_y) = run
        .on_ui(|p| {
            let (w, h) = p.main_window.window().client_size_pixels();
            (w / 2, h - 20)
        })
        .unwrap_or((400, 500));
    run.mouse_move(cx, cy).expect("hover");
    settle(run);
    shoot(
        rec,
        run,
        "toolbar-hover",
        combo,
        100,
        MIDDLE,
        "mouse over the Fit button",
    );
    run.mouse_move(far_x, far_y).expect("leave");
    run.mouse_move(cx, cy).expect("hover again");
    assert!(ui_driver::post_left_button(
        run.on_ui(|p| p.hwnd).expect("hwnd"),
        cx,
        cy,
        true
    ));
    settle(run);
    shoot(
        rec,
        run,
        "toolbar-pressed",
        combo,
        100,
        MIDDLE,
        "left button held down on the Fit button",
    );
    run.mouse_move(far_x, far_y).expect("drag away");
    let hwnd = run.on_ui(|p| p.hwnd).expect("hwnd");
    ui_driver::post_left_button(hwnd, far_x, far_y, false);
    settle(run);
}

// ---- helpers --------------------------------------------------------------------------------------------------------------------------------------------

fn overlay(p: &UiProbe) -> Rc<pr_platform_win::shell_overlay::overlay::state::ShellOverlay> {
    p.main_window
        .with_feature::<MainWindowOverlay, _>(|o| o.overlay().clone())
        .expect("production overlay")
}

fn localizer(lang: &str) -> Arc<Localizer> {
    let mut warnings = Vec::new();
    let english = LanguageCatalog::try_parse(
        include_str!("../../../assets/languages/en.json"),
        "en.json",
        &mut warnings,
    )
    .expect("en catalog");
    let overlays = if lang == "vi" {
        vec![
            LanguageCatalog::try_parse(
                include_str!("../../../assets/languages/vi.json"),
                "vi.json",
                &mut warnings,
            )
            .expect("vi catalog"),
        ]
    } else {
        Vec::new()
    };
    Arc::new(Localizer::create(&english, &overlays, &warnings))
}

/// Theme (the Settings combo path) and language of the running shell.
fn look(run: &UiSmokeRun, combo: Combo) {
    let choice = combo.choice;
    let lang = combo.lang;
    run.on_ui(move |_| {
        let paths = pr_core::app_paths::AppPaths::from_environment();
        let (_theme, _saved) = pr_platform_win::appearance::apply_and_save(&paths, choice);
        Localizer::set_current(localizer(lang));
    })
    .expect("theme and language");
    settle(run);
}

/// Client size in DIP at a scale in percent. A change of scale first sends the synthetic `WM_DPICHANGED`.
fn place(run: &UiSmokeRun, (width, height): (i32, i32), scale: i32) {
    run.on_ui(move |p| {
        let target_dpi = (96 * scale / 100) as u32;
        let current_dpi = (p.main_window.window().dpi_scale() * 96.0).round() as u32;
        if current_dpi != target_dpi {
            ui_driver::send_dpi_changed(p.hwnd, current_dpi, target_dpi);
        }
        // The frame is the one of the real (96) dpi, so ask with `GetDpiForWindow`: the client area then has exactly the requested size.
        ui_driver::set_window_client_size(p.hwnd, width * scale / 100, height * scale / 100);
    })
    .expect("place the window");
    settle(run);
}

/// Polls `condition` on the UI thread for up to `seconds` seconds (a frame is requested between the polls so that frame-driven state moves on).
fn wait_for(run: &UiSmokeRun, seconds: u64, condition: impl Fn(&UiProbe) -> bool + Clone + Send + 'static) -> bool {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(seconds);
    loop {
        if run.on_ui(condition.clone()).unwrap_or(false) {
            return true;
        }
        if std::time::Instant::now() >= deadline {
            return false;
        }
        let before = run.snapshot().frames;
        let _ = run.on_ui(|p| p.main_window.window().invalidate());
        let _ = run.wait_until("a frame", move |s| s.frames > before);
        run.wait_tick(deadline);
    }
}

/// A few rendered frames and no running fade: the picture is the state, not a transition.
fn settle(run: &UiSmokeRun) {
    // One invalidate renders one frame (a burst is one frame), so each round asks for its own frame.
    for _ in 0..3 {
        let before = run.snapshot().frames;
        let _ = run.on_ui(|p| p.main_window.window().invalidate());
        let _ = run.wait_until("a frame after a change", move |s| s.frames > before);
    }
    let _ = run.wait_ui_condition("overlay idle", |p| !overlay(p).is_animating());
    let before = run.snapshot().frames;
    let _ = run.on_ui(|p| p.main_window.window().invalidate());
    let _ = run.wait_until("a last frame", move |s| s.frames > before);
}

/// The next frame the window draws, read back from its render surface: `(width, height, bgra)` of the client area. A render tick that the pacer defers draws nothing, so each
/// round asks for a frame and waits for the render count (a `Condvar`) until one kept a picture; the deadline is only the hang guard.
fn capture_frame(run: &UiSmokeRun) -> Option<(u32, u32, Vec<u8>)> {
    run.on_ui(|p| p.main_window.with_surface(|s| s.arm_frame_capture()))
        .ok()??;
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
    while std::time::Instant::now() < deadline {
        let before = run.snapshot().frames;
        run.on_ui(|p| p.main_window.window().invalidate()).ok()?;
        run.wait_until("the captured frame", move |s| s.frames > before).ok()?;
        let kept = run.on_ui(|p| p.main_window.with_surface(|s| s.take_captured_frame()));
        if let Some(frame) = kept.ok()?? {
            return Some(frame);
        }
    }
    None
}

struct Geometry {
    client: (f64, f64),
    scale: f64,
    client_px: (i32, i32),
    elements: Vec<(String, [f64; 4])>,
}

fn geometry(p: &UiProbe) -> Geometry {
    let overlay = overlay(p);
    let mut elements: Vec<(String, [f64; 4])> = Vec::new();
    let mut add = |name: &str, base: &ElementBase| {
        let r = base.bounds();
        if base.is_visible && base.opacity() > 0.01 && r.width > 0.0 && r.height > 0.0 {
            elements.push((name.to_owned(), [r.x, r.y, r.width, r.height]));
        }
    };
    overlay.with_toolbar(|t| {
        add("toolbar", t.base());
        for button in t.buttons() {
            add(&format!("toolbar/{}", button.base().id()), button.base());
        }
    });
    overlay.with_status(|s| {
        add("status-panel", s.base());
        // Like the centred message: what a hidden parent holds keeps old bounds.
        if s.base().is_visible {
            add("status-text", s.status().base());
            add("exif-text", s.exif().base());
            if s.skipped_row().base().is_visible {
                add("view-list-button", s.view_list().base());
            }
        }
    });
    overlay.with_folder_info(|f| {
        add("folder-info", f.base());
        if let Some(text) = f.text() {
            add("folder-info-text", text.base());
        }
    });
    overlay.with_zoom_indicator(|z| add("zoom-indicator", z.base()));
    overlay.with_capture_pair(|c| add("capture-pair", c.base()));
    overlay.with_info_layer(|l| {
        if let Some(center) = l.child::<CenterMessagePanel>(4) {
            add("center-message", center.base());
            // A hidden panel is not laid out again: its text keeps the bounds of an earlier size.
            if let Some(text) = center.text().filter(|_| center.base().is_visible) {
                add("center-message-text", text.base());
            }
        }
    });
    let client = overlay.last_client();
    Geometry {
        client: (client.width, client.height),
        scale: overlay.last_dpi(),
        client_px: p.main_window.window().client_size_pixels(),
        elements,
    }
}

/// Settles, checks the geometry, takes the picture and records both.
fn shoot(rec: &mut Rec, run: &UiSmokeRun, surface: &str, combo: Combo, scale: i32, size: (i32, i32), note: &str) {
    settle(run);
    let size_label = if size == (0, 0) {
        "fullscreen".to_owned()
    } else {
        format!("{}x{}", size.0, size.1)
    };
    let file_name = format!("{surface}__{}__{}__{scale}__{size_label}.png", combo.theme, combo.lang);
    let Ok(geo) = run.on_ui(geometry) else {
        rec.not_possible(&format!("{file_name}: geometry unavailable"));
        return;
    };
    let eps = 0.75;
    for (name, [x, y, w, h]) in &geo.elements {
        if *x < -eps || *y < -eps || x + w > geo.client.0 + eps || y + h > geo.client.1 + eps {
            rec.violation(
                &file_name,
                "element-outside-client",
                format!(
                    "{name} at ({x:.1},{y:.1}) size {w:.1}x{h:.1} DIP leaves the client area {:.1}x{:.1} DIP (scale {:.2})",
                    geo.client.0, geo.client.1, geo.scale
                ),
            );
        }
    }
    if size != (0, 0) {
        let want = (size.0 * scale / 100, size.1 * scale / 100);
        if geo.client_px != want {
            rec.violation(
                &file_name,
                "client-size-differs-from-request",
                format!(
                    "asked {}x{} px, the window has {}x{} px (minimum track size or the monitor limit)",
                    want.0, want.1, geo.client_px.0, geo.client_px.1
                ),
            );
        }
    }
    let Some((width, height, bgra)) = capture_frame(run) else {
        rec.not_possible(&format!("{file_name}: no frame could be captured"));
        return;
    };
    let colours: std::collections::HashSet<[u8; 3]> =
        bgra.chunks_exact(4).step_by(7).map(|p| [p[0], p[1], p[2]]).collect();
    if colours.len() < 4 {
        rec.violation(
            &file_name,
            "capture-flat",
            format!(
                "the picture has only {} distinct colours: the surface may not have been printed",
                colours.len()
            ),
        );
    }
    let bytes = png::png(width, height, false, |x, y| {
        let i = (y as usize * width as usize + x as usize) * 4;
        [bgra[i + 2], bgra[i + 1], bgra[i], 255]
    });
    let path = rec.dir.join(&file_name);
    if let Err(error) = std::fs::write(&path, bytes) {
        rec.not_possible(&format!("{file_name}: cannot write: {error}"));
        return;
    }
    rec.shots.push(ShotRecord {
        file: path.to_string_lossy().replace('\\', "/"),
        surface: surface.to_owned(),
        theme: combo.theme.to_owned(),
        language: combo.lang.to_owned(),
        scale,
        size: if size == (0, 0) {
            format!("fullscreen {width}x{height} px client")
        } else {
            format!(
                "{}x{} client DIP ({width}x{height} px picture of the client area)",
                size.0, size.1
            )
        },
        note: note.to_owned(),
    });
}

// ---- the record -----------------------------------------------------------------------------------------------------------------------------------------

struct ShotRecord {
    file: String,
    surface: String,
    theme: String,
    language: String,
    scale: i32,
    size: String,
    note: String,
}

struct Rec {
    dir: PathBuf,
    shots: Vec<ShotRecord>,
    violations: Vec<(String, String, String)>,
    not_possible: Vec<String>,
}

impl Rec {
    fn new(dir: &Path) -> Self {
        Self {
            dir: dir.to_path_buf(),
            shots: Vec::new(),
            violations: Vec::new(),
            not_possible: Vec::new(),
        }
    }
    fn violation(&mut self, shot: &str, rule: &str, detail: String) {
        let entry = (shot.to_owned(), rule.to_owned(), detail);
        if !self.violations.contains(&entry) {
            self.violations.push(entry);
        }
    }
    fn not_possible(&mut self, text: &str) {
        if !self.not_possible.iter().any(|t| t == text) {
            self.not_possible.push(text.to_owned());
        }
    }
    /// Appends this part to `_parts/*.ndjson` and rebuilds the two JSON files from all parts.
    fn flush(&self, name: &str) {
        let parts = self.dir.join("_parts");
        let line_of = |s: &ShotRecord| {
            format!(
                "{{\"file\": {}, \"surface\": {}, \"theme\": {}, \"language\": {}, \"scale\": {}, \"size\": {}, \"note\": {}}}",
                json(&s.file),
                json(&s.surface),
                json(&s.theme),
                json(&s.language),
                s.scale,
                json(&s.size),
                json(&s.note)
            )
        };
        let shots: Vec<String> = self.shots.iter().map(line_of).collect();
        let violations: Vec<String> = self
            .violations
            .iter()
            .map(|(shot, rule, detail)| {
                format!(
                    "{{\"shot\": {}, \"rule\": {}, \"detail\": {}}}",
                    json(shot),
                    json(rule),
                    json(detail)
                )
            })
            .collect();
        let gaps: Vec<String> = self.not_possible.iter().map(|t| json(t)).collect();
        let _ = std::fs::write(parts.join(format!("{name}.shots.ndjson")), shots.join("\n"));
        let _ = std::fs::write(parts.join(format!("{name}.violations.ndjson")), violations.join("\n"));
        let _ = std::fs::write(parts.join(format!("{name}.gaps.ndjson")), gaps.join("\n"));
        let gather = |suffix: &str| -> Vec<String> {
            let mut names: Vec<PathBuf> = std::fs::read_dir(&parts)
                .map(|d| d.flatten().map(|e| e.path()).collect())
                .unwrap_or_default();
            names.sort();
            names
                .iter()
                .filter(|p| p.to_string_lossy().ends_with(suffix))
                .flat_map(|p| {
                    std::fs::read_to_string(p)
                        .unwrap_or_default()
                        .lines()
                        .filter(|l| !l.trim().is_empty())
                        .map(str::to_owned)
                        .collect::<Vec<_>>()
                })
                .collect()
        };
        let indent = |lines: Vec<String>, pad: &str| {
            lines
                .into_iter()
                .map(|l| format!("{pad}{l}"))
                .collect::<Vec<_>>()
                .join(",\n")
        };
        let _ = std::fs::write(
            self.dir.join("violations.json"),
            format!("[\n{}\n]\n", indent(gather(".violations.ndjson"), "  ")),
        );
        let _ = std::fs::write(
            self.dir.join("manifest.json"),
            format!(
                "{{\n  \"shots\": [\n{}\n  ],\n  \"notPossible\": [\n{}\n  ]\n}}\n",
                indent(gather(".shots.ndjson"), "    "),
                indent(gather(".gaps.ndjson"), "    ")
            ),
        );
    }
}

fn json(text: &str) -> String {
    let mut out = String::from("\"");
    for c in text.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}
