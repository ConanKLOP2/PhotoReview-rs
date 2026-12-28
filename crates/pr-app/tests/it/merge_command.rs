//! "Blend exposures" from the command to its end. Rust-only, no C# counterpart. Temporary photos and a fake merger
//! only. A held `PhotoReviewRs.Merge` job is a blend that is being planned or made.

use crate::support;

use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use pr_app::coordinators::develop::{EditAnswer, EditHandle, EditLook, EditSource, render_platform_image};
use pr_app::coordinators::export::{ExportFailure, ExportRequest, ExportStage, Exported, JpegExporter};
use pr_app::coordinators::merge::{
    MERGE_THREAD, MergeFailure, MergeKind, MergeOptions, MergeRequest, MergeStage, Merged, Merger, OutputSize,
};
use pr_app::coordinators::metadata::{MetadataFailure, MetadataWriter};
use pr_app::input::review_command::ReviewCommand;
use pr_app::localization::merge_texts::panorama;
use pr_app::localization::{batch_texts, merge_texts};
use pr_app::menus::edit::{EditAction, MergeAction};
use pr_app::viewmodels::main::{SelectKind, WorkspaceStore};
use pr_app::workspace::layout::WorkspaceView;
use pr_core::edit::recipe::EditRecipe;
use pr_core::edit::store::{EditBatch, EditTarget, EditUpdate, Fingerprint, PhotoIdentity};
use pr_core::library::json_store::StoreError;
use pr_core::metadata::{Rating, Replaced, XmpChange};
use pr_core::settings::workspace_settings::{LayoutChoice, WorkspaceSettings};
use pr_core::sync::CancelToken;
use pr_imaging::develop::Geometry;
use support::main_env::MainEnv;
use support::preview_fakes::lock;

const NAMES: [&str; 8] = ["0.jpg", "1.jpg", "2.jpg", "3.jpg", "4.jpg", "5.jpg", "6.jpg", "7.jpg"];

struct NoStore;

impl WorkspaceStore for NoStore {
    fn save(&self, _value: &WorkspaceSettings) -> io::Result<()> {
        Ok(())
    }
}

#[derive(Default)]
struct Blender {
    requests: Mutex<Vec<MergeRequest>>,
    failing: Mutex<Option<MergeFailure>>,
    reduced: AtomicBool,
}

impl Merger for Blender {
    fn merge(
        &self,
        request: &MergeRequest,
        _cancel: &CancelToken,
        stage: &dyn Fn(MergeStage),
    ) -> Result<Merged, MergeFailure> {
        lock(&self.requests).push(request.clone());
        stage(MergeStage::Writing);
        if let Some(failure) = lock(&self.failing).clone() {
            return Err(failure);
        }
        Ok(Merged {
            path: PathBuf::from("Merged").join("0-blend.jpg"),
            width: 60,
            height: 40,
            bytes: 12,
            reduced: self.reduced.load(Ordering::SeqCst),
            preview_only: false,
            source_bytes_read: 0,
        })
    }
}

struct Exporter;

impl JpegExporter for Exporter {
    fn export(
        &self,
        request: &ExportRequest,
        _cancel: &CancelToken,
        _stage: &dyn Fn(ExportStage),
    ) -> Result<Exported, ExportFailure> {
        Ok(Exported {
            path: PathBuf::from("Export").join(MainEnv::leaf(&request.source)),
            width: 60,
            height: 40,
            bytes: 12,
            preview_only: false,
            levels16: None,
            notes: Vec::new(),
        })
    }
}

/// `1.jpg` is stored a quarter turn to the right, the rest have no edit. Edit mode reads a brighter exposure, which
/// gives Copy something to paste.
#[derive(Default)]
struct Edits {
    /// Calls that write many recipes; nothing is kept.
    writes: AtomicUsize,
}

