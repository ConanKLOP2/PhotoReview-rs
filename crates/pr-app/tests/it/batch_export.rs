//! Export of the selected photos as one queue (ADR-D-2026-12-24, multi-select). Rust-only, no C# counterpart.
//! Temporary photos and a fake exporter only. A held `PhotoReviewRs.Export` job is a photo still being exported.

use crate::support;
use crate::video_refusals::show_videos;

use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use pr_app::coordinators::develop::{EditAnswer, EditHandle, EditLook, EditSource, render_platform_image};
use pr_app::coordinators::export::{
    EXPORT_SETTINGS_THREAD, EXPORT_THREAD, ExportFailure, ExportNote, ExportOptions, ExportRequest, ExportStage,
    ExportTarget, Exported, JpegExporter, Upscale,
};
use pr_app::localization::feature_texts::{self, ExportText, FeatureText};
use pr_app::localization::{batch_export_texts, batch_texts, export_texts, video_texts};
use pr_app::menus::export::ExportMenuAction;
use pr_app::viewmodels::main::{SelectKind, WorkspaceStore};
use pr_app::workspace::layout::WorkspaceView;
use pr_core::edit::export_format::ExportFormat;
use pr_core::edit::export_settings::{ExportChanges, ExportDialogResult, ExportStore};
use pr_core::file_actions::batch::BatchStop;
use pr_core::io::physical::PhysicalFileSystem;
use pr_core::library::json_store::StoreError;
use pr_core::model::RawPairMode;
use pr_core::settings::workspace_settings::{LayoutChoice, WorkspaceSettings};
use pr_core::sync::CancelToken;
use pr_imaging::develop::ToneRecipe;
use support::main_env::{EnvOptions, MainEnv};
use support::preview_fakes::lock;

const NAMES: [&str; 5] = ["0.jpg", "1.jpg", "2.jpg", "3.jpg", "4.jpg"];

struct NoStore;

impl WorkspaceStore for NoStore {
    fn save(&self, _value: &WorkspaceSettings) -> io::Result<()> {
        Ok(())
    }
}

#[derive(Default)]
struct Exporter {
    requests: Mutex<Vec<ExportRequest>>,
    /// File names whose export fails.
    failing: Mutex<Vec<&'static str>>,
    /// File names exported from a preview only.
    previews: Mutex<Vec<&'static str>>,
}

impl JpegExporter for Exporter {
    fn export(
        &self,
        request: &ExportRequest,
        _cancel: &CancelToken,
        stage: &dyn Fn(ExportStage),
    ) -> Result<Exported, ExportFailure> {
        lock(&self.requests).push(request.clone());
        stage(ExportStage::Writing);
        let name = MainEnv::leaf(&request.source);
        if lock(&self.failing).contains(&name.as_str()) {
            return Err(ExportFailure::Write("disk full".to_owned()));
        }
        let mut path = PathBuf::from("Export").join(&name);
        let mut notes = Vec::new();
        if request.options.format == ExportFormat::Dng {
            path.set_extension("dng");
            // Out of the order of the report and shared by two photos.
            notes = match name.as_str() {
                "0.jpg" => vec![ExportNote::Crop],
                "1.jpg" => vec![ExportNote::Tone, ExportNote::Crop],
                _ => Vec::new(),
            };
        }
        Ok(Exported {
            path,
            width: 60,
            height: 40,
            bytes: 12,
            preview_only: lock(&self.previews).contains(&name.as_str()),
            levels16: None,
            notes,
        })
    }
}

/// Every photo has its own saved exposure: the digit of its name.
struct Edits;

fn saved_look(name: &str) -> EditLook {
    EditLook {
        tone: ToneRecipe {
            exposure: name
                .chars()
                .next()
                .and_then(|c| c.to_digit(10))
                .map_or(0, |d| d as i32 * 10),
            ..ToneRecipe::default()
        },
        ..EditLook::default()
    }
}

impl EditSource for Edits {
    fn lookup(&self, photo: &str) -> EditAnswer {
        EditAnswer::Edit(saved_look(&MainEnv::leaf(photo)))
    }

    fn reset(&self) {}

    fn open(&self, _photo: &str) -> Result<EditHandle, String> {
        Err("not used".to_owned())
    }

