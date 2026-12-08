//! Amendments A3 and A6 of the Wave 8 B4 reconciliation (`contracts/README.md`): `MainViewModel::overlay_model` (C#
//! `OverlayModel.From(MainViewModel)`, `Shell.Win32/Overlay/OverlayModel.cs`) and `MainViewModel::settings_source`. Every test is
//! marked `// New test` (the C# `OverlayModel.From` has no direct test; the Rust shell windows consume it).

mod file_action_fakes;
mod support {
    pub mod main_env;
    pub mod presenter_fakes;
    pub mod preview_fakes;
}

use std::sync::Arc;

use pr_app::coordinators::traits::IFolderLoadSink;
use pr_core::model::RawPairMode;
use pr_imaging::decode_types::{DecodeRequest, DecodedImageView, ImageInfo};
use pr_imaging::decoder_traits::{DecodeError, ImageDecoder};
use support::main_env::{EnvOptions, MainEnv};

#[test]
fn overlay_model_without_a_folder_mirrors_the_closed_view_model() {
    // New test (amendment A3)
    let env = MainEnv::new();

    let model = env.vm.overlay_model();

    assert!(!model.has_images);
    assert!(!model.compare_visible);
    assert!(!model.capture_pair_visible);
    assert!(model.capture_pair_text.is_empty() && model.capture_pair_tool_tip.is_empty());
    assert!(!model.zoom_indicator_visible, "no image, no zoom indicator");
    assert_eq!(model.status_text, env.vm.status_text());
    assert_eq!(model.status_needs_attention, env.vm.status_needs_attention());
    assert_eq!(model.status_panel_visible, env.vm.is_status_panel_visible());
    let settings = env.vm.settings();
    assert_eq!(model.font_size, settings.info_overlay_font_size);
    assert_eq!(model.exif_font_size, settings.info_overlay_font_size - 1.0);
}

#[test]
fn overlay_model_with_an_open_folder_carries_the_view_model_getters() {
    // New test (amendment A3)
    let mut env = MainEnv::new();
    env.update_settings(|settings| {
        settings.show_zoom_indicator = true;
        settings.show_folder_info = true;
    });
    let (folder, _) = env.images("overlay_model_open", &["a.png", "b.png"]);
    env.open(&folder);

    let model = env.vm.overlay_model();

    assert!(model.has_images);
    assert!(model.zoom_indicator_visible);
    assert_eq!(
        model.zoom_indicator_text,
        format!("{}%", env.vm.viewer().borrow().display_zoom_percent())
    );
    assert_eq!(
        model.folder_info_visible,
        env.vm.info_overlay().is_folder_info_visible(&env.vm.settings())
    );
    assert_eq!(model.folder_info_text, env.vm.info_overlay().folder_info_text());
    assert_eq!(model.exif_text, env.vm.exif_text());
    assert_eq!(model.exif_visible, env.vm.is_exif_line_visible());
    assert_eq!(model.has_skipped_entries, env.vm.has_skipped_entries());
    assert_eq!(model.skipped_warning_text, env.vm.skipped_warning_text());
    assert_eq!(model.status_panel_visible, env.vm.is_status_panel_visible());
}

#[test]
fn overlay_model_follows_the_settings_and_compare_toggles() {
    // New test (amendment A3)
    // Compare needs a capture pair to stay visible.
    let mut env = MainEnv::with_options(EnvOptions {
        settings: Box::new(|settings| {
            settings.raw_support_enabled = true;
            settings.raw_pair_mode = RawPairMode::PreferJpeg;
        }),
        ..EnvOptions::default()
    });
    let (folder, _) = env.images("overlay_model_toggle", &["a.jpg", "a.cr2"]);
    env.open(&folder);
    assert!(env.vm.overlay_model().file_info_visible);

    env.vm.toggle_info_overlay();
    assert!(!env.vm.overlay_model().file_info_visible);

    env.vm.toggle_compare();
    env.settle();
    assert!(env.vm.overlay_model().compare_visible);
}

#[test]
fn overlay_model_reports_the_capture_pair_badge_and_tool_tip_only_for_a_pair() {
    // New test (amendment A3; C# `hasPair ? CapturePairBadge : string.Empty`)
    let mut env = MainEnv::with_options(EnvOptions {
        settings: Box::new(|settings| {
            settings.raw_support_enabled = true;
            settings.raw_pair_mode = RawPairMode::PreferJpeg;
        }),
        ..EnvOptions::default()
    });
    let (folder, _) = env.images("overlay_model_pair", &["a.jpg", "a.cr2"]);
    env.open(&folder);

    let model = env.vm.overlay_model();

    assert!(model.capture_pair_visible);
    assert_eq!(model.capture_pair_text, env.text("main.capturePair.badge.jpeg"));
    assert_eq!(model.capture_pair_tool_tip, env.vm.capture_pair_badge_tool_tip());
    assert!(!model.capture_pair_tool_tip.is_empty());
}

