//! Rust-only: `workspace.json` (ADR-D-2026-12-24).

use std::io;

use pr_core::io::physical::PhysicalFileSystem;
use pr_core::settings::workspace_settings::{
    ClosedSections, LayoutChoice, PanelFlags, WORKSPACE_FILE_NAME, WorkspaceSettings, load, parse_text, save, to_text,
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

#[test]
fn closed_sections_are_written_in_table_order_and_round_trip() {
    let root = TempRoot::new("workspace-closed");
    let path = root.path().join(WORKSPACE_FILE_NAME);
    let fs = PhysicalFileSystem;
    let value = WorkspaceSettings {
        closed: Some(ClosedSections::from_names(["keywords", "curve", "navigator"])),
        ..workspace()
    };
    let text = to_text(&value);
    assert!(
        text.ends_with(r#","cell":180,"known":35,"closed":["navigator","curve","keywords"]}"#),
        "{text}"
    );
    save(&fs, &path, &value).expect("save");
    assert_eq!(load(&fs, &path), value);

    // Every section open is not the same as never chosen.
    let none = WorkspaceSettings {
        closed: Some(ClosedSections::default()),
        ..workspace()
    };
    assert!(to_text(&none).ends_with(r#","closed":[]}"#));
    assert_eq!(parse_text(&to_text(&none)), none);
}

#[test]
fn unknown_names_and_damaged_closed_values_keep_the_other_fields() {
    let parse = |closed: &str| parse_text(&format!("{{\"layout\":\"workspace\",\"closed\":{closed}}}"));
    let history = WorkspaceSettings {
        closed: Some(ClosedSections::from_names([
            "history",
            "analysis",
            "bursts",
            "places",
            "people",
            "proof",
            "calibration",
        ])),
        ..workspace()
    };
    assert_eq!(parse(r#"["later","history",5,null,["curve"],"History"]"#), history);
    for bad in [r#""curve""#, "7", "true", "null", "{}"] {
        assert_eq!(parse(bad), workspace(), "{bad}");
    }
}

#[test]
fn a_section_newer_than_the_stored_list_starts_closed() {
    let parse = |known: &str| {
        let text = format!(r#"{{"layout":"workspace",{known}"closed":["curve"]}}"#);
        parse_text(&text).closed.expect("stored")
    };
    // Written before the list told what it knew, or a marker that is no number.
    for old in ["", r#""known":29,"#, r#""known":"30","#] {
        assert_eq!(
            parse(old),
            ClosedSections::from_names([
                "curve",
                "analysis",
                "bursts",
                "places",
                "people",
                "proof",
                "calibration"
            ]),
            "{old}"
        );
    }
    // A writer that had a section left it open.
    assert_eq!(
        parse(r#""known":30,"#),
        ClosedSections::from_names(["curve", "bursts", "places", "people", "proof", "calibration"])
    );
    assert_eq!(
        parse(r#""known":31,"#),
        ClosedSections::from_names(["curve", "places", "people", "proof", "calibration"])
    );
    assert_eq!(parse(r#""known":35,"#), ClosedSections::from_names(["curve"]));
    assert_eq!(parse(r#""known":99,"#), ClosedSections::from_names(["curve"]));
}

#[test]
fn a_file_without_closed_sections_is_written_as_it_was() {
    let old = r#"{"version":1,"layout":"workspace","panels":{"top":true,"left":false,"right":true,"film":true},"cell":200,"saveCpuAndRam":true}"#;
    let parsed = parse_text(old);
    assert_eq!(parsed.closed, None);
    assert_eq!(to_text(&parsed), old);
}

#[test]
fn a_new_install_starts_with_the_rarely_used_sections_closed() {
    let names: Vec<&str> = ClosedSections::initial().names().collect();
    assert_eq!(
        names,
        [
            "curve",
            "mix",
            "grading",
            "lens",
            "geometry",
            "perspective",
            "models",
            "assistant",
            "analysis",
            "bursts",
            "places",
            "people",
            "proof",
            "calibration"
        ]
    );
    assert!(ClosedSections::initial().contains("lens"));
    assert!(!ClosedSections::initial().contains("develop"));
}

#[test]
fn basic_mode_is_written_only_when_on_and_an_older_file_loads_with_it_off() {
    assert!(!to_text(&WorkspaceSettings::default()).contains("basicMode"));
    assert!(!parse_text(r#"{"version":1,"layout":"workspace"}"#).basic_mode);
    let on = WorkspaceSettings {
        layout: LayoutChoice::Workspace,
        basic_mode: true,
        ..WorkspaceSettings::default()
    };
    assert_eq!(parse_text(&to_text(&on)), on);
    // A value of another type is off and leaves the rest alone.
    let damaged = parse_text(r#"{"version":1,"layout":"workspace","basicMode":"yes"}"#);
    assert_eq!(damaged.layout, LayoutChoice::Workspace);
    assert!(!damaged.basic_mode);
}