impl EditSource for Edits {
    fn lookup(&self, photo: &str) -> EditAnswer {
        if MainEnv::leaf(photo) == "1.jpg" {
            return EditAnswer::Edit(EditLook {
                geometry: Geometry {
                    turns: 1,
                    straighten: 0,
                    ..Geometry::default()
                },
                ..EditLook::default()
            });
        }
        EditAnswer::Unchanged
    }

    fn reset(&self) {}

    fn open(&self, _photo: &str) -> Result<EditHandle, String> {
        Ok(EditHandle {
            recipe: EditRecipe {
                exposure: 50,
                ..EditRecipe::default()
            },
            fingerprint: FINGERPRINT,
        })
    }

    fn save(&self, _photo: &str, _handle: &EditHandle) -> Result<(), StoreError> {
        Ok(())
    }

    fn identity(&self, _photo: &str) -> io::Result<PhotoIdentity> {
        Ok(PhotoIdentity {
            fingerprint: FINGERPRINT,
            jpeg: true,
        })
    }

    fn update_many(
        &self,
        targets: &[EditTarget],
        change: &dyn Fn(&EditTarget, &EditRecipe) -> Option<EditRecipe>,
    ) -> Result<EditBatch, StoreError> {
        self.writes.fetch_add(1, Ordering::SeqCst);
        let before = EditRecipe::default();
        let updates = targets
            .iter()
            .filter_map(|target| {
                change(target, &before).map(|after| EditUpdate {
                    target: target.clone(),
                    before: before.clone(),
                    after,
                })
            })
            .collect();
        Ok(EditBatch {
            updates,
            failed: Vec::new(),
        })
    }
}

const FINGERPRINT: Fingerprint = Fingerprint {
    hash: [0; 32],
    length: 1,
};

/// Counts the ratings it is asked to write.
#[derive(Default)]
struct Ratings {
    writes: AtomicUsize,
}

impl MetadataWriter for Ratings {
    fn write(
        &self,
        _photo: &str,
        _change: &XmpChange,
        _expected: Option<&XmpChange>,
    ) -> Result<Replaced, MetadataFailure> {
        self.writes.fetch_add(1, Ordering::SeqCst);
        Ok(Replaced::Nothing)
    }
}

/// A JPEG that is only its EXIF: exposure time `1 / time` s at f/8 and ISO 100.
fn exposed(time: u32) -> Vec<u8> {
    let mut tiff = b"II".to_vec();
    tiff.extend(42_u16.to_le_bytes());
    tiff.extend(8_u32.to_le_bytes());
    let entry = |tiff: &mut Vec<u8>, tag: u16, kind: u16, value: u32| {
        tiff.extend(tag.to_le_bytes());
        tiff.extend(kind.to_le_bytes());
        tiff.extend(1_u32.to_le_bytes());
        tiff.extend(value.to_le_bytes());
    };
    // IFD0: the pointer to the Exif IFD at 26.
    tiff.extend(1_u16.to_le_bytes());
    entry(&mut tiff, 0x8769, 4, 26);
    tiff.extend(0_u32.to_le_bytes());
    // The Exif IFD: the two rationals follow it, at 68 and 76.
    tiff.extend(3_u16.to_le_bytes());
    entry(&mut tiff, 0x829A, 5, 68);
    entry(&mut tiff, 0x829D, 5, 76);
    entry(&mut tiff, 0x8827, 3, 100);
    tiff.extend(0_u32.to_le_bytes());
    for value in [1, time, 8, 1] {
        tiff.extend(u32::to_le_bytes(value));
    }
    let length = u16::try_from(tiff.len() + 8).expect("a short block");
    let mut jpeg = vec![0xFF, 0xD8, 0xFF, 0xE1];
    jpeg.extend(length.to_be_bytes());
    jpeg.extend(b"Exif\0\0");
    jpeg.extend(tiff);
    jpeg.extend([0xFF, 0xD9]);
    jpeg
}

struct Rig {
    env: MainEnv,
    blender: Arc<Blender>,
    edits: Arc<Edits>,
    paths: Vec<String>,
}

