//! Rust-only (no C# counterpart): what an imported settings or actions file would add that deserves a question before it is
//! applied (SECURITY-REVIEW-2026-12-03 `files-1`, `files-2`): external editor programs that are new or changed, and Move / Copy
//! destinations on a network (UNC) share that are not configured already. A file with none of these imports without a question.
//!
//! The language catalogs are synced from C# and have no keys for this question, so the text comes from the small English /
//! Vietnamese table below (the pattern of `theme::texts`): Vietnamese when the UI language is Vietnamese, English otherwise.
//!
//! Pure; no unsafe, no I/O (in particular a UNC path is only looked at as text, never touched).

use pr_core::model::FileOperationType;
use pr_core::settings::app_settings::AppSettings;
use pr_core::settings::external_editors::ExternalEditors;
use pr_core::settings::shortcuts::ReviewAction;
use pr_core::text::eq_ignore_case;

/// One entry of an imported file that needs the user's consent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ImportRisk {
    /// An external editor whose program path + arguments are not configured now.
    Editor {
        name: String,
        path: String,
        arguments: String,
    },
    /// A Move / Copy action with a network destination that no current action of the same operation has.
    Action {
        name: String,
        operation: FileOperationType,
        destination: String,
    },
    /// A new network folder in `LastMoveToFolder` / `LastCopyToFolder` (the "Move to..." / "Copy to..." commands can reuse it).
    LastFolder {
        operation: FileOperationType,
        destination: String,
    },
}

/// The question to show: Yes applies the import, No cancels it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImportConfirmation {
    pub title: String,
    pub message: String,
}

/// Whether `path` names a network location by its text: `\\server\share` (either slash), `\\?\UNC\...`, `\\.\UNC\...`. A device
/// path of a drive letter (`\\?\C:\x`) is local only when no segment starts with `..`, because Win32 normalisation turns
/// `\\.\C:\..\UNC\server\share` into the share. Every other device path (`GLOBALROOT`, volume names, ...) counts as network,
/// because it cannot be told apart safely.
pub fn is_network_path(path: &str) -> bool {
    let normalized = path.replace('/', "\\");
    let device = [r"\\?\", r"\\.\", r"\??\"]
        .into_iter()
        .find_map(|prefix| normalized.strip_prefix(prefix));
    match device {
        Some(rest) => {
            let mut chars = rest.chars();
            let drive = chars.next().is_some_and(|c| c.is_ascii_alphabetic())
                && chars.next() == Some(':')
                && matches!(chars.next(), None | Some('\\'));
            !drive || rest.split('\\').any(|segment| segment.starts_with(".."))
        }
        None => normalized.starts_with(r"\\"),
    }
}

/// The Move / Copy actions of `imported` with a network destination that `current` does not have for the same operation.
pub fn action_risks(current: &[ReviewAction], imported: &[ReviewAction]) -> Vec<ImportRisk> {
    imported
        .iter()
        .filter(|action| matches!(action.operation, FileOperationType::Move | FileOperationType::Copy))
        .filter(|action| is_network_path(&action.destination))
        .filter(|action| {
            !current.iter().any(|existing| {
                existing.operation == action.operation && eq_ignore_case(&existing.destination, &action.destination)
            })
        })
        .map(|action| ImportRisk::Action {
            name: action.name.clone(),
            operation: action.operation,
            destination: action.destination.clone(),
        })
        .collect()
}

/// Everything in `imported` that needs consent compared with `current`: editors (the effective list, so the legacy single path
/// counts too), actions, then the two remembered folders.
pub fn settings_risks(current: &AppSettings, imported: &AppSettings) -> Vec<ImportRisk> {
    let configured = ExternalEditors::effective(current);
    let mut risks: Vec<ImportRisk> = ExternalEditors::effective(imported)
        .into_iter()
        .filter(|editor| {
            !configured
                .iter()
                .any(|known| eq_ignore_case(&known.path, &editor.path) && known.arguments == editor.arguments)
        })
        .map(|editor| ImportRisk::Editor {
            name: editor.display_name(),
            path: editor.path,
            arguments: editor.arguments,
        })
        .collect();
    risks.extend(action_risks(&current.actions, &imported.actions));
    for (operation, old, new) in [
        (
            FileOperationType::Move,
            &current.last_move_to_folder,
            &imported.last_move_to_folder,
        ),
        (
            FileOperationType::Copy,
            &current.last_copy_to_folder,
            &imported.last_copy_to_folder,
        ),
    ] {
        let Some(new) = new.as_deref().filter(|folder| is_network_path(folder)) else {
            continue;
        };
        if !old.as_deref().is_some_and(|old| eq_ignore_case(old, new)) {
            risks.push(ImportRisk::LastFolder {
                operation,
                destination: new.to_owned(),
            });
        }
    }
    risks
}

struct Texts {
    title: &'static str,
    intro: &'static str,
    editor: &'static str,
    arguments: &'static str,
    action: &'static str,
    last_folder: &'static str,
    move_name: &'static str,
    copy_name: &'static str,
    question: &'static str,
}

const ENGLISH: Texts = Texts {
    title: "Confirm import",
    intro: "This file adds or changes programs or network destinations. Import it only if you trust where it came from:",
    editor: "External editor",
    arguments: "arguments",
    action: "Action",
    last_folder: "Remembered folder",
    move_name: "Move",
    copy_name: "Copy",
    question: "Import it? \"No\" cancels the import and keeps your current values.",
};

const VIETNAMESE: Texts = Texts {
    title: "Xác nhận nhập",
    intro: "Tệp này thêm hoặc đổi chương trình hay thư mục đích trên mạng. Chỉ nhập nếu bạn tin nguồn của tệp:",
    editor: "Trình sửa ảnh ngoài",
    arguments: "tham số",
    action: "Thao tác",
    last_folder: "Thư mục đã nhớ",
    move_name: "Di chuyển",
    copy_name: "Sao chép",
    question: "Nhập tệp này? Chọn \"No\" để hủy việc nhập và giữ các giá trị hiện tại.",
};

fn texts_for(language_code: &str) -> &'static Texts {
    let primary = language_code.trim().split(['-', '_']).next().unwrap_or("");
    if primary.eq_ignore_ascii_case("vi") {
        &VIETNAMESE
    } else {
        &ENGLISH
    }
}

