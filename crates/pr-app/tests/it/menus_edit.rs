//! The "Quick edit" submenu (`docs/LIGHTROOM-PLAN.md`, E5). Rust-only, no C# counterpart.

use pr_app::coordinators::merge::{MergeOptions, OutputSize};
use pr_app::input::shortcut_router::{RouteState, WorkspaceKeys};
use pr_app::menus::edit::{self, EditAction, EditMenu, EditMenuState, MergeAction, MergeMenuState, SettingsXmpMenu};
use pr_app::menus::library::MAX_VALUES;
use pr_app::menus::model::MenuItemModel;
use pr_core::edit::preset::{Preset, PresetValues};
use pr_core::settings::app_settings::AppSettings;

fn preset(name: &str, exposure: i32) -> Preset {
    Preset {
        name: name.to_owned(),
        values: PresetValues {
            exposure,
            ..PresetValues::default()
        },
    }
}

fn state(language: &str, editing: bool) -> EditMenuState {
    EditMenuState {
        language: language.to_owned(),
        photo: "1.jpg".to_owned(),
        folder_epoch: 1,
        editing,
        ready: editing,
        can_paste: false,
        lens_paste: false,
        presets_enabled: true,
        presets: vec![preset("Warm", 20), preset("Dark", -30)],
        merge: None,
        settings_xmp: None,
    }
}

fn all(items: &[MenuItemModel]) -> Vec<&MenuItemModel> {
    items
        .iter()
        .flat_map(|entry| std::iter::once(entry).chain(all(&entry.children)))
        .collect()
}

fn find<'a>(menu: &'a EditMenu, id: &str) -> Option<&'a MenuItemModel> {
    all(&menu.items).into_iter().find(|entry| entry.id == id)
}

fn build(state: &EditMenuState) -> EditMenu {
    edit::entries(state, &AppSettings::default(), RouteState::new(false, true))
}

#[test]
fn with_photos_selected_paste_and_the_presets_are_offered_outside_edit_mode() {
    let menu = build(&EditMenuState {
        ready: true,
        can_paste: true,
        ..state("en", false)
    });

    assert_eq!(menu.action("QuickEdit.Paste"), Some(&EditAction::Paste));
    assert!(find(&menu, "QuickEdit.Apply.1").expect("preset").is_enabled);
    for id in ["QuickEdit.Copy", "QuickEdit.SavePreset", "QuickEdit.RotateLeft"] {
        assert_eq!(menu.action(id), None, "{id}");
    }
}

#[test]
fn outside_edit_mode_only_the_toggle_is_listed() {
    let menu = build(&state("en", false));

    let ids: Vec<&str> = all(&menu.items).iter().map(|entry| entry.id.as_str()).collect();
    assert_eq!(ids, ["Separator.QuickEdit", "QuickEdit", "QuickEdit.Mode"]);
    let mode = find(&menu, "QuickEdit.Mode").expect("mode");
    assert_eq!(mode.shortcut_text.as_deref(), Some("E"));
    assert!(!mode.is_checked);
    assert_eq!(menu.action("QuickEdit.Mode"), Some(&EditAction::Toggle));
    assert_eq!(menu.action("QuickEdit.Copy"), None);
}

#[test]
fn the_entries_are_enabled_by_ready_and_can_paste() {
    for (language, title, copy, paste, save, apply) in [
        (
            "en",
            "Quick edit",
            "Copy edit settings",
            "Paste edit settings",
            "Save as preset…",
            "Apply preset",
        ),
        (
            "vi",
            "Chỉnh nhanh",
            "Sao chép thông số chỉnh",
            "Dán thông số chỉnh",
            "Lưu thành mẫu…",
            "Áp dụng mẫu",
        ),
    ] {
        let menu = build(&state(language, true));
        for (id, text, enabled) in [
            ("QuickEdit", title, true),
            ("QuickEdit.Copy", copy, true),
            ("QuickEdit.Paste", paste, false),
            ("QuickEdit.SavePreset", save, true),
            ("QuickEdit.Apply", apply, true),
        ] {
            let entry = find(&menu, id).expect(id);
            assert_eq!((entry.text.as_str(), entry.is_enabled), (text, enabled), "{id}");
        }
        assert!(find(&menu, "QuickEdit.Mode").expect("mode").is_checked);
    }

    let mut reading = state("en", true);
    reading.ready = false;
    reading.can_paste = true;
    let menu = build(&reading);
    assert!(!find(&menu, "QuickEdit.Copy").expect("copy").is_enabled);
    assert!(!find(&menu, "QuickEdit.SavePreset").expect("save").is_enabled);
    assert!(!find(&menu, "QuickEdit.Apply.0").expect("apply").is_enabled);
    assert!(find(&menu, "QuickEdit.Paste").expect("paste").is_enabled);
}