impl Rig {
    /// The eight photos opened on the first, in the grid of the workspace. `times`: the EXIF of the first files.
    fn with(times: &[u32]) -> Self {
        let mut env = MainEnv::new();
        env.vm.set_workspace_store(
            Arc::new(NoStore),
            WorkspaceSettings {
                layout: LayoutChoice::Workspace,
                ..WorkspaceSettings::default()
            },
        );
        let blender = Arc::new(Blender::default());
        env.vm.set_merger(blender.clone());
        env.vm.set_exporter(Arc::new(Exporter));
        let edits = Arc::new(Edits::default());
        env.vm.set_develop(
            Arc::clone(&edits) as Arc<dyn EditSource>,
            Arc::new(render_platform_image),
        );
        let (folder, written) = env.images("album", &NAMES);
        for (path, &time) in written.iter().zip(times) {
            std::fs::write(path, exposed(time)).expect("write");
        }
        env.open(&folder);
        env.vm.show_view(WorkspaceView::Grid);
        env.settle();
        let paths = env.vm.catalog().paths().to_vec();
        Self {
            env,
            blender,
            edits,
            paths,
        }
    }

    /// The photos up to `last` selected, from the current one.
    fn select_to(&mut self, last: usize) {
        let epoch = self.env.vm.folder_load_epoch();
        let path = self.paths[last].clone();
        self.env.vm.select_photo(&path, epoch, SelectKind::Range);
        self.env.settle();
    }

    fn with_three() -> Self {
        let mut rig = Self::with(&[]);
        rig.select_to(2);
        rig
    }

    fn blend(&mut self) {
        self.env.vm.merge_selection();
        self.env.settle();
    }

    /// The question answered and the blend queued.
    fn blend_to_the_job(&mut self) {
        self.env.vm.merge_selection();
        assert!(self.env.runner.run_tagged(MERGE_THREAD), "the planning");
        self.env.pump();
        assert_eq!(self.env.runner.count_of(MERGE_THREAD), 1, "the blend");
    }

    /// An entry of the menu, chosen for the photo on screen.
    fn choose(&mut self, action: MergeAction) {
        self.choose_edit(&EditAction::Merge(action));
    }

    fn choose_edit(&mut self, action: &EditAction) {
        let menu = self.env.vm.edit_menu_state().expect("a quick edit menu");
        self.env.vm.apply_edit_action(&menu.photo, menu.folder_epoch, action);
    }

    fn requests(&self) -> Vec<MergeRequest> {
        lock(&self.blender.requests).clone()
    }

    fn blended(&self) -> Vec<Vec<String>> {
        self.requests()
            .iter()
            .map(|request| request.photos.iter().map(|photo| MainEnv::leaf(&photo.path)).collect())
            .collect()
    }

    fn confirmations(&self) -> Vec<(String, String)> {
        lock(&self.env.dialog.confirmations).clone()
    }

    fn question(&self, files: &[&str], options: MergeOptions, range: Option<f64>) -> String {
        let files: Vec<String> = files.iter().map(|&file| file.to_owned()).collect();
        let folder = Path::new(&self.paths[0]).parent().expect("a folder").join("Merged");
        merge_texts::confirm(
            "en",
            &merge_texts::Question {
                files: &files,
                folder: Some(&folder),
                options,
                range,
            },
        )
    }
}

fn three() -> Vec<Vec<String>> {
    vec![vec!["0.jpg".to_owned(), "1.jpg".to_owned(), "2.jpg".to_owned()]]
}

#[test]
fn one_question_names_the_files_and_the_selected_photos_are_blended() {
    let mut rig = Rig::with_three();

    rig.blend();

    assert_eq!(
        rig.confirmations(),
        [(
            merge_texts::title("en"),
            rig.question(&["0.jpg", "1.jpg", "2.jpg"], MergeOptions::default(), None)
        )]
    );
    assert_eq!(rig.blended(), three());
    let turns: Vec<i32> = rig.requests()[0].photos.iter().map(|photo| photo.turns).collect();
    assert_eq!(turns, [0, 1, 0]);
    assert_eq!(rig.requests()[0].options, MergeOptions::default());
    let status = rig.env.vm.status_text();
    assert!(status.starts_with("Blended: 0-blend.jpg (60 × 40, "), "{status}");
    assert!(!rig.env.vm.is_merging());
}