#[test]
fn settings_source_shares_the_override_with_the_view_model() {
    // New test (amendment A6)
    let mut env = MainEnv::new();
    let source = env.vm.settings_source();
    let mut changed = (*env.vm.settings()).clone();
    changed.info_overlay_font_size += 3.0;
    let changed = Arc::new(changed);

    env.vm.set_settings(Arc::clone(&changed));

    assert!(
        Arc::ptr_eq(&source.current(), &changed),
        "the view model's override is visible through the clone"
    );
    assert!(source.has_override());

    let other = Arc::new((*changed).clone());
    source.set_override(Some(Arc::clone(&other)));

    assert!(
        Arc::ptr_eq(&env.vm.settings(), &other),
        "an override set through the clone is visible to the view model"
    );
    assert!(Arc::ptr_eq(env.vm.settings_source().store(), source.store()));
}

#[test]
fn overlay_model_shows_the_status_line_for_an_attention_message_even_with_file_info_off() {
    // New test (UI finding #0, divergence from C#): the message must not be invisible because "file info" is off.
    let mut env = MainEnv::with_options(EnvOptions {
        settings: Box::new(|settings| settings.show_info_overlay = false),
        ..EnvOptions::default()
    });
    let quiet = env.vm.overlay_model();
    assert!(!quiet.file_info_visible && !quiet.status_panel_visible && !quiet.status_needs_attention);

    env.vm.set_status_text("Could not open the folder");

    let model = env.vm.overlay_model();
    assert!(model.file_info_visible, "the status line carries the message");
    assert!(model.status_panel_visible);
    assert!(model.status_needs_attention);
    assert_eq!(model.status_text, "Could not open the folder");

    env.vm.set_status_text("");
    let cleared = env.vm.overlay_model();
    assert!(!cleared.file_info_visible && !cleared.status_panel_visible);
}

#[test]
fn overlay_model_centres_the_open_folder_hint_when_no_folder_is_open() {
    // New test (UI finding #8, Rust only): an empty window says how to start instead of staying a blank canvas.
    let env = MainEnv::new();

    let model = env.vm.overlay_model();

    assert!(
        !model.center_message_text.is_empty(),
        "the hint is shown with no folder open"
    );
    assert!(!model.has_images);
}

#[test]
fn overlay_model_empty_state_says_a_folder_or_photo_can_be_dropped() {
    // New test (PARITY D-ui-empty-drop-hint, UI finding #81, Rust only): the catalog label, then the drop hint on its own line.
    use pr_app::overlay::center_message::drop_hint;
    let env = MainEnv::new();

    let text = env.vm.overlay_model().center_message_text;

    let lines: Vec<&str> = text.split('\n').collect();
    assert_eq!(lines.len(), 2, "{text}");
    assert!(!lines[0].is_empty());
    assert_eq!(lines[1], drop_hint("en"));
    assert!(drop_hint("en").contains("drop"));
    assert_ne!(drop_hint("vi"), drop_hint("en"));
    assert_eq!(drop_hint("vi-VN"), drop_hint("vi"));
    assert_eq!(drop_hint("VI"), drop_hint("vi"));
    assert_eq!(drop_hint("de"), drop_hint("en"));
}

#[test]
fn overlay_model_centres_a_message_while_no_image_is_on_screen_and_hides_it_when_one_is() {
    // New test (UI finding #6, Rust only): the message replaces the hint, and an image on screen hides it (the status line
    // carries the message then).
    let mut env = MainEnv::new();
    let hint = env.vm.overlay_model().center_message_text;

    env.vm.set_status_text("No supported images found.");
    assert_eq!(env.vm.overlay_model().center_message_text, "No supported images found.");

    env.vm.set_status_text("");
    assert_eq!(env.vm.overlay_model().center_message_text, hint);

    let (folder, _) = env.images("overlay_center_message", &["a.png"]);
    env.open(&folder);
    assert!(env.vm.current_image().is_some());
    env.vm.set_status_text("something to read");
    assert_eq!(
        env.vm.overlay_model().center_message_text,
        "",
        "an image on screen hides the centred message"
    );
}

/// A decoder that rejects every file.
#[derive(Debug)]
struct BrokenDecoder;

