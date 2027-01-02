//! What a video refuses: every command kind is classified, and the commands for pictures say so and do nothing.
//! Rust-only, no C# counterpart.

use crate::support;

use std::collections::HashMap;
use std::io;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use pr_app::coordinators::develop::{EditAnswer, EditHandle, EditSource, render_platform_image};
use pr_app::coordinators::export::{ExportFailure, ExportRequest, ExportStage, Exported, JpegExporter};
use pr_app::coordinators::presenter::state::VideoPresentSources;
use pr_app::input::review_command::{ReviewCommand, ReviewCommandType};
use pr_app::localization::{export_dialog_texts, video_texts};
use pr_app::video::VideoInfo;
use pr_app::video::test_support::FakeVideoSource;
use pr_app::viewmodels::main::{
    ExternalEditorFailure, ExternalEditorLauncher, SelectKind, VideoSettingsStore, WorkspaceStore,
};
use pr_app::workspace::layout::WorkspaceView;
use pr_app::workspace::panels::{self, PanelKind, PanelSnapshot, ShellSnapshot};
use pr_core::library::json_store::StoreError;
use pr_core::settings::external_editors::ExternalEditor;
use pr_core::settings::workspace_settings::{LayoutChoice, WorkspaceSettings};
use pr_core::sync::CancelToken;
use support::main_env::MainEnv;
use support::preview_fakes::lock;

struct Shown;

impl VideoSettingsStore for Shown {
    fn load(&self) -> bool {
        true
    }

    fn save(&self, _show: bool) -> io::Result<()> {
        Ok(())
    }
}

/// Switches "Show videos" on; an open folder is listed again.
pub(crate) fn show_videos(env: &mut MainEnv) {
    env.vm.set_video_settings_store(Arc::new(Shown));
    env.settle();
}

struct NoStore;

impl WorkspaceStore for NoStore {
    fn save(&self, _value: &WorkspaceSettings) -> io::Result<()> {
        Ok(())
    }
}

#[derive(Default)]
struct Edits {
    asked: Mutex<Vec<String>>,
}

impl EditSource for Edits {
    fn lookup(&self, photo: &str) -> EditAnswer {
        lock(&self.asked).push(MainEnv::leaf(photo));
        EditAnswer::Unchanged
    }

    fn reset(&self) {}

    fn open(&self, photo: &str) -> Result<EditHandle, String> {
        lock(&self.asked).push(MainEnv::leaf(photo));
        Err("not used".to_owned())
    }

    fn save(&self, _photo: &str, _handle: &EditHandle) -> Result<(), StoreError> {
        Ok(())
    }
}

#[derive(Default)]
struct Exporter {
    requests: Mutex<Vec<ExportRequest>>,
}