#[test]
fn the_question_says_how_far_apart_the_exposures_are() {
    // log2((1/15) / (1/250)) = 4.06 and log2((1/100) / (1/125)) = 0.32 stops.
    for (times, shown, little) in [([250, 60, 15], "4.1 EV.", false), ([100, 110, 125], "0.3 EV.", true)] {
        let mut rig = Rig::with(&times);
        rig.select_to(2);

        rig.blend();

        let question = rig.confirmations()[0].1.clone();
        assert!(question.contains(&format!("Exposure range: {shown}")), "{question}");
        assert_eq!(question.contains("will change little"), little, "{question}");
    }
}

#[test]
fn a_no_blends_nothing() {
    let mut rig = Rig::with_three();
    rig.env.dialog.confirm_answer.store(false, Ordering::SeqCst);

    rig.blend();

    assert_eq!(rig.confirmations().len(), 1);
    assert_eq!(rig.requests(), Vec::new());
    assert!(!rig.env.vm.is_merging());
}

#[test]
fn two_to_seven_photos_are_blended() {
    let mut rig = Rig::with(&[]);
    rig.blend();
    assert_eq!(rig.env.vm.status_text(), merge_texts::limits("en"));

    rig.select_to(7);
    let menu = rig.env.vm.edit_menu_state().and_then(|state| state.merge);
    assert!(!menu.expect("offered").can_run, "eight photos");
    rig.blend();
    assert_eq!(rig.env.vm.status_text(), merge_texts::limits("en"));
    assert_eq!(rig.confirmations(), Vec::new());

    for last in [1, 6] {
        let mut rig = Rig::with(&[]);
        rig.select_to(last);
        rig.blend();
        assert_eq!(rig.blended()[0].len(), last + 1);
    }
}

#[test]
fn the_classic_layout_has_no_blend() {
    let mut env = MainEnv::new();
    env.vm.set_merger(Arc::new(Blender::default()));
    env.vm
        .set_develop(Arc::new(Edits::default()), Arc::new(render_platform_image));
    let (folder, _) = env.images("album", &["0.jpg", "1.jpg"]);
    env.open(&folder);

    env.vm.merge_selection();

    assert!(!env.vm.is_merging());
    assert_eq!(env.vm.edit_menu_state().and_then(|state| state.merge), None);
}

#[test]
fn the_options_of_the_menu_are_kept_for_the_next_blend() {
    let mut rig = Rig::with_three();
    for action in [
        MergeAction::Align,
        MergeAction::ReduceMoving,
        MergeAction::Size(OutputSize::Megapixels16),
        MergeAction::Quality(85),
        MergeAction::Quality(1),
    ] {
        rig.choose(action);
    }
    let options = MergeOptions {
        align: false,
        reduce_moving: true,
        quality: 85,
        size: OutputSize::Megapixels16,
        ..MergeOptions::default()
    };

    rig.choose(MergeAction::Run);
    rig.env.settle();

    assert_eq!(
        rig.confirmations()[0].1,
        rig.question(&["0.jpg", "1.jpg", "2.jpg"], options, None)
    );
    assert_eq!(rig.requests()[0].options, options);
}