    fn save(&self, _photo: &str, _handle: &EditHandle) -> Result<(), StoreError> {
        Ok(())
    }
}

struct Rig {
    env: MainEnv,
    exporter: Arc<Exporter>,
    folder: String,
    paths: Vec<String>,
}

impl Rig {
    /// `files` opened on the first, in the grid of the workspace.
    fn with(options: EnvOptions, files: &[&str]) -> Self {
        let mut env = MainEnv::with_options(options);
        env.vm.set_workspace_store(
            Arc::new(NoStore),
            WorkspaceSettings {
                layout: LayoutChoice::Workspace,
                ..WorkspaceSettings::default()
            },
        );
        let exporter = Arc::new(Exporter::default());
        env.vm.set_exporter(exporter.clone());
        let (folder, _) = env.images("album", files);
        env.open(&folder);
        env.vm.show_view(WorkspaceView::Grid);
        env.settle();
        let paths = env.vm.catalog().paths().to_vec();
        Self {
            env,
            exporter,
            folder,
            paths,
        }
    }

    /// 0.jpg to 2.jpg selected, 0.jpg current.
    fn with_three() -> Self {
        let mut rig = Self::with(EnvOptions::default(), &NAMES);
        rig.select_to(2);
        rig
    }

    fn select_to(&mut self, last: usize) {
        let epoch = self.env.vm.folder_load_epoch();
        let path = self.paths[last].clone();
        self.env.vm.select_photo(&path, epoch, SelectKind::Range);
        self.env.settle();
    }

    fn export(&mut self) {
        self.env.vm.export_current();
        self.env.settle();
    }

    /// The export up to the question answered and the job of the first photo queued.
    fn export_to_first_photo(&mut self) {
        self.env.vm.export_current();
        assert!(self.env.runner.run_tagged(EXPORT_THREAD), "the planning");
        self.env.pump();
        assert_eq!(self.env.runner.count_of(EXPORT_THREAD), 1, "the first photo");
    }

    fn exported(&self) -> Vec<String> {
        lock(&self.exporter.requests)
            .iter()
            .map(|request| MainEnv::leaf(&request.source))
            .collect()
    }

    /// Each request's photo and its `{n}`.
    fn numbered(&self) -> Vec<(String, usize)> {
        lock(&self.exporter.requests)
            .iter()
            .map(|request| (MainEnv::leaf(&request.source), request.number))
            .collect()
    }

    fn selected(&self) -> Vec<String> {
        self.env
            .vm
            .selected_photos()
            .iter()
            .map(|path| MainEnv::leaf(path))
            .collect()
    }

    fn confirmations(&self) -> Vec<(String, String)> {
        lock(&self.env.dialog.confirmations).clone()
    }

    fn errors(&self) -> Vec<(String, String)> {
        lock(&self.env.dialog.errors).clone()
    }
}

fn sentence(text: ExportText<'_>) -> String {
    feature_texts::english(FeatureText::Export(text))
}

#[test]
fn one_question_then_every_selected_photo_is_exported_and_the_set_stays() {
    let mut rig = Rig::with_three();

    rig.export();

    assert_eq!(
        rig.confirmations(),
        [(
            batch_export_texts::title("en"),
            batch_export_texts::confirm("en", 3, 0, ExportFormat::Jpeg, None)
        )]
    );
    assert_eq!(rig.exported(), ["0.jpg", "1.jpg", "2.jpg"]);
    assert_eq!(rig.env.vm.status_text(), batch_export_texts::summary("en", 3, 0, 0));
    assert_eq!(rig.selected(), ["0.jpg", "1.jpg", "2.jpg"]);
    assert_eq!(rig.errors(), Vec::new());
    assert!(!rig.env.vm.is_exporting());
}

#[test]
fn the_question_of_an_enlarged_batch_names_the_factor_and_every_photo_gets_it() {
    let mut rig = Rig::with_three();
    let options = ExportOptions {
        upscale: Some(Upscale::X4),
        ..ExportOptions::default()
    };
    *lock(&rig.env.dialog.export_answer) = Some(ExportDialogResult {
        options: options.clone(),
        run: true,
        preset_changes: Vec::new(),
    });

    rig.env.vm.export_with_options();
    rig.env.settle();

    let question = format!(
        "{}\n\n{}",
        batch_export_texts::confirm("en", 3, 0, ExportFormat::Jpeg, None),
        export_texts::enlarge_question("en", Upscale::X4)
    );
    assert_eq!(rig.confirmations(), [(batch_export_texts::title("en"), question)]);
    let requests = lock(&rig.exporter.requests);
    assert_eq!(requests.len(), 3);
    assert!(requests.iter().all(|request| request.options == options));
}

