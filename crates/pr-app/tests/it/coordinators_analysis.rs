//! Rust-only: one analysis run with fake transport, pictures, key and wait; settings and results in a `TempRoot`.

use std::cell::RefCell;
use std::collections::{HashMap, VecDeque};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use pr_app::coordinators::analysis::{
    AnalysisBackend, AnalysisSettingChange, AnalysisSettingsStore, AnalysisWait, FileAnalysisSettings, ItemFailure,
    ItemOutcome, ResultsProblem, RunEnd, RunEvent, RunInput, RunStage, StopReason, TokenWait, request_log_line, run,
};
use pr_app::coordinators::develop::EditLook;
use pr_app::coordinators::reduced_picture::{ReducedPicture, ReducedPictureError, ReducedPictureSource};
use pr_core::abstractions::{Clock, FileSystem};
use pr_core::analysis::AnswerLanguage;
use pr_core::analysis::consent::{AnalysisConsent, AnalysisItem, AnalysisJob};
use pr_core::analysis::models::{AnalysisKind, AnalysisModel, Usage};
use pr_core::analysis::secret::{Secret, SecretKind, SecretProblem, SecretSource};
use pr_core::analysis::transport::{ApiProblem, ApiResponse, AuthorizedRequest, MessagesTransport, SendFailure};
use pr_core::file_actions::undo::RewriteLog;
use pr_core::io::physical::PhysicalFileSystem;
use pr_core::library::analysis_results::AnalysisResults;
use pr_core::library::analysis_spending::{AnalysisSpending, MonthSpending};
use pr_core::sync::CancelToken;
use pr_core::text::base64;
use pr_core::time::DateTimeUtc;
use pr_test_support::{FakeClock, TempRoot};
use serde_json::json;

const KEY: &str = "sk-test-SENTINEL-0123";
const PLENTY: u64 = 10_000_000_000;
/// The most one description of a tiny picture costs with Opus: 1501 input and 4000 output tokens, inside the US.
const WORST_ONE: u64 = 94_604_400;
/// 1000 input and 100 output tokens.
const PAID: u64 = 6_000_000;

enum Step {
    Reply {
        status: u16,
        headers: Vec<(&'static str, &'static str)>,
        body: String,
    },
    Fail(SendFailure),
    Panic,
}

fn reply(status: u16, body: String) -> Step {
    Step::Reply {
        status,
        headers: Vec::new(),
        body,
    }
}

fn answer(stop: &str, text: &str, output_tokens: u64) -> Step {
    let body = json!({
        "stop_reason": stop,
        "content": [{"type": "text", "text": text}],
        "usage": {"input_tokens": 1000, "output_tokens": output_tokens},
    });
    reply(200, body.to_string())
}

fn description_text() -> String {
    json!({
        "title": "Boats",
        "caption": "Two boats.",
        "keywords": ["boat"],
        "technical": "Fine.",
        "aesthetic": "Calm.",
        "rating": 4,
    })
    .to_string()
}

fn described() -> Step {
    answer("end_turn", &description_text(), 100)
}

fn refused() -> Step {
    answer("refusal", "", 100)
}

fn error(status: u16, kind: &str) -> Step {
    reply(
        status,
        json!({"type": "error", "error": {"type": kind, "message": "m"}}).to_string(),
    )
}

#[derive(Default)]
struct Transport {
    script: Mutex<VecDeque<Step>>,
    bodies: Mutex<Vec<String>>,
    /// Saved while the next call is on its way.
    change: Mutex<Option<(Arc<FileAnalysisSettings>, AnalysisSettingChange)>>,
    /// Damaged while the next call is on its way.
    damage: Mutex<Option<PathBuf>>,
    /// Locked, as another window would, while the next call is on its way; let go by dropping `held`.
    lock: Mutex<Option<PathBuf>>,
    held: Mutex<Option<std::fs::File>>,
}

impl MessagesTransport for Transport {
    fn send(&self, request: &AuthorizedRequest, _cancel: &CancelToken) -> Result<ApiResponse, SendFailure> {
        assert!(request.headers().contains(&("x-api-key", KEY)));
        let body = String::from_utf8_lossy(request.body()).into_owned();
        self.bodies.lock().expect("bodies").push(body);
        if let Some((settings, change)) = self.change.lock().expect("change").take() {
            settings.change(&change).expect("saved");
        }
        if let Some(path) = self.damage.lock().expect("damage").take() {
            std::fs::write(path, "[").expect("write");
        }
        if let Some(path) = self.lock.lock().expect("lock").take() {
            *self.held.lock().expect("held") = Some(locked(&path));
        }
        let step = self.script.lock().expect("script").pop_front();
        match step.expect("a call that was not scripted") {
            Step::Reply { status, headers, body } => Ok(ApiResponse {
                status,
                headers: headers
                    .into_iter()
                    .map(|(name, value)| (name.to_owned(), value.to_owned()))
                    .collect(),
                body: body.into_bytes(),
            }),
            Step::Fail(failure) => Err(failure),
            Step::Panic => panic!("the transport broke"),
        }
    }
}

/// The file held so that nobody else can open it.
fn locked(path: &Path) -> std::fs::File {
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create(true).truncate(false);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt as _;
        options.share_mode(0);
    }
    options.open(path).expect("lock file")
}

#[derive(Clone)]
enum Rendering {
    Fail(ReducedPictureError),
    Rewrite,
    /// Cancels the run and says so.
    Cancel,
    /// Cancels the run and still gives the picture.
    CancelLate,
    Panic,
}

#[derive(Default)]
struct Pictures {
    rules: Mutex<HashMap<String, Rendering>>,
    /// Path, whether a look was held, longest side.
    rendered: Mutex<Vec<(String, bool, i32)>>,
}

/// The least a JPEG needs for the consent: APP0, a table, the frame header and the start of the scan.
fn jpeg_of(width: u16) -> Vec<u8> {
    let mut bytes = vec![
        0xFF, 0xD8, 0xFF, 0xE0, 0x00, 0x04, 0x00, 0x00, 0xFF, 0xDB, 0x00, 0x03, 0x00, 0xFF, 0xC0, 0x00, 0x0B, 0x08,
    ];
    bytes.extend_from_slice(&8_u16.to_be_bytes());
    bytes.extend_from_slice(&width.to_be_bytes());
    bytes.extend_from_slice(&[0x01, 0x01, 0x11, 0x00, 0xFF, 0xDA, 0x00, 0x02, 0xFF, 0xD9]);
    bytes
}