#[test]
fn a_blend_and_an_export_refuse_each_other() {
    let mut rig = Rig::with_three();
    rig.blend_to_the_job();

    rig.env.vm.export_current();
    assert_eq!(rig.env.vm.status_text(), merge_texts::export_waits("en"));
    assert!(!rig.env.vm.is_exporting());
    rig.env.vm.merge_selection();
    assert_eq!(rig.env.vm.status_text(), merge_texts::busy("en"));
    assert_eq!(rig.env.runner.count_of(MERGE_THREAD), 1);
    rig.env.settle();
    assert_eq!(rig.blended(), three());

    rig.env.vm.export_current();
    assert!(rig.env.vm.is_exporting());
    rig.env.vm.merge_selection();
    assert_eq!(rig.env.vm.status_text(), merge_texts::blend_waits("en"));
    assert!(!rig.env.vm.is_merging());
    rig.env.settle();
}

#[test]
fn an_export_of_one_photo_is_refused_while_a_blend_runs() {
    let mut rig = Rig::with_three();
    rig.blend_to_the_job();
    rig.env.vm.apply_workspace_command(ReviewCommand::WORKSPACE_ESCAPE);

    rig.env.vm.export_current();

    assert_eq!(rig.env.vm.status_text(), merge_texts::export_waits("en"));
    rig.env.settle();
}

#[test]
fn a_smaller_result_is_said_without_naming_one_cause() {
    let mut rig = Rig::with_three();
    rig.blender.reduced.store(true, Ordering::SeqCst);

    rig.blend();

    let status = rig.env.vm.status_text();
    assert!(status.ends_with(&merge_texts::done_reduced("en")), "{status}");
    assert_eq!(
        merge_texts::done_reduced("en"),
        "Made smaller than the photos (size limit or free memory)."
    );
}

#[test]
fn what_would_change_the_photos_of_a_running_blend_is_refused() {
    let mut rig = Rig::with(&[]);
    rig.env.vm.toggle_edit_mode();
    rig.env.settle();
    rig.choose_edit(&EditAction::Copy);
    rig.env.vm.show_view(WorkspaceView::Grid);
    rig.env.settle();
    rig.select_to(2);
    // A paste to take back.
    rig.choose_edit(&EditAction::Paste);
    rig.env.settle();
    assert_eq!(rig.edits.writes.load(Ordering::SeqCst), 1);
    let ratings = Arc::new(Ratings::default());
    rig.env.vm.set_metadata_writer(ratings.clone(), true);
    rig.env.settle();
    rig.blend_to_the_job();
    let asked = rig.confirmations().len();
    let busy = rig.env.text("core.undo.busy");

    rig.env.vm.recycle();
    assert_eq!(rig.env.vm.status_text(), busy, "recycle");

    let stars = XmpChange::Rating(Rating::new(3).expect("stars"));
    rig.env
        .vm
        .apply_metadata_command(ReviewCommand::metadata(&stars, true).expect("a command"));
    assert_eq!(rig.env.vm.status_text(), busy, "rating");

    rig.choose_edit(&EditAction::Paste);
    assert_eq!(rig.env.vm.status_text(), busy, "paste");

    // The blend is the newest operation; the key after it reaches the paste.
    rig.env.vm.undo();
    assert_eq!(rig.env.vm.status_text(), batch_texts::nothing_to_undo("en"));
    rig.env.vm.undo();
    assert_eq!(rig.env.vm.status_text(), busy, "undo of the paste");

    assert_eq!(rig.confirmations().len(), asked);
    rig.env.settle();
    assert!(rig.paths.iter().all(|path| Path::new(path).exists()));
    assert_eq!(ratings.writes.load(Ordering::SeqCst), 0);
    assert_eq!(rig.edits.writes.load(Ordering::SeqCst), 1);
    assert_eq!(rig.blended(), three());
}

#[test]
fn esc_stops_the_planning_before_the_question() {
    let mut rig = Rig::with_three();
    rig.env.vm.merge_selection();

    assert!(rig.env.vm.cancel_merge());
    assert!(!rig.env.vm.cancel_merge(), "already cancelled");
    rig.env.settle();

    assert_eq!(rig.confirmations(), Vec::new());
    assert_eq!(rig.requests(), Vec::new());
    assert_eq!(rig.env.vm.status_text(), merge_texts::canceled("en"));
    assert!(!rig.env.vm.is_merging());
}