#[test]
fn videos_of_the_selection_are_left_out_of_the_export_and_counted() {
    let mut rig = Rig::with(EnvOptions::default(), &["0.jpg", "1.jpg", "2.mp4"]);
    show_videos(&mut rig.env);
    rig.env.vm.select_all_shown();
    rig.env.settle();

    rig.export();

    assert_eq!(
        rig.confirmations(),
        [(
            batch_export_texts::title("en"),
            batch_export_texts::confirm("en", 2, 0, ExportFormat::Jpeg, None)
        )]
    );
    assert_eq!(rig.exported(), ["0.jpg", "1.jpg"]);
    assert_eq!(
        rig.env.vm.status_text(),
        format!(
            "{} {}",
            batch_export_texts::summary("en", 2, 0, 0),
            video_texts::videos_skipped("en", 1)
        )
    );
}

#[test]
fn a_dng_export_of_the_selection_names_once_what_the_files_leave_out() {
    let mut rig = Rig::with_three();
    rig.env
        .vm
        .apply_export_action(ExportMenuAction::Format(ExportFormat::Dng));

    rig.export();

    assert_eq!(
        rig.env.vm.status_text(),
        format!(
            "{} {}",
            batch_export_texts::summary("en", 3, 0, 0),
            export_texts::dng_done("en", &[ExportNote::Tone, ExportNote::Crop])
        )
    );
}

#[test]
fn a_no_exports_nothing() {
    let mut rig = Rig::with_three();
    rig.env.dialog.confirm_answer.store(false, Ordering::SeqCst);

    rig.export();

    assert_eq!(rig.confirmations().len(), 1);
    assert_eq!(rig.exported(), Vec::<String>::new());
    assert!(!rig.env.vm.is_exporting());
}

#[test]
fn a_failure_does_not_stop_the_rest_and_the_failed_photos_are_selected_again() {
    let mut rig = Rig::with_three();
    lock(&rig.exporter.failing).extend(["0.jpg", "2.jpg"]);

    rig.export();

    assert_eq!(rig.exported(), ["0.jpg", "1.jpg", "2.jpg"]);
    assert_eq!(rig.env.vm.status_text(), batch_export_texts::summary("en", 1, 2, 0));
    assert!(rig.env.vm.status_needs_attention());
    assert_eq!(rig.selected(), ["0.jpg", "2.jpg"]);
    let errors = rig.errors();
    assert_eq!(errors.len(), 1, "one dialog");
    let reason = sentence(ExportText::WriteFailed { detail: "disk full" });
    for name in ["0.jpg", "2.jpg"] {
        assert!(errors[0].1.contains(&format!("{name}: {reason}")), "{errors:?}");
    }
}

fn owned((name, number): (&str, usize)) -> (String, usize) {
    (name.to_owned(), number)
}

#[test]
fn a_retry_of_the_failed_photos_keeps_their_numbers() {
    let mut rig = Rig::with(EnvOptions::default(), &NAMES);
    rig.select_to(3);
    lock(&rig.exporter.failing).extend(["1.jpg", "3.jpg"]);
    rig.export();
    assert_eq!(rig.selected(), ["1.jpg", "3.jpg"]);
    lock(&rig.exporter.requests).clear();
    lock(&rig.exporter.failing).retain(|name| *name == "3.jpg");

    rig.export();

    assert_eq!(rig.numbered(), [("1.jpg", 2), ("3.jpg", 4)].map(owned));
    // Only one photo is left: the selection stays, and its retry as the current photo keeps its number too.
    lock(&rig.exporter.requests).clear();
    lock(&rig.exporter.failing).clear();
    for index in [1, 3] {
        let path = rig.paths[index].clone();
        let epoch = rig.env.vm.folder_load_epoch();
        rig.env.vm.select_photo(&path, epoch, SelectKind::Toggle);
        rig.env.settle();
    }
    assert_eq!(rig.selected(), Vec::<String>::new());
    rig.export();
    assert_eq!(rig.numbered(), [("3.jpg", 4)].map(owned));
}