impl ReducedPictureSource for Pictures {
    fn render(
        &self,
        photo: &str,
        held: Option<EditLook>,
        longest_side: i32,
        cancel: &CancelToken,
    ) -> Result<ReducedPicture, ReducedPictureError> {
        let width = {
            let mut rendered = self.rendered.lock().expect("rendered");
            rendered.push((photo.to_owned(), held.is_some(), longest_side));
            u16::try_from(rendered.len() * 8).expect("few pictures")
        };
        let rule = self.rules.lock().expect("rules").get(photo).cloned();
        match rule {
            Some(Rendering::Fail(failure)) => return Err(failure),
            Some(Rendering::Rewrite) => std::fs::write(photo, b"rewritten while read").expect("write"),
            Some(Rendering::Cancel) => {
                cancel.cancel();
                return Err(ReducedPictureError::Canceled);
            }
            Some(Rendering::CancelLate) => cancel.cancel(),
            Some(Rendering::Panic) => panic!("the renderer broke"),
            None => {}
        }
        Ok(ReducedPicture {
            jpeg: jpeg_of(width),
            width: i32::from(width),
            height: 8,
            edited: false,
        })
    }
}

#[derive(Default)]
struct Secrets {
    problem: Mutex<Option<SecretProblem>>,
    loads: Mutex<Vec<SecretKind>>,
}

impl SecretSource for Secrets {
    fn find(&self) -> Result<Option<SecretKind>, SecretProblem> {
        Ok(Some(SecretKind::Environment))
    }

    fn load(&self, kind: SecretKind) -> Result<Secret, SecretProblem> {
        self.loads.lock().expect("loads").push(kind);
        match *self.problem.lock().expect("problem") {
            Some(problem) => Err(problem),
            None => Secret::from_text(KEY),
        }
    }
}

#[derive(Default)]
struct Wait {
    waits: Mutex<Vec<Duration>>,
    cancels: AtomicBool,
}

impl AnalysisWait for Wait {
    fn wait(&self, time: Duration, cancel: &CancelToken) -> bool {
        self.waits.lock().expect("waits").push(time);
        if self.cancels.load(Ordering::Relaxed) {
            cancel.cancel();
        }
        !cancel.is_canceled()
    }
}

struct Rig {
    root: TempRoot,
    paths: Vec<String>,
    transport: Arc<Transport>,
    pictures: Arc<Pictures>,
    secrets: Arc<Secrets>,
    wait: Arc<Wait>,
    settings: Arc<FileAnalysisSettings>,
    results: Arc<AnalysisResults>,
    spending: Arc<AnalysisSpending>,
    clock: Arc<FakeClock>,
    rewrites: RewriteLog,
    cancel: CancelToken,
}

impl Rig {
    fn new(photos: usize, script: Vec<Step>) -> Self {
        let root = TempRoot::new("analysis-run");
        let paths: Vec<String> = (0..photos)
            .map(|index| {
                let path = root.join(format!("SENTINEL-{index}.jpg"));
                std::fs::write(&path, b"photo").expect("write");
                path.to_string_lossy().into_owned()
            })
            .collect();
        let file_system: Arc<dyn FileSystem> = Arc::new(PhysicalFileSystem);
        let settings = Arc::new(FileAnalysisSettings::new(
            Arc::clone(&file_system),
            root.join("analysis-settings.json"),
        ));
        settings.change(&AnalysisSettingChange::Enabled(true)).expect("saved");
        let results = Arc::new(AnalysisResults::new(
            Arc::clone(&file_system),
            root.join("analysis-results.json"),
        ));
        // No wait, so that a held record is told at once.
        let spending = AnalysisSpending::new(file_system, root.join("analysis-spending.json"));
        let spending = Arc::new(spending.with_lock_wait(Duration::ZERO));
        let transport = Transport::default();
        transport.script.lock().expect("script").extend(script);
        Self {
            root,
            paths,
            transport: Arc::new(transport),
            pictures: Arc::default(),
            secrets: Arc::default(),
            wait: Arc::default(),
            settings,
            results,
            spending,
            clock: Arc::default(),
            rewrites: RewriteLog::default(),
            cancel: CancelToken::new(),
        }
    }

    fn rule(&self, photo: usize, rendering: Rendering) {
        let path = self.paths[photo].clone();
        self.pictures.rules.lock().expect("rules").insert(path, rendering);
    }

    fn consent(&self, kind: AnalysisKind, limit: u64) -> AnalysisConsent {
        let items = self
            .paths
            .iter()
            .map(|path| AnalysisItem {
                path: path.clone(),
                stat: PhysicalFileSystem.get_file_stat(Path::new(path)).expect("a file"),
            })
            .collect();
        let job = AnalysisJob {
            kind,
            model: AnalysisModel::Opus56,
            language: AnswerLanguage::English,
            secret: SecretKind::Environment,
            items,
            limit,
        };
        AnalysisConsent::ask(job, |_| true).expect("a good job").expect("a yes")
    }

    fn run_input(&self, input: RunInput) -> Vec<RunEvent> {
        self.run_watched(input, &|_| {})
    }

    /// `watch` sees each event while the run is at it.
    fn run_watched(&self, input: RunInput, watch: &dyn Fn(&RunEvent)) -> Vec<RunEvent> {
        let backend = AnalysisBackend {
            transport: self.transport.clone(),
            secrets: self.secrets.clone(),
            pictures: self.pictures.clone(),
            file_system: Arc::new(PhysicalFileSystem),
            results: self.results.clone(),
            spending: self.spending.clone(),
            settings: self.settings.clone(),
            clock: self.clock.clone(),
            wait: self.wait.clone(),
        };
        let events = RefCell::new(Vec::new());
        run(input, &backend, &self.cancel, &|event| {
            watch(&event);
            events.borrow_mut().push(event);
        });
        events.into_inner()
    }

    fn run_consent(&self, consent: AnalysisConsent) -> Vec<RunEvent> {
        self.run_input(RunInput {
            consent,
            held: Vec::new(),
            rewrites: self.rewrites.clone(),
        })
    }

    fn describe(&self) -> Vec<RunEvent> {
        self.run_consent(self.consent(AnalysisKind::Describe, PLENTY))
    }

    fn watch(&self, watch: &dyn Fn(&RunEvent)) -> Vec<RunEvent> {
        let input = RunInput {
            consent: self.consent(AnalysisKind::Describe, PLENTY),
            held: Vec::new(),
            rewrites: self.rewrites.clone(),
        };
        self.run_watched(input, watch)
    }