#[test]
fn esc_stops_the_queued_blend() {
    let mut rig = Rig::with_three();
    rig.blend_to_the_job();

    assert!(rig.env.vm.cancel_merge());
    rig.env.settle();

    assert_eq!(rig.requests(), Vec::new());
    assert_eq!(rig.env.vm.status_text(), merge_texts::canceled("en"));
    assert!(!rig.env.vm.is_merging());
}

#[test]
fn a_change_of_the_set_before_the_question_cancels_all() {
    let mut rig = Rig::with_three();
    rig.env.vm.merge_selection();
    let epoch = rig.env.vm.folder_load_epoch();
    let fourth = rig.paths[3].clone();
    rig.env.vm.select_photo(&fourth, epoch, SelectKind::Toggle);

    rig.env.settle();

    assert_eq!(rig.confirmations(), Vec::new());
    assert_eq!(rig.requests(), Vec::new());
    assert_eq!(rig.env.vm.status_text(), merge_texts::selection_changed("en"));
    assert!(!rig.env.vm.is_merging());
}

#[test]
fn another_folder_while_the_question_is_open_cancels_all() {
    let mut rig = Rig::with_three();
    let clock = Arc::clone(&rig.env.clock);
    *lock(&rig.env.dialog.on_confirm) = Some(Box::new(move || {
        clock.next_folder();
    }));

    rig.blend();

    assert_eq!(rig.confirmations().len(), 1);
    assert_eq!(rig.requests(), Vec::new());
    assert_eq!(rig.env.vm.status_text(), merge_texts::selection_changed("en"));
    assert!(!rig.env.vm.is_merging());
}

#[test]
fn a_photo_gone_before_the_question_stops_the_blend() {
    let mut rig = Rig::with_three();
    std::fs::remove_file(&rig.paths[1]).expect("remove");

    rig.blend();

    assert_eq!(rig.confirmations(), Vec::new());
    assert_eq!(rig.requests(), Vec::new());
    assert_eq!(rig.env.vm.status_text(), merge_texts::missing("en", "1.jpg"));
    assert!(!rig.env.vm.is_merging());
}

#[test]
fn a_failure_reported_while_a_blend_runs_stays_beside_its_result() {
    let mut rig = Rig::with_three();
    rig.blend_to_the_job();
    rig.env.vm.set_failure_status("A rating was not saved.");

    // The stage and the end of the job.
    rig.env.settle();

    let status = rig.env.vm.status_text();
    assert!(status.starts_with("A rating was not saved.\n"), "{status}");
    assert!(status.contains("0-blend.jpg"), "{status}");
}

#[test]
fn a_failure_reported_while_a_blend_runs_stays_when_it_is_canceled() {
    let mut rig = Rig::with_three();
    rig.blend_to_the_job();
    rig.env.vm.set_failure_status("A rating was not saved.");
    assert!(rig.env.vm.cancel_merge());

    rig.env.settle();

    assert_eq!(
        rig.env.vm.status_text(),
        format!("A rating was not saved.\n{}", merge_texts::canceled("en"))
    );
    assert!(rig.env.vm.status_needs_attention());
    assert!(!rig.env.vm.is_merging());
}

#[test]
fn a_failure_is_shown_on_the_status_line() {
    let mut rig = Rig::with_three();
    *lock(&rig.blender.failing) = Some(MergeFailure::SizesDiffer);

    rig.blend();

    assert_eq!(
        rig.env.vm.status_text(),
        merge_texts::failed("en", &MergeFailure::SizesDiffer)
    );
    assert!(rig.env.vm.status_needs_attention());
    assert!(!rig.env.vm.is_merging());
}

