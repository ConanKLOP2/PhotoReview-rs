//! Rust-only: `workspace.json` (ADR-D-2026-12-24).

use std::io;

use pr_core::io::physical::PhysicalFileSystem;
use pr_core::settings::workspace_settings::{
    LayoutChoice, PanelFlags, WORKSPACE_FILE_NAME, WorkspaceSettings, load, parse_text, save, to_text,
};
use pr_test_support::TempRoot;

fn workspace() -> WorkspaceSettings {
    WorkspaceSettings {
        layout: LayoutChoice::Workspace,
        ..WorkspaceSettings::default()
    }
}

#[test]
fn to_text_of_the_default_is_the_documented_json() {
    assert_eq!(
        to_text(&WorkspaceSettings::default()),
        r#"{"version":1,"layout":"classic","panels":{"top":true,"left":true,"right":true,"film":true},"cell":180}"#
    );
}

#[test]
fn save_then_load_round_trips_and_a_missing_file_is_the_default() {
    let root = TempRoot::new("workspace-roundtrip");
    let path = root.path().join("sub").join(WORKSPACE_FILE_NAME);
    let fs = PhysicalFileSystem;
    assert_eq!(load(&fs, &path), WorkspaceSettings::default());

    let all = PanelFlags::default();
    for panels in [
        PanelFlags { top: false, ..all },
        PanelFlags { left: false, ..all },
        PanelFlags { right: false, ..all },
        PanelFlags { film: false, ..all },
    ] {
        let value = WorkspaceSettings {
            panels,
            cell_dip: 200,
            ..workspace()
        };
        save(&fs, &path, &value).expect("save");
        assert_eq!(load(&fs, &path), value);
    }
}

#[test]
fn damaged_text_gives_the_defaults() {
    for bad in [
        "",
        "not json",
        "[]",
        "null",
        r#"{"layout":"workspace""#,
        r#"{"layout":"neon"}"#,
        r#"{"layout":5}"#,
        r#"{"layout":"workspace","panels":3}"#,
        r#"{"layout":"workspace","panels":{"left":"no"}}"#,
        r#"{"layout":"workspace","cell":-1}"#,
        r#"{"layout":"workspace","cell":180.5}"#,
        r#"{"layout":"workspace","cell":"180"}"#,
        r#"{"layout":"workspace","version":"1"}"#,
        r#"{"layout":"workspace","version":2}"#,
    ] {
        assert_eq!(parse_text(bad), WorkspaceSettings::default(), "{bad}");
    }
}

#[test]
fn missing_fields_take_their_default_and_a_bom_is_accepted() {
    assert_eq!(parse_text("{}"), WorkspaceSettings::default());
    assert_eq!(
        parse_text("\u{feff}{\"layout\":\"Workspace\",\"panels\":{\"right\":false},\"other\":1}"),
        WorkspaceSettings {
            panels: PanelFlags {
                right: false,
                ..PanelFlags::default()
            },
            ..workspace()
        }
    );
}

#[test]
fn cell_is_clamped_to_120_and_280() {
    for (stored, expected) in [
        (0, 120),
        (119, 120),
        (120, 120),
        (280, 280),
        (281, 280),
        (u64::MAX, 280),
    ] {
        assert_eq!(
            parse_text(&format!("{{\"cell\":{stored}}}")).cell_dip,
            expected,
            "{stored}"
        );
    }
    for (value, expected) in [(0, "\"cell\":120}"), (u16::MAX, "\"cell\":280}")] {
        let text = to_text(&WorkspaceSettings {
            cell_dip: value,
            ..workspace()
        });
        assert!(text.ends_with(expected), "{text}");
    }
}

#[test]
fn a_newer_version_reads_as_defaults_and_is_never_overwritten() {
    let root = TempRoot::new("workspace-newer");
    let path = root.path().join(WORKSPACE_FILE_NAME);
    let newer = "\u{feff}{\"version\":2,\"layout\":\"workspace\",\"new\":true}";
    std::fs::write(&path, newer).expect("write");
    let fs = PhysicalFileSystem;

    assert_eq!(load(&fs, &path), WorkspaceSettings::default());
    let error = save(&fs, &path, &workspace()).expect_err("must refuse");
    assert_eq!(error.kind(), io::ErrorKind::PermissionDenied);
    assert_eq!(std::fs::read_to_string(&path).expect("read"), newer);
}

#[test]
fn a_damaged_file_is_overwritten_by_save() {
    let root = TempRoot::new("workspace-damaged");
    let path = root.path().join(WORKSPACE_FILE_NAME);
    std::fs::write(&path, "{broken").expect("write");
    let fs = PhysicalFileSystem;

    save(&fs, &path, &workspace()).expect("save");
    assert_eq!(load(&fs, &path), workspace());
}

#[test]
fn save_cpu_and_ram_is_written_only_while_on_and_round_trips() {
    let on = WorkspaceSettings {
        save_cpu_and_ram: true,
        ..workspace()
    };
    let text = to_text(&on);
    assert!(text.ends_with(r#","cell":180,"saveCpuAndRam":true}"#), "{text}");
    assert_eq!(parse_text(&text), on);
    assert!(!to_text(&workspace()).contains("saveCpuAndRam"));
}

#[test]
fn a_save_cpu_and_ram_of_another_type_is_off_and_keeps_the_layout() {
    for bad in [r#""true""#, "1", "null", "{}"] {
        let parsed = parse_text(&format!("{{\"layout\":\"workspace\",\"saveCpuAndRam\":{bad}}}"));
        assert_eq!(parsed, workspace(), "{bad}");
    }
}