    fn month_limit(&self, cents: u64) {
        let change = AnalysisSettingChange::MonthLimitCents(cents);
        self.settings.change(&change).expect("saved");
    }

    /// What the record holds of the month the clock is in.
    fn month(&self) -> MonthSpending {
        self.spending.month(self.clock.utc_now()).expect("readable")
    }

    fn record_file(&self) -> PathBuf {
        self.root.join("analysis-spending.json")
    }

    fn calls(&self) -> usize {
        self.transport.bodies.lock().expect("bodies").len()
    }

    fn waits(&self) -> Vec<Duration> {
        self.wait.waits.lock().expect("waits").clone()
    }
}

/// The last event, which is the only end.
fn end(events: &[RunEvent]) -> RunEnd {
    let ends = events
        .iter()
        .filter(|event| matches!(event, RunEvent::Ended(_)))
        .count();
    assert_eq!(ends, 1);
    match events.last() {
        Some(RunEvent::Ended(end)) => *end,
        other => panic!("not ended: {other:?}"),
    }
}

/// The failure of each photo that has an outcome, `None` for a described one, in the order told.
fn outcomes(events: &[RunEvent]) -> Vec<(usize, Option<ItemFailure>)> {
    events
        .iter()
        .filter_map(|event| match event {
            RunEvent::Item { index, outcome } => Some((
                *index,
                match outcome {
                    ItemOutcome::Described { .. } => None,
                    ItemOutcome::Failed(failure) => Some(*failure),
                },
            )),
            _ => None,
        })
        .collect()
}

fn summary(
    done: usize,
    failed: usize,
    not_tried: usize,
    spent: u64,
    spent_is_exact: bool,
    stopped: Option<StopReason>,
) -> RunEnd {
    RunEnd {
        done,
        failed,
        not_tried,
        spent,
        spent_is_exact,
        stopped,
    }
}

#[test]
fn off_or_another_model_touches_nothing() {
    for change in [
        AnalysisSettingChange::Enabled(false),
        AnalysisSettingChange::Model(AnalysisModel::Sonnet56),
    ] {
        let rig = Rig::new(2, Vec::new());
        let consent = rig.consent(AnalysisKind::Describe, PLENTY);
        rig.settings.change(&change).expect("saved");
        let events = rig.run_consent(consent);
        assert_eq!(end(&events), summary(0, 0, 2, 0, true, Some(StopReason::Off)));
        assert_eq!(rig.calls(), 0);
        assert!(rig.secrets.loads.lock().expect("loads").is_empty());
        assert!(rig.pictures.rendered.lock().expect("rendered").is_empty());
    }
}

#[test]
fn switched_off_or_another_model_during_a_run_sends_nothing_more() {
    for change in [
        AnalysisSettingChange::Enabled(false),
        AnalysisSettingChange::Model(AnalysisModel::Sonnet56),
    ] {
        // Before the next photo, and before the same request is sent again.
        for (first, done, spent) in [(described(), 1, PAID), (error(429, "rate_limit_error"), 0, 0)] {
            let rig = Rig::new(2, vec![first]);
            *rig.transport.change.lock().expect("change") = Some((Arc::clone(&rig.settings), change));
            let events = rig.describe();
            assert_eq!(rig.calls(), 1);
            let stopped = Some(StopReason::Off);
            assert_eq!(end(&events), summary(done, 0, 2 - done, spent, true, stopped));
        }
    }
}

#[test]
fn a_missing_key_ends_the_run_without_trying_another_source() {
    let rig = Rig::new(1, Vec::new());
    *rig.secrets.problem.lock().expect("problem") = Some(SecretProblem::Empty);
    let events = rig.describe();
    let stopped = Some(StopReason::Secret(SecretProblem::Empty));
    assert_eq!(end(&events), summary(0, 0, 1, 0, true, stopped));
    assert_eq!(rig.calls(), 0);
    assert_eq!(*rig.secrets.loads.lock().expect("loads"), [SecretKind::Environment]);
    assert!(rig.pictures.rendered.lock().expect("rendered").is_empty());
}

#[test]
fn a_photo_changed_or_gone_after_the_yes_is_not_sent_and_the_next_one_is() {
    let rig = Rig::new(4, vec![described()]);
    let consent = rig.consent(AnalysisKind::Describe, PLENTY);
    std::fs::write(&rig.paths[0], b"changed after the yes").expect("write");
    std::fs::remove_file(&rig.paths[1]).expect("remove");
    rig.rule(2, Rendering::Rewrite);
    let events = rig.run_consent(consent);
    assert_eq!(
        outcomes(&events),
        [
            (0, Some(ItemFailure::Changed)),
            (1, Some(ItemFailure::Missing)),
            (2, Some(ItemFailure::Changed)),
            (3, None),
        ]
    );
    assert_eq!(end(&events), summary(1, 3, 0, PAID, true, None));
    assert_eq!(rig.calls(), 1);
}

#[test]
fn a_photo_without_its_picture_is_not_sent() {
    let rig = Rig::new(4, Vec::new());
    let failures = [
        ReducedPictureError::EditNotDrawable("x".to_owned()),
        ReducedPictureError::EditUnreadable,
        ReducedPictureError::Unreadable("x".to_owned()),
        ReducedPictureError::Missing,
    ];
    for (photo, failure) in failures.into_iter().enumerate() {
        rig.rule(photo, Rendering::Fail(failure));
    }
    let events = rig.describe();
    assert_eq!(
        outcomes(&events),
        [
            (0, Some(ItemFailure::EditNotDrawable)),
            (1, Some(ItemFailure::EditNotDrawable)),
            (2, Some(ItemFailure::Unreadable)),
            (3, Some(ItemFailure::Missing)),
        ]
    );
    assert_eq!(end(&events), summary(0, 4, 0, 0, true, None));
    assert_eq!(rig.calls(), 0);
}