#[test]
fn a_close_cancels_the_blend_and_waits_for_its_end() {
    let mut rig = Rig::with_three();
    rig.blend_to_the_job();
    let closed = Arc::new(AtomicBool::new(false));
    let flag = Arc::clone(&closed);

    assert!(rig.env.vm.defer_close_for_file_action());
    assert!(
        !rig.env
            .vm
            .when_file_action_idle(Box::new(move || flag.store(true, Ordering::SeqCst)))
    );
    rig.env.vm.show_close_deferred_status();
    assert_eq!(rig.env.vm.status_text(), merge_texts::closing("en"));
    assert!(!closed.load(Ordering::SeqCst), "the job has not ended");
    rig.env.settle();

    assert!(closed.load(Ordering::SeqCst));
    assert_eq!(rig.requests(), Vec::new());
}

#[test]
fn ctrl_z_after_a_blend_does_not_reach_an_older_file_action() {
    let mut rig = Rig::with(&[]);
    rig.env.vm.recycle();
    rig.env.settle();
    rig.paths = rig.env.vm.catalog().paths().to_vec();
    rig.select_to(1);
    rig.blend();
    assert_eq!(rig.blended().len(), 1);

    rig.env.vm.undo();
    rig.env.settle();

    assert_eq!(rig.env.vm.status_text(), batch_texts::nothing_to_undo("en"));
    assert_eq!(rig.env.bin.restore_calls(), 0);
}

#[test]
fn a_panorama_asks_its_own_question_and_takes_more_photos_than_a_blend() {
    let mut rig = Rig::with(&[]);
    rig.select_to(7);
    let menu = rig
        .env
        .vm
        .edit_menu_state()
        .and_then(|state| state.merge)
        .expect("offered");
    assert!(menu.can_join && !menu.can_run, "eight photos");
    rig.choose(MergeAction::Trim);

    rig.choose(MergeAction::Panorama);
    rig.env.settle();

    let options = MergeOptions {
        kind: MergeKind::Panorama,
        trim: false,
        ..MergeOptions::default()
    };
    let files: Vec<String> = NAMES.iter().map(|&name| name.to_owned()).collect();
    let folder = Path::new(&rig.paths[0]).parent().expect("a folder").join("Merged");
    let question = panorama::confirm(
        "en",
        &merge_texts::Question {
            files: &files,
            folder: Some(&folder),
            options,
            range: None,
        },
    );
    assert_eq!(rig.confirmations(), [(panorama::title("en"), question)]);
    assert_eq!(rig.requests()[0].options, options);
    assert_eq!(rig.requests()[0].photos.len(), 8);
    let status = rig.env.vm.status_text();
    assert!(status.starts_with("Panorama: 0-blend.jpg (60 × 40, "), "{status}");

    // The blend that follows is a blend again.
    rig.select_to(2);
    rig.blend();
    assert_eq!(rig.requests()[1].options.kind, MergeKind::Blend);
}

#[test]
fn a_running_panorama_refuses_what_a_blend_refuses_in_its_own_words() {
    let mut rig = Rig::with_three();
    rig.env.vm.panorama_selection();
    assert!(rig.env.runner.run_tagged(MERGE_THREAD), "the planning");
    rig.env.pump();

    let menu = rig
        .env
        .vm
        .edit_menu_state()
        .and_then(|state| state.merge)
        .expect("offered");
    assert!(menu.running && menu.joining && !menu.can_join && !menu.can_run);
    rig.env.vm.export_current();
    assert_eq!(rig.env.vm.status_text(), panorama::export_waits("en"));
    rig.env.vm.merge_selection();
    assert_eq!(rig.env.vm.status_text(), panorama::busy("en"));

    assert!(rig.env.vm.cancel_merge());
    rig.env.settle();

    assert_eq!(rig.requests(), Vec::new());
    assert_eq!(rig.env.vm.status_text(), panorama::canceled("en"));
}

#[test]
fn one_photo_is_no_panorama() {
    let mut rig = Rig::with(&[]);

    rig.env.vm.panorama_selection();

    assert_eq!(rig.env.vm.status_text(), panorama::limits("en"));
    assert!(!rig.env.vm.is_merging());
}
