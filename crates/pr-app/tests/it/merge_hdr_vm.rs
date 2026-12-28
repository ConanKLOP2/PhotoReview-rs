//! "Merge to HDR" in the view model. Rust-only, no C# counterpart. Temporary photos and a fake merger only, which also
//! answers for the headers of the RAWs.

use crate::support;

use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use pr_app::coordinators::develop::{EditAnswer, EditHandle, EditSource, render_platform_image};
use pr_app::coordinators::merge::{MergeFailure, MergeKind, MergeOptions, MergeRequest, MergeStage, Merged, Merger};
use pr_app::localization::merge_texts::{self, hdr};
use pr_app::menus::edit::MergeMenuState;
use pr_app::viewmodels::main::{SelectKind, VideoSettingsStore, WorkspaceStore};
use pr_app::workspace::layout::WorkspaceView;
use pr_core::library::json_store::StoreError;
use pr_core::settings::workspace_settings::{LayoutChoice, WorkspaceSettings};
use pr_core::sync::CancelToken;
use pr_imaging::exif_summary::{ExifRational, ExifSummary};
use support::main_env::MainEnv;
use support::preview_fakes::lock;

struct NoStore;

impl WorkspaceStore for NoStore {
    fn save(&self, _value: &WorkspaceSettings) -> io::Result<()> {
        Ok(())
    }
}

/// No photo has an edit. The quick edit menu, which holds the merge entries, needs a source.
struct NoEdits;

impl EditSource for NoEdits {
    fn lookup(&self, _photo: &str) -> EditAnswer {
        EditAnswer::Unchanged
    }

    fn reset(&self) {}

    fn open(&self, _photo: &str) -> Result<EditHandle, String> {
        Err("no edits here".to_owned())
    }

    fn save(&self, _photo: &str, _handle: &EditHandle) -> Result<(), StoreError> {
        Ok(())
    }
}

/// "Show videos" is on.
struct ShowVideos;

impl VideoSettingsStore for ShowVideos {
    fn load(&self) -> bool {
        true
    }

    fn save(&self, _show: bool) -> io::Result<()> {
        Ok(())
    }
}

/// The exposure time of `0.nef` is 1/200 s, of `1.nef` 1/100 s and so on; `unknown` says nothing.
#[derive(Default)]
struct Blender {
    requests: Mutex<Vec<MergeRequest>>,
    unknown: Mutex<Option<String>>,
}

impl Merger for Blender {
    fn raw_exif(&self, path: &str) -> Option<ExifSummary> {
        let name = MainEnv::leaf(path);
        if lock(&self.unknown).as_deref() == Some(name.as_str()) {
            return None;
        }
        let speed = match name.as_str() {
            "0.nef" => 200,
            "1.nef" => 100,
            _ => 50,
        };
        Some(ExifSummary {
            exposure_time: Some(ExifRational::new(1, speed)),
            ..ExifSummary::default()
        })
    }

    fn merge(
        &self,
        request: &MergeRequest,
        _cancel: &CancelToken,
        stage: &dyn Fn(MergeStage),
    ) -> Result<Merged, MergeFailure> {
        lock(&self.requests).push(request.clone());
        stage(MergeStage::Writing);
        Ok(Merged {
            path: PathBuf::from("Merged").join("0-hdr.dng"),
            width: 60,
            height: 40,
            bytes: 12,
            reduced: false,
            preview_only: false,
            source_bytes_read: 0,
        })
    }
}

struct Rig {
    env: MainEnv,
    blender: Arc<Blender>,
    paths: Vec<String>,
}

impl Rig {
    /// The photos of `names` opened on the first, in the grid of the workspace.
    fn with(names: &[&str]) -> Self {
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
        env.vm.set_develop(Arc::new(NoEdits), Arc::new(render_platform_image));
        env.vm.set_video_settings_store(Arc::new(ShowVideos));
        // The switch is read on a worker, before the folder is listed.
        env.settle();
        let (folder, _) = env.images("bracket", names);
        env.open(&folder);
        env.vm.show_view(WorkspaceView::Grid);
        env.settle();
        let paths = env.vm.catalog().paths().to_vec();
        Self { env, blender, paths }
    }

    /// The photos up to `last` selected, from the current one.
    fn select_to(&mut self, last: usize) {
        let epoch = self.env.vm.folder_load_epoch();
        let path = self.paths[last].clone();
        self.env.vm.select_photo(&path, epoch, SelectKind::Range);
        self.env.settle();
    }

    fn menu(&mut self) -> MergeMenuState {
        let menu = self.env.vm.edit_menu_state().expect("a quick edit menu");
        menu.merge.expect("merge entries")
    }

    fn requests(&self) -> Vec<MergeRequest> {
        lock(&self.blender.requests).clone()
    }

    fn confirmations(&self) -> Vec<(String, String)> {
        lock(&self.env.dialog.confirmations).clone()
    }

