//! The photo analysis in `MainViewModel` over files under a `TempRoot`, with a fake transport, pictures, key and
//! dialog. Rust-only, no C# counterpart. A queued `photo-analysis` job is a run still going.

use crate::support;
use crate::video_refusals::show_videos;

use std::collections::VecDeque;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use pr_app::coordinators::analysis::{
    AnalysisBackend, AnalysisSettingChange, AnalysisSettingsStore, FileAnalysisSettings, ResultsProblem, RunEnd,
    RunEvent, StopReason, TokenWait,
};
use pr_app::coordinators::develop::EditLook;
use pr_app::coordinators::metadata::SettingsMetadataWriter;
use pr_app::coordinators::metadata_index::{MetadataSource, PreloadGate};
use pr_app::coordinators::reduced_picture::{ReducedPicture, ReducedPictureError, ReducedPictureSource};
use pr_app::input::review_command::ReviewCommand;
use pr_app::localization::{analysis_texts, batch_rating_texts, video_texts};
use pr_app::menus::library::LibraryAction;
use pr_app::services::contracts::ClipboardService;
use pr_app::viewmodels::main::{
    AnalysisEvent, AnalysisPhotoView, AnalysisView, AnalysisViewState, MainEvent, WorkspaceStore,
};
use pr_app::workspace::layout::WorkspaceView;
use pr_app::workspace::panels::PanelKind;
use pr_core::abstractions::{FileReplacer, FileSystem, SystemClock};
use pr_core::analysis::models::{AnalysisKind, AnalysisModel};
use pr_core::analysis::secret::{Secret, SecretKind, SecretProblem, SecretSource};
use pr_core::analysis::transport::{ApiResponse, AuthorizedRequest, MessagesTransport, SendFailure};
use pr_core::io::physical::PhysicalFileSystem;
use pr_core::library::analysis_results::AnalysisResults;
use pr_core::library::analysis_spending::{AnalysisSpending, MonthSpending};
use pr_core::library::json_store::StoreError;
use pr_core::library::meta::{ExifMeta, XmpMeta};
use pr_core::metadata::{
    KeywordEdit, LabelNames, Rating, TextEdit, TextField, XmpChange, read_jpeg_xmp, read_photo_xmp,
};
use pr_core::model::RawPairMode;
use pr_core::settings::workspace_settings::{LayoutChoice, WorkspaceSettings};
use pr_core::sync::CancelToken;
use pr_test_support::{FakeClock, FakeFileSystem, FsOp};
use serde_json::json;
use support::main_env::{EnvOptions, MainEnv};
use support::preview_fakes::lock;

const KEY: &str = "sk-test-SENTINEL-0123";
const RUN: &str = "photo-analysis";
const STORE: &str = "photo-analysis-store";

fn description() -> String {
    json!({
        "title": "Boats",
        "caption": "Two boats.",
        "keywords": ["boat", "sea"],
        "technical": "Fine.",
        "aesthetic": "Calm.",
        "rating": 4,
    })
    .to_string()
}

fn answer(text: &str) -> String {
    json!({
        "stop_reason": "end_turn",
        "content": [{"type": "text", "text": text}],
        "usage": {"input_tokens": 1000, "output_tokens": 100},
    })
    .to_string()
}

#[derive(Default)]
struct Transport {
    /// Answered in order; after them every request gets the description.
    script: Mutex<VecDeque<String>>,
    /// Every key is turned down.
    reject: AtomicBool,
    calls: AtomicUsize,
    /// Damaged while the next call is on its way.
    damage: Mutex<Option<PathBuf>>,
}

impl MessagesTransport for Transport {
    fn send(&self, _request: &AuthorizedRequest, _cancel: &CancelToken) -> Result<ApiResponse, SendFailure> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        if let Some(path) = lock(&self.damage).take() {
            std::fs::write(path, "not json").expect("write");
        }
        let body = lock(&self.script).pop_front().unwrap_or_else(|| answer(&description()));
        Ok(ApiResponse {
            status: if self.reject.load(Ordering::SeqCst) { 401 } else { 200 },
            headers: Vec::new(),
            body: body.into_bytes(),
        })
    }
}

#[derive(Default)]
struct Pictures {
    rendered: AtomicUsize,
}

/// The least a JPEG needs for the consent: APP0, a table, the frame header and the start of the scan.
fn reduced_jpeg() -> Vec<u8> {
    vec![
        0xFF, 0xD8, 0xFF, 0xE0, 0x00, 0x04, 0x00, 0x00, 0xFF, 0xDB, 0x00, 0x03, 0x00, 0xFF, 0xC0, 0x00, 0x0B, 0x08,
        0x00, 0x08, 0x00, 0x08, 0x01, 0x01, 0x11, 0x00, 0xFF, 0xDA, 0x00, 0x02, 0xFF, 0xD9,
    ]
}

impl ReducedPictureSource for Pictures {
    fn render(
        &self,
        _photo: &str,
        _held: Option<EditLook>,
        _longest_side: i32,
        _cancel: &CancelToken,
    ) -> Result<ReducedPicture, ReducedPictureError> {
        self.rendered.fetch_add(1, Ordering::SeqCst);
        Ok(ReducedPicture {
            jpeg: reduced_jpeg(),
            width: 8,
            height: 8,
            edited: false,
        })
    }
}

struct Secrets(Mutex<Result<Option<SecretKind>, SecretProblem>>);

impl SecretSource for Secrets {
    fn find(&self) -> Result<Option<SecretKind>, SecretProblem> {
        *lock(&self.0)
    }

    fn load(&self, _kind: SecretKind) -> Result<Secret, SecretProblem> {
        Secret::from_text(KEY)
    }
}

struct Clipboard;

impl ClipboardService for Clipboard {
    fn try_set_text(&self, _text: &str) -> bool {
        true
    }
}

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

fn segment(code: u8, payload: &[u8]) -> Vec<u8> {
    let length = u16::try_from(payload.len() + 2).expect("short segment");
    [&[0xFF, code][..], &length.to_be_bytes(), payload].concat()
}