#[test]
fn two_photos_are_two_calls_in_order_and_the_results_are_kept() {
    let rig = Rig::new(2, vec![described(), described()]);
    let consent = rig.consent(AnalysisKind::Describe, PLENTY);
    let events = rig.run_input(RunInput {
        consent,
        held: vec![(rig.paths[1].to_uppercase(), EditLook::default())],
        rewrites: RewriteLog::default(),
    });

    let bodies = rig.transport.bodies.lock().expect("bodies").clone();
    assert_eq!(bodies.len(), 2);
    let folder = rig
        .root
        .path()
        .file_name()
        .expect("a name")
        .to_string_lossy()
        .into_owned();
    for (body, width) in bodies.iter().zip([8, 16]) {
        assert!(body.contains(&base64::encode(&jpeg_of(width))), "{width}");
        for secret in ["SENTINEL", ".jpg", folder.as_str()] {
            assert!(!body.contains(secret), "{secret}");
        }
    }
    let rendered = rig.pictures.rendered.lock().expect("rendered").clone();
    assert_eq!(
        rendered,
        [(rig.paths[0].clone(), false, 1092), (rig.paths[1].clone(), true, 1092)]
    );

    let order: Vec<String> = events
        .iter()
        .map(|event| match event {
            RunEvent::Stage { request, stage } => format!("{request} {stage:?}"),
            RunEvent::Item { index, .. } => format!("item {index}"),
            RunEvent::Compared(_) => "compared".to_owned(),
            RunEvent::Spent(nano) => format!("spent {nano}"),
            RunEvent::Ended(_) => "ended".to_owned(),
        })
        .collect();
    assert_eq!(
        order,
        [
            "0 Preparing",
            "0 Sending",
            "spent 6000000",
            "item 0",
            "1 Preparing",
            "1 Sending",
            "spent 12000000",
            "item 1",
            "ended"
        ]
    );
    assert_eq!(end(&events), summary(2, 0, 0, 2 * PAID, true, None));

    let kept = rig.results.load().expect("readable");
    assert_eq!(kept.len(), 2);
    for (result, path) in kept.iter().zip(&rig.paths) {
        let stat = PhysicalFileSystem.get_file_stat(Path::new(path)).expect("a file");
        assert_eq!(&result.path, path);
        assert!(result.matches(&stat));
        assert_eq!(result.model, "claude-opus-5-6");
        assert_eq!(result.language, "en");
        assert_eq!(result.at, FakeClock::new().utc_now().to_json());
        assert_eq!(result.cost, PAID);
        assert_eq!(result.description.title, "Boats");
    }
}

#[test]
fn a_description_that_cannot_be_kept_is_still_told() {
    let rig = Rig::new(1, vec![described()]);
    *rig.transport.damage.lock().expect("damage") = Some(rig.root.join("analysis-results.json"));
    let events = rig.describe();
    let stored = events.iter().find_map(|event| match event {
        RunEvent::Item {
            outcome: ItemOutcome::Described { stored, cost, .. },
            ..
        } => Some((*stored, *cost)),
        _ => None,
    });
    assert_eq!(stored, Some((false, Some(PAID))));
}

#[test]
fn a_comparison_with_one_unreadable_photo_sends_nothing() {
    let rig = Rig::new(3, Vec::new());
    rig.rule(1, Rendering::Fail(ReducedPictureError::Unreadable("x".to_owned())));
    let events = rig.run_consent(rig.consent(AnalysisKind::Compare, PLENTY));
    assert_eq!(
        outcomes(&events),
        [
            (1, Some(ItemFailure::Unreadable)),
            (0, Some(ItemFailure::NotTried)),
            (2, Some(ItemFailure::NotTried)),
        ]
    );
    assert_eq!(end(&events), summary(0, 1, 2, 0, true, None));
    assert_eq!(rig.calls(), 0);
}

#[test]
fn a_comparison_is_one_call_and_is_not_kept() {
    let ranking = json!({
        "ranking": [{"photo": 2, "reason": "a"}, {"photo": 1, "reason": "b"}],
        "summary": "Close.",
    });
    let rig = Rig::new(2, vec![answer("end_turn", &ranking.to_string(), 100)]);
    let events = rig.run_consent(rig.consent(AnalysisKind::Compare, PLENTY));
    let ranked: Vec<usize> = events
        .iter()
        .filter_map(|event| match event {
            RunEvent::Compared(comparison) => Some(comparison.ranking.iter().map(|r| r.photo).collect::<Vec<_>>()),
            _ => None,
        })
        .flatten()
        .collect();
    assert_eq!(ranked, [1, 0]);
    assert!(outcomes(&events).is_empty());
    assert_eq!(end(&events), summary(2, 0, 0, PAID, true, None));
    assert_eq!(rig.calls(), 1);
    assert!(rig.results.load().expect("readable").is_empty());
}

#[test]
fn a_busy_server_is_asked_twice_more_and_then_the_run_stops() {
    let busy = || error(429, "rate_limit_error");
    let rig = Rig::new(2, vec![busy(), busy(), busy()]);
    let events = rig.describe();
    assert_eq!(rig.waits(), [Duration::from_secs(2), Duration::from_secs(8)]);
    let waiting: Vec<u64> = events
        .iter()
        .filter_map(|event| match event {
            RunEvent::Stage {
                stage: RunStage::Waiting { seconds },
                ..
            } => Some(*seconds),
            _ => None,
        })
        .collect();
    assert_eq!(waiting, [2, 8]);
    let bodies = rig.transport.bodies.lock().expect("bodies").clone();
    assert_eq!(bodies.len(), 3);
    assert!(bodies.iter().all(|body| body == &bodies[0]));
    let stopped = Some(StopReason::Api(ApiProblem::Busy));
    assert_eq!(end(&events), summary(0, 0, 2, 0, true, stopped));
}

#[test]
fn an_overloaded_server_that_stays_skips_only_that_photo_for_free() {
    let broken = || error(503, "overloaded_error");
    let rig = Rig::new(2, vec![broken(), broken(), broken(), described()]);
    let events = rig.describe();
    assert_eq!(rig.waits(), [Duration::from_secs(2), Duration::from_secs(8)]);
    assert_eq!(outcomes(&events), [(0, Some(ItemFailure::Busy)), (1, None)]);
    assert_eq!(end(&events), summary(1, 1, 0, PAID, true, None));
}

#[test]
fn every_attempt_after_a_server_error_counts_as_billed() {
    let broken = || error(502, "api_error");
    let rig = Rig::new(2, vec![broken(), broken(), broken(), described()]);
    let events = rig.describe();
    assert_eq!(outcomes(&events), [(0, Some(ItemFailure::MaybeBilled)), (1, None)]);
    assert_eq!(end(&events), summary(1, 1, 0, 3 * WORST_ONE + PAID, false, None));

    let rig = Rig::new(1, vec![broken(), described()]);
    let events = rig.describe();
    assert_eq!(outcomes(&events), [(0, None)]);
    assert_eq!(end(&events), summary(1, 0, 0, WORST_ONE + PAID, false, None));
}