#[test]
fn paste_crop_and_straighten_is_enabled_as_paste_is() {
    for can_paste in [false, true] {
        let menu = build(&EditMenuState {
            can_paste,
            ..state("en", true)
        });
        let entry = find(&menu, "QuickEdit.PasteGeometry").expect("entry");
        assert_eq!(entry.is_enabled, can_paste);
        assert_eq!(menu.action("QuickEdit.PasteGeometry"), Some(&EditAction::PasteGeometry));
    }
}

#[test]
fn each_preset_can_be_updated_renamed_and_deleted_from_the_menu() {
    let menu = build(&state("en", true));

    assert_eq!(find(&menu, "QuickEdit.Presets.1").expect("dark").text, "Dark");
    let dark = preset("Dark", -30);
    for (id, action) in [
        ("QuickEdit.Presets.1.Update", EditAction::UpdatePreset(dark.clone())),
        ("QuickEdit.Presets.1.Rename", EditAction::RenamePreset(dark.clone())),
        ("QuickEdit.Presets.1.Delete", EditAction::DeletePreset(dark.clone())),
    ] {
        assert_eq!(menu.action(id), Some(&action), "{id}");
    }
    assert_eq!(find(&build(&state("en", false)), "QuickEdit.Presets"), None);
}

#[test]
fn edit_mode_offers_both_quarter_turns() {
    for (language, left, right) in [("en", "Rotate left", "Rotate right"), ("vi", "Xoay trái", "Xoay phải")] {
        let menu = build(&state(language, true));
        for (id, text, turns) in [("QuickEdit.RotateLeft", left, -1), ("QuickEdit.RotateRight", right, 1)] {
            let entry = find(&menu, id).expect(id);
            assert_eq!((entry.text.as_str(), entry.is_enabled), (text, true), "{id}");
            assert_eq!(menu.action(id), Some(&EditAction::Turn(turns)));
        }
    }
}

#[test]
fn preset_entries_carry_their_values_and_a_long_list_is_cut() {
    let menu = build(&state("en", true));
    assert_eq!(find(&menu, "QuickEdit.Apply.1").expect("dark").text, "Dark");
    assert_eq!(
        menu.action("QuickEdit.Apply.1"),
        Some(&EditAction::ApplyPreset(preset("Dark", -30).values))
    );

    let mut none = state("en", true);
    none.presets.clear();
    assert_eq!(find(&build(&none), "QuickEdit.Apply"), None);

    let mut without_store = state("en", true);
    without_store.presets_enabled = false;
    let menu = build(&without_store);
    assert_eq!(find(&menu, "QuickEdit.SavePreset"), None);
    assert_eq!(find(&menu, "QuickEdit.Apply"), None);

    let mut many = state("en", true);
    many.presets = (0..MAX_VALUES + 3).map(|at| preset(&format!("P{at}"), 0)).collect();
    let menu = build(&many);
    let apply = find(&menu, "QuickEdit.Apply").expect("apply");
    assert_eq!(apply.children.len(), MAX_VALUES + 1);
    let more = find(&menu, "QuickEdit.Apply.More").expect("more");
    assert!(!more.is_enabled);
    assert_eq!(more.text, "3 more not listed");
}

#[test]
fn the_key_is_not_shown_when_the_user_bound_it() {
    let mut settings = AppSettings::default();
    settings.shortcuts.next = "E".to_owned();

    let menu = edit::entries(&state("en", false), &settings, RouteState::new(false, true));

    assert_eq!(find(&menu, "QuickEdit.Mode").expect("mode").shortcut_text, None);
}

/// The shortcut text of the mode entry under the workspace keys `keys`.
fn workspace_hint(editing: bool, keys: WorkspaceKeys, settings: &AppSettings) -> Option<String> {
    let mut route = RouteState::new(false, true);
    route.workspace = keys;
    let menu = edit::entries(&state("en", editing), settings, route);
    find(&menu, "QuickEdit.Mode").expect("mode").shortcut_text.clone()
}

#[test]
fn in_the_workspace_the_key_is_the_one_that_works_there() {
    let settings = AppSettings::default();
    for keys in [WorkspaceKeys::Loupe, WorkspaceKeys::Compare, WorkspaceKeys::Survey] {
        assert_eq!(workspace_hint(false, keys, &settings).as_deref(), Some("D"), "{keys:?}");
    }
    assert_eq!(
        workspace_hint(true, WorkspaceKeys::Develop, &settings).as_deref(),
        Some("E")
    );
}

#[test]
fn in_the_workspace_a_key_the_user_bound_is_not_shown() {
    let mut settings = AppSettings::default();
    settings.shortcuts.next = "D".to_owned();
    assert_eq!(workspace_hint(false, WorkspaceKeys::Loupe, &settings), None);

    settings.shortcuts.next = "E".to_owned();
    assert_eq!(workspace_hint(true, WorkspaceKeys::Develop, &settings), None);
}