impl ImageDecoder for BrokenDecoder {
    fn decode(&self, _request: &DecodeRequest) -> Result<Arc<dyn DecodedImageView>, DecodeError> {
        Err(DecodeError::InvalidData {
            message: "the file is damaged".to_owned(),
        })
    }

    fn read_info(&self, _path: &str) -> Result<ImageInfo, DecodeError> {
        Ok(ImageInfo::new(10, 10))
    }
}

#[test]
fn overlay_model_flags_a_decode_error_and_a_failed_folder_open_as_errors_that_wrap() {
    // New test (P-493, Rust only): the overlay tints failures; an information event text only wraps.
    let mut broken = MainEnv::with_options(EnvOptions {
        decoder: Arc::new(BrokenDecoder),
        ..EnvOptions::default()
    });
    let (folder, _) = broken.images("overlay_decode_error", &["a.png"]);
    broken.open(&folder);
    let model = broken.vm.overlay_model();
    assert!(model.status_text.contains("a.png"), "{}", model.status_text);
    assert!(model.status_is_error && model.status_wraps, "{model:?}");
    assert_eq!(model.center_message_text, model.status_text, "the canvas is empty");

    let mut env = MainEnv::new();
    let (folder, _) = env.images("overlay_error_flags", &["a.png"]);
    env.open(&folder);
    let quiet = env.vm.overlay_model();
    assert!(!quiet.status_is_error && !quiet.status_wraps, "{quiet:?}");

    env.vm.set_status_text("Moved 1 file");
    let event = env.vm.overlay_model();
    assert!(!event.status_is_error && event.status_wraps, "{event:?}");
    env.vm.set_status_text("");

    let error = std::io::Error::other("access denied");
    env.vm
        .replay_sink_calls_for_tests(|sink| sink.on_failed("missing", &error));
    let failed = env.vm.overlay_model();
    assert!(failed.status_is_error && failed.status_wraps, "{failed:?}");

    env.vm.set_status_text("Moved 1 file");
    let covered = env.vm.overlay_model();
    assert!(
        !covered.status_is_error,
        "the event text is on the line, not the failure"
    );

    // A launch path that does not exist is the same failure as a folder that cannot be opened.
    let mut launch = MainEnv::new();
    launch.vm.show_launch_path_missing(r"Z:\gone\photos");
    let missing = launch.vm.overlay_model();
    assert!(missing.status_is_error && missing.status_wraps, "{missing:?}");
    assert_eq!(missing.center_message_text, missing.status_text);
}

#[test]
fn a_failure_event_is_tinted_until_it_is_replaced_or_cleared() {
    // New test (UI finding 74, P-493, Rust only): the level travels with the event text; the text itself is unchanged.
    let mut env = MainEnv::new();
    let (folder, _) = env.images("overlay_failure_level", &["a.png", "b.png"]);
    env.open(&folder);

    env.vm.set_failure_status("Could not move a.png");
    let failed = env.vm.overlay_model();
    assert_eq!(failed.status_text, "Could not move a.png");
    assert!(failed.status_is_error && failed.status_wraps, "{failed:?}");

    // The same text as information is a change of the status, and not tinted.
    let changes = env.vm.set_status_text("Could not move a.png");
    assert!(
        changes
            .main
            .contains(pr_app::viewmodels::main::state::MainProperty::StatusText)
    );
    assert!(!env.vm.overlay_model().status_is_error);

    env.vm.set_failure_status("Could not move a.png");
    env.vm.next();
    env.settle();
    assert!(!env.vm.overlay_model().status_is_error, "navigation clears it");

    env.vm.set_failure_status("Could not move b.png");
    env.open(&folder);
    assert!(!env.vm.overlay_model().status_is_error, "a new open clears it");

    // On an empty canvas the centred message is the same failure.
    let mut empty = MainEnv::new();
    empty.vm.set_failure_status("Could not open it");
    let centred = empty.vm.overlay_model();
    assert!(centred.status_is_error, "{centred:?}");
    assert_eq!(centred.center_message_text, "Could not open it");
}

