//! The backup commands of the view model over a fake core: flows, refusals, what is read again, both languages.
//! Rust-only, no C# counterpart.

use crate::support;

use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use pr_app::coordinators::develop::{EditAnswer, EditHandle, EditLook, EditSource, ToneRenderer};
use pr_app::menus::model::MenuItemModel;
use pr_app::viewmodels::main::AppBackupHost;
use pr_core::abstractions::{FormValue, FormValues};
use pr_core::edit::recipe::EditRecipe;
use pr_core::edit::store::{EditStore, Fingerprint};
use pr_core::io::physical::PhysicalFileSystem;
use pr_core::library::collections::CollectionStore;
use pr_core::library::json_store::StoreError;
use pr_core::library::searches::SearchStore;
use pr_core::model::RawPairMode;
use pr_core::output::app_backup::{
    BackupError, Counts, ExportReport, LEFT_OUT, MergeReport, Part, PartReport, Plan, PrefixChange,
};
use pr_core::sync::CancelToken;
use pr_imaging::decode_types::PlatformImage;
use pr_imaging::develop::RenderScale;
use support::main_env::{EnvOptions, MainEnv};
use support::preview_fakes::lock;

const BACK_UP: &str = "Feature.AppBackup.Export";
const ADD: &str = "Feature.AppBackup.Import";
const CANCEL: &str = "Feature.AppBackup.Cancel";
/// The job name the view model runs the backup on.
const JOB: &str = "app-backup";
const OPEN: &str = "PhotoReviewRs.EditOpen";
const VERSIONS: &str = "PhotoReviewRs.Versions";

#[derive(Default)]
struct Host {
    exports: Mutex<Vec<PathBuf>>,
    plans: Mutex<Vec<Option<PrefixChange>>>,
    applied: Mutex<Vec<Option<PrefixChange>>>,
    /// What the next plan fails with.
    plan_error: Mutex<Option<BackupError>>,
    /// How many edits the merge adds.
    edits_added: Mutex<usize>,
    /// How many stores a cancelled merge had done.
    done_before_stop: Mutex<usize>,
}

fn part(part: Part, added: usize, conflicts: usize) -> PartReport {
    PartReport {
        part,
        added,
        versions: 0,
        conflicts: (0..conflicts).map(|number| number.to_string()).collect(),
        skipped: Vec::new(),
        failed: None,
    }
}

impl Host {
    fn merge(&self) -> MergeReport {
        MergeReport {
            parts: vec![
                part(Part::Edits, *lock(&self.edits_added), 0),
                part(Part::Collections, 1, 2),
            ],
            missing_files: 0,
        }
    }
}

impl AppBackupHost for Host {
    fn export(&self, chosen: &Path, cancel: &CancelToken) -> Result<ExportReport, BackupError> {
        if cancel.is_canceled() {
            return Err(BackupError::Canceled);
        }
        lock(&self.exports).push(chosen.to_path_buf());
        Ok(ExportReport {
            folder: chosen.join("PhotoReview-backup-2026-12-28"),
            counts: Counts {
                edits: 3,
                ..Counts::default()
            },
            missing_files: 0,
            unreadable: Vec::new(),
            left_out: LEFT_OUT,
        })
    }

    fn plan(&self, folder: &Path, prefix: Option<PrefixChange>) -> Result<Plan, BackupError> {
        lock(&self.plans).push(prefix.clone());
        if let Some(error) = lock(&self.plan_error).take() {
            return Err(error);
        }
        Ok(Plan {
            folder: folder.to_path_buf(),
            prefix,
            created: "2026-12-28T10:00:00Z".to_owned(),
            app_version: "0.1.0".to_owned(),
            counts: Counts::default(),
            merge: self.merge(),
        })
    }

    fn apply(&self, plan: &Plan, cancel: &CancelToken) -> Result<MergeReport, BackupError> {
        lock(&self.applied).push(plan.prefix.clone());
        let mut merge = self.merge();
        if cancel.is_canceled() {
            merge.parts.truncate(*lock(&self.done_before_stop));
        }
        Ok(merge)
    }
}

struct Rig {
    env: MainEnv,
    host: Arc<Host>,
}

fn rig() -> Rig {
    rig_in(MainEnv::new())
}

fn rig_in(mut env: MainEnv) -> Rig {
    let host = Arc::new(Host::default());
    env.vm.set_app_backup_host(host.clone());
    *lock(&env.dialog.picked) = Some(env.root.join("picked"));
    *lock(&env.dialog.form_answer) = Some(FormValues::default());
    Rig { env, host }
}