#[test]
fn an_earlier_attempt_that_may_have_been_billed_is_told_however_the_request_ends() {
    // The last answers are for free, the first one was not.
    let busy = || error(503, "overloaded_error");
    let rig = Rig::new(2, vec![error(502, "api_error"), busy(), busy(), described()]);
    let events = rig.describe();
    assert_eq!(outcomes(&events), [(0, Some(ItemFailure::MaybeBilled)), (1, None)]);
    assert_eq!(end(&events), summary(1, 1, 0, WORST_ONE + PAID, false, None));

    let rig = Rig::new(2, vec![error(500, "api_error"), Step::Fail(SendFailure::NotSent)]);
    let events = rig.describe();
    assert_eq!(
        outcomes(&events),
        [(0, Some(ItemFailure::MaybeBilled)), (1, Some(ItemFailure::NotTried))]
    );
    let stopped = Some(StopReason::Offline);
    assert_eq!(end(&events), summary(0, 1, 1, WORST_ONE, false, stopped));

    // A server error that stops the run at once.
    let told = Step::Reply {
        status: 500,
        headers: vec![("retry-after", "61")],
        body: String::new(),
    };
    let rig = Rig::new(2, vec![told]);
    let events = rig.describe();
    assert_eq!(
        outcomes(&events),
        [(0, Some(ItemFailure::MaybeBilled)), (1, Some(ItemFailure::NotTried))]
    );
    let stopped = Some(StopReason::Api(ApiProblem::Busy));
    assert_eq!(end(&events), summary(0, 1, 1, WORST_ONE, false, stopped));
}

#[test]
fn no_retry_is_sent_that_the_limit_cannot_pay() {
    let rig = Rig::new(2, vec![error(500, "api_error")]);
    // The first request at its largest fits; two attempts do not.
    let events = rig.run_consent(rig.consent(AnalysisKind::Describe, 150_000_000));
    assert_eq!(rig.calls(), 1);
    assert!(rig.waits().is_empty());
    assert_eq!(
        outcomes(&events),
        [(0, Some(ItemFailure::MaybeBilled)), (1, Some(ItemFailure::NotTried))]
    );
    let stopped = Some(StopReason::Limit);
    assert_eq!(end(&events), summary(0, 1, 1, WORST_ONE, false, stopped));
}

#[test]
fn a_stop_after_a_server_error_says_the_photo_may_have_been_billed() {
    let rig = Rig::new(2, vec![error(500, "api_error")]);
    rig.wait.cancels.store(true, Ordering::Relaxed);
    let events = rig.describe();
    assert_eq!(
        outcomes(&events),
        [
            (0, Some(ItemFailure::StoppedMaybeBilled)),
            (1, Some(ItemFailure::NotTried))
        ]
    );
    let stopped = Some(StopReason::Canceled);
    assert_eq!(end(&events), summary(0, 1, 1, WORST_ONE, false, stopped));
}

