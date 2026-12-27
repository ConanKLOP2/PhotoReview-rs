//! The photo analysis in `MainViewModel` over files under a `TempRoot`, with a fake transport, pictures, key and
//! dialog. Rust-only, no C# counterpart. A queued `photo-analysis` job is a run still going.

use crate::support;

use std::collections::VecDeque;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use pr_app::coordinators::analysis::{
    AnalysisBackend, AnalysisSettingChange, AnalysisSettingsStore, FileAnalysisSettings, RunEnd, RunEvent, TokenWait,
};
use pr_app::coordinators::develop::EditLook;
use pr_app::coordinators::metadata::SettingsMetadataWriter;
use pr_app::coordinators::metadata_index::{MetadataSource, PreloadGate};
use pr_app::coordinators::reduced_picture::{ReducedPicture, ReducedPictureError, ReducedPictureSource};
use pr_app::localization::analysis_texts;
use pr_app::menus::library::LibraryAction;
use pr_app::services::contracts::ClipboardService;
use pr_app::viewmodels::main::{
    AnalysisEvent, AnalysisPhotoView, AnalysisView, AnalysisViewState, MainEvent, WorkspaceStore,
};
use pr_app::workspace::layout::WorkspaceView;
use pr_core::abstractions::{FileReplacer, FileSystem, SystemClock};
use pr_core::analysis::models::{AnalysisKind, AnalysisModel};
use pr_core::analysis::secret::{Secret, SecretKind, SecretProblem, SecretSource};
use pr_core::analysis::transport::{ApiResponse, AuthorizedRequest, MessagesTransport, SendFailure};
use pr_core::io::physical::PhysicalFileSystem;
use pr_core::library::analysis_results::AnalysisResults;
use pr_core::library::json_store::StoreError;
use pr_core::library::meta::{ExifMeta, XmpMeta};
use pr_core::metadata::{KeywordEdit, LabelNames, Rating, XmpChange, read_jpeg_xmp, read_photo_xmp};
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
        let transport: Arc<Transport> = Arc::default();
        let pictures: Arc<Pictures> = Arc::default();
        let secrets = Arc::new(Secrets(Mutex::new(Ok(Some(SecretKind::Environment)))));
        env.vm.set_analysis(AnalysisBackend {
            transport: transport.clone(),
            secrets: secrets.clone(),
            pictures: pictures.clone(),
            file_system,
            results: results.clone(),
            settings: settings.clone(),
            clock: Arc::new(FakeClock::new()),
            wait: Arc::new(TokenWait),
        });
        env.settle();

        let (folder, paths) = env.images("album", files);
        for path in paths.iter() {
            std::fs::write(path, photo_jpeg()).expect("photo");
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
                "Model: Claude Opus 5.6.",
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