    fn question_of(&self, kind: MergeKind) -> (String, String) {
        let files: Vec<String> = self.paths[..3].iter().map(|path| MainEnv::leaf(path)).collect();
        let folder = Path::new(&self.paths[0]).parent().expect("a folder").join("Merged");
        let question = merge_texts::Question {
            files: &files,
            folder: Some(&folder),
            options: MergeOptions {
                kind,
                ..MergeOptions::default()
            },
            range: Some(2.0),
        };
        if kind == MergeKind::Hdr {
            (hdr::title("en"), hdr::confirm("en", &question))
        } else {
            (merge_texts::title("en"), merge_texts::confirm("en", &question))
        }
    }
}

#[test]
fn the_hdr_entry_is_offered_for_two_to_seven_raws() {
    let names = [
        "0.nef", "1.nef", "2.nef", "3.nef", "4.nef", "5.nef", "6.nef", "7.nef", "8.jpg",
    ];

    for (last, can_hdr, can_run) in [(1, true, true), (6, true, true), (7, false, false), (8, false, false)] {
        let mut rig = Rig::with(&names);
        rig.select_to(last);
        let menu = rig.menu();
        assert_eq!((menu.can_hdr, menu.can_run), (can_hdr, can_run), "{last}");
        assert!(!menu.merging_hdr);
    }

    let mut mixed = Rig::with(&["0.nef", "1.nef", "2.jpg"]);
    mixed.select_to(2);
    let menu = mixed.menu();
    assert_eq!((menu.can_hdr, menu.can_run, menu.can_join), (false, true, true));
}

#[test]
fn an_hdr_merge_asks_with_the_exposure_range_of_the_raws() {
    let mut rig = Rig::with(&["0.nef", "1.nef", "2.nef"]);
    rig.select_to(2);

    rig.env.vm.hdr_selection();
    rig.env.settle();

    assert_eq!(rig.confirmations(), [rig.question_of(MergeKind::Hdr)]);
    let requests = rig.requests();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].options.kind, MergeKind::Hdr);
    assert_eq!(requests[0].photos.len(), 3);
    let status = rig.env.vm.status_text();
    assert!(status.starts_with("HDR: 0-hdr.dng (60 × 40"), "{status}");
}

#[test]
fn a_blend_of_raws_knows_their_exposure_range_too() {
    let mut rig = Rig::with(&["0.nef", "1.nef", "2.nef"]);
    rig.select_to(2);

    rig.env.vm.merge_selection();
    rig.env.settle();

    assert_eq!(rig.confirmations(), [rig.question_of(MergeKind::Blend)]);
    assert_eq!(rig.requests()[0].options.kind, MergeKind::Blend);
}

#[test]
fn a_jpeg_in_the_selection_is_refused_without_a_question() {
    let mut rig = Rig::with(&["0.nef", "1.jpg"]);
    rig.select_to(1);

    rig.env.vm.hdr_selection();
    rig.env.settle();

    assert_eq!(
        rig.env.vm.status_text(),
        hdr::failed("en", &MergeFailure::NeedsRawBracket)
    );
    assert!(rig.confirmations().is_empty() && rig.requests().is_empty());
}

#[test]
fn an_unknown_exposure_is_refused_without_a_question() {
    let mut rig = Rig::with(&["0.nef", "1.nef"]);
    rig.select_to(1);
    *lock(&rig.blender.unknown) = Some("1.nef".to_owned());

    rig.env.vm.hdr_selection();
    rig.env.settle();

    assert_eq!(
        rig.env.vm.status_text(),
        hdr::failed("en", &MergeFailure::ExposureUnknown)
    );
    assert!(rig.confirmations().is_empty() && rig.requests().is_empty());
}

#[test]
fn a_video_is_left_out_of_a_blend_and_a_panorama() {
    for panorama in [false, true] {
        let mut rig = Rig::with(&["0.jpg", "1.jpg", "2.mp4"]);
        rig.select_to(2);
        assert_eq!(rig.paths.len(), 3, "the video is listed");

        if panorama {
            rig.env.vm.panorama_selection();
        } else {
            rig.env.vm.merge_selection();
        }
        rig.env.settle();

        let requests = rig.requests();
        assert_eq!(requests.len(), 1);
        let read: Vec<String> = requests[0]
            .photos
            .iter()
            .map(|photo| MainEnv::leaf(&photo.path))
            .collect();
        assert_eq!(read, ["0.jpg", "1.jpg"]);
    }
}

#[test]
fn one_photo_and_a_video_are_too_few_to_blend() {
    let mut rig = Rig::with(&["0.jpg", "1.mp4"]);
    rig.select_to(1);

    rig.env.vm.merge_selection();
    rig.env.settle();

    assert_eq!(rig.env.vm.status_text(), merge_texts::limits("en"));
    assert!(rig.confirmations().is_empty() && rig.requests().is_empty());
}