#[test]
fn another_selection_after_a_failure_is_numbered_from_one() {
    let mut rig = Rig::with_three();
    lock(&rig.exporter.failing).extend(["1.jpg", "2.jpg"]);
    rig.export();
    lock(&rig.exporter.requests).clear();
    lock(&rig.exporter.failing).clear();
    rig.select_to(3);

    rig.export();

    let numbers: Vec<usize> = rig.numbered().into_iter().map(|(_, number)| number).collect();
    assert_eq!(numbers, (1..=rig.selected().len()).collect::<Vec<_>>());
}

#[test]
fn esc_keeps_the_finished_files_and_selects_what_did_not_run() {
    let mut rig = Rig::with_three();
    rig.export_to_first_photo();
    assert!(rig.env.runner.run_tagged(EXPORT_THREAD), "the first photo");
    rig.env.pump();

    assert!(rig.env.vm.cancel_export());
    assert!(!rig.env.vm.cancel_export(), "already cancelled");
    rig.env.settle();

    assert_eq!(rig.exported(), ["0.jpg"]);
    assert_eq!(
        rig.env.vm.status_text(),
        format!(
            "{} {}",
            batch_export_texts::summary("en", 1, 0, 2),
            batch_texts::stop_reason("en", BatchStop::Cancelled)
        )
    );
    assert_eq!(rig.selected(), ["1.jpg", "2.jpg"]);
    assert_eq!(rig.errors(), Vec::new(), "nothing failed");
    assert!(!rig.env.vm.is_exporting());
}

#[test]
fn a_second_export_is_refused_also_between_two_photos() {
    let mut rig = Rig::with_three();
    rig.export_to_first_photo();

    rig.env.vm.export_current();

    assert_eq!(rig.env.vm.status_text(), sentence(ExportText::Busy));
    assert_eq!(rig.env.runner.count_of(EXPORT_THREAD), 1);
    rig.env.settle();
    assert_eq!(rig.exported(), ["0.jpg", "1.jpg", "2.jpg"]);
    assert_eq!(rig.confirmations().len(), 1);
}

#[test]
fn a_photo_changed_or_gone_after_the_question_is_reported() {
    let mut rig = Rig::with_three();
    rig.export_to_first_photo();
    std::fs::write(&rig.paths[1], b"changed by another program").expect("write");
    std::fs::remove_file(&rig.paths[2]).expect("remove");

    rig.env.settle();

    assert_eq!(rig.exported(), ["0.jpg"]);
    let errors = rig.errors();
    assert!(
        errors[0]
            .1
            .contains(&format!("1.jpg: {}", batch_export_texts::changed("en"))),
        "{errors:?}"
    );
    assert!(
        errors[0]
            .1
            .contains(&format!("2.jpg: {}", feature_texts::english(FeatureText::PhotoMissing))),
        "{errors:?}"
    );
}

#[test]
fn a_missing_photo_is_left_out_of_the_question() {
    let mut rig = Rig::with_three();
    std::fs::remove_file(&rig.paths[1]).expect("remove");

    rig.export();

    assert_eq!(
        rig.confirmations()[0].1,
        batch_export_texts::confirm("en", 2, 1, ExportFormat::Jpeg, None)
    );
    assert_eq!(rig.exported(), ["0.jpg", "2.jpg"]);
}

#[test]
fn a_change_of_the_set_before_the_question_cancels_all() {
    let mut rig = Rig::with_three();
    rig.env.vm.export_current();
    let epoch = rig.env.vm.folder_load_epoch();
    let fourth = rig.paths[3].clone();
    rig.env.vm.select_photo(&fourth, epoch, SelectKind::Toggle);

    rig.env.settle();

    assert_eq!(rig.confirmations(), Vec::new());
    assert_eq!(rig.exported(), Vec::<String>::new());
    assert_eq!(rig.env.vm.status_text(), batch_export_texts::list_changed("en"));
    assert!(!rig.env.vm.is_exporting());
}

