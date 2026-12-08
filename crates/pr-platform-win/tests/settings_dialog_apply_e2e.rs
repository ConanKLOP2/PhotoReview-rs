//! Settings Save/Apply on a real window with config isolated under TempRoot (W8-19l).
#[path = "common/dialogs_dialog_fixture.rs"]
mod desktop;
#[path = "common/settings_dialog_fixture.rs"]
mod fixture;
use pr_platform_win::dialogs::settings::dialog::{SettingsDialog, frame::APPLY_ID};

#[test]
#[ignore = "native: needs desktop"]
fn worker_post_runs_on_the_ui_thread_and_posts_after_close_are_dropped() {
    desktop::on_sta(|| {
        use pr_platform_win::dialogs::settings::{
            context::SettingsPageHost,
            dialog::{frame::WM_APP_QUEUE, host::PageHost},
        };
        let _styles = desktop::activate_visual_styles();
        let d = fixture::dialog();
        let host = PageHost::new(std::rc::Rc::downgrade(d.content()));
        let retained = std::cell::RefCell::new(None);
        let observed = std::sync::Arc::new(std::sync::Mutex::new(None));
        let ui = std::thread::current().id();
        let ready = |d: &SettingsDialog| {
            let poster = host.ui_post();
            let seen = observed.clone();
            let worker_poster = poster.clone();
            std::thread::spawn(move || {
                worker_poster.post(Box::new(move |_| {
                    *seen.lock().unwrap() = Some(std::thread::current().id());
                }))
            })
            .join()
            .unwrap();
            assert!(observed.lock().unwrap().is_none());
            // SAFETY: integer-only queue wake to this test's own dialog; queued work is owned by the WindowPoster.
            unsafe {
                pr_platform_win::win32::dialog_native::user32::send_message(d.hwnd(), WM_APP_QUEUE, 0, 0);
            }
            assert_eq!(*observed.lock().unwrap(), Some(ui));
            *retained.borrow_mut() = Some(poster);
            d.close();
        };
        assert_eq!(d.show_modal(0, Some(&ready), None).unwrap(), 2);
        // Close requests end the modal loop; cleanup happens when show_modal returns.
        assert_eq!(host.hwnd(), 0);
        assert_eq!(host.control_text(1), "");
        assert_eq!(host.combo_selected_index(1), -1);
        retained
            .borrow()
            .as_ref()
            .unwrap()
            .post(Box::new(|_| panic!("post after close executed")));
    });
}

// C#: Apply_SavesAndStaysOpen_AndASubsequentCancelStillReportsSaved;
// AMandatoryBoxEmptied_IsRefusedAtSave_WithTheInvalidShortcutMessage.
#[test]
#[ignore = "native: needs desktop"]
fn invalid_shortcut_writes_nothing_then_apply_persists_and_cancel_keeps_saved_state() {
    desktop::on_sta(|| {
        use pr_core::{
            abstractions::{NullLog, SystemClock},
            app_paths::AppPaths,
            io::physical::PhysicalFileSystem,
            settings::{app_settings::EnglishSettingsTexts, store::SettingsStore},
        };
        use std::{rc::Rc, sync::Arc};
        let _styles = desktop::activate_visual_styles();
        let root = pr_test_support::TempRoot::new("settings-native-save");
        let paths = AppPaths::new(root.path(), None, false);
        let store = Arc::new(SettingsStore::new(
            paths.clone(),
            Arc::new(PhysicalFileSystem),
            Arc::new(NullLog),
            Arc::new(SystemClock),
            Arc::new(EnglishSettingsTexts),
        ));
        let warnings = Rc::new(fixture::Warnings::default());
        let mut args = fixture::args();
        args.current.logging_enabled = true;
        args.presenter.store = Some(store);
        args.options.warnings = Some(warnings.clone());
        let dialog = SettingsDialog::new(args).unwrap();
        let ready = |d: &SettingsDialog| {
            d.activate_page(4, false, true);
            d.set_control_text(5006, "");
            assert!(!d.try_save_all());
            assert!(!d.saved());
            assert!(!paths.config_file.exists());
            assert_eq!(warnings.0.borrow().len(), 1);
            assert_eq!(warnings.0.borrow()[0].0, pr_l10n::tr::dialog_settings_invalid_title());
            assert!(!warnings.0.borrow()[0].1.is_empty());
            assert!(!d.is_closed());
            d.set_control_text(5006, "Right");
            desktop::command(d.native(), APPLY_ID, 0);
            assert!(d.saved());
            assert!(!d.is_closed());
            let saved: serde_json::Value =
                serde_json::from_str(&std::fs::read_to_string(&paths.config_file).unwrap()).unwrap();
            assert_eq!(saved["LoggingEnabled"], true); // Unvisited General page survives Save.
            assert_eq!(saved["Shortcuts"]["Next"], "Right");
            d.close();
        };
        assert_eq!(dialog.show_modal(0, Some(&ready), None).unwrap(), 2);
        assert!(dialog.saved());
        assert!(paths.config_file.is_file());
    });
}