#[test]
fn the_blend_entries_follow_their_state_and_options() {
    let menu = build(&EditMenuState {
        merge: Some(MergeMenuState {
            can_run: true,
            can_join: true,
            can_hdr: true,
            running: false,
            joining: false,
            merging_hdr: false,
            options: MergeOptions::default(),
        }),
        ..state("en", false)
    });

    let enabled = |id: &str| find(&menu, id).expect(id).is_enabled;
    let checked = |id: &str| find(&menu, id).expect(id).is_checked;
    assert!(enabled("QuickEdit.Merge.Run"));
    assert!(!enabled("QuickEdit.Merge.Cancel"));
    assert!(checked("QuickEdit.Merge.Align"));
    assert!(!checked("QuickEdit.Merge.ReduceMoving"));
    assert!(checked("QuickEdit.Merge.Size.40"));
    assert!(!checked("QuickEdit.Merge.Size.16"));
    assert!(checked("QuickEdit.Merge.Quality.92"));
    assert!(enabled("QuickEdit.Hdr.Run"));
    assert!(!enabled("QuickEdit.Hdr.Cancel"));
    assert!(enabled("QuickEdit.Pano.Run"));
    assert!(!enabled("QuickEdit.Pano.Cancel"));
    assert!(checked("QuickEdit.Pano.Trim"));
    assert!(checked("QuickEdit.Pano.Size.40"));
    assert!(checked("QuickEdit.Pano.Quality.92"));
    for (id, action) in [
        ("QuickEdit.Merge.Run", MergeAction::Run),
        ("QuickEdit.Merge.Cancel", MergeAction::Cancel),
        ("QuickEdit.Merge.Align", MergeAction::Align),
        ("QuickEdit.Merge.ReduceMoving", MergeAction::ReduceMoving),
        ("QuickEdit.Merge.Size.16", MergeAction::Size(OutputSize::Megapixels16)),
        ("QuickEdit.Merge.Quality.75", MergeAction::Quality(75)),
        ("QuickEdit.Hdr.Run", MergeAction::Hdr),
        ("QuickEdit.Hdr.Cancel", MergeAction::Cancel),
        ("QuickEdit.Hdr.Align", MergeAction::Align),
        ("QuickEdit.Hdr.ReduceMoving", MergeAction::ReduceMoving),
        ("QuickEdit.Pano.Run", MergeAction::Panorama),
        ("QuickEdit.Pano.Cancel", MergeAction::Cancel),
        ("QuickEdit.Pano.Trim", MergeAction::Trim),
        ("QuickEdit.Pano.Size.16", MergeAction::Size(OutputSize::Megapixels16)),
        ("QuickEdit.Pano.Quality.75", MergeAction::Quality(75)),
    ] {
        assert_eq!(menu.action(id), Some(&EditAction::Merge(action)), "{id}");
    }
}

#[test]
fn paste_lens_correction_follows_paste_where_it_is_offered() {
    for (language, text) in [("en", "Paste lens correction"), ("vi", "Dán hiệu chỉnh ống kính")] {
        for (editing, can_paste) in [(true, true), (true, false), (false, true)] {
            let menu = build(&EditMenuState {
                ready: true,
                can_paste,
                lens_paste: true,
                ..state(language, editing)
            });
            let entry = find(&menu, "QuickEdit.PasteLens").expect("entry");
            assert_eq!((entry.text.as_str(), entry.is_enabled), (text, can_paste), "{editing}");
            assert_eq!(menu.action("QuickEdit.PasteLens"), Some(&EditAction::PasteLens));
        }
    }
    // The Classic layout.
    assert_eq!(find(&build(&state("en", true)), "QuickEdit.PasteLens"), None);
}

#[test]
fn the_settings_entries_are_the_switch_and_with_it_on_the_two_commands() {
    for (language, on, expected) in [
        ("en", false, vec!["Allow saving settings to XMP"]),
        (
            "vi",
            true,
            vec![
                "Cho phép lưu thông số vào XMP",
                "Lưu thông số vào XMP…",
                "Gỡ thông số đã lưu",
            ],
        ),
    ] {
        let menu = build(&EditMenuState {
            settings_xmp: Some(SettingsXmpMenu { on, can_save: false }),
            ..state(language, false)
        });

        let texts: Vec<&str> = all(&menu.items)
            .iter()
            .filter(|entry| entry.id.starts_with("QuickEdit.Xmp."))
            .map(|entry| entry.text.as_str())
            .collect();
        assert_eq!(texts, expected);
        assert_eq!(
            menu.action("QuickEdit.Xmp.Switch"),
            Some(&EditAction::ToggleSettingsXmp)
        );
        assert_eq!(find(&menu, "QuickEdit.Xmp.Switch").expect("switch").is_checked, on);
        if on {
            assert!(!find(&menu, "QuickEdit.Xmp.Save").expect("save").is_enabled);
            assert_eq!(
                menu.action("QuickEdit.Xmp.Remove"),
                Some(&EditAction::RemoveSettingsXmp)
            );
        }
    }
}