/// A JPEG the metadata writer can write into.
fn photo_jpeg() -> Vec<u8> {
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

pub(crate) struct Rig {
    pub(crate) env: MainEnv,
    paths: Vec<String>,
    transport: Arc<Transport>,
    pictures: Arc<Pictures>,
    secrets: Arc<Secrets>,
    settings: Arc<FileAnalysisSettings>,
    results: Arc<AnalysisResults>,
}

impl Rig {
    /// `files` opened in the grid of the workspace with ratings written to sidecars, the analysis switched on and its
    /// panel not shown yet.
    pub(crate) fn new(files: &[&str]) -> Self {
        Self::with_jpeg_writes(files, false)
    }

    fn with_jpeg_writes(files: &[&str], jpeg_on: bool) -> Self {
        Self::with_results_on(files, jpeg_on, Arc::new(PhysicalFileSystem))
    }

    /// As [`with_jpeg_writes`](Self::with_jpeg_writes), with the results file kept on `results_files`.
    fn with_results_on(files: &[&str], jpeg_on: bool, results_files: Arc<dyn FileSystem>) -> Self {
        Self::with_photos(files, jpeg_on, results_files, &photo_jpeg())
    }

    /// As [`with_results_on`](Self::with_results_on), with `content` in every file.
    fn with_photos(files: &[&str], jpeg_on: bool, results_files: Arc<dyn FileSystem>, content: &[u8]) -> Self {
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

        let metadata_file = env.paths.metadata_settings_file();
        std::fs::create_dir_all(metadata_file.parent().expect("data folder")).expect("data folder");
        std::fs::write(
            &metadata_file,
            format!(r#"{{"ratingEnabled":true,"jpegXmp":{jpeg_on}}}"#),
        )
        .expect("settings");
        let file_system: Arc<dyn FileSystem> = Arc::new(PhysicalFileSystem);
        let writer = Arc::new(SettingsMetadataWriter::new(
            Arc::clone(&file_system),
            Arc::new(RenameReplacer),
            Arc::new(SystemClock),
            metadata_file,
            env.root.join("xmp-backup"),
        ));
        env.vm.set_metadata_writer(writer.clone(), true);
        env.vm.set_rating_store(writer);

        let settings = Arc::new(FileAnalysisSettings::new(
            Arc::clone(&file_system),
            env.root.join("analysis-settings.json"),
        ));
        settings.change(&AnalysisSettingChange::Enabled(true)).expect("saved");
        let results = Arc::new(AnalysisResults::new(
            results_files,
            env.root.join("analysis-results.json"),
        ));
        let spending = Arc::new(AnalysisSpending::new(
            Arc::clone(&file_system),
            env.root.join("analysis-spending.json"),
        ));
        let transport: Arc<Transport> = Arc::default();
        let pictures: Arc<Pictures> = Arc::default();
        let secrets = Arc::new(Secrets(Mutex::new(Ok(Some(SecretKind::Environment)))));
        env.vm.set_analysis(AnalysisBackend {
            transport: transport.clone(),
            secrets: secrets.clone(),
            pictures: pictures.clone(),
            file_system,
            results: results.clone(),
            spending,
            settings: settings.clone(),
            clock: Arc::new(FakeClock::new()),
            wait: Arc::new(TokenWait),
        });
        env.settle();

        let (folder, paths) = env.images("album", files);
        for path in paths.iter() {
            std::fs::write(path, content).expect("photo");
        }
        env.open(&folder);
        env.vm.show_view(WorkspaceView::Grid);
        env.settle();
        Self {
            env,
            paths,
            transport,
            pictures,
            secrets,
            settings,
            results,
        }
    }

    /// The panel is shown.
    fn show(&mut self) {
        self.env.vm.analysis_want(true);
        self.env.settle();
    }

    pub(crate) fn shown(files: &[&str]) -> Self {
        let mut rig = Self::new(files);
        rig.show();
        rig
    }

    fn start(&mut self) {
        self.env.vm.analysis_start(AnalysisKind::Describe);
    }

    fn describe(&mut self) {
        self.start();
        self.env.settle();
    }

    pub(crate) fn view(&self) -> AnalysisView {
        self.env.vm.analysis_view().expect("a backend")
    }

    fn photo(&self) -> Option<AnalysisPhotoView> {
        self.view().photo
    }

    pub(crate) fn calls(&self) -> usize {
        self.transport.calls.load(Ordering::SeqCst)
    }

    fn rendered(&self) -> usize {
        self.pictures.rendered.load(Ordering::SeqCst)
    }

    fn runs_queued(&self) -> usize {
        self.env.runner.count_of(RUN)
    }

    fn questions(&self) -> Vec<(String, String)> {
        lock(&self.env.dialog.confirmations).clone()
    }

    fn in_dialog(&self, hook: impl FnMut() + Send + 'static) {
        *lock(&self.env.dialog.on_confirm) = Some(Box::new(hook));
    }

    pub(crate) fn sidecar_stars(&self, photo: usize) -> Option<u8> {
        read_photo_xmp(&PhysicalFileSystem, &self.paths[photo], &LabelNames::default())
            .expect("sidecar")
            .rating
            .map(Rating::stars)
    }

    fn sidecar_words(&self, photo: usize) -> Vec<String> {
        read_photo_xmp(&PhysicalFileSystem, &self.paths[photo], &LabelNames::default())
            .expect("sidecar")
            .keywords
            .to_vec()
    }

    fn sidecar_count(&self) -> usize {
        let folder = Path::new(&self.paths[0]).parent().expect("folder");
        std::fs::read_dir(folder)
            .expect("folder")
            .filter(|entry| {
                let name = entry.as_ref().expect("entry").file_name();
                name.to_string_lossy().ends_with(".xmp")
            })
            .count()
    }

    fn assert_nothing_sent(&self) {
        assert_eq!((self.calls(), self.rendered()), (0, 0));
    }
}

#[test]
fn without_a_backend_there_is_no_view_and_no_command() {
    let mut env = MainEnv::new();
    env.vm.analysis_want(true);
    env.vm.analysis_start(AnalysisKind::Describe);
    env.vm.analysis_set_enabled(true);
    env.vm.analysis_forget(None);
    env.settle();
    assert_eq!(env.vm.analysis_view(), None);
    assert!(lock(&env.dialog.confirmations).is_empty());
}

#[test]
fn off_no_key_or_a_no_sends_and_draws_nothing() {
    let mut off = Rig::new(&["a.jpg"]);
    off.settings
        .change(&AnalysisSettingChange::Enabled(false))
        .expect("saved");
    off.show();
    off.describe();
    assert_eq!(off.view().state, AnalysisViewState::Off);
    assert!(off.questions().is_empty());
    off.assert_nothing_sent();

    let mut no_key = Rig::new(&["a.jpg"]);
    *lock(&no_key.secrets.0) = Ok(None);
    no_key.show();
    no_key.describe();
    assert_eq!(
        no_key.view().state,
        AnalysisViewState::NoKey {
            help: analysis_texts::key_help("en"),
            command: analysis_texts::KEY_COMMAND,
        }
    );
    assert!(no_key.questions().is_empty());
    no_key.assert_nothing_sent();

    let mut no = Rig::shown(&["a.jpg"]);
    no.env.dialog.confirm_answer.store(false, Ordering::SeqCst);
    no.describe();
    assert_eq!(no.questions().len(), 1);
    no.assert_nothing_sent();
}

#[test]
fn a_video_is_never_sent() {
    let mut rig = Rig::shown(&["a.jpg", "b.mp4"]);
    show_videos(&mut rig.env);

    rig.env.vm.select_all_shown();
    rig.env.settle();
    rig.describe();

    assert_eq!(rig.questions().len(), 1);
    assert_eq!(rig.rendered(), 1);
    assert_eq!(rig.transport.calls.load(Ordering::SeqCst), 1);
    let status = rig.env.vm.status_text();
    assert!(status.contains(&video_texts::videos_skipped("en", 1)), "{status}");

    // The video alone on screen, without a selection.
    let mut alone = Rig::shown(&["a.jpg", "b.mp4"]);
    show_videos(&mut alone.env);
    alone.env.vm.next();
    alone.env.settle();
    alone.describe();

    assert_eq!(alone.env.vm.status_text(), video_texts::this_is_a_video("en"));
    assert!(alone.questions().is_empty());
    alone.assert_nothing_sent();
}

#[test]
fn switching_on_saves_the_setting_and_sends_nothing() {
    let mut rig = Rig::new(&["a.jpg"]);
    rig.settings
        .change(&AnalysisSettingChange::Enabled(false))
        .expect("saved");
    rig.show();
    rig.env.vm.analysis_set_enabled(true);
    rig.env.settle();
    assert!(rig.settings.load().settings.enabled);
    assert!(matches!(rig.view().state, AnalysisViewState::Ready { count: 1, .. }));
    assert!(rig.questions().is_empty());
    rig.assert_nothing_sent();
}

#[test]
fn the_question_holds_count_host_model_source_estimate_and_limit() {
    for (vietnamese, title, parts) in [
        (
            false,
            "Send photos for analysis",
            [
                "Send 2 photos to Anthropic (api.anthropic.com)",
                "Model: Claude Opus 5.6.",
                "Paid with: the API key in ANTHROPIC_API_KEY.",
                "Estimated cost: about $0.06.",
                "more than $1.00.",
            ],
        ),
        (
            true,
            "Gửi ảnh để phân tích",
            [
                "Gửi 2 ảnh tới Anthropic (api.anthropic.com)",
                "Mô hình: Claude Opus 5.6.",
                "Trả bằng: khoá API trong ANTHROPIC_API_KEY.",
                "khoảng 0,06 USD.",
                "tốn hơn 1,00 USD.",
            ],
        ),
    ] {
        let mut rig = Rig::shown(&["a.jpg", "b.jpg"]);
        rig.env.format.use_language(vietnamese);
        rig.env.vm.select_all_shown();
        rig.env.dialog.confirm_answer.store(false, Ordering::SeqCst);
        rig.describe();
        let questions = rig.questions();
        assert_eq!(questions.len(), 1);
        assert_eq!(questions[0].0, title);
        for part in parts {
            assert!(questions[0].1.contains(part), "{part}: {}", questions[0].1);
        }
    }
}

#[test]
fn the_folder_changed_inside_the_question_sends_nothing() {
    let mut rig = Rig::shown(&["a.jpg"]);
    let clock = Arc::clone(&rig.env.clock);
    rig.in_dialog(move || {
        clock.next_folder();
    });
    rig.describe();
    assert_eq!(rig.view().note, Some(analysis_texts::changed_list("en")));
    assert_eq!(rig.runs_queued(), 0);
    rig.assert_nothing_sent();
}

/// The hook reaches only the file, so the view model sees nothing; the run reads it before it sends.
#[test]
fn a_model_saved_during_the_question_is_stopped_by_the_run() {
    let mut rig = Rig::shown(&["a.jpg"]);
    let settings = Arc::clone(&rig.settings);
    rig.in_dialog(move || {
        settings
            .change(&AnalysisSettingChange::Model(AnalysisModel::Sonnet56))
            .expect("saved");
    });
    rig.start();
    assert_eq!(rig.runs_queued(), 1);
    rig.env.settle();
    rig.assert_nothing_sent();
    let note = rig.view().note.expect("a note");
    assert!(note.contains("switched off or its model was changed"), "{note}");
}

#[test]
fn what_changes_behind_the_question_sends_nothing() {
    for change in ["model", "key", "selection", "busy"] {
        let mut rig = Rig::shown(&["a.jpg", "b.jpg"]);
        let runner = Arc::clone(&rig.env.runner);
        let secrets = Arc::clone(&rig.secrets);
        rig.env.vm.analysis_start_asking(AnalysisKind::Describe, |vm, _| {
            match change {
                "model" => {
                    vm.analysis_set_model(AnalysisModel::Sonnet56);
                    runner.run_all();
                    vm.pump();
                }
                "key" => {
                    *lock(&secrets.0) = Ok(None);
                    vm.analysis_check_key();
                    runner.run_all();
                    vm.pump();
                }
                "selection" => {
                    vm.select_all_shown();
                }
                // The same settings, still being saved.
                _ => {
                    vm.analysis_set_enabled(true);
                }
            }
            true
        });
        assert_eq!(rig.view().note, Some(analysis_texts::changed_list("en")), "{change}");
        assert_eq!(rig.runs_queued(), 0, "{change}");
        rig.env.settle();
        rig.assert_nothing_sent();
    }
}

#[test]
fn a_window_that_is_closing_asks_and_sends_nothing() {
    let mut rig = Rig::shown(&["a.jpg"]);
    let path = rig.paths[0].clone();
    rig.env.vm.apply_to_photo(&path, stars(2));
    assert!(rig.env.vm.defer_close_for_file_action(), "a write is outstanding");
    rig.describe();
    // The write is done; the close still stands.
    rig.describe();
    assert!(rig.questions().is_empty());
    rig.assert_nothing_sent();
}

#[test]
fn a_close_waits_until_the_results_are_written() {
    let mut rig = Rig::with_jpeg_writes(&["a.jpg"], true);
    rig.show();
    rig.describe();
    let path = rig.paths[0].clone();
    rig.env.vm.apply_to_photo(&path, stars(2));
    assert!(rig.env.vm.defer_close_for_file_action());
    let ran = Arc::new(AtomicBool::new(false));
    let flag = Arc::clone(&ran);
    let waiter = Box::new(move || flag.store(true, Ordering::SeqCst));
    assert!(!rig.env.vm.when_file_action_idle(waiter));

    rig.env.settle_holding("the rating", &[STORE], |_| false);
    assert!(rig.env.runner.count_of(STORE) > 0);
    assert!(!ran.load(Ordering::SeqCst), "the result still has the old stat");
    assert!(rig.env.vm.defer_close_for_file_action());

    rig.env.settle();
    assert!(ran.load(Ordering::SeqCst));
    assert!(!rig.env.vm.defer_close_for_file_action());
    let after = PhysicalFileSystem.get_file_stat(Path::new(&path)).expect("a file");
    let stored = rig.results.load().expect("results");
    assert!(stored.iter().all(|result| result.matches(&after)));
}

#[test]
fn a_close_waits_for_a_write_of_the_analysis_alone() {
    let mut rig = Rig::shown(&["a.jpg"]);
    rig.describe();
    rig.env.vm.analysis_forget(None);
    assert!(rig.env.vm.defer_close_for_file_action());
    let ran = Arc::new(AtomicBool::new(false));
    let flag = Arc::clone(&ran);
    let waiter = Box::new(move || flag.store(true, Ordering::SeqCst));
    assert!(!rig.env.vm.when_file_action_idle(waiter));
    assert!(!ran.load(Ordering::SeqCst));

    rig.env.settle();
    assert!(ran.load(Ordering::SeqCst));
    assert!(rig.results.load().expect("results").is_empty());
}

#[test]
fn the_running_view_tells_what_was_spent() {
    let mut rig = Rig::shown(&["a.jpg"]);
    rig.start();
    let spent = |rig: &Rig| match rig.view().state {
        AnalysisViewState::Running { spent, .. } => spent,
        state => panic!("not running: {state:?}"),
    };
    assert_eq!(spent(&rig), "$0.00");
    // The id of the run is not told; the events of every other id are ignored.
    for id in 0..32 {
        rig.env.inbox.send(MainEvent::Analysis(AnalysisEvent::Run {
            id,
            event: RunEvent::Spent(12_000_000),
        }));
    }
    rig.env.settle_holding("the run", &[RUN], |_| false);
    assert_eq!(spent(&rig), "$0.02");
}

#[test]
fn a_description_that_cannot_be_saved_is_told() {
    let mut rig = Rig::new(&["a.jpg"]);
    *lock(&rig.transport.damage) = Some(rig.env.root.join("analysis-results.json"));
    rig.show();
    rig.describe();
    assert!(rig.photo().and_then(|photo| photo.result).is_some());
    let note = rig.view().note.expect("a note");
    assert!(note.ends_with(&analysis_texts::not_saved("en", 1)), "{note}");
}

#[test]
fn an_estimate_below_a_cent_is_not_about_less_than() {
    let mut rig = Rig::new(&["a.jpg"]);
    rig.settings
        .change(&AnalysisSettingChange::Model(AnalysisModel::Haiku55))
        .expect("saved");
    rig.show();
    let AnalysisViewState::Ready { price, .. } = rig.view().state else {
        panic!("not ready");
    };
    assert_eq!(price, "Estimated cost: less than $0.01");
    rig.env.dialog.confirm_answer.store(false, Ordering::SeqCst);
    rig.describe();
    let question = &rig.questions()[0].1;
    assert!(question.contains("Estimated cost: less than $0.01."), "{question}");
    assert_eq!(
        analysis_texts::price_line("vi", 742_100),
        "Chi phí ước tính: dưới 0,01 USD"
    );
}

struct IdleGate;

impl PreloadGate for IdleGate {
    fn wait_idle(&self, _timeout: Duration) -> bool {
        true
    }
}

/// The keywords the index of the folder holds, by file name.
struct FolderWords;

impl MetadataSource for FolderWords {
    fn exif(&self, _photo: &str) -> Option<ExifMeta> {
        None
    }

    fn label_names(&self) -> LabelNames {
        LabelNames::default()
    }

    fn xmp(&self, photo: &str, _names: &LabelNames) -> XmpMeta {
        let words: &[&str] = match MainEnv::leaf(photo).as_str() {
            "b.cr3" => &["Boat"],
            "c.cr3" => &["Boat", "sea"],
            _ => &[],
        };
        XmpMeta {
            keywords: words.iter().map(|word| (*word).to_owned()).collect::<Vec<_>>().into(),
            ..XmpMeta::default()
        }
    }
}

#[test]
fn apply_all_keywords_adds_what_is_missing_in_the_spelling_of_the_folder() {
    let mut rig = Rig::shown(&["a.cr3", "b.cr3", "c.cr3"]);
    let adding = |words: &[&str]| {
        XmpChange::Keywords(KeywordEdit::adding(
            words.iter().map(|word| (*word).to_owned()).collect(),
        ))
    };
    for (photo, words) in [(1, &["Boat"][..]), (2, &["Boat", "sea"][..])] {
        let path = rig.paths[photo].clone();
        rig.env.vm.apply_to_photo(&path, adding(words));
        rig.env.settle();
    }
    rig.env.vm.set_metadata_index(Arc::new(FolderWords), Arc::new(IdleGate));
    let epoch = rig.env.vm.folder_load_epoch();
    rig.env.vm.apply_library_action(epoch, &LibraryAction::Read);
    rig.env.settle();

    rig.env.vm.select_all_shown();
    rig.describe();
    rig.env.vm.analysis_apply_all_keywords();
    rig.env.settle();
    assert_eq!(rig.sidecar_words(0), ["Boat", "sea"]);
    assert_eq!(rig.sidecar_words(1), ["Boat", "sea"]);
    let mut applied: Vec<String> = rig
        .results
        .load()
        .expect("results")
        .iter()
        .filter(|result| result.applied_keywords)
        .map(|result| MainEnv::leaf(&result.path))
        .collect();
    applied.sort();
    assert_eq!(applied, ["a.cr3", "b.cr3"], "nothing is new for the third photo");

    rig.env.vm.undo();
    rig.env.settle();
    assert!(rig.sidecar_words(0).is_empty());
    assert_eq!(rig.sidecar_words(1), ["Boat"]);
    assert_eq!(rig.sidecar_words(2), ["Boat", "sea"]);
}

#[test]
fn one_run_at_a_time_and_leaving_the_photo_keeps_it() {
    let mut rig = Rig::shown(&["a.jpg", "b.jpg"]);
    rig.start();
    rig.start();
    assert_eq!((rig.questions().len(), rig.runs_queued()), (1, 1));
    assert!(matches!(
        rig.view().state,
        AnalysisViewState::Running { done: 0, total: 1, .. }
    ));
    rig.env.vm.next();
    rig.env.settle();
    assert_eq!(rig.calls(), 1);
    assert_eq!(rig.photo(), None, "the other photo has no result");
    rig.env.vm.analysis_show(&rig.paths[0]);
    rig.env.settle();
    let result = rig.photo().and_then(|photo| photo.result).expect("a result");
    assert_eq!((result.title.as_str(), result.rating), ("Boats", 4));
    assert_eq!(
        rig.view().note.as_deref(),
        Some("1 analysed, 0 failed, 0 not sent. Cost: less than $0.01.")
    );
}

#[test]
fn closing_the_window_cancels_the_run_without_waiting() {
    for by_session in [false, true] {
        let mut rig = Rig::shown(&["a.jpg"]);
        rig.start();
        if by_session {
            rig.env.vm.close_session();
        } else {
            assert!(!rig.env.vm.defer_close_for_file_action());
        }
        rig.env.settle();
        rig.assert_nothing_sent();
    }
}

#[test]
fn events_of_another_run_are_ignored() {
    let mut rig = Rig::shown(&["a.jpg"]);
    rig.start();
    rig.env.inbox.send(MainEvent::Analysis(AnalysisEvent::Run {
        id: 0,
        event: RunEvent::Ended(RunEnd {
            done: 1,
            failed: 0,
            not_tried: 0,
            spent: 0,
            spent_is_exact: true,
            stopped: None,
        }),
    }));
    rig.env.pump();
    assert!(matches!(rig.view().state, AnalysisViewState::Running { .. }));
    assert_eq!(rig.view().note, None);
    rig.env.settle();
    assert_eq!(rig.calls(), 1);
}

#[test]
fn nothing_is_written_without_an_apply_and_one_apply_changes_one_photo() {
    let mut rig = Rig::shown(&["a.cr3", "b.cr3", "c.cr3"]);
    rig.env.vm.select_all_shown();
    rig.describe();
    assert_eq!(rig.calls(), 3);
    assert_eq!(rig.sidecar_count(), 0);

    rig.env.vm.analysis_apply_rating(&rig.paths[1]);
    rig.env.settle();
    assert_eq!(rig.sidecar_count(), 1);
    assert_eq!(rig.sidecar_stars(1), Some(4));
    let stored = rig.results.load().expect("results");
    let applied: Vec<String> = stored
        .iter()
        .filter(|result| result.applied_rating)
        .map(|result| MainEnv::leaf(&result.path))
        .collect();
    assert_eq!(applied, ["b.cr3"]);
}

#[test]
fn a_write_that_fails_leaves_the_result_not_applied() {
    // A JPEG without a RAW file, with writing into JPEG files off.
    let mut rig = Rig::shown(&["a.jpg"]);
    rig.describe();
    rig.env.vm.analysis_apply_rating(&rig.paths[0]);
    rig.env.settle();

    assert_eq!(rig.sidecar_count(), 0);
    let shown = rig.photo().and_then(|photo| photo.result).expect("a result");
    assert!(!shown.applied_rating);
    let stored = rig.results.load().expect("results");
    assert!(!stored[0].applied_rating);
}

#[test]
fn unticked_words_are_not_written() {
    let mut rig = Rig::shown(&["a.cr3"]);
    rig.describe();
    rig.env.vm.analysis_toggle_keyword(&rig.paths[0], "Sea");
    let words = rig.photo().and_then(|photo| photo.result).expect("a result").keywords;
    let ticked: Vec<bool> = words.iter().map(|word| word.ticked).collect();
    assert_eq!(ticked, [true, false]);
    rig.env.vm.analysis_apply_keywords(&rig.paths[0]);
    rig.env.settle();
    assert_eq!(rig.sidecar_words(0), ["boat"]);
}

#[test]
fn apply_all_is_one_undo() {
    let mut rig = Rig::shown(&["a.cr3", "b.cr3"]);
    rig.env.vm.select_all_shown();
    rig.describe();
    rig.env.vm.analysis_apply_all_ratings();
    rig.env.settle();
    assert_eq!((rig.sidecar_stars(0), rig.sidecar_stars(1)), (Some(4), Some(4)));
    rig.env.vm.undo();
    rig.env.settle();
    assert_eq!((rig.sidecar_stars(0), rig.sidecar_stars(1)), (Some(0), Some(0)));
}

#[test]
fn a_rating_written_into_the_jpeg_keeps_the_result() {
    for during_the_run in [true, false] {
        let mut rig = Rig::with_jpeg_writes(&["a.jpg"], true);
        rig.show();
        let path = rig.paths[0].clone();
        rig.start();
        // The answer is on its way while the file is written.
        let held = if during_the_run {
            assert!(rig.env.runner.run_tagged(RUN));
            rig.env.inbox.drain()
        } else {
            rig.env.settle();
            Vec::new()
        };
        let before = PhysicalFileSystem.get_file_stat(Path::new(&path)).expect("a file");
        rig.env.vm.apply_to_photo(&path, stars(2));
        // Not idle while the run is held back: the write alone is waited for.
        rig.env.settle_holding("the rating", &["none"], |_| false);
        let after = PhysicalFileSystem.get_file_stat(Path::new(&path)).expect("a file");
        assert_ne!(before, after);
        if during_the_run {
            // As if the run had saved the result only now, after the write: with the stat it read.
            rig.results.restat(&path, &after, &before).expect("restat");
        }
        for event in held {
            rig.env.inbox.send(event);
        }
        rig.env.settle();

        assert!(rig.photo().and_then(|photo| photo.result).is_some(), "{during_the_run}");
        let stored = rig.results.load().expect("results");
        assert!(stored.iter().all(|result| result.matches(&after)), "{during_the_run}");
        assert_eq!(stored.len(), 1);

        rig.env.vm.analysis_apply_rating(&path);
        rig.env.settle();
        let written = read_jpeg_xmp(&PhysicalFileSystem, &path, &LabelNames::default()).expect("jpeg");
        assert_eq!(written.rating.map(Rating::stars), Some(4));
    }
}

#[test]
fn a_photo_rated_into_its_jpeg_before_it_is_sent_is_still_sent() {
    let mut rig = Rig::with_jpeg_writes(&["a.jpg"], true);
    rig.show();
    let path = rig.paths[0].clone();
    rig.start();
    let before = PhysicalFileSystem.get_file_stat(Path::new(&path)).expect("a file");
    rig.env.vm.apply_to_photo(&path, stars(2));
    rig.env.settle_holding("the rating", &[RUN], |_| false);
    let after = PhysicalFileSystem.get_file_stat(Path::new(&path)).expect("a file");
    assert_ne!(before, after);
    assert_eq!(rig.calls(), 0);

    rig.env.settle();
    assert_eq!(rig.calls(), 1);
    let photo = rig.photo().expect("a photo");
    assert_eq!(photo.failure, None);
    assert!(photo.result.is_some());
}

#[test]
fn a_comparison_ranks_the_selected_photos() {
    let mut rig = Rig::shown(&["a.jpg", "b.jpg"]);
    rig.env.vm.analysis_start(AnalysisKind::Compare);
    assert_eq!(rig.view().note, Some(analysis_texts::compare_needs("en")));
    assert!(rig.questions().is_empty());

    lock(&rig.transport.script).push_back(answer(
        &json!({
            "ranking": [{"photo": 2, "reason": "sharper"}, {"photo": 1, "reason": "soft"}],
            "summary": "Two.",
        })
        .to_string(),
    ));
    rig.env.vm.select_all_shown();
    rig.env.vm.analysis_start(AnalysisKind::Compare);
    rig.env.settle();
    let view = rig.view();
    let rows: Vec<(String, &str)> = view
        .comparison
        .iter()
        .map(|row| (MainEnv::leaf(&row.path), row.reason.as_str()))
        .collect();
    assert_eq!(rows, [("b.jpg".to_owned(), "sharper"), ("a.jpg".to_owned(), "soft")]);
    assert_eq!(view.summary, "Two.");
}

fn ready_count(rig: &Rig) -> usize {
    match rig.view().state {
        AnalysisViewState::Ready { count, .. } => count,
        state => panic!("not ready: {state:?}"),
    }
}

#[test]
fn the_count_follows_the_selection_and_a_closed_section_does_not_count() {
    let mut rig = Rig::shown(&["a.jpg", "b.jpg"]);
    assert_eq!(ready_count(&rig), 1);
    rig.env.vm.select_all_shown();
    assert_eq!(ready_count(&rig), 2);

    rig.env.vm.analysis_want(false);
    assert_eq!(ready_count(&rig), 0);
    rig.show();
    assert_eq!(ready_count(&rig), 2);
}

#[test]
fn only_a_run_over_several_photos_counts_the_analysed() {
    let mut two = Rig::shown(&["a.jpg", "b.jpg"]);
    two.env.vm.select_all_shown();
    two.describe();
    assert_eq!(two.view().analysed, 2);

    // Counted only as far as the panel asks.
    let mut three = Rig::shown(&["a.jpg", "b.jpg", "c.jpg"]);
    three.env.vm.select_all_shown();
    three.describe();
    assert_eq!(three.view().analysed, 2);

    let mut one = Rig::shown(&["a.jpg"]);
    one.describe();
    assert!(one.view().stored);
    assert_eq!(one.view().analysed, 0);
}

#[test]
fn the_stage_counts_the_requests_not_the_photos() {
    for (kind, expected) in [
        (AnalysisKind::Describe, "Preparing 1 of 2"),
        (AnalysisKind::Compare, "Preparing 1 of 1"),
    ] {
        let mut rig = Rig::shown(&["a.jpg", "b.jpg"]);
        rig.env.vm.select_all_shown();
        rig.env.vm.analysis_start(kind);
        match rig.view().state {
            AnalysisViewState::Running { stage, total, .. } => {
                assert_eq!((stage.as_str(), total), (expected, 2));
            }
            state => panic!("not running: {state:?}"),
        }
    }
}

#[test]
fn a_raw_and_its_jpeg_are_sent_once() {
    let mut rig = Rig::shown(&["a.cr3", "a.jpg"]);
    rig.env.vm.select_all_shown();
    assert_eq!(rig.env.vm.selected_count(), 2);
    rig.describe();
    assert_eq!(rig.calls(), 1);
    assert!(rig.questions()[0].1.starts_with("Send 1 photo to "));
}

#[test]
fn damaged_settings_show_off_and_are_left_alone() {
    let mut rig = Rig::new(&["a.jpg"]);
    let file = rig.env.root.join("analysis-settings.json");
    std::fs::write(&file, "not json").expect("write");
    rig.show();
    assert_eq!(rig.view().state, AnalysisViewState::Off);
    assert_eq!(rig.view().damaged, Some(analysis_texts::settings_damaged("en")));
    rig.env.vm.analysis_set_enabled(true);
    rig.env.settle();
    assert_eq!(rig.view().state, AnalysisViewState::Off);
    assert_eq!(std::fs::read_to_string(&file).expect("read"), "not json");
}

#[test]
fn the_status_never_holds_a_path_or_the_key() {
    let mut rig = Rig::shown(&["SENTINEL-photo.jpg"]);
    lock(&rig.transport.script).push_back(answer("not a description"));
    rig.describe();
    assert_eq!(
        rig.photo().and_then(|photo| photo.failure),
        Some("The answer could not be used.".to_owned())
    );
    let status = rig.env.vm.status_text();
    assert!(status.contains("0 analysed, 1 failed"), "{status}");
    for text in [status, rig.view().note.unwrap_or_default()] {
        assert!(!text.contains("SENTINEL"), "{text}");
    }
}

#[test]
fn forgetting_removes_the_result_here_and_in_the_file() {
    let mut rig = Rig::shown(&["a.jpg"]);
    rig.describe();
    assert_eq!(rig.results.load().expect("results").len(), 1);
    rig.env.vm.analysis_forget(Some(&rig.paths[0]));
    rig.env.settle();
    assert_eq!(rig.photo(), None);
    assert!(rig.results.load().expect("results").is_empty());
}

fn leaves(rig: &Rig) -> Vec<String> {
    let mut leaves: Vec<String> = rig
        .results
        .load()
        .expect("results")
        .iter()
        .map(|result| MainEnv::leaf(&result.path))
        .collect();
    leaves.sort();
    leaves
}

fn applied_ratings(rig: &Rig) -> Vec<String> {
    let mut applied: Vec<String> = rig
        .results
        .load()
        .expect("results")
        .iter()
        .filter(|result| result.applied_rating)
        .map(|result| MainEnv::leaf(&result.path))
        .collect();
    applied.sort();
    applied
}

#[test]
fn the_question_says_how_many_photos_are_paid_for_again() {
    let mut rig = Rig::shown(&["a.jpg", "b.jpg"]);
    rig.describe();
    rig.env.vm.select_all_shown();
    rig.env.dialog.confirm_answer.store(false, Ordering::SeqCst);
    rig.describe();
    let questions = rig.questions();
    assert!(!questions[0].1.contains("already"), "{}", questions[0].1);
    let expected = "for analysis?\n\n1 of them already has a result and will be paid for again.\n\nSent:";
    assert!(questions[1].1.contains(expected), "{}", questions[1].1);
}

#[test]
fn the_question_about_all_keywords_names_the_words() {
    let mut rig = Rig::shown(&["a.cr3", "b.cr3"]);
    rig.env.vm.select_all_shown();
    rig.describe();
    rig.env.dialog.confirm_answer.store(false, Ordering::SeqCst);
    rig.env.vm.analysis_apply_all_keywords();
    let question = &rig.questions()[1].1;
    assert!(question.contains("\nWords (photos): boat (2), sea (2)."), "{question}");
}

#[test]
fn a_renamed_photo_keeps_its_result() {
    let mut rig = Rig::shown(&["a.cr3"]);
    rig.describe();
    rig.env.vm.rename_current("z");
    rig.env.settle();
    let shown = rig.photo().expect("the photo");
    assert_eq!(MainEnv::leaf(&shown.path), "z.cr3");
    assert!(shown.result.is_some());
    assert_eq!(leaves(&rig), ["z.cr3"]);

    rig.env.vm.undo();
    rig.env.settle();
    assert!(rig.photo().and_then(|photo| photo.result).is_some());
    assert_eq!(leaves(&rig), ["a.cr3"]);
}

#[test]
fn a_photo_renamed_while_it_is_described_keeps_the_answer() {
    let mut rig = Rig::shown(&["a.cr3"]);
    let old = rig.paths[0].clone();
    rig.start();
    assert!(rig.env.runner.run_tagged(RUN));
    let held = rig.env.inbox.drain();
    rig.env.vm.rename_current("z");
    rig.env.settle_holding("the rename", &["none"], |_| false);
    // As if the run had saved the result only now, after the rename: under the path it read.
    let new = rig.env.vm.catalog().paths()[0].clone();
    let renames = std::iter::once((new, old)).collect();
    rig.results.rename(&renames).expect("rename");
    for event in held {
        rig.env.inbox.send(event);
    }
    rig.env.settle();

    assert!(rig.photo().and_then(|photo| photo.result).is_some());
    assert_eq!(leaves(&rig), ["z.cr3"]);
}

#[test]
fn a_dropped_or_undone_apply_takes_its_marks_back() {
    let mut rig = Rig::shown(&["a.cr3", "b.cr3", "c.cr3"]);
    rig.env.vm.select_all_shown();
    rig.describe();
    rig.env.vm.analysis_apply_rating(&rig.paths[1]);
    rig.env.settle();

    // Esc before a write is taken: the mark of the earlier apply stays.
    rig.env.vm.analysis_apply_all_ratings();
    assert!(rig.env.vm.cancel_batch());
    rig.env.settle();
    assert_eq!(applied_ratings(&rig), ["b.cr3"]);

    rig.env.vm.analysis_apply_all_ratings();
    rig.env.settle();
    assert_eq!(applied_ratings(&rig), ["a.cr3", "b.cr3", "c.cr3"]);
    rig.env.vm.undo();
    rig.env.settle();
    assert_eq!(applied_ratings(&rig), ["b.cr3"]);
}

fn applied_keywords(rig: &Rig) -> Vec<String> {
    let mut applied: Vec<String> = rig
        .results
        .load()
        .expect("results")
        .iter()
        .filter(|result| result.applied_keywords)
        .map(|result| MainEnv::leaf(&result.path))
        .collect();
    applied.sort();
    applied
}

/// Three described sidecar photos, selected; no write of the store waits. The results file is on the returned fake,
/// its counts at zero.
fn described_three() -> (Rig, Arc<FakeFileSystem>) {
    let results_files = Arc::new(FakeFileSystem::new());
    let mut rig = Rig::with_results_on(&["a.cr3", "b.cr3", "c.cr3"], false, results_files.clone());
    rig.show();
    rig.env.vm.select_all_shown();
    rig.describe();
    assert_eq!(rig.env.runner.count_of(STORE), 0);
    results_files.reset_counts();
    (rig, results_files)
}

#[test]
fn apply_to_each_and_its_undo_write_the_results_once_each() {
    for keywords in [true, false] {
        let (mut rig, results_files) = described_three();
        if keywords {
            rig.env.vm.analysis_apply_all_keywords();
        } else {
            rig.env.vm.analysis_apply_all_ratings();
        }
        rig.env.settle();
        assert_eq!(results_files.count(FsOp::WriteAtomic), 1, "{keywords}");
        let (marked, other) = if keywords {
            (applied_keywords(&rig), applied_ratings(&rig))
        } else {
            (applied_ratings(&rig), applied_keywords(&rig))
        };
        assert_eq!(marked, ["a.cr3", "b.cr3", "c.cr3"], "{keywords}");
        assert!(other.is_empty(), "{keywords}");

        results_files.reset_counts();
        rig.env.vm.undo();
        rig.env.settle();
        assert_eq!(results_files.count(FsOp::WriteAtomic), 1, "{keywords}");
        assert!(applied_keywords(&rig).is_empty(), "{keywords}");
        assert!(applied_ratings(&rig).is_empty(), "{keywords}");
    }
}

#[test]
fn a_dropped_batch_takes_its_marks_back_in_one_write() {
    let (mut rig, results_files) = described_three();
    rig.env.vm.analysis_apply_all_ratings();
    assert!(rig.env.vm.cancel_batch());
    rig.env.settle();
    // The marks, then taking all of them back.
    assert_eq!(results_files.count(FsOp::WriteAtomic), 2);
    assert!(applied_ratings(&rig).is_empty());
}

#[test]
fn a_failed_photo_of_a_batch_loses_only_its_own_mark() {
    // `b` is a JPEG without a RAW file, with writing into JPEG files off.
    let mut rig = Rig::shown(&["a.cr3", "b.jpg", "c.cr3"]);
    rig.env.vm.select_all_shown();
    rig.describe();
    rig.env.vm.analysis_apply_all_ratings();
    rig.env.settle();
    assert_eq!(applied_ratings(&rig), ["a.cr3", "c.cr3"]);
}

#[test]
fn a_close_waits_for_the_one_write_of_a_batch() {
    let (mut rig, results_files) = described_three();
    rig.env.vm.analysis_apply_all_ratings();
    rig.env.settle_holding("the ratings", &[STORE], |_| false);
    assert_eq!(rig.env.runner.count_of(STORE), 1);
    assert!(rig.env.vm.defer_close_for_file_action());
    let ran = Arc::new(AtomicBool::new(false));
    let flag = Arc::clone(&ran);
    let waiter = Box::new(move || flag.store(true, Ordering::SeqCst));
    assert!(!rig.env.vm.when_file_action_idle(waiter));
    assert!(!ran.load(Ordering::SeqCst));

    rig.env.settle();
    assert!(ran.load(Ordering::SeqCst));
    assert!(!rig.env.vm.defer_close_for_file_action());
    assert_eq!(results_files.count(FsOp::WriteAtomic), 1);
    assert_eq!(applied_ratings(&rig), ["a.cr3", "b.cr3", "c.cr3"]);
}

#[test]
fn an_undone_single_apply_is_not_applied() {
    let mut rig = Rig::shown(&["a.cr3"]);
    rig.describe();
    rig.env.vm.analysis_apply_rating(&rig.paths[0]);
    rig.env.settle();
    assert_eq!(applied_ratings(&rig), ["a.cr3"]);
    rig.env.vm.undo();
    rig.env.settle();
    assert!(applied_ratings(&rig).is_empty());
}

#[test]
fn a_delete_that_fails_is_told_and_shows_what_is_left() {
    let mut rig = Rig::shown(&["a.jpg"]);
    rig.describe();
    let file = rig.env.root.join("analysis-results.json");
    let good = std::fs::read(&file).expect("results");
    std::fs::write(&file, "not json").expect("write");
    rig.env.vm.analysis_forget(Some(&rig.paths[0]));
    assert!(rig.env.runner.run_tagged(STORE));
    // Readable again for the read that follows.
    std::fs::write(&file, good).expect("write");
    rig.env.settle();

    assert_eq!(rig.view().note, Some(analysis_texts::not_deleted("en")));
    assert!(rig.photo().and_then(|photo| photo.result).is_some());
}

#[test]
fn a_result_file_that_cannot_be_read_is_told() {
    let mut rig = Rig::new(&["a.jpg"]);
    std::fs::write(rig.env.root.join("analysis-results.json"), "not json").expect("write");
    rig.show();
    let problem = analysis_texts::results_unreadable("en", &StoreError::Damaged);
    assert!(problem.contains("analysis-results.json"));
    assert_eq!(rig.view().results_problem, Some(problem));
}

#[test]
fn results_that_could_not_be_read_are_read_again_when_the_panel_opens_and_after_a_run() {
    for by_a_run in [false, true] {
        let mut rig = Rig::shown(&["a.jpg", "b.jpg"]);
        rig.describe();
        let file = rig.env.root.join("analysis-results.json");
        let good = std::fs::read(&file).expect("results");
        let mut late = Rig::new(&["a.jpg", "b.jpg"]);
        let other = late.env.root.join("analysis-results.json");
        std::fs::write(&other, "not json").expect("write");
        late.show();
        assert!(late.view().results_problem.is_some());

        std::fs::write(&other, good).expect("write");
        if by_a_run {
            late.describe();
        } else {
            late.env.vm.analysis_want(false);
            late.env.vm.analysis_want(true);
            late.env.settle();
        }
        assert_eq!(late.view().results_problem, None, "{by_a_run}");
        assert!(late.view().stored, "{by_a_run}");
    }
}

#[test]
fn a_ranking_of_another_folder_is_not_shown() {
    let mut rig = Rig::shown(&["a.jpg", "b.jpg"]);
    lock(&rig.transport.script).push_back(answer(
        &json!({
            "ranking": [{"photo": 2, "reason": "sharper"}, {"photo": 1, "reason": "soft"}],
            "summary": "Two.",
        })
        .to_string(),
    ));
    rig.env.vm.select_all_shown();
    rig.env.vm.analysis_start(AnalysisKind::Compare);
    rig.env.settle();
    let sent: Vec<(usize, bool)> = rig.view().comparison.iter().map(|row| (row.sent, row.listed)).collect();
    assert_eq!(sent, [(2, true), (1, true)]);

    let (other, _) = rig.env.images("other", &["x.jpg"]);
    rig.env.open(&other);
    assert!(rig.view().comparison.is_empty());
    assert_eq!(rig.view().summary, "");
}

#[test]
fn the_key_buttons_answer() {
    let mut rig = Rig::new(&["a.jpg"]);
    *lock(&rig.secrets.0) = Ok(None);
    rig.env.vm.set_clipboard(Box::new(Clipboard));
    rig.show();
    assert_eq!(rig.view().note, None, "nothing was clicked");

    rig.env.vm.analysis_copy_key_command();
    assert_eq!(rig.view().note, Some(analysis_texts::command_copied("en")));
    rig.env.vm.analysis_check_key();
    rig.env.settle();
    assert_eq!(rig.view().note, Some(analysis_texts::no_key("en")));

    *lock(&rig.secrets.0) = Ok(Some(SecretKind::Environment));
    rig.env.vm.analysis_check_key();
    rig.env.settle();
    assert_eq!(rig.view().note, None);
}

#[test]
fn checking_an_unusable_key_again_answers_each_time() {
    let mut rig = Rig::new(&["a.jpg"]);
    *lock(&rig.secrets.0) = Err(SecretProblem::Empty);
    rig.show();
    assert_eq!(rig.view().note, None, "nothing was clicked");

    let answer = analysis_texts::checked_again("en", SecretProblem::Empty);
    rig.env.vm.analysis_check_key();
    rig.env.settle();
    assert_eq!(rig.view().note, Some(answer.clone()));
    rig.env.vm.analysis_check_key();
    assert_eq!(rig.view().note, None, "cleared until the answer is back");
    rig.env.settle();
    assert_eq!(rig.view().note, Some(answer));
}

#[test]
fn a_key_found_later_takes_the_old_answer_away() {
    let mut rig = Rig::new(&["a.jpg"]);
    *lock(&rig.secrets.0) = Ok(None);
    rig.show();
    rig.env.vm.analysis_check_key();
    rig.env.settle();
    assert_eq!(rig.view().note, Some(analysis_texts::no_key("en")));

    *lock(&rig.secrets.0) = Ok(Some(SecretKind::Environment));
    rig.env.vm.analysis_want(false);
    rig.show();
    assert_eq!(rig.view().note, None);
}

#[test]
fn copying_the_command_keeps_what_the_run_said() {
    let mut rig = Rig::shown(&["a.jpg"]);
    rig.env.vm.set_clipboard(Box::new(Clipboard));
    rig.transport.reject.store(true, Ordering::SeqCst);
    rig.describe();
    let run = rig.view().note.expect("the end of the run");

    rig.env.vm.analysis_copy_key_command();
    let copied = analysis_texts::command_copied("en");
    assert_eq!(rig.view().note, Some(format!("{run} {copied}")));
}

#[test]
fn an_apply_to_all_with_nothing_to_write_says_so() {
    let mut rig = Rig::shown(&["a.cr3", "b.cr3"]);
    rig.env.vm.select_all_shown();
    rig.describe();
    for photo in rig.paths.clone() {
        rig.env.vm.analysis_toggle_keyword(&photo, "boat");
        rig.env.vm.analysis_toggle_keyword(&photo, "sea");
    }
    rig.env.settle();
    rig.env.vm.analysis_apply_all_keywords();
    assert_eq!(rig.view().note, Some(analysis_texts::no_new_keywords("en")));

    rig.env.vm.analysis_forget(None);
    rig.env.settle();
    rig.env.vm.analysis_apply_all_ratings();
    assert_eq!(rig.view().note, Some(analysis_texts::no_stars("en")));
    assert_eq!(rig.questions().len(), 1, "only the one before the run");
}

#[test]
fn an_apply_that_changes_nothing_leaves_the_earlier_marks_undoable() {
    let mut rig = Rig::shown(&["a.cr3", "b.cr3"]);
    rig.env.vm.select_all_shown();
    rig.describe();
    rig.env.vm.analysis_apply_all_ratings();
    rig.env.settle();
    // The file holds this rating already: the Undo on offer stays that of the batch.
    rig.env.vm.analysis_apply_rating(&rig.paths[0]);
    rig.env.settle();
    assert_eq!(applied_ratings(&rig), ["a.cr3", "b.cr3"]);

    rig.env.vm.undo();
    rig.env.settle();
    assert_eq!((rig.sidecar_stars(0), rig.sidecar_stars(1)), (Some(0), Some(0)));
    assert!(applied_ratings(&rig).is_empty());
}

#[test]
fn a_moved_photo_keeps_its_result() {
    let mut rig = Rig::shown(&["a.cr3", "b.cr3"]);
    rig.describe();
    let target = rig.env.folder("target");
    *lock(&rig.env.picker.answer) = Some(target);
    let parent = |rig: &Rig| {
        let stored = rig.results.load().expect("results");
        assert_eq!(stored.len(), 1);
        MainEnv::leaf(
            Path::new(&stored[0].path)
                .parent()
                .and_then(Path::to_str)
                .expect("folder"),
        )
    };

    rig.env.vm.move_to_folder(false);
    rig.env.settle();
    assert_eq!(parent(&rig), "target");
    assert_eq!(leaves(&rig), ["a.cr3"]);

    rig.env.vm.undo();
    rig.env.settle();
    assert_eq!(parent(&rig), "album");
}

#[test]
fn a_key_that_is_turned_down_offers_the_command_again() {
    let mut rig = Rig::shown(&["a.jpg"]);
    rig.transport.reject.store(true, Ordering::SeqCst);
    rig.describe();
    assert!(rig.view().key_rejected);

    rig.transport.reject.store(false, Ordering::SeqCst);
    rig.describe();
    assert!(!rig.view().key_rejected);
}

#[test]
fn one_photo_is_told_as_one() {
    assert_eq!(
        analysis_texts::left_out("en", 1),
        "1 photo without a known size and time was left out."
    );
    assert_eq!(
        analysis_texts::not_saved("en", 1),
        "1 description could not be saved and is kept only until the window is closed."
    );
}

// Writing the suggested title and caption.

fn description_with(title: &str, caption: &str) -> String {
    json!({
        "title": title,
        "caption": caption,
        "keywords": [],
        "technical": "Fine.",
        "aesthetic": "Calm.",
        "rating": 4,
    })
    .to_string()
}

fn text_change(title: &str, caption: &str) -> XmpChange {
    let set = [(TextField::Title, title), (TextField::Caption, caption)]
        .into_iter()
        .filter(|(_, value)| !value.is_empty())
        .map(|(field, value)| (field, vec![value.to_owned()]))
        .collect();
    XmpChange::Text(TextEdit {
        set,
        only_if: Vec::new(),
    })
}

/// Title and caption of the sidecar, empty when it has none.
fn texts(rig: &Rig, photo: usize) -> (String, String) {
    let text = read_photo_xmp(&PhysicalFileSystem, &rig.paths[photo], &LabelNames::default())
        .expect("sidecar")
        .text
        .unwrap_or_default();
    (
        text.get(TextField::Title).concat(),
        text.get(TextField::Caption).concat(),
    )
}

fn pair(title: &str, caption: &str) -> (String, String) {
    (title.to_owned(), caption.to_owned())
}

fn set_texts(rig: &mut Rig, photo: usize, title: &str, caption: &str) {
    let path = rig.paths[photo].clone();
    rig.env.vm.apply_to_photo(&path, text_change(title, caption));
    rig.env.settle();
}

fn apply_text(rig: &mut Rig, photo: usize) {
    let path = rig.paths[photo].clone();
    rig.env.vm.analysis_apply_text(&path);
    rig.env.settle();
}

fn new_text(rig: &Rig) -> bool {
    rig.photo().and_then(|photo| photo.result).expect("a result").new_text
}

/// The text question without the one about the JPEG.
fn replacing(old: &str) -> (String, String) {
    (
        batch_rating_texts::title("en", &text_change("", "")),
        analysis_texts::replace_text("en", old),
    )
}

#[test]
fn title_and_caption_are_written_and_one_undo_takes_them_back() {
    let mut rig = Rig::shown(&["a.cr3"]);
    rig.describe();
    assert!(new_text(&rig));

    apply_text(&mut rig, 0);
    assert_eq!(texts(&rig, 0), pair("Boats", "Two boats."));
    assert!(!new_text(&rig), "the photo holds both");
    assert_eq!(rig.questions().len(), 1, "only the one before the run");

    rig.env.vm.undo();
    rig.env.settle();
    assert_eq!(texts(&rig, 0), pair("", ""));
    assert!(new_text(&rig));
}

#[test]
fn a_blank_suggestion_never_clears_a_text() {
    let mut rig = Rig::shown(&["a.cr3", "b.cr3"]);
    set_texts(&mut rig, 0, "Mine", "My caption");
    lock(&rig.transport.script).push_back(answer(&description_with("", " ")));
    rig.describe();
    assert!(!new_text(&rig));
    apply_text(&mut rig, 0);
    rig.env.vm.analysis_apply_all_text();
    assert_eq!(rig.view().note, Some(analysis_texts::no_new_texts("en")));
    rig.env.settle();
    assert_eq!(texts(&rig, 0), pair("Mine", "My caption"));
    assert_eq!(rig.questions().len(), 1);

    let mut one = Rig::shown(&["a.cr3"]);
    set_texts(&mut one, 0, "Mine", "");
    lock(&one.transport.script).push_back(answer(&description_with("", "Two boats.")));
    one.describe();
    apply_text(&mut one, 0);
    assert_eq!(texts(&one, 0), pair("Mine", "Two boats."));
    assert_eq!(one.questions().len(), 1, "nothing is replaced");
}

#[test]
fn a_text_is_replaced_only_after_a_yes_that_names_it() {
    // Longer than a question names.
    let long = "x".repeat(250);
    let named = format!("Title: {}\u{2026}", "x".repeat(199));
    let mut rig = Rig::shown(&["a.cr3"]);
    set_texts(&mut rig, 0, &long, "");
    rig.describe();
    assert!(new_text(&rig));

    rig.env.dialog.confirm_answer.store(false, Ordering::SeqCst);
    apply_text(&mut rig, 0);
    assert_eq!(rig.questions().last(), Some(&replacing(&named)));
    assert_eq!(texts(&rig, 0), pair(&long, ""));

    rig.env.dialog.confirm_answer.store(true, Ordering::SeqCst);
    apply_text(&mut rig, 0);
    assert_eq!(texts(&rig, 0), pair("Boats", "Two boats."));
    assert_eq!(rig.questions().len(), 3);
}

#[test]
fn the_question_about_a_text_is_vietnamese_too() {
    let mut rig = Rig::shown(&["a.cr3"]);
    set_texts(&mut rig, 0, "Mine", "");
    rig.describe();
    rig.env.format.use_language(true);
    rig.env.dialog.confirm_answer.store(false, Ordering::SeqCst);
    apply_text(&mut rig, 0);
    assert_eq!(
        rig.questions().last().map(|question| question.1.as_str()),
        Some("Thay tiêu đề hoặc chú thích của ảnh này?\nHiện có: Tiêu đề: Mine")
    );
}

#[test]
fn a_text_that_was_not_read_is_never_replaced() {
    let mut rig = Rig::shown(&["a.cr3", "b.cr3"]);
    rig.env.vm.select_all_shown();
    rig.describe();
    // `b` was never on screen: what it holds is not known to the window.
    set_texts(&mut rig, 1, "Mine", "");
    apply_text(&mut rig, 1);
    assert_eq!(texts(&rig, 1), pair("Mine", "Two boats."));

    set_texts(&mut rig, 1, "Mine", "My caption");
    apply_text(&mut rig, 1);
    assert_eq!(texts(&rig, 1), pair("Mine", "My caption"));
    assert_eq!(rig.env.vm.status_text(), analysis_texts::text_kept("en"));
    assert!(lock(&rig.env.dialog.errors).is_empty());
    assert_eq!(rig.questions().len(), 1, "no question about an unread text");
}

#[test]
fn a_text_changed_on_disk_after_the_question_is_kept() {
    let mut rig = Rig::shown(&["a.cr3"]);
    set_texts(&mut rig, 0, "Mine", "My caption");
    rig.describe();
    let sidecar = Path::new(&rig.paths[0]).with_extension("xmp");
    rig.in_dialog(move || {
        let text = std::fs::read_to_string(&sidecar).expect("sidecar");
        let text = text.replace("Mine", "Theirs").replace("My caption", "Their caption");
        std::fs::write(&sidecar, text).expect("sidecar");
    });
    apply_text(&mut rig, 0);

    assert_eq!(texts(&rig, 0), pair("Theirs", "Their caption"));
    assert_eq!(rig.env.vm.status_text(), analysis_texts::text_kept("en"));
    let shown = rig.env.vm.metadata_value(&rig.paths[0]).text.unwrap_or_default();
    assert_eq!(shown.get(TextField::Title).concat(), "Theirs", "read again");
    assert!(lock(&rig.env.dialog.errors).is_empty());
}

#[test]
fn a_folder_that_changed_inside_the_text_question_writes_nothing() {
    let mut rig = Rig::shown(&["a.cr3"]);
    set_texts(&mut rig, 0, "Mine", "");
    rig.describe();
    let clock = Arc::clone(&rig.env.clock);
    rig.in_dialog(move || {
        clock.next_folder();
    });
    apply_text(&mut rig, 0);
    assert_eq!(rig.env.vm.status_text(), batch_rating_texts::list_changed("en"));
    assert_eq!(texts(&rig, 0), pair("Mine", ""));
}

#[test]
fn a_text_with_ratings_off_is_not_written() {
    let mut rig = Rig::shown(&["a.cr3"]);
    rig.describe();
    rig.env.vm.set_rating_enabled(false);
    apply_text(&mut rig, 0);
    assert_eq!(rig.env.vm.status_text(), batch_rating_texts::switched_off("en"));
    assert_eq!(rig.sidecar_count(), 0);
}

#[test]
fn a_jpeg_that_is_rewritten_gets_one_question_for_both() {
    let mut empty = Rig::with_jpeg_writes(&["a.jpg"], true);
    empty.show();
    empty.describe();
    apply_text(&mut empty, 0);
    assert_eq!(empty.questions().len(), 2);
    assert_eq!(
        empty.questions()[1],
        (
            batch_rating_texts::write_jpeg_title("en"),
            batch_rating_texts::confirm_write_jpeg("en")
        )
    );

    let mut held = Rig::with_jpeg_writes(&["a.jpg"], true);
    held.show();
    held.describe();
    set_texts(&mut held, 0, "Mine", "");
    let before = held.questions().len();
    apply_text(&mut held, 0);
    let questions = held.questions();
    assert_eq!(questions.len(), before + 1);
    let (title, question) = replacing("Title: Mine");
    let both = format!("{question}\n\n{}", batch_rating_texts::confirm_write_jpeg("en"));
    assert_eq!(questions.last(), Some(&(title, both)));
    let written = read_jpeg_xmp(&PhysicalFileSystem, &held.paths[0], &LabelNames::default()).expect("jpeg");
    let text = written.text.unwrap_or_default();
    assert_eq!(text.get(TextField::Title).concat(), "Boats");
}

#[test]
fn all_titles_and_captions_fill_only_what_is_empty() {
    let mut rig = Rig::shown(&["a.cr3", "b.cr3", "c.cr3"]);
    rig.env.vm.select_all_shown();
    rig.describe();
    set_texts(&mut rig, 1, "Mine", "My caption");

    rig.env.vm.analysis_apply_all_text();
    rig.env.settle();
    let first = text_change("", "");
    assert_eq!(
        rig.questions()[1].1,
        batch_rating_texts::confirm_suggested_texts("en", &first, 3, 0, false)
    );
    assert_eq!(texts(&rig, 0), pair("Boats", "Two boats."));
    assert_eq!(texts(&rig, 1), pair("Mine", "My caption"));
    assert_eq!(texts(&rig, 2), pair("Boats", "Two boats."));
    let summary = format!(
        "{} {}",
        batch_rating_texts::summary("en", 2, 0, 0),
        batch_rating_texts::kept("en", 1)
    );
    assert_eq!(rig.env.vm.status_text(), summary);
    assert!(lock(&rig.env.dialog.errors).is_empty());

    rig.env.vm.undo();
    rig.env.settle();
    assert_eq!(texts(&rig, 0), pair("", ""));
    assert_eq!(texts(&rig, 1), pair("Mine", "My caption"));
    assert_eq!(texts(&rig, 2), pair("", ""));
}

#[test]
fn a_suggestion_that_was_cut_is_left_to_the_single_button() {
    let long = "t".repeat(130);
    let cut = format!("{}\u{2026}", "t".repeat(119));
    let mut rig = Rig::shown(&["a.cr3", "b.cr3"]);
    for _ in 0..2 {
        lock(&rig.transport.script).push_back(answer(&description_with(&long, "Two boats.")));
    }
    rig.env.vm.select_all_shown();
    rig.describe();
    rig.env.vm.analysis_apply_all_text();
    rig.env.settle();
    assert_eq!(texts(&rig, 0), pair("", "Two boats."));
    assert_eq!(texts(&rig, 1), pair("", "Two boats."));

    apply_text(&mut rig, 0);
    assert_eq!(texts(&rig, 0), pair(&cut, "Two boats."));
}

#[test]
fn texts_leave_the_marks_of_the_results_alone() {
    let (mut rig, results_files) = described_three();
    apply_text(&mut rig, 0);
    rig.env.vm.analysis_apply_all_text();
    rig.env.settle();
    rig.env.vm.undo();
    rig.env.settle();
    assert_eq!(results_files.count(FsOp::WriteAtomic), 0);

    let (mut dropped, results_files) = described_three();
    dropped.env.vm.analysis_apply_all_text();
    assert!(dropped.env.vm.cancel_batch());
    dropped.env.settle();
    assert_eq!(results_files.count(FsOp::WriteAtomic), 0);
    assert_eq!(dropped.sidecar_count(), 0);

    // `b` is a JPEG without a RAW file, with writing into JPEG files off.
    let results_files = Arc::new(FakeFileSystem::new());
    let mut failed = Rig::with_results_on(&["a.cr3", "b.jpg", "c.cr3"], false, results_files.clone());
    failed.show();
    failed.env.vm.select_all_shown();
    failed.describe();
    results_files.reset_counts();
    failed.env.vm.analysis_apply_all_text();
    failed.env.settle();
    assert_eq!(failed.env.vm.status_text(), batch_rating_texts::summary("en", 2, 1, 0));
    apply_text(&mut failed, 1);
    assert_eq!(results_files.count(FsOp::WriteAtomic), 0);
}

#[test]
fn a_batch_is_refused_while_a_text_is_being_written() {
    let mut rig = Rig::shown(&["a.cr3", "b.cr3"]);
    rig.env.vm.select_all_shown();
    rig.describe();
    let path = rig.paths[0].clone();
    rig.env.vm.analysis_apply_text(&path);
    rig.env.vm.analysis_apply_all_ratings();
    assert!(!rig.env.vm.cancel_batch(), "no batch was started");
    rig.env.settle();
    assert_eq!(texts(&rig, 0), pair("Boats", "Two boats."));
    assert!(applied_ratings(&rig).is_empty());
}

#[test]
fn undo_takes_back_a_rename_before_the_text_written_ahead_of_it() {
    let mut rig = Rig::shown(&["a.cr3"]);
    rig.describe();
    apply_text(&mut rig, 0);
    rig.env.vm.rename_current("z");
    rig.env.settle();

    rig.env.vm.undo();
    rig.env.settle();
    assert_eq!(rig.env.names(), ["a.cr3"]);
    assert_eq!(texts(&rig, 0), pair("Boats", "Two boats."));

    rig.env.vm.undo();
    rig.env.settle();
    assert_eq!(texts(&rig, 0), pair("", ""));
}

/// A JPEG whose own XMP holds the title "Inside".
fn titled_jpeg() -> Vec<u8> {
    let packet = concat!(
        r#"<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#">"#,
        r#"<rdf:Description xmlns:dc="http://purl.org/dc/elements/1.1/">"#,
        r#"<dc:title><rdf:Alt><rdf:li xml:lang="x-default">Inside</rdf:li></rdf:Alt></dc:title>"#,
        "</rdf:Description></rdf:RDF></x:xmpmeta>"
    );
    let xmp = [&b"http://ns.adobe.com/xap/1.0/\0"[..], packet.as_bytes()].concat();
    [vec![0xFF, 0xD8], segment(0xE1, &xmp), photo_jpeg().split_off(2)].concat()
}

/// A capture pair whose JPEG holds a title of its own, its analysis panel shown.
fn titled_pair() -> Rig {
    let mut rig = Rig::with_photos(&["a.cr3", "a.jpg"], false, Arc::new(PhysicalFileSystem), &titled_jpeg());
    rig.show();
    rig
}

/// Puts the JPEG on screen and lets the Info panel read its title from inside the file.
fn read_inside(rig: &mut Rig) {
    let path = rig.paths[1].clone();
    rig.env.vm.analysis_show(&path);
    for _ in 0..3 {
        rig.env.settle();
        rig.env.vm.want_panels(&[PanelKind::PhotoInfo, PanelKind::Analysis]);
    }
    rig.env.settle();
}

/// The JPEG of a capture pair on screen and described, its title read by the Info panel from inside the file.
fn titled_inside() -> Rig {
    let mut rig = titled_pair();
    read_inside(&mut rig);
    rig.describe();
    rig
}

#[test]
fn a_title_that_only_the_jpeg_holds_is_named_and_replaced_after_a_yes() {
    let mut rig = titled_inside();
    apply_text(&mut rig, 1);
    assert_eq!(rig.questions().last(), Some(&replacing("Title: Inside")));
    assert_eq!(texts(&rig, 1), pair("Boats", "Two boats."));
}

#[test]
fn all_titles_and_captions_leave_a_title_that_only_the_jpeg_holds() {
    let mut rig = titled_inside();
    rig.env.vm.analysis_apply_all_text();
    rig.env.settle();
    assert_eq!(texts(&rig, 1), pair("", "Two boats."));
}

/// The pair shares one sidecar: the RAW must not write over the title that the panel shows for the JPEG, whether the
/// JPEG is in the run or not.
#[test]
fn all_titles_and_captions_leave_the_title_inside_the_jpeg_for_the_raw_too() {
    for both in [true, false] {
        let mut rig = titled_pair();
        if both {
            rig.env.vm.select_all_shown();
        }
        rig.describe();
        rig.env.vm.apply_workspace_command(ReviewCommand::WORKSPACE_ESCAPE);
        assert_eq!(rig.env.vm.selected_count(), 0);
        read_inside(&mut rig);

        rig.env.vm.analysis_apply_all_text();
        rig.env.settle();
        assert_eq!(texts(&rig, 0), pair("", "Two boats."), "both in the run: {both}");
    }
}

#[test]
fn the_button_for_all_keeps_a_title_inside_a_jpeg_that_was_never_read() {
    let mut rig = titled_pair();
    lock(&rig.transport.script).push_back(answer(&description_with("Boats", "")));
    rig.describe();

    rig.env.vm.analysis_apply_all_text();
    rig.env.settle();

    assert_eq!(rig.sidecar_count(), 0);
    let summary = format!(
        "{} {}",
        batch_rating_texts::summary("en", 0, 0, 0),
        batch_rating_texts::kept("en", 1)
    );
    assert_eq!(rig.env.vm.status_text(), summary);
}

#[test]
fn the_single_button_keeps_a_title_inside_a_jpeg_that_was_never_read() {
    let mut rig = titled_pair();
    rig.describe();

    apply_text(&mut rig, 0);

    assert_eq!(texts(&rig, 0), pair("", "Two boats."));
    assert_eq!(rig.questions().len(), 1, "only the one before the run");
}

/// The lines about this month and the month limit, as the panel has them.
fn month_of(rig: &Rig) -> (String, Vec<String>) {
    match rig.view().state {
        AnalysisViewState::Ready { month_limit, month, .. } => (month_limit, month),
        state => panic!("not ready: {state:?}"),
    }
}

#[test]
fn the_month_is_told_in_the_panel_and_the_question_and_read_again_after_a_run() {
    for (vietnamese, before, after, note, cheaper) in [
        (
            false,
            "This month (UTC): $0.00 of $20.00",
            "This month (UTC): $0.02 of $20.00",
            "Estimated from prices read 2026-12, counted on this PC only. The Console has the real bill.",
            [
                "With Claude Sonnet 5.6: about $0.03.",
                "With Claude Haiku 5.5: less than $0.01.",
            ],
        ),
        (
            true,
            "Tháng này (UTC): 0,00 USD trên 20,00 USD",
            "Tháng này (UTC): 0,02 USD trên 20,00 USD",
            "Ước tính theo giá đọc 2026-12, chỉ tính trên máy này. Hoá đơn thật xem ở Console.",
            [
                "Với Claude Sonnet 5.6: khoảng 0,03 USD.",
                "Với Claude Haiku 5.5: dưới 0,01 USD.",
            ],
        ),
    ] {
        let mut rig = Rig::new(&["a.jpg", "b.jpg"]);
        rig.env.format.use_language(vietnamese);
        rig.show();
        rig.env.vm.select_all_shown();
        assert_eq!(month_of(&rig).1, [before, note]);

        rig.describe();
        let question = &rig.questions()[0].1;
        assert!(question.contains(before), "{question}");
        for part in cheaper {
            assert!(question.contains(part), "{part}: {question}");
        }
        // Two answers of 1000 input and 100 output tokens are 1.2 cents, rounded up.
        assert_eq!(month_of(&rig).1, [after, note]);
    }
}

#[test]
fn the_month_limit_button_goes_round_the_listed_limits() {
    let mut rig = Rig::shown(&["a.jpg"]);
    assert_eq!(month_of(&rig).0, "$20.00");
    for (cents, shown) in [(5000, "$50.00"), (0, "none"), (500, "$5.00"), (1000, "$10.00")] {
        rig.env.vm.analysis_cycle_month_limit();
        rig.env.settle();
        assert_eq!(rig.settings.load().settings.month_limit_cents, cents);
        assert_eq!(month_of(&rig).0, shown);
    }

    // An amount that is not listed goes on to the next higher one, above them all to no limit.
    for (written, next) in [(300, 500), (9000, 0)] {
        let mut rig = Rig::new(&["a.jpg"]);
        rig.settings
            .change(&AnalysisSettingChange::MonthLimitCents(written))
            .expect("saved");
        rig.show();
        rig.env.vm.analysis_cycle_month_limit();
        rig.env.settle();
        assert_eq!(rig.settings.load().settings.month_limit_cents, next);
    }
}

#[test]
fn a_run_the_month_limit_refuses_says_so_in_both_languages() {
    let mut rig = Rig::new(&["a.jpg"]);
    rig.settings
        .change(&AnalysisSettingChange::MonthLimitCents(1))
        .expect("saved");
    rig.show();
    rig.describe();
    assert_eq!(rig.calls(), 0);
    let note = rig.view().note.expect("a note");
    let refused = "The month limit of $0.01 has no room for the next request: $0.00 spent, up to $0.00 not confirmed. Nothing was sent.";
    assert!(note.starts_with(refused), "{note}");

    let month = MonthSpending {
        spent: 10_000_000,
        unconfirmed: 20_000_000,
    };
    let reason = |sent| StopReason::MonthLimit {
        month,
        limit: 30_000_000,
        sent,
    };
    assert_eq!(
        analysis_texts::stop("en", reason(true), 0).as_deref(),
        Some(
            "The month limit of $0.03 has no room for the next request: $0.01 spent, up to $0.02 not confirmed. The run stopped."
        )
    );
    assert_eq!(
        analysis_texts::stop("vi", reason(false), 0).as_deref(),
        Some(
            "Trần tháng 0,03 USD không còn đủ cho yêu cầu tiếp theo: đã chi 0,01 USD, tối đa 0,02 USD chưa xác nhận. Chưa gửi gì."
        )
    );
    assert_eq!(
        analysis_texts::month_lines("en", month, None),
        [
            "This month (UTC): $0.01, no limit",
            "Up to $0.02 more is not confirmed."
        ]
    );
    assert_eq!(
        analysis_texts::month_lines("vi", month, None),
        [
            "Tháng này (UTC): 0,01 USD, không giới hạn",
            "Thêm tối đa 0,02 USD chưa xác nhận."
        ]
    );
    for problem in [
        ResultsProblem::Busy,
        ResultsProblem::Damaged,
        ResultsProblem::Newer,
        ResultsProblem::Unreadable,
    ] {
        for code in ["en", "vi"] {
            let reason = StopReason::Spending { problem, sent: false };
            let text = analysis_texts::stop(code, reason, 0).expect("a text");
            assert!(text.contains("analysis-spending.json"), "{text}");
        }
    }
}