/// Text taken from the file, kept on its own line: control characters (line breaks) and bidirectional overrides become spaces,
/// so a value cannot forge or reorder the lines of the question.
fn shown(value: &str) -> String {
    value
        .chars()
        .map(|c| match c {
            '\u{2028}' | '\u{2029}' | '\u{200E}' | '\u{200F}' | '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}' => {
                ' '
            }
            c if c.is_control() => ' ',
            c => c,
        })
        .collect()
}

/// The question listing exactly `risks`, in the UI language; `None` when there is nothing to ask.
pub fn confirmation(language_code: &str, risks: &[ImportRisk]) -> Option<ImportConfirmation> {
    if risks.is_empty() {
        return None;
    }
    let texts = texts_for(language_code);
    let operation_name = |operation: FileOperationType| {
        if operation == FileOperationType::Copy {
            texts.copy_name
        } else {
            texts.move_name
        }
    };
    let lines: Vec<String> = risks
        .iter()
        .map(|risk| match risk {
            ImportRisk::Editor { name, path, arguments } => format!(
                "- {} \"{}\": {} ({}: {})",
                texts.editor,
                shown(name),
                shown(path),
                texts.arguments,
                shown(arguments)
            ),
            ImportRisk::Action {
                name,
                operation,
                destination,
            } => format!(
                "- {} \"{}\" ({}): {}",
                texts.action,
                shown(name),
                operation_name(*operation),
                shown(destination)
            ),
            ImportRisk::LastFolder { operation, destination } => format!(
                "- {} ({}): {}",
                texts.last_folder,
                operation_name(*operation),
                shown(destination)
            ),
        })
        .collect();
    Some(ImportConfirmation {
        title: texts.title.to_owned(),
        message: format!("{}\n\n{}\n\n{}", texts.intro, lines.join("\n"), texts.question),
    })
}
