//! Rating, flag and label on the selected photos as one batch, and its Undo (ADR-D-2026-12-24, multi-select). Rust-only,
//! no C# counterpart. Synthetic JPEGs under a `TempRoot` only; a held "metadata-write" job is a batch not written yet.

use crate::support;

use std::collections::HashSet;
use std::io;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use pr_app::coordinators::export::{ExportFailure, ExportRequest, ExportStage, Exported, JpegExporter};
use pr_app::coordinators::metadata::{MetadataFailure, MetadataWriter, SettingsMetadataWriter};
use pr_app::coordinators::metadata_index::{MetadataSource, PreloadGate};
use pr_app::input::review_command::ReviewCommand;
use pr_app::localization::{batch_rating_texts, batch_texts};
use pr_app::menus::library::{FacetValue, LibraryAction};
use pr_app::viewmodels::main::WorkspaceStore;
use pr_app::workspace::layout::WorkspaceView;
use pr_core::abstractions::{FileReplacer, FileSystem, SystemClock};
use pr_core::io::physical::PhysicalFileSystem;
use pr_core::library::collections::CollectionStore;
use pr_core::library::index::{LibraryFollow, LibraryStore, PhotoRecord, SettingsMarks, Shard, Staleness};
use pr_core::library::meta::{ExifMeta, Stars, XmpMeta};
use pr_core::metadata::{LabelNames, Rating, Replaced, XmpChange, patch_jpeg, read_jpeg_xmp, read_photo_xmp};
use pr_core::model::RawPairMode;
use pr_core::settings::workspace_settings::{LayoutChoice, WorkspaceSettings};
use pr_core::sync::CancelToken;
use pr_test_support::RecordingLog;
use support::main_env::{EnvOptions, MainEnv};
use support::preview_fakes::{Gate, lock};

const WRITE: &str = "metadata-write";

struct NoStore;

impl WorkspaceStore for NoStore {
    fn save(&self, _value: &WorkspaceSettings) -> io::Result<()> {
        Ok(())
    }
}

/// `ReplaceFileW` in miniature (two renames), on files of the test root only.
struct RenameReplacer;

impl FileReplacer for RenameReplacer {
    fn is_read_only(&self, path: &Path) -> io::Result<bool> {
        Ok(std::fs::metadata(path)?.permissions().readonly())
    }

    fn replace(&self, target: &Path, replacement: &Path, displaced: &Path) -> io::Result<()> {
        std::fs::rename(target, displaced)?;
        std::fs::rename(replacement, target)
    }
}

/// Writes nothing: records the file name of every write, fails for `failing`, and does not know what `unknown` held.
#[derive(Default)]
struct Scripted {
    calls: Mutex<Vec<String>>,
    failing: HashSet<&'static str>,
    all_fail: bool,
    /// Files that hold the asked value already, once `unchanged` is set.
    unchanged: AtomicBool,
    unknown: HashSet<&'static str>,
    /// The write of this file opens the first gate and waits for the second.
    stop_at: Option<(&'static str, Arc<Gate>, Arc<Gate>)>,
}

impl MetadataWriter for Scripted {
    fn write(
        &self,
        photo: &str,
        change: &XmpChange,
        _expected: Option<&XmpChange>,
    ) -> Result<Replaced, MetadataFailure> {
        let name = MainEnv::leaf(photo);
        lock(&self.calls).push(name.clone());
        if let Some((stop, reached, release)) = &self.stop_at
            && name == *stop
        {
            reached.open();
            assert!(release.wait(), "released");
        }
        if self.all_fail || self.failing.contains(name.as_str()) {
            return Err(MetadataFailure::Folder(io::Error::other("fake")));
        }
        if self.unchanged.load(Ordering::SeqCst) {
            return Ok(Replaced::Nothing);
        }
        if self.unknown.contains(name.as_str()) {
            return Ok(Replaced::Unknown);
        }
        Ok(Replaced::Value {
            previous: stars(1),
            written: change.clone(),
        })
    }
}

/// Every sidecar on disk is unrated, so only a noted value can match a rating filter.
struct Unrated;

impl MetadataSource for Unrated {
    fn exif(&self, _photo: &str) -> Option<ExifMeta> {
        None
    }

