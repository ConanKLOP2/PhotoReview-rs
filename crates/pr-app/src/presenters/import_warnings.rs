//! Rust-only (no C# counterpart): what an imported settings or actions file would add that deserves a question before it is
//! applied (SECURITY-REVIEW-2026-12-03 `files-1`, `files-2`): external editor programs that are new or changed, and Move / Copy
//! destinations on a network (UNC) share that are not configured already. A file with none of these imports without a question.
//!
//! The language catalogs are synced from C# and have no keys for this question, so the text comes from the small English /
//! Vietnamese table below (the pattern of `theme::texts`): Vietnamese when the UI language is Vietnamese, English otherwise.
//!
//! Pure; no unsafe, no I/O (in particular a UNC path is only looked at as text, never touched).

use pr_core::model::FileOperationType;
use pr_core::settings::app_settings::{AppSettings, EnglishSettingsTexts};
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

/// What a first-run import of the C# settings left out until the user agrees (P-490, [`hold_back`]).
#[derive(Debug, Clone)]
pub struct HeldBackImport {
    risks: Vec<ImportRisk>,
    /// The settings as the C# file has them.
    full: Box<AppSettings>,
}

impl HeldBackImport {
    /// What was left out.
    pub fn risks(&self) -> &[ImportRisk] {
        &self.risks
    }

    /// The first-run question about adding the left-out entries, in the UI language.
    pub fn question(&self, language_code: &str) -> ImportConfirmation {
        let texts = texts_for(language_code);
        question_of(texts, texts.first_run_intro, texts.first_run_question, &self.risks)
    }

    /// Title and text of the error box when the user agreed but the entries could not be saved (nobody asks again).
    pub fn save_failure(&self, language_code: &str, error: &str) -> ImportConfirmation {
        let texts = texts_for(language_code);
        ImportConfirmation {
            title: texts.save_failed_title.to_owned(),
            message: format!(
                "{}\n\n{}\n\n{}",
                texts.save_failed_intro,
                shown(error),
                texts.save_failed_hint
            ),
        }
    }

    /// The user agreed: puts the left-out entries into `target` (only the groups that had a risk are replaced).
    pub fn restore(&self, target: &mut AppSettings) {
        let full = &*self.full;
        if self.risks.iter().any(|r| matches!(r, ImportRisk::Editor { .. })) {
            target.external_editors.clone_from(&full.external_editors);
            target.external_editor_path.clone_from(&full.external_editor_path);
            target
                .default_external_editor_id
                .clone_from(&full.default_external_editor_id);
        }
        if self.risks.iter().any(|r| matches!(r, ImportRisk::Action { .. })) {
            target.actions.clone_from(&full.actions);
        }
        if self.risks.iter().any(|r| matches!(r, ImportRisk::LastFolder { .. })) {
            target.last_move_to_folder.clone_from(&full.last_move_to_folder);
            target.last_copy_to_folder.clone_from(&full.last_copy_to_folder);
        }
    }
}

/// The unattended side of the consent question, for an import nobody picked (the first run, P-490): removes from `imported`
/// everything [`settings_risks`] reports against the default settings (every external editor, Move / Copy actions and remembered
/// folders on a network location). `None` (and `imported` untouched) when there is nothing to ask about.
pub fn hold_back(imported: &mut AppSettings) -> Option<HeldBackImport> {
    let risks = settings_risks(&AppSettings::new(&EnglishSettingsTexts), imported);
    if risks.is_empty() {
        return None;
    }
    let full = Box::new(imported.clone());
    if risks.iter().any(|r| matches!(r, ImportRisk::Editor { .. })) {
        imported.external_editors.clear();
        imported.external_editor_path.clear();
        imported.default_external_editor_id.clear();
    }
    imported.actions.retain(|action| {
        !(matches!(action.operation, FileOperationType::Move | FileOperationType::Copy)
            && is_network_path(&action.destination))
    });
    for folder in [&mut imported.last_move_to_folder, &mut imported.last_copy_to_folder] {
        if folder.as_deref().is_some_and(is_network_path) {
            *folder = None;
        }
    }
    Some(HeldBackImport { risks, full })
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
    first_run_intro: &'static str,
    first_run_question: &'static str,
    save_failed_title: &'static str,
    save_failed_intro: &'static str,
    save_failed_hint: &'static str,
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
    first_run_intro: "The settings of the C# PhotoReview were imported, but these programs or network destinations were left out. Add them only if you trust them:",
    first_run_question: "Add them? \"No\" leaves them out; you can add them later with Settings > Import of the C# config.json.",
    save_failed_title: "Settings not saved",
    save_failed_intro: "The programs or network destinations could not be saved, so they were not added:",
    save_failed_hint: "This question is not asked again. You can add them with Settings > Import of the C# config.json.",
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
    first_run_intro: "Đã nhập cài đặt của PhotoReview bản C#, nhưng các chương trình hay thư mục đích trên mạng sau đây chưa được thêm. Chỉ thêm nếu bạn tin chúng:",
    first_run_question: "Thêm chúng? Chọn \"No\" để bỏ qua; sau này vẫn thêm được bằng Cài đặt > Nhập với tệp config.json của bản C#.",
    save_failed_title: "Chưa lưu được cài đặt",
    save_failed_intro: "Không lưu được các chương trình hay thư mục đích trên mạng, nên chúng chưa được thêm:",
    save_failed_hint: "Câu hỏi này sẽ không hiện lại. Bạn có thể thêm chúng bằng Cài đặt > Nhập với tệp config.json của bản C#.",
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
    Some(question_of(texts, texts.intro, texts.question, risks))
}

fn question_of(texts: &Texts, intro: &str, question: &str, risks: &[ImportRisk]) -> ImportConfirmation {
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
    ImportConfirmation {
        title: texts.title.to_owned(),
        message: format!("{intro}\n\n{}\n\n{question}", lines.join("\n")),
    }
}