// UI finding 59 (Rust only): a key box shows the name printed on the key and keeps the stored name for Save.
#[test]
#[ignore = "native: needs desktop"]
fn key_boxes_show_readable_names_and_save_the_stored_ones() {
    desktop::on_sta(|| {
        use pr_core::{
            abstractions::{NullLog, SystemClock},
            app_paths::AppPaths,
            io::physical::PhysicalFileSystem,
            settings::{app_settings::EnglishSettingsTexts, store::SettingsStore},
        };
        use pr_platform_win::win32::{dialog_native::user32, messages::WM_KEYDOWN};
        use std::{rc::Rc, sync::Arc};
        let _styles = desktop::activate_visual_styles();
        let root = pr_test_support::TempRoot::new("settings-native-key-names");
        let paths = AppPaths::new(root.path(), None, false);
        let store = Arc::new(SettingsStore::new(
            paths.clone(),
            Arc::new(PhysicalFileSystem),
            Arc::new(NullLog),
            Arc::new(SystemClock),
            Arc::new(EnglishSettingsTexts),
        ));
        let warnings = Rc::new(fixture::Warnings::default());
        let mut args = fixture::args();
        args.current.shortcuts.zoom_actual_size = "D1".to_owned();
        args.presenter.store = Some(store);
        args.options.warnings = Some(warnings.clone());
        let dialog = SettingsDialog::new(args).unwrap();
        let ready = |d: &SettingsDialog| {
            d.activate_page(4, false, true);
            let boxes: Vec<i32> = (5000..5400).filter(|id| d.content().is_key_box_id(*id)).collect();
            assert_eq!(boxes.len(), 29);
            let (next, actual) = (boxes[0], boxes[10]);
            let shown = |id| desktop::text_of(d.native().item(id));
            let press = |id, vk: usize| {
                // SAFETY: WM_KEYDOWN carries only integers to a live key box of this test's own dialog.
                unsafe { user32::send_message(d.native().item(id), WM_KEYDOWN, vk, 1) };
            };
            let saved_shortcuts = || {
                let json: serde_json::Value =
                    serde_json::from_str(&std::fs::read_to_string(&paths.config_file).unwrap()).unwrap();
                json["Shortcuts"].clone()
            };
            assert_eq!((shown(actual).as_str(), d.control_text(actual).as_str()), ("1", "D1"));

            // Save with the boxes untouched: the label must never reach the file.
            assert!(d.try_save_all(), "{:?}", warnings.0.borrow());
            assert_eq!(saved_shortcuts()["ZoomActualSize"], "D1");

            press(next, 0x31);
            assert_eq!((shown(next).as_str(), d.control_text(next).as_str()), ("1", "D1"));
            assert!(shown(actual - 1).starts_with('\u{26A0}'), "{}", shown(actual - 1));
            assert!(!d.try_save_all());
            let message = warnings.0.borrow().last().unwrap().1.clone();
            assert!(message.contains("Key 1 "), "{message}");

            press(next, 0xBB);
            assert_eq!(
                (shown(next).as_str(), d.control_text(next).as_str()),
                ("Main +", "OemPlus")
            );

            desktop::command(d.native(), actual + 1, 0);
            assert_eq!((shown(actual).as_str(), d.control_text(actual).as_str()), ("", ""));

            let reset = (5000..5400)
                .find(|id| shown(*id) == pr_l10n::tr::settings_shortcuts_reset_keys())
                .expect("restore default keys button");
            desktop::command(d.native(), reset, 0);
            assert_eq!(
                (shown(next).as_str(), d.control_text(next).as_str()),
                ("Right", "Right")
            );
            press(actual, 0x31);
            assert!(d.try_save_all(), "{:?}", warnings.0.borrow());
            let after = saved_shortcuts();
            assert_eq!(after["ZoomActualSize"], "D1");
            assert_eq!(after["Next"], "Right");
            d.close();
        };
        assert_eq!(dialog.show_modal(0, Some(&ready), None).unwrap(), 2);
    });
}