impl Rig {
    /// Runs the oldest job of the backup and applies its answer.
    fn step(&mut self) {
        assert!(self.env.runner.run_tagged(JOB));
        self.env.pump();
    }

    fn messages(&self) -> Vec<(String, String)> {
        lock(&self.env.dialog.messages).clone()
    }

    fn errors(&self) -> Vec<(String, String)> {
        lock(&self.env.dialog.errors).clone()
    }

    fn applied(&self) -> Vec<Option<PrefixChange>> {
        lock(&self.host.applied).clone()
    }
}

fn ids(menu: &[MenuItemModel]) -> Vec<String> {
    menu.iter()
        .flat_map(|item| std::iter::once(item.id.clone()).chain(ids(&item.children)))
        .collect()
}

fn change(from: &str, to: &str) -> FormValues {
    FormValues::default()
        .with("from", FormValue::Text(from.to_owned()))
        .with("to", FormValue::Text(to.to_owned()))
}

/// (export instead of merge, the failure, the key of the text).
type Case = (bool, fn() -> BackupError, &'static str);

#[test]
fn the_menu_has_both_commands_only_with_a_host_and_a_cancel_while_one_runs() {
    let env = MainEnv::new();
    assert!(!ids(&env.vm.feature_menu()).contains(&BACK_UP.to_owned()));
    let mut rig = rig();
    let listed = ids(&rig.env.vm.feature_menu());
    assert!(listed.contains(&BACK_UP.to_owned()) && listed.contains(&ADD.to_owned()));
    rig.env.vm.apply_feature(BACK_UP);
    let listed = ids(&rig.env.vm.feature_menu());
    assert!(listed.contains(&CANCEL.to_owned()) && !listed.contains(&ADD.to_owned()));
}

#[test]
fn a_backup_reports_the_counts_and_what_is_left_out_in_both_languages() {
    for (vietnamese, counted, left) in [
        (false, "Edits: 3", "Not included:"),
        (true, "Ảnh đã chỉnh: 3", "Không gồm:"),
    ] {
        let mut rig = rig();
        rig.env.format.use_language(vietnamese);
        rig.env.vm.apply_feature(BACK_UP);
        assert!(lock(&rig.host.exports).is_empty(), "the export runs on a worker");
        rig.step();
        assert_eq!(*lock(&rig.host.exports), [rig.env.root.join("picked")]);
        let messages = rig.messages();
        assert_eq!(messages.len(), 1);
        assert!(messages[0].1.contains(counted), "{}", messages[0].1);
        assert!(messages[0].1.contains(left), "{}", messages[0].1);
    }
}

#[test]
fn a_cancelled_backup_says_so_and_reports_nothing() {
    let mut rig = rig();
    rig.env.vm.apply_feature(BACK_UP);
    assert!(rig.env.vm.cancel_features());
    rig.step();
    assert!(rig.messages().is_empty() && rig.errors().is_empty());
    assert!(rig.env.vm.status_text().contains("Backup cancelled."));
}

#[test]
fn nothing_is_applied_before_the_form_is_accepted() {
    let mut rig = rig();
    *lock(&rig.env.dialog.form_answer) = None;
    rig.env.vm.apply_feature(ADD);
    rig.step();
    assert_eq!(lock(&rig.env.dialog.forms).len(), 1);
    assert_eq!(rig.env.runner.count_of(JOB), 0);
    assert!(rig.applied().is_empty());
    assert!(ids(&rig.env.vm.feature_menu()).contains(&ADD.to_owned()));
}

#[test]
fn adding_merges_reports_and_reads_the_stores_again() {
    let mut rig = rig();
    let data = rig.env.root.join("data");
    let fs = Arc::new(PhysicalFileSystem);
    rig.env.vm.set_collection_store(Arc::new(CollectionStore::new(
        fs.clone(),
        data.join("collections.json"),
    )));
    rig.env
        .vm
        .set_search_store(Arc::new(SearchStore::new(fs, data.join("searches.json"))));
    rig.env.settle();
    rig.env.vm.apply_feature(ADD);
    rig.step();
    assert_eq!(rig.env.runner.count_of("collections"), 0);
    rig.step();
    assert_eq!(rig.applied(), [None]);
    assert_eq!(rig.env.runner.count_of("collections"), 1);
    assert_eq!(rig.env.runner.count_of("searches"), 1);
    let messages = rig.messages();
    assert_eq!(messages.len(), 1);
    assert!(
        messages[0].1.contains("Collections: 1 added, 2 kept as here"),
        "{}",
        messages[0].1
    );
}

#[test]
fn a_folder_change_is_planned_again_and_confirmed() {
    for confirmed in [true, false] {
        let mut rig = rig();
        *lock(&rig.env.dialog.form_answer) = Some(change(r"D:\Photos", r"E:\Photos"));
        rig.env.dialog.confirm_answer.store(confirmed, Ordering::SeqCst);
        rig.env.vm.apply_feature(ADD);
        rig.step();
        assert!(rig.applied().is_empty());
        rig.step();
        let prefix = Some(PrefixChange {
            from: r"D:\Photos".to_owned(),
            to: r"E:\Photos".to_owned(),
        });
        assert_eq!(*lock(&rig.host.plans), [None, prefix.clone()]);
        let questions = lock(&rig.env.dialog.confirmations).clone();
        assert_eq!(questions.len(), 1);
        assert!(
            questions[0].1.contains("2 items exist here and stay as they are."),
            "{}",
            questions[0].1
        );
        if confirmed {
            rig.step();
            assert_eq!(rig.applied(), [prefix]);
        } else {
            assert_eq!(rig.env.runner.count_of(JOB), 0);
            assert!(rig.applied().is_empty());
        }
    }
}

#[test]
fn a_cancelled_import_says_which_stores_were_not_done() {
    for (done, listed, status) in [
        (0, "Stopped. Not done: Edits, Collections", "Nothing was added."),
        (1, "Stopped. Not done: Collections", "Adding data was stopped."),
    ] {
        let mut rig = rig();
        *lock(&rig.host.done_before_stop) = done;
        rig.env.vm.apply_feature(ADD);
        rig.step();
        assert!(rig.env.vm.cancel_features());
        rig.step();
        let messages = rig.messages();
        assert!(messages[0].1.contains(listed), "{}", messages[0].1);
        assert!(
            rig.env.vm.status_text().contains(status),
            "{}",
            rig.env.vm.status_text()
        );
    }
}

#[test]
fn a_window_close_waits_for_the_merge_and_shows_nothing() {
    let mut rig = rig();
    rig.env.vm.apply_feature(ADD);
    rig.step();
    assert!(rig.env.vm.defer_close_for_file_action());
    rig.env.settle();
    assert!(rig.messages().is_empty());
}

#[test]
fn damaged_and_newer_backups_are_told_in_both_languages() {
    let cases: [Case; 4] = [
        (
            false,
            || BackupError::Damaged("edits.json".to_owned()),
            "The backup is damaged: edits.json",
        ),
        (
            true,
            || BackupError::Damaged("edits.json".to_owned()),
            "Bản sao lưu bị hỏng: edits.json",
        ),
        (
            false,
            || BackupError::Newer,
            "The backup is from a newer version of the app.",
        ),
        (
            true,
            || BackupError::Newer,
            "Bản sao lưu được tạo bởi phiên bản app mới hơn.",
        ),
    ];
    for (vietnamese, error, told) in cases {
        let mut rig = rig();
        rig.env.format.use_language(vietnamese);
        *lock(&rig.host.plan_error) = Some(error());
        rig.env.vm.apply_feature(ADD);
        rig.step();
        let errors = rig.errors();
        assert_eq!(errors.len(), 1);
        assert_eq!(errors[0].1, told);
        assert!(lock(&rig.env.dialog.forms).is_empty());
        assert!(rig.applied().is_empty());
    }
}

/// Holds the recipe saved last, for every photo; none before the first save.
#[derive(Default)]
struct Source {
    saved: Mutex<EditRecipe>,
}

impl EditSource for Source {
    fn lookup(&self, _photo: &str) -> EditAnswer {
        EditAnswer::Unchanged
    }

    fn reset(&self) {}

    fn open(&self, _photo: &str) -> Result<EditHandle, String> {
        Ok(EditHandle {
            recipe: lock(&self.saved).clone(),
            fingerprint: Fingerprint {
                hash: [0; 32],
                length: 1,
            },
        })
    }

    fn save(&self, _photo: &str, handle: &EditHandle) -> Result<(), StoreError> {
        *lock(&self.saved) = handle.recipe.clone();
        Ok(())
    }
}

/// A rig in edit mode on a photo, its recipe read.
fn editing() -> Rig {
    let mut rig = with_develop(rig());
    let (folder, _) = rig.env.images("album", &["a.jpg"]);
    rig.env.open(&folder);
    rig.env.vm.toggle_edit_mode();
    rig.env.settle();
    rig
}

fn with_develop(mut rig: Rig) -> Rig {
    let renderer: ToneRenderer = Arc::new(|_: &PlatformImage, _: &EditLook, _: RenderScale, _: &CancelToken| Ok(None));
    rig.env.vm.set_develop(Arc::new(Source::default()), renderer);
    rig.env
        .vm
        .set_edit_delay(Arc::new(|_: Duration, cancel: &CancelToken| !cancel.is_canceled()));
    rig
}

#[test]
fn adding_is_refused_while_an_edit_is_not_stored_yet() {
    let mut rig = editing();
    rig.env.vm.edit_adjust(1, false);
    rig.env.vm.apply_feature(ADD);
    assert_eq!(rig.env.runner.count_of(JOB), 0);
    assert!(lock(&rig.env.dialog.pick_initials).is_empty());
    assert!(rig.env.vm.status_text().contains("being saved"));
    rig.env.settle();
    rig.env.vm.apply_feature(ADD);
    assert_eq!(rig.env.runner.count_of(JOB), 1);
}

#[test]
fn added_edits_are_read_again_for_the_photo_in_develop() {
    for (added, reads) in [(1, 1), (0, 0)] {
        let mut rig = editing();
        *lock(&rig.host.edits_added) = added;
        rig.env.vm.apply_feature(ADD);
        rig.step();
        rig.step();
        assert_eq!(rig.env.runner.count_of(OPEN), reads, "{added} added");
    }
}

#[test]
fn added_edits_are_read_again_for_the_pair_member_in_develop() {
    let env = MainEnv::with_options(EnvOptions {
        settings: Box::new(|settings| {
            settings.raw_support_enabled = true;
            settings.raw_pair_mode = RawPairMode::PreferJpeg;
        }),
        ..EnvOptions::default()
    });
    let mut rig = with_develop(rig_in(env));
    let (folder, _) = rig.env.images("album", &["1.jpg", "1.cr3"]);
    rig.env.open(&folder);
    rig.env.vm.toggle_capture_group_member();
    rig.env.settle();
    rig.env.vm.toggle_edit_mode();
    rig.env.settle();
    *lock(&rig.host.edits_added) = 1;
    rig.env.vm.apply_feature(ADD);
    rig.step();
    rig.step();
    assert_eq!(rig.env.runner.count_of(OPEN), 1);
}

#[test]
fn adding_edits_keeps_the_undo_steps_of_the_photo_in_develop() {
    let mut rig = editing();
    rig.env.vm.edit_adjust(1, false);
    rig.env.settle();
    assert_ne!(rig.env.vm.edit_recipe(), Some(EditRecipe::default()));
    *lock(&rig.host.edits_added) = 1;
    rig.env.vm.apply_feature(ADD);
    rig.step();
    rig.step();
    rig.env.settle();
    rig.env.vm.edit_undo();
    assert_eq!(rig.env.vm.edit_recipe(), Some(EditRecipe::default()));
}

#[test]
fn a_change_made_while_the_merge_runs_is_not_read_over() {
    let mut rig = editing();
    *lock(&rig.host.edits_added) = 1;
    rig.env.vm.apply_feature(ADD);
    rig.step();
    rig.env.vm.edit_adjust(1, false);
    rig.env.vm.flush_edit();
    let changed = rig.env.vm.edit_recipe();
    rig.step();
    assert_eq!(rig.env.runner.count_of(OPEN), 0);
    assert_eq!(rig.env.vm.edit_recipe(), changed);
}

#[test]
fn added_versions_are_listed_again() {
    for (added, reads) in [(1, 1), (0, 0)] {
        let mut rig = editing();
        let file = rig.env.root.join("data").join("edits.json");
        rig.env
            .vm
            .set_version_store(Arc::new(EditStore::new(Arc::new(PhysicalFileSystem), file)));
        rig.env.vm.want_versions(true);
        rig.env.settle();
        *lock(&rig.host.edits_added) = added;
        rig.env.vm.apply_feature(ADD);
        rig.step();
        rig.step();
        assert_eq!(rig.env.runner.count_of(VERSIONS), reads, "{added} added");
    }
}

#[test]
fn a_merge_stopped_by_a_window_close_logs_the_stores_left_out() {
    let mut rig = rig();
    rig.env.vm.apply_feature(ADD);
    rig.step();
    assert!(rig.env.vm.defer_close_for_file_action());
    rig.env.settle();

    let logged = rig.env.log.entries();
    let line = logged
        .iter()
        .map(|(_, text)| text)
        .find(|text| text.starts_with("A backup merge was stopped"))
        .expect("logged");
    for part in [Part::Edits, Part::Collections] {
        assert!(line.contains(part.file_name()), "{line}");
    }
}