#[test]
fn another_folder_while_the_question_is_open_cancels_all() {
    let mut rig = Rig::with_three();
    let clock = Arc::clone(&rig.env.clock);
    *lock(&rig.env.dialog.on_confirm) = Some(Box::new(move || {
        clock.next_folder();
    }));

    rig.export();

    assert_eq!(rig.confirmations().len(), 1);
    assert_eq!(rig.exported(), Vec::<String>::new());
    assert_eq!(rig.env.vm.status_text(), batch_export_texts::list_changed("en"));
    assert!(!rig.env.vm.is_exporting());
}

#[test]
fn a_close_waits_and_stops_the_queue_without_a_dialog() {
    let mut rig = Rig::with_three();
    rig.export_to_first_photo();
    let closed = Arc::new(AtomicBool::new(false));
    let flag = Arc::clone(&closed);

    assert!(rig.env.vm.defer_close_for_file_action());
    assert!(
        !rig.env
            .vm
            .when_file_action_idle(Box::new(move || flag.store(true, Ordering::SeqCst)))
    );
    rig.env.settle();

    assert!(closed.load(Ordering::SeqCst));
    assert_eq!(rig.exported(), Vec::<String>::new());
    assert_eq!(rig.errors(), Vec::new());
}

#[test]
fn another_folder_stops_the_queue_after_the_running_photo() {
    let mut rig = Rig::with_three();
    let (other, _) = rig.env.images("other", &["x.jpg"]);
    rig.export_to_first_photo();
    rig.env.vm.open_folder(&other, None).expect("open");
    rig.env.settle_holding("the other folder", &[EXPORT_THREAD], |_| false);

    rig.env.settle();

    assert_eq!(rig.exported(), ["0.jpg"]);
    assert_eq!(
        rig.env.vm.status_text(),
        format!(
            "{} {}",
            batch_export_texts::summary("en", 1, 0, 2),
            batch_texts::stop_reason("en", BatchStop::FolderChanged)
        )
    );
    assert!(!rig.env.vm.is_exporting());
}

#[test]
fn a_file_made_from_a_preview_is_named() {
    let mut rig = Rig::with_three();
    lock(&rig.exporter.previews).push("1.jpg");

    rig.export();

    assert_eq!(
        rig.env.vm.status_text(),
        format!(
            "{} {}",
            batch_export_texts::summary("en", 3, 0, 0),
            batch_export_texts::preview_count("en", 1)
        )
    );
    let messages = lock(&rig.env.dialog.messages).clone();
    assert_eq!(messages.len(), 1);
    assert!(
        messages[0]
            .1
            .contains(&format!("{}\n1.jpg", batch_export_texts::preview_heading("en"))),
        "{messages:?}"
    );
}

#[test]
fn each_photo_takes_its_own_saved_edit() {
    let mut rig = Rig::with_three();
    rig.env.vm.set_develop(Arc::new(Edits), Arc::new(render_platform_image));

    rig.export();

    let edits: Vec<EditLook> = lock(&rig.exporter.requests)
        .iter()
        .map(|request| request.edit.clone())
        .collect();
    assert_eq!(edits, [saved_look("0.jpg"), saved_look("1.jpg"), saved_look("2.jpg")]);
}

/// 1.cr3 + 1.jpg (one entry), 2.jpg and 3.jpg selected, the pair current in the Loupe and toggled to the RAW.
fn with_the_raw_of_a_pair_shown() -> Rig {
    let options = EnvOptions {
        settings: Box::new(|settings| {
            settings.raw_support_enabled = true;
            settings.raw_pair_mode = RawPairMode::PreferJpeg;
        }),
        ..EnvOptions::default()
    };
    let mut rig = Rig::with(options, &["1.cr3", "1.jpg", "2.jpg", "3.jpg"]);
    rig.env.vm.show_view(WorkspaceView::Loupe);
    rig.env.settle();
    rig.select_to(2);
    rig.env.vm.toggle_capture_group_member();
    rig.env.settle();
    rig
}

#[test]
fn the_current_capture_pair_is_exported_as_the_member_on_screen() {
    let mut rig = with_the_raw_of_a_pair_shown();

    rig.export();

    assert_eq!(rig.exported(), ["1.cr3", "2.jpg", "3.jpg"]);
    assert!(Path::new(&rig.folder).join("1.jpg").exists());
}

