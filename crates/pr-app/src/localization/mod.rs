//! Localization service and export.

pub mod ai_texts;
pub mod analysis_texts;
pub mod assistant_texts;
pub mod backup_texts;
pub mod batch_collection_texts;
pub mod batch_edit_texts;
pub mod batch_export_texts;
pub mod batch_rating_texts;
pub mod batch_texts;
pub mod book_texts;
pub mod burst_texts;
pub mod cull_action_texts;
pub mod cull_texts;
pub mod curve_texts;
pub mod develop_texts;
pub mod export;
pub mod export_dialog_texts;
pub mod export_texts;
pub mod face_texts;
pub mod feature_texts;
pub mod find_texts;
pub mod gallery_texts;
pub mod import_texts;
pub mod keyword_texts;
pub mod language_options;
pub mod look_texts;
pub mod merge_texts;
pub mod photo_info_texts;
pub mod place_texts;
pub mod print_texts;
pub mod proof_texts;
pub mod range_texts;
pub mod recent_texts;
pub mod search_texts;
pub mod second_screen_texts;
pub mod service;
pub mod settings_texts;
pub mod settings_xmp_texts;
pub mod slideshow_texts;
pub mod source;
pub mod stack_texts;
pub mod store_texts;
pub mod tool_texts;
pub mod translation_problems;
pub mod upright_texts;
pub mod video_texts;
pub mod workspace_texts;

/// `"vi"`, `"vi-VN"`, `"vi_VN"`, in any case.
pub(crate) fn is_vietnamese(language_code: &str) -> bool {
    let primary = language_code.trim().split(['-', '_']).next().unwrap_or("");
    primary.eq_ignore_ascii_case("vi")
}

fn pick<T>(language_code: &str, english: T, vietnamese: T) -> T {
    if is_vietnamese(language_code) {
        vietnamese
    } else {
        english
    }
}

/// [`pick`] that builds only the sentence it returns.
fn pick_with(language_code: &str, english: impl FnOnce() -> String, vietnamese: impl FnOnce() -> String) -> String {
    if is_vietnamese(language_code) {
        vietnamese()
    } else {
        english()
    }
}

/// [`pick`] of two sentences without arguments.
fn fixed(language_code: &str, english: &str, vietnamese: &str) -> String {
    pick(language_code, english, vietnamese).to_owned()
}

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};

    fn sources(folder: &Path, found: &mut Vec<PathBuf>) {
        for entry in std::fs::read_dir(folder).expect("localization folder") {
            let path = entry.expect("entry").path();
            if path.is_dir() {
                sources(&path, found);
            } else if path.extension().is_some_and(|extension| extension == "rs") {
                found.push(path);
            }
        }
    }

    /// One spelling in all tables, the one of the language catalogs.
    #[test]
    fn the_vietnamese_tables_spell_delete_as_the_catalogs_do() {
        let mut found = Vec::new();
        sources(
            &Path::new(env!("CARGO_MANIFEST_DIR")).join("src/localization"),
            &mut found,
        );
        assert!(!found.is_empty());
        // Written as escapes so that this file does not match itself.
        let other = ["xo\u{e1}", "Xo\u{e1}"];
        for path in found {
            let text = std::fs::read_to_string(&path).expect("source");
            assert!(!other.iter().any(|word| text.contains(word)), "{}", path.display());
        }
    }
}
