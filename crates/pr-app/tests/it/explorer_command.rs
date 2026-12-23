//! `pr_app::misc::explorer`: Explorer is started by its full path under the Windows directory with the C# argument
//! string unchanged. Nothing here spawns a process.

use std::ffi::OsString;
use std::path::Path;

use pr_app::misc::explorer::{explorer_command, explorer_path};

fn value(text: &str) -> Option<OsString> {
    Some(OsString::from(text))
}

#[test]
fn explorer_path_prefers_system_root_then_windir() {
    assert_eq!(
        explorer_path(value(r"D:\Win"), value(r"E:\Other")),
        Path::new(r"D:\Win\explorer.exe")
    );
    assert_eq!(
        explorer_path(None, value(r"E:\Other")),
        Path::new(r"E:\Other\explorer.exe")
    );
}

#[test]
fn explorer_path_never_uses_an_empty_or_relative_folder() {
    let fallback = Path::new(r"C:\Windows\explorer.exe");
    for bad in ["", "Windows", r".\Windows", r"\Windows", "C:Windows"] {
        assert_eq!(explorer_path(value(bad), value(bad)), fallback, "{bad:?}");
        assert_eq!(
            explorer_path(value(bad), value(r"E:\W")),
            Path::new(r"E:\W\explorer.exe"),
            "{bad:?}"
        );
    }
    assert_eq!(explorer_path(None, None), fallback);
}

#[test]
fn explorer_command_names_the_real_explorer_and_keeps_the_arguments() {
    let arguments = r#"/select,"C:\a b\x.jpg""#;
    let command = explorer_command(arguments);
    let program = Path::new(command.get_program());
    assert!(program.is_absolute(), "{}", program.display());
    assert!(program.is_file(), "{}", program.display());
    assert_eq!(command.get_args().collect::<Vec<_>>(), [arguments]);
}