    fn label_names(&self) -> LabelNames {
        LabelNames::default()
    }

    fn xmp(&self, _photo: &str, _names: &LabelNames) -> XmpMeta {
        XmpMeta::default()
    }
}

struct IdleGate;

impl PreloadGate for IdleGate {
    fn wait_idle(&self, _timeout: Duration) -> bool {
        true
    }
}

fn segment(code: u8, payload: &[u8]) -> Vec<u8> {
    let length = u16::try_from(payload.len() + 2).expect("short segment");
    [&[0xFF, code][..], &length.to_be_bytes(), payload].concat()
}

fn jpeg() -> Vec<u8> {
    [
        vec![0xFF, 0xD8],
        segment(0xC0, &[8, 0, 1, 0, 1, 1, 1, 0x11, 0]),
        segment(0xDA, &[1, 1, 0, 0, 63, 0]),
        vec![7, 0xFF, 0xD9],
    ]
    .concat()
}

fn stars(value: u8) -> XmpChange {
    XmpChange::Rating(Rating::new(value).expect("stars"))
}

struct Rig {
    env: MainEnv,
    folder: String,
}

impl Rig {
    /// `files` opened in the grid of the workspace, RAW and JPEG as separate entries. `connect` adds the writer.
    fn new<S: AsRef<str>>(files: &[S], connect: impl FnOnce(&mut MainEnv)) -> Self {
        let mut env = MainEnv::with_options(EnvOptions {
            settings: Box::new(|settings| {
                settings.raw_support_enabled = true;
                settings.raw_pair_mode = RawPairMode::Separate;
            }),
            ..EnvOptions::default()
        });
        env.vm.set_workspace_store(
            Arc::new(NoStore),
            WorkspaceSettings {
                layout: LayoutChoice::Workspace,
                ..WorkspaceSettings::default()
            },
        );
        connect(&mut env);
        env.settle();
        let files: Vec<&str> = files.iter().map(AsRef::as_ref).collect();
        let (folder, paths) = env.images("album", &files);
        for path in paths
            .iter()
            .filter(|path| path.ends_with(".jpg") || path.ends_with(".jpeg"))
        {
            std::fs::write(path, jpeg()).expect("photo");
        }
        env.open(&folder);
        env.vm.show_view(WorkspaceView::Grid);
        env.settle();
        Self { env, folder }
    }

    /// The production writer, with writing into JPEG files as `jpeg_on` says.
    fn real<S: AsRef<str>>(files: &[S], jpeg_on: bool) -> Self {
        Self::new(files, |env| {
            let settings_file = env.paths.metadata_settings_file();
            std::fs::create_dir_all(settings_file.parent().expect("data folder")).expect("data folder");
            std::fs::write(
                &settings_file,
                format!(r#"{{"ratingEnabled":true,"jpegXmp":{jpeg_on}}}"#),
            )
            .expect("settings");
            let file_system: Arc<dyn FileSystem> = Arc::new(PhysicalFileSystem);
            let writer = Arc::new(SettingsMetadataWriter::new(
                file_system,
                Arc::new(RenameReplacer),
                Arc::new(SystemClock),
                settings_file,
                env.root.join("xmp-backup"),
            ));
            env.vm.set_metadata_writer(writer.clone(), true);
            env.vm.set_rating_store(writer);
        })
    }

    fn scripted(writer: &Arc<Scripted>) -> Self {
        let writer = Arc::clone(writer);
        Self::new(&["0.jpg", "1.jpg", "2.jpg", "3.jpg"], move |env| {
            env.vm.set_metadata_writer(writer, true);
        })
    }

    /// Every photo, the first one current.
    fn select_all(&mut self) {
        self.env.vm.select_all_shown();
        self.env.settle();
    }

    /// The key, without running the writes.
    fn press(&mut self, value: u8) {
        self.env
            .vm
            .apply_metadata_command(ReviewCommand::metadata(&stars(value), true).expect("a command"));
    }

    fn rate(&mut self, value: u8) {
        self.press(value);
        self.env.settle();
    }

    fn undo(&mut self) {
        self.env.vm.undo();
        self.env.settle();
    }

    fn path(&self, name: &str) -> String {
        Path::new(&self.folder).join(name).to_string_lossy().into_owned()
    }

    fn jpeg_stars(&self, name: &str) -> Option<u8> {
        read_jpeg_xmp(&PhysicalFileSystem, &self.path(name), &LabelNames::default())
            .expect("jpeg")
            .rating
            .map(Rating::stars)
    }

    fn sidecar_stars(&self, photo: &str) -> Option<u8> {
        read_photo_xmp(&PhysicalFileSystem, &self.path(photo), &LabelNames::default())
            .expect("sidecar")
            .rating
            .map(Rating::stars)
    }

    fn sidecars(&self) -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(&self.folder)
            .expect("folder")
            .map(|entry| entry.expect("entry").file_name().to_string_lossy().into_owned())
            .filter(|name| name.ends_with(".xmp"))
            .collect();
        names.sort();
        names
    }

