use std::io;

use pr_core::io::physical::PhysicalFileSystem;
use pr_core::settings::colour_settings::{
    ColourSettings, MonitorManagement, RenderingIntent, load, parse_text, save, to_text,
};
use pr_test_support::TempRoot;

fn changed() -> ColourSettings {
    ColourSettings {
        monitor_management: MonitorManagement::Auto,
        proof_profile: Some(r"C:\profiles\printer.icc".to_owned()),
        intent: RenderingIntent::Perceptual,
        black_point: false,
        simulate_paper: true,
        warn_gamut: true,
    }
}

#[test]
fn defaults_manage_nothing_and_compensate_the_black_point() {
    let settings = ColourSettings::default();
    assert_eq!(settings.monitor_management, MonitorManagement::Off);
    assert_eq!(settings.intent, RenderingIntent::Relative);
    assert!(settings.black_point);
    assert!(!settings.simulate_paper);
    assert!(!settings.warn_gamut);
    assert_eq!(settings.proof_profile, None);
}

#[test]
fn save_then_load_gives_the_same_settings() {
    let root = TempRoot::new("colour-settings");
    let fs = PhysicalFileSystem;
    let path = root.join("sub").join("colour-settings.json");
    assert_eq!(load(&fs, &path), ColourSettings::default());
    save(&fs, &path, &changed()).expect("save");
    assert_eq!(load(&fs, &path), changed());
}

#[test]
fn every_intent_round_trips() {
    for intent in [
        RenderingIntent::Perceptual,
        RenderingIntent::Relative,
        RenderingIntent::Saturation,
        RenderingIntent::Absolute,
    ] {
        let settings = ColourSettings { intent, ..changed() };
        assert_eq!(parse_text(&to_text(&settings)), settings);
    }
}

#[test]
fn a_field_of_the_wrong_kind_takes_its_default() {
    let settings = parse_text(r#"{"version":1,"blackPoint":"no","intent":7,"warnGamut":true}"#);
    assert_eq!(
        settings,
        ColourSettings {
            warn_gamut: true,
            ..ColourSettings::default()
        }
    );
}

#[test]
fn a_damaged_or_newer_file_is_not_overwritten() {
    let root = TempRoot::new("colour-settings-damaged");
    let fs = PhysicalFileSystem;
    let path = root.join("colour-settings.json");
    for text in ["{", r#"{"version":2,"warnGamut":true}"#] {
        std::fs::write(&path, text).expect("write");
        assert_eq!(load(&fs, &path), ColourSettings::default());
        let error = save(&fs, &path, &changed()).expect_err("must refuse");
        assert_eq!(error.kind(), io::ErrorKind::PermissionDenied);
        assert_eq!(std::fs::read_to_string(&path).expect("read"), text);
    }
}