#[test]
fn a_late_failure_is_tinted_on_an_idle_line_and_never_replaces_a_message() {
    // New test (UI finding 74): both sink traits of the real `SinkLog` keep the failure level.
    use pr_app::coordinators::traits::{IDuplicateCleanupSink, IFileActionSink};
    let mut env = MainEnv::new();
    env.vm
        .replay_sink_calls_for_tests(|sink| IFileActionSink::set_failure_status(sink, "action failed"));
    assert!(env.vm.overlay_model().status_is_error);
    env.vm.set_status_text("");
    env.vm
        .replay_sink_calls_for_tests(|sink| IDuplicateCleanupSink::set_failure_status(sink, "check failed"));
    assert!(env.vm.overlay_model().status_is_error);

    env.vm.set_status_text("busy loading");
    env.vm
        .replay_sink_calls_for_tests(|sink| IFileActionSink::show_late_failure_status(sink, "late"));
    assert_eq!(env.vm.status_text(), "busy loading");
    assert!(!env.vm.overlay_model().status_is_error);

    for duplicate in [false, true] {
        env.vm.set_status_text("");
        env.vm.replay_sink_calls_for_tests(|sink| {
            if duplicate {
                IDuplicateCleanupSink::show_late_failure_status(sink, "late");
            } else {
                IFileActionSink::show_late_failure_status(sink, "late");
            }
        });
        assert_eq!(env.vm.status_text(), "late");
        assert!(env.vm.overlay_model().status_is_error, "duplicate {duplicate}");
    }
}

// ---- UI finding 101 (Rust only, P-493): the "journal not saved" warning is latched on the status line ------------------------

/// Latches the warning through the real recorder, as a coordinator does.
fn note_journal(env: &mut MainEnv, duplicate: bool) -> pr_app::viewmodels::main::ChangeSet {
    use pr_app::coordinators::traits::{IDuplicateCleanupSink, IFileActionSink};
    env.vm.replay_sink_calls_for_tests(|sink| {
        if duplicate {
            IDuplicateCleanupSink::note_journal_not_saved(sink);
        } else {
            IFileActionSink::note_journal_not_saved(sink);
        }
    })
}

#[test]
fn the_journal_warning_follows_every_later_status_until_the_user_navigates() {
    use pr_app::coordinators::traits::IFileActionSink;
    use pr_app::viewmodels::main::state::MainProperty;
    for duplicate in [false, true] {
        let mut env = MainEnv::new();
        let (folder, _) = env.images("journal_latch", &["a.png", "b.png", "c.png"]);
        env.open(&folder);
        let warning = env.text("status.actionJournalNotSaved");

        let changes = note_journal(&mut env, duplicate);
        for property in [
            MainProperty::StatusText,
            MainProperty::StatusNeedsAttention,
            MainProperty::IsStatusPanelVisible,
        ] {
            assert!(changes.main.contains(property), "{property:?}");
        }
        env.vm
            .replay_sink_calls_for_tests(|sink| IFileActionSink::set_status_text(sink, "Moved a.png"));
        let model = env.vm.overlay_model();
        assert_eq!(model.status_text, format!("Moved a.png {warning}"));
        assert!(model.status_is_error && model.status_wraps, "{model:?}");
        assert!(env.vm.status_needs_attention());

        // A line that already carries the warning does not repeat it; a dropped late failure does not lose it.
        let both = format!("Copied a.png. {warning}");
        env.vm.set_failure_status(&both);
        assert_eq!(env.vm.status_text(), both);
        env.vm
            .replay_sink_calls_for_tests(|sink| IFileActionSink::show_late_failure_status(sink, &warning));
        assert_eq!(env.vm.status_text(), both);

        // A new folder open (`start_load`, `FolderPresent`) keeps it; the next photo and Skip dismiss it.
        env.open(&folder);
        assert!(env.vm.status_text().ends_with(&warning), "{}", env.vm.status_text());
        env.vm.next();
        env.settle();
        assert!(!env.vm.status_text().contains(&warning));
        assert!(!env.vm.overlay_model().status_is_error);

        note_journal(&mut env, duplicate);
        env.vm.skip();
        env.settle();
        assert!(!env.vm.status_text().contains(&warning));
    }
}

#[test]
fn the_journal_warning_shows_with_file_info_off_and_on_an_empty_canvas() {
    let mut env = MainEnv::new();
    env.update_settings(|settings| settings.show_info_overlay = false);
    let (folder, _) = env.images("journal_hidden_info", &["a.png"]);
    env.open(&folder);
    assert!(!env.vm.overlay_model().file_info_visible);
    note_journal(&mut env, false);
    let model = env.vm.overlay_model();
    assert!(model.file_info_visible && model.status_panel_visible, "{model:?}");

    let mut empty = MainEnv::new();
    note_journal(&mut empty, false);
    let model = empty.vm.overlay_model();
    let warning = empty.text("status.actionJournalNotSaved");
    assert_eq!(model.status_text, warning);
    assert_eq!(model.center_message_text, warning);

    empty.format.use_language(true);
    let vietnamese = empty.vm.status_text();
    assert_eq!(
        vietnamese,
        support::presenter_fakes::FormatFixture::vietnamese()
            .ctx()
            .texts
            .get("status.actionJournalNotSaved")
    );
    assert_ne!(vietnamese, warning);
}