    fn selected(&self) -> Vec<String> {
        self.env
            .vm
            .selected_photos()
            .iter()
            .map(|path| MainEnv::leaf(path))
            .collect()
    }

    fn confirmations(&self) -> Vec<String> {
        lock(&self.env.dialog.confirmations)
            .iter()
            .map(|(_, message)| message.clone())
            .collect()
    }

    fn errors(&self) -> Vec<(String, String)> {
        lock(&self.env.dialog.errors).clone()
    }
}

const PAIR_AND_LONE: [&str; 3] = ["a.cr3", "a.jpg", "b.jpg"];

#[test]
fn a_separate_raw_and_jpeg_get_one_sidecar_and_one_jpeg_write() {
    let mut rig = Rig::real(&PAIR_AND_LONE, true);
    rig.select_all();
    assert_eq!(rig.env.vm.selected_count(), 3);
    let shown = rig.env.vm.catalog().current_index();

    rig.rate(3);

    assert_eq!(
        rig.confirmations(),
        [batch_rating_texts::confirm("en", &stars(3), 3, 2, false)]
    );
    assert_eq!(rig.sidecars(), ["a.xmp"]);
    assert_eq!(rig.sidecar_stars("a.cr3"), Some(3));
    assert_eq!((rig.jpeg_stars("a.jpg"), rig.jpeg_stars("b.jpg")), (Some(3), Some(3)));
    assert_eq!(rig.env.vm.status_text(), batch_rating_texts::summary("en", 3, 0, 0));
    assert_eq!(rig.env.vm.catalog().current_index(), shown, "no auto-advance");
    assert_eq!(rig.env.vm.selected_count(), 3);
    assert_eq!(rig.errors(), Vec::new());
}

#[test]
fn one_ctrl_z_takes_the_whole_batch_back() {
    let mut rig = Rig::real(&PAIR_AND_LONE, true);
    rig.select_all();
    rig.rate(3);

    rig.undo();

    assert_eq!(rig.confirmations().len(), 2);
    assert_eq!(rig.confirmations()[1], batch_rating_texts::confirm_undo("en", 3, 2));
    assert_eq!(rig.sidecar_stars("a.cr3"), Some(0));
    assert_eq!((rig.jpeg_stars("a.jpg"), rig.jpeg_stars("b.jpg")), (Some(0), Some(0)));
    assert_eq!(
        rig.env.vm.status_text(),
        batch_rating_texts::undo_summary("en", 3, 0, 0)
    );
    assert!(!rig.env.vm.is_file_action_in_progress());

    rig.undo();
    assert_eq!(rig.confirmations().len(), 2, "one level");
}

#[test]
fn a_change_made_outside_is_kept_and_counted_by_the_undo() {
    let mut rig = Rig::real(&PAIR_AND_LONE, true);
    rig.select_all();
    rig.rate(3);
    let changed = std::fs::read(rig.path("b.jpg")).expect("photo");
    let outside = patch_jpeg(&changed, &stars(5), &LabelNames::default(), "2030-01-01T00:00:00Z")
        .expect("patch")
        .expect("changed");
    std::fs::write(rig.path("b.jpg"), outside).expect("photo");

    rig.undo();

    assert_eq!(rig.jpeg_stars("b.jpg"), Some(5));
    assert_eq!(rig.jpeg_stars("a.jpg"), Some(0));
    assert_eq!(
        rig.env.vm.status_text(),
        batch_rating_texts::undo_summary("en", 2, 1, 0)
    );
    let errors = rig.errors();
    assert_eq!(errors.len(), 1, "one dialog");
    assert!(errors[0].1.contains("b.jpg"), "{errors:?}");
}

#[test]
fn an_unknown_old_value_is_counted_and_not_written_by_the_undo() {
    let writer = Arc::new(Scripted {
        unknown: HashSet::from(["2.jpg"]),
        ..Scripted::default()
    });
    let mut rig = Rig::scripted(&writer);
    rig.select_all();
    rig.rate(3);
    assert_eq!(lock(&writer.calls).len(), 4);

    rig.undo();

    assert_eq!(lock(&writer.calls)[4..], ["0.jpg", "1.jpg", "3.jpg"]);
    assert_eq!(
        rig.env.vm.status_text(),
        batch_rating_texts::undo_summary("en", 3, 1, 0)
    );
    assert!(rig.errors()[0].1.contains("2.jpg"));
}

#[test]
fn failures_are_reported_once_and_selected_again() {
    let writer = Arc::new(Scripted {
        failing: HashSet::from(["0.jpg", "2.jpg"]),
        ..Scripted::default()
    });
    let mut rig = Rig::scripted(&writer);
    rig.select_all();

    rig.rate(3);

    let errors = rig.errors();
    assert_eq!(errors.len(), 1, "one dialog for the batch");
    assert!(
        errors[0].1.contains("0.jpg") && errors[0].1.contains("2.jpg"),
        "{errors:?}"
    );
    assert_eq!(rig.env.vm.status_text(), batch_rating_texts::summary("en", 2, 2, 0));
    assert_eq!(rig.selected(), ["0.jpg", "2.jpg"]);
}

#[test]
fn a_no_writes_nothing() {
    let writer = Arc::new(Scripted::default());
    let mut rig = Rig::scripted(&writer);
    rig.select_all();
    rig.env.dialog.confirm_answer.store(false, Ordering::SeqCst);

    rig.rate(3);

    assert_eq!(rig.confirmations().len(), 1);
    assert!(lock(&writer.calls).is_empty());
    assert_eq!(rig.env.vm.selected_count(), 4);
}

#[test]
fn another_folder_while_the_question_is_open_writes_nothing() {
    let writer = Arc::new(Scripted::default());
    let mut rig = Rig::scripted(&writer);
    rig.select_all();
    let clock = Arc::clone(&rig.env.clock);
    *lock(&rig.env.dialog.on_confirm) = Some(Box::new(move || {
        clock.next_folder();
    }));

    rig.rate(3);

    assert!(lock(&writer.calls).is_empty());
    assert_eq!(rig.env.vm.status_text(), batch_rating_texts::list_changed("en"));
}

#[test]
fn esc_drops_the_changes_that_wait() {
    let writer = Arc::new(Scripted::default());
    let mut rig = Rig::scripted(&writer);
    rig.select_all();
    rig.press(3);

    assert!(rig.env.vm.cancel_batch());
    assert!(!rig.env.vm.cancel_batch(), "nothing waits any more");
    rig.env.settle();

    assert!(lock(&writer.calls).is_empty());
    assert_eq!(rig.env.vm.status_text(), batch_rating_texts::summary("en", 0, 0, 4));
    assert_eq!(rig.env.vm.selected_count(), 4);
    assert_eq!(rig.errors(), Vec::new());
}

/// Counts the exports that ran.
#[derive(Default)]
struct Exports(Mutex<usize>);

impl JpegExporter for Exports {
    fn export(
        &self,
        _request: &ExportRequest,
        _cancel: &CancelToken,
        _stage: &dyn Fn(ExportStage),
    ) -> Result<Exported, ExportFailure> {
        *lock(&self.0) += 1;
        Err(ExportFailure::PhotoMissing)
    }
}

#[test]
fn esc_that_drops_the_writes_of_a_photo_starts_its_waiting_export() {
    let writer = Arc::new(Scripted::default());
    let mut rig = Rig::scripted(&writer);
    let exports = Arc::new(Exports::default());
    rig.env.vm.set_exporter(exports.clone());
    rig.select_all();
    rig.press(3);
    // Classic has no selection; the rating batch goes on.
    rig.env.vm.switch_layout();
    rig.env.vm.export_current();
    assert!(rig.env.vm.is_exporting());

    assert!(rig.env.vm.cancel_batch());
    rig.env.settle_holding("everything but the writes", &[WRITE], |_| false);

    assert_eq!(*lock(&exports.0), 1);
    assert!(!rig.env.vm.is_exporting());
}

#[test]
fn another_batch_and_a_delete_are_refused_until_the_writes_end() {
    let mut rig = Rig::real(&["0.jpg", "1.jpg", "2.jpg"], true);
    rig.select_all();
    rig.press(3);
    assert_eq!(rig.env.runner.count_of(WRITE), 1, "one job for the whole batch");
    let busy = rig.env.text("core.undo.busy");

    rig.press(4);
    assert_eq!(rig.env.vm.status_text(), busy);
    rig.env.vm.set_status_text("");
    rig.env.vm.recycle();
    assert_eq!(rig.env.vm.status_text(), busy);
    assert_eq!(rig.confirmations().len(), 1);
    rig.env.settle();

    // Planned with the stats the writes left.
    rig.env.vm.recycle();
    rig.env.settle();
    assert_eq!(rig.env.bin.recycled().len(), 3);
    assert_eq!(rig.env.vm.status_text(), batch_texts::delete_summary("en", 3, 0, 0));
}

#[test]
fn five_hundred_rewritten_photos_restart_preload_once() {
    let names: Vec<String> = (0..500).map(|index| format!("{index:03}.jpg")).collect();
    let mut rig = Rig::real(&names, true);
    rig.select_all();
    rig.env.preload.clear_events();

    rig.rate(3);

    assert_eq!(rig.env.preload.preload_centers(), [0]);
    assert_eq!(rig.env.vm.status_text(), batch_rating_texts::summary("en", 500, 0, 0));
    assert_eq!(rig.jpeg_stars("499.jpg"), Some(3));
}

#[test]
fn two_jpeg_files_of_one_base_name_are_both_written() {
    for files in [&["a.jpeg", "a.jpg"][..], &["a.cr3", "a.jpeg", "a.jpg"]] {
        let mut rig = Rig::real(files, true);
        rig.select_all();

        rig.rate(3);

        assert_eq!(
            rig.confirmations(),
            [batch_rating_texts::confirm("en", &stars(3), files.len(), 2, false)]
        );
        assert_eq!((rig.jpeg_stars("a.jpg"), rig.jpeg_stars("a.jpeg")), (Some(3), Some(3)));
        assert_eq!(
            rig.env.vm.status_text(),
            batch_rating_texts::summary("en", files.len(), 0, 0)
        );

        rig.undo();

        assert_eq!((rig.jpeg_stars("a.jpg"), rig.jpeg_stars("a.jpeg")), (Some(0), Some(0)));
        assert_eq!(rig.errors(), Vec::new());
    }
}

#[test]
fn the_question_names_a_jpeg_without_raw_only_when_there_is_one() {
    for (files, lone) in [(&PAIR_AND_LONE[..], true), (&["a.cr3", "a.jpg"][..], false)] {
        let mut rig = Rig::real(files, false);
        rig.select_all();
        rig.env.dialog.confirm_answer.store(false, Ordering::SeqCst);

        rig.rate(3);

        assert_eq!(
            rig.confirmations(),
            [batch_rating_texts::confirm("en", &stars(3), files.len(), 0, lone)]
        );
    }
}

#[test]
fn the_filter_counts_are_asked_for_once_per_batch_and_not_per_photo() {
    let writer = Arc::new(Scripted::default());
    let mut rig = Rig::scripted(&writer);
    rig.select_all();
    let before = rig.env.vm.workspace_revisions().library;

    rig.rate(3);

    // Once at the key, once at the end.
    assert_eq!(rig.env.vm.workspace_revisions().library - before, 2);
}

#[test]
fn a_batch_newer_than_a_delete_is_taken_back_first() {
    let writer = Arc::new(Scripted::default());
    let mut rig = Rig::scripted(&writer);
    rig.env.vm.recycle();
    rig.env.settle();
    assert_eq!(rig.env.names().len(), 3);
    rig.select_all();
    rig.rate(3);

    rig.undo();

    assert_eq!(lock(&writer.calls).len(), 6, "three writes and their Undo");
    assert_eq!(rig.env.bin.restore_calls(), 0);
}

#[test]
fn a_batch_that_changed_nothing_is_not_skipped_silently_by_ctrl_z() {
    let writer = Arc::new(Scripted::default());
    let mut rig = Rig::scripted(&writer);
    // One rating of the current photo, older than the batch.
    rig.rate(3);
    writer.unchanged.store(true, Ordering::SeqCst);
    rig.select_all();
    rig.rate(5);
    let written = lock(&writer.calls).len();

    rig.undo();

    assert_eq!(rig.env.vm.status_text(), batch_texts::nothing_to_undo("en"));
    assert_eq!(lock(&writer.calls).len(), written, "nothing older is taken back");
    assert!(!rig.env.vm.is_file_action_in_progress());

    rig.undo();

    assert_eq!(lock(&writer.calls).len(), written + 1, "now the older rating");
}

#[test]
fn a_delete_newer_than_a_batch_is_taken_back_first() {
    let writer = Arc::new(Scripted::default());
    let mut rig = Rig::scripted(&writer);
    rig.select_all();
    rig.rate(3);
    // The Classic layout has no selection, so the Delete takes one file.
    rig.env.vm.switch_layout();
    rig.env.settle();
    assert_eq!(rig.env.vm.selected_count(), 0);
    rig.env.vm.recycle();
    rig.env.settle();
    assert_eq!(rig.env.names().len(), 3);

    rig.undo();

    assert_eq!(rig.env.bin.restore_calls(), 1);
    assert_eq!(rig.env.names().len(), 4);
    assert_eq!(lock(&writer.calls).len(), 4, "the batch stays");
}

#[test]
fn esc_after_some_writes_counts_both_and_selects_what_was_not_written() {
    let writer = Arc::new(Scripted {
        stop_at: Some(("1.jpg", Gate::new(), Gate::new())),
        ..Scripted::default()
    });
    let mut rig = Rig::scripted(&writer);
    rig.select_all();
    rig.press(3);
    let (_, reached, release) = writer.stop_at.as_ref().expect("a stop");
    let runner = Arc::clone(&rig.env.runner);
    let worker = std::thread::spawn(move || runner.run_tagged(WRITE));
    assert!(reached.wait(), "the second write started");

    assert!(rig.env.vm.cancel_batch());
    release.open();
    assert!(worker.join().expect("worker"));
    rig.env.settle();

    assert_eq!(lock(&writer.calls)[..], ["0.jpg", "1.jpg"]);
    assert_eq!(rig.env.vm.status_text(), batch_rating_texts::summary("en", 2, 0, 2));
    assert_eq!(rig.selected(), ["2.jpg", "3.jpg"]);
}

#[test]
fn a_rating_filter_does_not_show_what_failed_or_was_dropped() {
    let writer = Arc::new(Scripted {
        failing: HashSet::from(["0.jpg"]),
        stop_at: Some(("1.jpg", Gate::new(), Gate::new())),
        ..Scripted::default()
    });
    let connected = Arc::clone(&writer);
    let mut rig = Rig::new(&["0.jpg", "1.jpg", "2.jpg", "3.jpg"], move |env| {
        env.vm.set_metadata_index(Arc::new(Unrated), Arc::new(IdleGate));
        env.vm.set_metadata_writer(connected, true);
    });
    rig.select_all();
    rig.press(3);
    let (_, reached, release) = writer.stop_at.as_ref().expect("a stop");
    let runner = Arc::clone(&rig.env.runner);
    let worker = std::thread::spawn(move || runner.run_tagged(WRITE));
    assert!(reached.wait(), "the second write started");
    assert!(rig.env.vm.cancel_batch());
    release.open();
    assert!(worker.join().expect("worker"));
    rig.env.settle();

    let epoch = rig.env.vm.folder_load_epoch();
    let three = LibraryAction::Toggle(FacetValue::Rating(Stars::from_value(3)));
    rig.env.vm.apply_library_action(epoch, &three);
    rig.env.settle();

    let catalog = rig.env.vm.catalog();
    let listed: Vec<String> = (0..catalog.count())
        .map(|at| MainEnv::leaf(catalog.path_at(at)))
        .collect();
    assert_eq!(listed, ["1.jpg"]);
}

#[test]
fn esc_during_the_undo_keeps_what_was_not_taken_back_on_offer() {
    let writer = Arc::new(Scripted::default());
    let mut rig = Rig::scripted(&writer);
    rig.select_all();
    rig.rate(3);
    rig.env.vm.undo();

    assert!(rig.env.vm.cancel_batch());
    rig.env.settle();
    assert_eq!(
        rig.env.vm.status_text(),
        batch_rating_texts::undo_summary("en", 0, 0, 4)
    );
    assert_eq!(lock(&writer.calls).len(), 4);

    rig.undo();

    assert_eq!(lock(&writer.calls).len(), 8);
    assert_eq!(rig.confirmations()[2], batch_rating_texts::confirm_undo("en", 4, 0));
}

#[test]
fn a_window_close_lists_at_most_twenty_failed_writes() {
    let writer = Arc::new(Scripted {
        all_fail: true,
        ..Scripted::default()
    });
    let names: Vec<String> = (0..25).map(|index| format!("{index:02}.jpg")).collect();
    let connected = Arc::clone(&writer);
    let mut rig = Rig::new(&names, move |env| {
        env.vm.set_metadata_writer(connected, true);
    });
    rig.select_all();
    rig.press(3);

    assert!(rig.env.vm.defer_close_for_file_action());
    rig.env.settle();

    let errors = rig.errors();
    assert_eq!(errors.len(), 1, "{errors:?}");
    let lines: Vec<&str> = errors[0].1.lines().collect();
    assert_eq!(lines.len(), 21, "{lines:?}");
    assert_eq!(lines[20], "…and 5 more");
}

#[test]
fn a_window_close_waits_for_every_write_of_the_batch() {
    let writer = Arc::new(Scripted::default());
    let mut rig = Rig::scripted(&writer);
    rig.select_all();
    rig.press(3);

    assert!(rig.env.vm.defer_close_for_file_action());
    rig.env.vm.show_close_deferred_status();
    rig.env.settle();

    assert_eq!(lock(&writer.calls).len(), 4);
}

/// An empty library, connected to the view model.
fn follow_library(env: &mut MainEnv) -> Arc<LibraryStore> {
    let data = std::path::PathBuf::from(env.folder("library-data"));
    let store = Arc::new(LibraryStore::new(
        Arc::new(PhysicalFileSystem),
        Arc::new(RecordingLog::new()),
        data.join("library.json"),
        data.join("library-index"),
    ));
    env.vm
        .set_library_follow(Arc::new(LibraryFollow::new(Arc::clone(&store))));
    store
}

/// `folder` as a root of the library, every photo indexed as unrated.
fn index_unrated(store: &LibraryStore, folder: &str) {
    store.add_root(folder).expect("root");
    let photos = ["0.jpg", "1.jpg", "2.jpg", "3.jpg"]
        .iter()
        .map(|name| {
            let mut record = PhotoRecord::unread((*name).to_owned(), None);
            record.set_read(None, &XmpMeta::default());
            record
        })
        .collect();
    let shard = Shard {
        folder: folder.to_owned(),
        marks: SettingsMarks::default(),
        stale: Staleness::default(),
        changes: 0,
        photos,
    };
    store.write_shard(&shard).expect("shard");
}

/// [`follow_library`] with the folder of the photos indexed.
fn connect_library(rig: &mut Rig) -> Arc<LibraryStore> {
    let store = follow_library(&mut rig.env);
    index_unrated(&store, &rig.folder);
    store
}

fn indexed_stars(store: &LibraryStore, folder: &str) -> Vec<u8> {
    let shard = store.read_shard(folder).expect("read").expect("indexed");
    shard
        .photos
        .iter()
        .map(|record| record.meta().xmp.ready().expect("read").rating.value())
        .collect()
}

#[test]
fn without_a_library_a_second_rating_in_a_folder_does_not_hold_a_close() {
    let mut rig = Rig::scripted(&Arc::new(Scripted::default()));
    follow_library(&mut rig.env);
    rig.rate(3);
    rig.rate(4);

    assert!(!rig.env.vm.defer_close_for_file_action());
}

#[test]
fn a_rating_key_reaches_the_library_index_when_another_folder_opens() {
    let mut rig = Rig::scripted(&Arc::new(Scripted::default()));
    let store = connect_library(&mut rig);
    rig.rate(4);
    assert_eq!(indexed_stars(&store, &rig.folder), [0, 0, 0, 0]);

    let (other, _) = rig.env.images("other", &["x.jpg"]);
    rig.env.open(&other);
    rig.env.settle();

    assert_eq!(indexed_stars(&store, &rig.folder), [4, 0, 0, 0]);
}

#[test]
fn the_end_of_a_rating_batch_writes_the_library_index() {
    let mut rig = Rig::scripted(&Arc::new(Scripted::default()));
    let store = connect_library(&mut rig);
    rig.select_all();

    rig.rate(4);

    assert_eq!(indexed_stars(&store, &rig.folder), [4, 4, 4, 4]);
}

/// The follower is connected before the writer, and a list opens without the folder load that also writes.
#[test]
fn a_rating_key_reaches_the_library_index_when_a_collection_opens() {
    let mut library = None;
    let mut rig = Rig::new(&["0.jpg", "1.jpg", "2.jpg", "3.jpg"], |env| {
        library = Some(follow_library(env));
        env.vm.set_metadata_writer(Arc::new(Scripted::default()), true);
        let file = env.root.join("data").join("collections.json");
        let collections = Arc::new(CollectionStore::new(Arc::new(PhysicalFileSystem), file));
        let member = Path::new(&env.folder("album")).join("1.jpg");
        collections
            .add("Trip", &[member.to_string_lossy().into_owned()])
            .expect("collection");
        env.vm.set_collection_store(collections);
    });
    let store = library.expect("connected");
    index_unrated(&store, &rig.folder);
    rig.rate(4);
    assert_eq!(indexed_stars(&store, &rig.folder), [0, 0, 0, 0]);

    rig.env.vm.open_collection_everywhere("Trip");
    rig.env.settle();

    assert!(rig.env.vm.is_list_view());
    assert_eq!(indexed_stars(&store, &rig.folder), [4, 0, 0, 0]);
}