impl JpegExporter for Exporter {
    fn export(
        &self,
        request: &ExportRequest,
        _cancel: &CancelToken,
        _stage: &dyn Fn(ExportStage),
    ) -> Result<Exported, ExportFailure> {
        lock(&self.requests).push(request.clone());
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

struct Launcher(Arc<Mutex<Vec<String>>>);

impl ExternalEditorLauncher for Launcher {
    fn launch(&mut self, _exe: &str, file: &str, _arguments: &str) -> Result<(), ExternalEditorFailure> {
        lock(&self.0).push(file.to_owned());
        Ok(())
    }
}

struct Rig {
    env: MainEnv,
    edits: Arc<Edits>,
    exporter: Arc<Exporter>,
    launched: Arc<Mutex<Vec<String>>>,
    paths: Vec<String>,
}

impl Rig {
    /// `files` in the workspace with videos listed, opened on the file of index `current`.
    fn new(files: &[&str], current: usize) -> Self {
        let mut env = MainEnv::new();
        env.vm.set_workspace_store(
            Arc::new(NoStore),
            WorkspaceSettings {
                layout: LayoutChoice::Workspace,
                ..WorkspaceSettings::default()
            },
        );
        let edits = Arc::new(Edits::default());
        env.vm.set_develop(
            Arc::clone(&edits) as Arc<dyn EditSource>,
            Arc::new(render_platform_image),
        );
        let exporter = Arc::new(Exporter::default());
        env.vm.set_exporter(exporter.clone());

        let editor = env.root.join("editor.exe");
        std::fs::write(&editor, [0]).expect("editor");
        let mut settings = (*env.settings.current()).clone();
        settings.external_editors = vec![ExternalEditor {
            id: "a".into(),
            name: "a".into(),
            path: editor.to_string_lossy().into_owned(),
            ..ExternalEditor::default()
        }];
        env.settings.set_override(Some(Arc::new(settings)));
        let launched = Arc::new(Mutex::new(Vec::new()));
        env.vm
            .set_external_editor_launcher(Box::new(Launcher(Arc::clone(&launched))));

        let (folder, paths) = env.images("album", files);
        let videos = paths
            .iter()
            .filter(|path| path.ends_with(".mp4"))
            .map(|path| {
                let info = VideoInfo {
                    duration: Duration::from_secs(12),
                    width: 1920,
                    height: 1080,
                    fps: 29.97,
                    codec: "H.264".to_owned(),
                    ..VideoInfo::default()
                };
                (path.clone(), info)
            })
            .collect::<HashMap<_, _>>();
        let source = Arc::new(FakeVideoSource { videos });
        env.vm.set_video_sources(VideoPresentSources {
            info: source.clone(),
            thumbnails: source,
            max_side: Arc::new(|| 4096),
        });
        show_videos(&mut env);
        env.open_at(&folder, &paths[current]);
        let paths = env.vm.catalog().paths().to_vec();
        Self {
            env,
            edits,
            exporter,
            launched,
            paths,
        }
    }

    fn on_video() -> Self {
        Self::new(&["a.jpg", "b.mp4"], 1)
    }

    fn assert_nothing_happened(&mut self) {
        self.env.settle();
        assert!(lock(&self.exporter.requests).is_empty());
        assert!(lock(&self.launched).is_empty());
        assert!(!lock(&self.edits.asked).iter().any(|name| name == "b.mp4"));
        assert!(!self.env.vm.is_edit_mode());
        assert!(lock(&self.env.dialog.confirmations).is_empty());
    }
}

/// What a command does while a video is on screen.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum OnVideo {
    /// "This is a video", and nothing else.
    Refused,
    /// Only reaches an open edit session, which a video never has.
    NeedsEditMode,
    /// Navigation, view, rating, file and collection commands; Compare and Survey leave videos out themselves.
    Runs,
}

/// Exhaustive on purpose: a new kind does not compile until it is classified here (and listed in [`KINDS`]).
fn on_video(kind: ReviewCommandType) -> OnVideo {
    use ReviewCommandType as C;
    match kind {
        C::ExportJpeg
        | C::ToggleEdit
        | C::OpenInDefaultEditor
        | C::CopyEdits
        | C::PasteEdits
        | C::AutoTone
        | C::ToggleCrop
        | C::ToggleSpot => OnVideo::Refused,
        C::EditSelect
        | C::EditAdjust
        | C::EditReset
        | C::EditTurn
        | C::EditUndo
        | C::EditRedo
        | C::ToggleBeforeAfter
        | C::MaskKey
        | C::GuideKey
        | C::CurveDelete => OnVideo::NeedsEditMode,
        C::Fullscreen
        | C::ExitFullscreen
        | C::Close
        | C::NextFolder
        | C::PreviousFolder
        | C::FirstImage
        | C::LastImage
        | C::Undo
        | C::ToggleCompare
        | C::RunAction
        | C::Recycle
        | C::Skip
        | C::ToggleFit
        | C::ZoomIn
        | C::ZoomOut
        | C::ZoomActualSize
        | C::ToggleInfoOverlay
        | C::Next
        | C::Previous
        | C::MoveToFolder
        | C::CopyToFolder
        | C::ClickZoom
        | C::FitWidth
        | C::FitHeight
        | C::ToggleKeepZoom
        | C::OpenFolder
        | C::CustomZoom
        | C::ToggleCaptureMember
        | C::FitWidth2
        | C::Refresh
        | C::RenameFile
        | C::SetRating
        | C::SetFlag
        | C::SetLabel
        | C::ToggleQuickCollection
        | C::MarkForSurvey
        | C::ToggleSurvey
        | C::SurveyPrevious
        | C::SurveyNext
        | C::SurveyDrop
        | C::ShowGrid
        | C::ShowLoupe
        | C::ShowDevelop
        | C::TwoPhotoView
        | C::TogglePanels
        | C::GridMove
        | C::CellSize
        | C::WorkspaceEscape
        | C::ZoomToggleActual
        | C::ToggleFilterBar
        | C::SelectAll
        | C::AddKeywords
        | C::ApplyMetadataTemplate
        | C::Feature
        | C::AppKey => OnVideo::Runs,
    }
}

const KINDS: [ReviewCommandType; 73] = {
    use ReviewCommandType as C;
    [
        C::Fullscreen,
        C::ExitFullscreen,
        C::Close,
        C::NextFolder,
        C::PreviousFolder,
        C::FirstImage,
        C::LastImage,
        C::Undo,
        C::ToggleCompare,
        C::RunAction,
        C::Recycle,
        C::Skip,
        C::ToggleFit,
        C::ZoomIn,
        C::ZoomOut,
        C::ZoomActualSize,
        C::ToggleInfoOverlay,
        C::Next,
        C::Previous,
        C::MoveToFolder,
        C::CopyToFolder,
        C::ClickZoom,
        C::FitWidth,
        C::FitHeight,
        C::ToggleKeepZoom,
        C::OpenFolder,
        C::CustomZoom,
        C::ToggleCaptureMember,
        C::FitWidth2,
        C::Refresh,
        C::OpenInDefaultEditor,
        C::RenameFile,
        C::SetRating,
        C::SetFlag,
        C::SetLabel,
        C::ToggleQuickCollection,
        C::MarkForSurvey,
        C::ToggleSurvey,
        C::SurveyPrevious,
        C::SurveyNext,
        C::SurveyDrop,
        C::ExportJpeg,
        C::ToggleEdit,
        C::EditSelect,
        C::EditAdjust,
        C::EditReset,
        C::ShowGrid,
        C::ShowLoupe,
        C::ShowDevelop,
        C::TwoPhotoView,
        C::TogglePanels,
        C::GridMove,
        C::CellSize,
        C::WorkspaceEscape,
        C::ZoomToggleActual,
        C::ToggleFilterBar,
        C::ToggleBeforeAfter,
        C::ToggleCrop,
        C::CopyEdits,
        C::PasteEdits,
        C::EditUndo,
        C::SelectAll,
        C::EditRedo,
        C::EditTurn,
        C::AddKeywords,
        C::MaskKey,
        C::ApplyMetadataTemplate,
        C::GuideKey,
        C::CurveDelete,
        C::AutoTone,
        C::ToggleSpot,
        C::Feature,
        C::AppKey,
    ]
};

/// Gives the command to the view model the way the shell does.
fn send(env: &mut MainEnv, kind: ReviewCommandType) {
    let command = ReviewCommand::new(kind);
    match kind {
        ReviewCommandType::ExportJpeg => {
            env.vm.export_current();
        }
        ReviewCommandType::OpenInDefaultEditor => {
            env.vm.open_in_external_editor().expect("no bug");
        }
        ReviewCommandType::ToggleEdit
        | ReviewCommandType::EditSelect
        | ReviewCommandType::EditAdjust
        | ReviewCommandType::EditReset
        | ReviewCommandType::EditTurn => {
            env.vm.apply_edit_command(command);
        }
        _ => {
            env.vm.apply_workspace_command(command);
        }
    }
}

#[test]
fn every_command_kind_is_listed_once_in_order() {
    for (index, kind) in KINDS.into_iter().enumerate() {
        assert_eq!(kind as usize, index, "{kind:?}");
    }
}

#[test]
fn a_command_for_pictures_is_refused_on_a_video() {
    for kind in KINDS.into_iter().filter(|&kind| on_video(kind) == OnVideo::Refused) {
        let mut rig = Rig::on_video();

        send(&mut rig.env, kind);

        assert_eq!(rig.env.vm.status_text(), "This is a video", "{kind:?}");
        rig.assert_nothing_happened();
    }
}

#[test]
fn a_command_of_edit_mode_does_nothing_on_a_video() {
    for kind in KINDS
        .into_iter()
        .filter(|&kind| on_video(kind) == OnVideo::NeedsEditMode)
    {
        let mut rig = Rig::on_video();

        send(&mut rig.env, kind);

        rig.assert_nothing_happened();
    }
}

#[test]
fn the_texts_are_in_both_languages() {
    assert_eq!(video_texts::this_is_a_video("en"), "This is a video");
    assert_eq!(video_texts::this_is_a_video("vi"), "Đây là video");
    assert_eq!(video_texts::videos_skipped("en", 1), "1 video skipped.");
    assert_eq!(video_texts::videos_skipped("en", 2), "2 videos skipped.");
    assert_eq!(video_texts::videos_skipped("vi", 2), "Đã bỏ qua 2 video.");
}

#[test]
fn an_export_of_videos_alone_says_how_many_were_skipped() {
    let mut rig = Rig::new(&["a.mp4", "b.mp4"], 0);
    rig.env.vm.show_view(WorkspaceView::Grid);
    rig.env.settle();
    let epoch = rig.env.vm.folder_load_epoch();
    let second = rig.paths[1].clone();
    rig.env.vm.select_photo(&second, epoch, SelectKind::Range);
    rig.env.settle();

    rig.env.vm.export_current();
    rig.env.settle();

    assert_eq!(rig.env.vm.status_text(), video_texts::videos_skipped("en", 2));
    assert!(lock(&rig.exporter.requests).is_empty());
    assert!(lock(&rig.env.dialog.confirmations).is_empty());
}

#[test]
fn the_export_dialog_counts_the_pictures_of_a_selection_only() {
    let mut rig = Rig::new(&["a.jpg", "b.mp4", "c.jpg"], 0);
    rig.env.vm.show_view(WorkspaceView::Grid);
    rig.env.settle();
    let epoch = rig.env.vm.folder_load_epoch();
    let last = rig.paths[2].clone();
    rig.env.vm.select_photo(&last, epoch, SelectKind::Range);
    rig.env.settle();

    let (_, ask) = rig.env.vm.begin_export_options();

    let ask = ask.expect("a dialog");
    assert_eq!(ask.request.scope, export_dialog_texts::scope_many("en", 2));
}

#[test]
fn a_video_has_its_length_on_the_cell_and_its_facts_in_the_info_line_and_details() {
    let rig = Rig::on_video();

    let badge = rig.env.vm.photo_badge(&rig.paths[1]).video.expect("a video badge");
    assert_eq!(badge.seconds, Some(12));
    assert_eq!(badge.text(), "\u{25b6} 0:12");
    assert_eq!(rig.env.vm.photo_badge(&rig.paths[0]).video, None);

    let line = rig.env.vm.exif_text();
    let PanelSnapshot::Details(details) = panels::read(PanelKind::Details, &rig.env.vm, &ShellSnapshot::default())
    else {
        panic!("not the details panel");
    };
    // The file of the test is 4 bytes long.
    for part in ["0:12", "29.97 fps", "H.264", "4 B"] {
        assert!(line.contains(part), "{part} in {line}");
        assert!(
            details.rows.iter().any(|row| row == part),
            "{part} in {:?}",
            details.rows
        );
    }
}