#[test]
fn results_that_cannot_be_read_stop_a_description_before_anything_is_paid() {
    for (content, problem) in [
        ("[", ResultsProblem::Damaged),
        (r#"{"version":2}"#, ResultsProblem::Newer),
    ] {
        let rig = Rig::new(2, Vec::new());
        std::fs::write(rig.root.join("analysis-results.json"), content).expect("write");
        let events = rig.describe();
        let stopped = Some(StopReason::Results(problem));
        assert_eq!(end(&events), summary(0, 0, 2, 0, true, stopped), "{content}");
        assert_eq!(rig.calls(), 0);
        assert!(rig.pictures.rendered.lock().expect("rendered").is_empty());
    }
}

fn set_readonly(path: &Path, readonly: bool) {
    let mut permissions = std::fs::metadata(path).expect("metadata").permissions();
    permissions.set_readonly(readonly);
    std::fs::set_permissions(path, permissions).expect("permissions");
}

#[test]
fn results_that_cannot_be_written_stop_a_description_before_anything_is_paid() {
    let rig = Rig::new(2, Vec::new());
    let file = rig.root.join("analysis-results.json");
    std::fs::write(&file, r#"{"version":1,"results":[]}"#).expect("write");
    set_readonly(&file, true);
    let events = rig.describe();
    set_readonly(&file, false);
    let stopped = Some(StopReason::Results(ResultsProblem::Unreadable));
    assert_eq!(end(&events), summary(0, 0, 2, 0, true, stopped));
    assert_eq!(rig.calls(), 0);
}

#[test]
fn results_that_stop_taking_descriptions_during_a_run_end_it() {
    let rig = Rig::new(2, vec![described()]);
    *rig.transport.damage.lock().expect("damage") = Some(rig.root.join("analysis-results.json"));
    let events = rig.describe();
    assert_eq!(rig.calls(), 1);
    assert_eq!(outcomes(&events), [(0, None), (1, Some(ItemFailure::NotTried))]);
    let stopped = Some(StopReason::NotStored);
    assert_eq!(end(&events), summary(1, 0, 1, PAID, true, stopped));
}

#[test]
fn a_photo_the_window_itself_rewrote_after_the_yes_is_still_sent() {
    let rig = Rig::new(2, vec![described()]);
    let consent = rig.consent(AnalysisKind::Describe, PLENTY);
    let stat = |photo: usize| {
        PhysicalFileSystem
            .get_file_stat(Path::new(&rig.paths[photo]))
            .expect("a file")
    };
    let before = [stat(0), stat(1)];
    for (photo, before) in before.into_iter().enumerate() {
        std::fs::write(&rig.paths[photo], b"photo with a rating in it").expect("write");
        rig.rewrites.note(&rig.paths[photo], before, stat(photo));
    }
    // The second one was changed by someone else afterwards.
    std::fs::write(&rig.paths[1], b"something else").expect("write");
    let events = rig.run_consent(consent);
    assert_eq!(outcomes(&events), [(0, None), (1, Some(ItemFailure::Changed))]);
    assert_eq!(rig.calls(), 1);
}

#[test]
fn the_production_wait_says_whether_the_run_goes_on() {
    let token = CancelToken::new();
    assert!(TokenWait.wait(Duration::ZERO, &token));
    token.cancel();
    assert!(!TokenWait.wait(Duration::from_secs(60), &token));
}

#[test]
fn a_wait_of_more_than_a_minute_stops_the_run() {
    let told = Step::Reply {
        status: 429,
        headers: vec![("retry-after", "61")],
        body: String::new(),
    };
    let rig = Rig::new(2, vec![told]);
    let events = rig.describe();
    assert!(rig.waits().is_empty());
    assert_eq!(rig.calls(), 1);
    let stopped = Some(StopReason::Api(ApiProblem::Busy));
    assert_eq!(end(&events), summary(0, 0, 2, 0, true, stopped));
}

#[test]
fn what_may_have_been_sent_is_never_sent_again() {
    for failure in [SendFailure::MaybeSent, SendFailure::TooLarge] {
        let rig = Rig::new(2, vec![Step::Fail(failure), described()]);
        let events = rig.describe();
        assert_eq!(outcomes(&events), [(0, Some(ItemFailure::MaybeBilled)), (1, None)]);
        let bodies = rig.transport.bodies.lock().expect("bodies").clone();
        assert_eq!(bodies.len(), 2);
        assert_ne!(bodies[0], bodies[1]);
        assert_eq!(end(&events), summary(1, 1, 0, WORST_ONE + PAID, false, None));
    }
}

#[test]
fn a_skipped_photo_is_billed_only_when_that_is_unknown() {
    for (step, failure, spent, exact) in [
        (error(413, "request_too_large"), ItemFailure::TooLarge, 0, true),
        (error(504, "timeout_error"), ItemFailure::MaybeBilled, WORST_ONE, false),
        (error(524, "api_error"), ItemFailure::MaybeBilled, WORST_ONE, false),
    ] {
        let rig = Rig::new(2, vec![step, described()]);
        let events = rig.describe();
        assert_eq!(outcomes(&events), [(0, Some(failure)), (1, None)]);
        assert_eq!(end(&events), summary(1, 1, 0, spent + PAID, exact, None));
    }
}

#[test]
fn a_stop_or_no_connection_sends_nothing_more() {
    for (step, stopped) in [
        (error(401, "authentication_error"), StopReason::Api(ApiProblem::SignIn)),
        (Step::Fail(SendFailure::NotSent), StopReason::Offline),
    ] {
        let rig = Rig::new(2, vec![step]);
        let events = rig.describe();
        assert_eq!(rig.calls(), 1);
        assert_eq!(end(&events), summary(0, 0, 2, 0, true, Some(stopped)));
    }
}

#[test]
fn a_cancelled_call_counts_as_billed_only_when_it_may_have_been_sent() {
    for (maybe_sent, first, failed, spent) in [
        (true, ItemFailure::StoppedMaybeBilled, 1, WORST_ONE),
        (false, ItemFailure::NotTried, 0, 0),
    ] {
        let rig = Rig::new(2, vec![Step::Fail(SendFailure::Canceled { maybe_sent })]);
        let events = rig.describe();
        assert_eq!(outcomes(&events), [(0, Some(first)), (1, Some(ItemFailure::NotTried))]);
        let stopped = Some(StopReason::Canceled);
        assert_eq!(
            end(&events),
            summary(0, failed, 2 - failed, spent, !maybe_sent, stopped)
        );
    }
}

#[test]
fn the_limit_reached_in_the_middle_leaves_the_rest_untried() {
    // 1000 input and 1000 output tokens are 24 million; a second worst case does not fit in 110 million then.
    let rig = Rig::new(3, vec![answer("end_turn", &description_text(), 1000)]);
    let events = rig.run_consent(rig.consent(AnalysisKind::Describe, 110_000_000));
    assert_eq!(
        outcomes(&events),
        [
            (0, None),
            (1, Some(ItemFailure::NotTried)),
            (2, Some(ItemFailure::NotTried))
        ]
    );
    assert_eq!(rig.calls(), 1);
    assert_eq!(
        end(&events),
        summary(1, 0, 2, 24_000_000, true, Some(StopReason::Limit))
    );
}

#[test]
fn cancel_while_waiting_stops_without_another_call() {
    let rig = Rig::new(2, vec![error(529, "overloaded_error")]);
    rig.wait.cancels.store(true, Ordering::Relaxed);
    let events = rig.describe();
    assert_eq!(rig.calls(), 1);
    assert_eq!(rig.waits(), [Duration::from_secs(2)]);
    let stopped = Some(StopReason::Canceled);
    assert_eq!(end(&events), summary(0, 0, 2, 0, true, stopped));
}

#[test]
fn cancel_while_rendering_sends_nothing() {
    for rendering in [Rendering::Cancel, Rendering::CancelLate] {
        let rig = Rig::new(2, Vec::new());
        rig.rule(0, rendering);
        let events = rig.describe();
        assert_eq!(rig.calls(), 0);
        let stopped = Some(StopReason::Canceled);
        assert_eq!(end(&events), summary(0, 0, 2, 0, true, stopped));
    }
}

#[test]
fn three_failures_in_a_row_stop_the_run_and_their_cost_is_counted() {
    let rig = Rig::new(4, vec![refused(), refused(), refused()]);
    let events = rig.describe();
    assert_eq!(rig.calls(), 3);
    let stopped = Some(StopReason::TooManyFailures);
    assert_eq!(end(&events), summary(0, 3, 1, 3 * PAID, true, stopped));
}

#[test]
fn a_description_between_failures_starts_the_count_again() {
    let script = vec![
        refused(),
        answer("max_tokens", "", 100),
        described(),
        answer("end_turn", "not the asked text", 100),
        error(413, "request_too_large"),
        described(),
    ];
    let rig = Rig::new(6, script);
    let events = rig.describe();
    assert_eq!(
        outcomes(&events),
        [
            (0, Some(ItemFailure::Refused)),
            (1, Some(ItemFailure::CutOff)),
            (2, None),
            (3, Some(ItemFailure::BadAnswer)),
            (4, Some(ItemFailure::TooLarge)),
            (5, None),
        ]
    );
    assert_eq!(end(&events), summary(2, 4, 0, 5 * PAID, true, None));
}

#[test]
fn an_answer_without_usage_counts_with_its_most() {
    let body = json!({"stop_reason": "end_turn", "content": [{"type": "text", "text": description_text()}]});
    let rig = Rig::new(1, vec![reply(200, body.to_string())]);
    let events = rig.describe();
    let cost = events.iter().find_map(|event| match event {
        RunEvent::Item {
            outcome: ItemOutcome::Described { cost, .. },
            ..
        } => Some(*cost),
        _ => None,
    });
    assert_eq!(cost, Some(None));
    assert_eq!(end(&events), summary(1, 0, 0, WORST_ONE, false, None));
}

#[test]
fn a_panic_still_ends_the_run() {
    let rig = Rig::new(2, vec![described()]);
    rig.rule(1, Rendering::Panic);
    let events = rig.describe();
    let stopped = Some(StopReason::Panicked);
    assert_eq!(end(&events), summary(1, 0, 1, PAID, true, stopped));

    let rig = Rig::new(2, vec![Step::Panic]);
    let events = rig.describe();
    assert_eq!(
        outcomes(&events),
        [(0, Some(ItemFailure::MaybeBilled)), (1, Some(ItemFailure::NotTried))]
    );
    assert_eq!(end(&events), summary(0, 1, 1, WORST_ONE, false, stopped));
}

#[test]
fn a_change_of_the_settings_is_saved_alone_and_a_damaged_file_is_kept() {
    let rig = Rig::new(0, Vec::new());
    let changed = rig
        .settings
        .change(&AnalysisSettingChange::RunLimitCents(150))
        .expect("saved");
    assert_eq!(changed.settings.run_limit_cents, 100);
    assert!(changed.settings.enabled);
    let changed = rig
        .settings
        .change(&AnalysisSettingChange::Model(AnalysisModel::Haiku55))
        .expect("saved");
    assert_eq!(changed.settings, rig.settings.load().settings);
    assert_eq!(changed.settings.model, AnalysisModel::Haiku55);
    assert!(changed.settings.enabled);

    let path = rig.root.join("analysis-settings.json");
    std::fs::write(&path, "[").expect("write");
    let refused = rig.settings.change(&AnalysisSettingChange::Enabled(true));
    assert_eq!(
        refused.map(|_| ()).map_err(|error| error.kind()),
        Err(io::ErrorKind::PermissionDenied)
    );
    assert_eq!(std::fs::read_to_string(&path).expect("read"), "[");
}

#[test]
fn the_log_line_holds_the_status_type_id_and_counts_only() {
    let response = |status, body: String| ApiResponse {
        status,
        headers: vec![("request-id".to_owned(), "req_1".to_owned())],
        body: body.into_bytes(),
    };
    let message = format!(r"D:\Photos\SENTINEL.jpg {KEY}");
    let body = json!({"error": {"type": "invalid_request_error", "message": message}});
    assert_eq!(
        request_log_line(&response(400, body.to_string()), None),
        "analysis request status=400 type=invalid_request_error id=req_1 in=0 out=0"
    );
    let body = json!({"error": {"type": format!("a b:1.{}", "c".repeat(60))}});
    assert_eq!(
        request_log_line(&response(500, body.to_string()), None),
        format!(
            "analysis request status=500 type=ab{} id=req_1 in=0 out=0",
            "c".repeat(38)
        )
    );
    let usage = Usage {
        input_tokens: 7,
        output_tokens: 9,
        us_inference: false,
    };
    let answered = ApiResponse {
        status: 200,
        headers: Vec::new(),
        body: message.into_bytes(),
    };
    assert_eq!(
        request_log_line(&answered, Some(usage)),
        "analysis request status=200 type=- id=- in=7 out=9"
    );
}

fn month(spent: u64, unconfirmed: u64) -> MonthSpending {
    MonthSpending { spent, unconfirmed }
}

fn over(spent: u64, unconfirmed: u64, cents: u64, sent: bool) -> Option<StopReason> {
    Some(StopReason::MonthLimit {
        month: month(spent, unconfirmed),
        limit: cents * 10_000_000,
        sent,
    })
}

#[test]
fn a_request_is_in_the_record_before_it_is_sent_and_booked_after_it() {
    let rig = Rig::new(2, vec![described(), described()]);
    let at_send = RefCell::new(Vec::new());
    rig.watch(&|event| {
        if let RunEvent::Stage {
            stage: RunStage::Sending,
            ..
        } = event
        {
            at_send.borrow_mut().push(rig.month());
        }
    });
    assert_eq!(*at_send.borrow(), [month(0, WORST_ONE), month(PAID, WORST_ONE)]);
    assert_eq!(rig.month(), month(2 * PAID, 0));
}

#[test]
fn a_request_that_does_not_fit_the_month_is_not_sent() {
    // One request at its most is a little under 10 cents.
    let rig = Rig::new(2, Vec::new());
    rig.month_limit(9);
    let events = rig.describe();
    assert_eq!(rig.calls(), 0);
    assert_eq!(end(&events), summary(0, 0, 2, 0, true, over(0, 0, 9, false)));
    assert_eq!(rig.month(), month(0, 0));

    // The second one does not fit any more.
    let rig = Rig::new(2, vec![described()]);
    rig.month_limit(10);
    let events = rig.describe();
    assert_eq!(rig.calls(), 1);
    assert_eq!(end(&events), summary(1, 0, 1, PAID, true, over(PAID, 0, 10, true)));
    assert_eq!(rig.month(), month(PAID, 0));

    // Without a limit it goes on, and is recorded all the same.
    let rig = Rig::new(2, vec![described(), described()]);
    rig.month_limit(0);
    rig.describe();
    assert_eq!(rig.month(), month(2 * PAID, 0));
}

#[test]
fn a_month_limit_lowered_during_a_run_counts() {
    let rig = Rig::new(2, vec![described()]);
    let lowered = AnalysisSettingChange::MonthLimitCents(10);
    *rig.transport.change.lock().expect("change") = Some((Arc::clone(&rig.settings), lowered));
    let events = rig.describe();
    assert_eq!(rig.calls(), 1);
    assert_eq!(end(&events), summary(1, 0, 1, PAID, true, over(PAID, 0, 10, true)));
}

#[test]
fn a_retry_that_would_pass_the_month_limit_is_not_sent() {
    let rig = Rig::new(2, vec![error(500, "api_error")]);
    rig.month_limit(15);
    let events = rig.describe();
    assert_eq!(rig.calls(), 1);
    assert!(rig.waits().is_empty());
    assert_eq!(
        outcomes(&events),
        [(0, Some(ItemFailure::MaybeBilled)), (1, Some(ItemFailure::NotTried))]
    );
    let stopped = over(0, WORST_ONE, 15, true);
    assert_eq!(end(&events), summary(0, 1, 1, WORST_ONE, false, stopped));
    assert_eq!(rig.month(), month(0, WORST_ONE));
}

#[test]
fn a_retry_that_cannot_be_recorded_is_not_sent() {
    let rig = Rig::new(2, vec![error(500, "api_error")]);
    *rig.transport.damage.lock().expect("damage") = Some(rig.record_file());
    let events = rig.describe();
    assert_eq!(rig.calls(), 1);
    assert!(rig.waits().is_empty());
    assert_eq!(
        outcomes(&events),
        [(0, Some(ItemFailure::MaybeBilled)), (1, Some(ItemFailure::NotTried))]
    );
    let problem = ResultsProblem::Damaged;
    let stopped = Some(StopReason::Spending { problem, sent: true });
    assert_eq!(end(&events), summary(0, 1, 1, WORST_ONE, false, stopped));
}

#[test]
fn a_booking_that_fails_after_the_last_request_is_told() {
    let rig = Rig::new(1, vec![described()]);
    *rig.transport.damage.lock().expect("damage") = Some(rig.record_file());
    let events = rig.describe();
    let problem = ResultsProblem::Damaged;
    let stopped = Some(StopReason::Spending { problem, sent: true });
    assert_eq!(end(&events), summary(1, 0, 0, PAID, true, stopped));
}

#[test]
fn a_request_answered_after_a_billed_attempt_books_both() {
    let rig = Rig::new(1, vec![error(502, "api_error"), described()]);
    rig.describe();
    assert_eq!(rig.month(), month(PAID, WORST_ONE));
}

#[test]
fn a_request_that_cost_nothing_leaves_nothing() {
    let rig = Rig::new(1, vec![error(413, "request_too_large")]);
    rig.describe();
    assert_eq!(rig.month(), month(0, 0));
}

#[test]
fn each_request_is_booked_in_the_month_it_was_reserved_in() {
    let rig = Rig::new(2, vec![described(), described()]);
    let january = DateTimeUtc::parse_json("2026-01-31T23:59:59Z").expect("a time").0;
    rig.clock.set(january);
    // The month ends while the first answer is on its way.
    rig.watch(&|event| {
        if let RunEvent::Stage {
            request: 0,
            stage: RunStage::Sending,
        } = event
        {
            rig.clock.advance_seconds(2);
        }
    });
    assert_eq!(rig.spending.month(january).expect("readable"), month(PAID, 0));
    assert_eq!(rig.month(), month(PAID, 0));
}

#[test]
fn a_panic_still_books_the_request() {
    let rig = Rig::new(2, vec![Step::Panic]);
    rig.describe();
    assert_eq!(rig.month(), month(0, WORST_ONE));
    let text = std::fs::read_to_string(rig.record_file()).expect("record");
    let saved: serde_json::Value = serde_json::from_str(&text).expect("JSON");
    assert_eq!(saved["pending"], json!([]));
}

#[test]
fn a_record_that_cannot_take_a_request_means_nothing_is_sent() {
    for kind in [AnalysisKind::Describe, AnalysisKind::Compare] {
        for (content, readonly, problem) in [
            ("[", false, ResultsProblem::Damaged),
            (r#"{"version":2}"#, false, ResultsProblem::Newer),
            (r#"{"version":1}"#, true, ResultsProblem::Unreadable),
        ] {
            let rig = Rig::new(2, Vec::new());
            std::fs::write(rig.record_file(), content).expect("write");
            set_readonly(&rig.record_file(), readonly);
            let events = rig.run_consent(rig.consent(kind, PLENTY));
            set_readonly(&rig.record_file(), false);
            assert_eq!(rig.calls(), 0, "{content}");
            let stopped = Some(StopReason::Spending { problem, sent: false });
            assert_eq!(end(&events), summary(0, 0, 2, 0, true, stopped), "{content}");
            assert_eq!(std::fs::read_to_string(rig.record_file()).expect("read"), content);
        }
    }
}

#[cfg(windows)]
#[test]
fn a_record_another_window_holds_means_nothing_is_sent() {
    let rig = Rig::new(2, Vec::new());
    let held = locked(&rig.root.join("analysis-spending.json.lock"));
    let events = rig.describe();
    drop(held);
    assert_eq!(rig.calls(), 0);
    let problem = ResultsProblem::Busy;
    let stopped = Some(StopReason::Spending { problem, sent: false });
    assert_eq!(end(&events), summary(0, 0, 2, 0, true, stopped));
}

#[cfg(windows)]
#[test]
fn a_booking_the_record_was_too_busy_for_is_made_later() {
    // Let go after the first photo: booked before the second request. After the second: booked at the end.
    for photos in [2, 1] {
        let rig = Rig::new(photos, (0..photos).map(|_| described()).collect());
        *rig.transport.lock.lock().expect("lock") = Some(rig.root.join("analysis-spending.json.lock"));
        let events = rig.watch(&|event| {
            if matches!(event, RunEvent::Item { index: 0, .. }) {
                rig.transport.held.lock().expect("held").take();
            }
        });
        assert_eq!(rig.calls(), photos);
        assert_eq!(end(&events).stopped, None);
        let paid = if photos == 1 { PAID } else { 2 * PAID };
        assert_eq!(rig.month(), month(paid, 0));
    }

    // Held to the end of the run: the next request cannot be recorded, and the first stays as not confirmed.
    let rig = Rig::new(2, vec![described()]);
    *rig.transport.lock.lock().expect("lock") = Some(rig.root.join("analysis-spending.json.lock"));
    let events = rig.describe();
    rig.transport.held.lock().expect("held").take();
    assert_eq!(rig.calls(), 1);
    let problem = ResultsProblem::Busy;
    let stopped = Some(StopReason::Spending { problem, sent: true });
    assert_eq!(end(&events), summary(1, 0, 1, PAID, true, stopped));
    assert_eq!(rig.month(), month(0, WORST_ONE));
}

#[test]
fn a_booking_the_record_refuses_stops_the_run_before_the_next_request() {
    let rig = Rig::new(2, vec![described()]);
    *rig.transport.damage.lock().expect("damage") = Some(rig.record_file());
    // Whole again before the next request, which the reservation alone would then let through.
    let events = rig.watch(&|event| {
        if matches!(event, RunEvent::Item { index: 0, .. }) {
            std::fs::write(rig.record_file(), r#"{"version":1}"#).expect("write");
        }
    });
    assert_eq!(rig.calls(), 1);
    let problem = ResultsProblem::Damaged;
    let stopped = Some(StopReason::Spending { problem, sent: true });
    assert_eq!(end(&events), summary(1, 0, 1, PAID, true, stopped));
}