#[test]
fn a_retry_exports_the_raw_of_the_current_pair_again() {
    let mut rig = with_the_raw_of_a_pair_shown();
    lock(&rig.exporter.failing).extend(["1.cr3", "2.jpg"]);

    rig.export();
    rig.export();

    assert_eq!(rig.exported(), ["1.cr3", "2.jpg", "3.jpg", "1.cr3", "2.jpg"]);
}

#[test]
fn a_retry_exports_the_raw_also_after_the_user_moved_on() {
    let mut rig = with_the_raw_of_a_pair_shown();
    lock(&rig.exporter.failing).extend(["1.cr3", "2.jpg"]);
    rig.export_to_first_photo();
    rig.env.vm.next();
    rig.env.vm.next();
    rig.env.settle();

    rig.export();

    assert_eq!(rig.exported(), ["1.cr3", "2.jpg", "3.jpg", "1.cr3", "2.jpg"]);
}

#[test]
fn ctrl_z_after_an_export_says_so_before_it_takes_an_older_delete() {
    let mut rig = Rig::with(EnvOptions::default(), &NAMES);
    rig.env.vm.recycle();
    rig.env.settle();
    rig.select_to(3);
    rig.export();

    rig.env.vm.undo();
    rig.env.settle();

    assert_eq!(rig.env.vm.status_text(), batch_texts::nothing_to_undo("en"));
    assert_eq!(rig.env.bin.restore_calls(), 0);

    rig.env.vm.undo();
    rig.env.settle();

    assert_eq!(rig.env.bin.restore_calls(), 1);
}

#[test]
fn a_batch_before_the_options_were_read_asks_and_exports_with_the_stored_ones() {
    let mut rig = Rig::with_three();
    let file = rig.env.paths.export_file();
    let store = Arc::new(ExportStore::new(Arc::new(PhysicalFileSystem), file));
    let changes = ExportChanges {
        format: Some(ExportFormat::Tiff8),
        ..ExportChanges::default()
    };
    store.remember(changes).expect("seed export.json");
    // Connected with the photo already on screen: nothing has read it.
    rig.env.vm.set_export_store(store);
    assert_eq!(rig.env.runner.count_of(EXPORT_SETTINGS_THREAD), 0);

    rig.export();

    assert!(
        rig.confirmations()[0].1.contains("TIFF"),
        "{}",
        rig.confirmations()[0].1
    );
    let formats: Vec<ExportFormat> = lock(&rig.exporter.requests)
        .iter()
        .map(|request| request.options.format)
        .collect();
    assert_eq!(formats, [ExportFormat::Tiff8; 3]);
}

#[test]
fn a_batch_into_a_folder_that_is_not_there_is_refused_before_the_question() {
    let mut rig = Rig::with_three();
    let folder = format!("{}-gone", rig.folder);
    let options = ExportOptions {
        target: ExportTarget {
            name_pattern: None,
            folder: Some(folder),
        },
        ..ExportOptions::default()
    };
    *lock(&rig.env.dialog.export_answer) = Some(ExportDialogResult {
        options,
        run: true,
        preset_changes: Vec::new(),
    });

    rig.env.vm.export_with_options();
    rig.env.settle();

    assert!(rig.confirmations().is_empty());
    assert_eq!(rig.errors().len(), 1);
    assert_eq!(rig.exported(), Vec::<String>::new());
}

#[test]
fn a_batch_numbers_its_photos_and_the_question_names_the_chosen_folder() {
    let mut rig = Rig::with_three();
    let folder = rig.folder.clone();
    let options = ExportOptions {
        target: ExportTarget {
            name_pattern: Some("p{n}".to_owned()),
            folder: Some(folder.clone()),
        },
        ..ExportOptions::default()
    };
    *lock(&rig.env.dialog.export_answer) = Some(ExportDialogResult {
        options,
        run: true,
        preset_changes: Vec::new(),
    });

    rig.env.vm.export_with_options();
    rig.env.settle();

    assert_eq!(
        rig.confirmations(),
        [(
            batch_export_texts::title("en"),
            batch_export_texts::confirm("en", 3, 0, ExportFormat::Jpeg, Some(&folder))
        )]
    );
    assert_eq!(rig.numbered(), [("0.jpg", 1), ("1.jpg", 2), ("2.jpg", 3)].map(owned));
}
