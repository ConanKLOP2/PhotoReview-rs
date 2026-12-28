//! Model files: download on request, install from a file, check and removal, with a fake server and disk.

use std::collections::VecDeque;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::Duration;

use pr_core::ai::models::{
    self, DiskSpace, DownloadConsent, DownloadRequest, ListError, ModelError, ModelFile, ModelState, ModelStore,
    ModelTransport, Resume,
};
use pr_core::session::store::Sha256;
use pr_core::sync::CancelToken;
use pr_core::updates::checker::{HttpBody, HttpError, HttpResponse};
use pr_test_support::TempRoot;

const DATA: &[u8] = b"0123456789";
const URL: &str = "https://github.com/owner/repo/releases/download/v1/m.onnx";

fn model() -> ModelFile {
    let mut hasher = Sha256::new();
    hasher.update(DATA);
    ModelFile {
        id: "m".into(),
        feature: "subject".into(),
        version: "1".into(),
        file: "m.onnx".into(),
        bytes: 10,
        sha256: hasher.finalize().iter().map(|b| format!("{b:02x}")).collect(),
        url: Some(URL.into()),
        licence: "MIT".into(),
        attribution: "authors".into(),
    }
}

fn store(root: &TempRoot) -> ModelStore {
    ModelStore::new(root.path(), vec![model()]).expect("list")
}

struct Reply {
    status: u16,
    headers: Vec<(&'static str, &'static str)>,
    chunks: Vec<&'static [u8]>,
    /// Canceled when the first chunk is handed out.
    cancel: Option<CancelToken>,
}

fn reply(status: u16, headers: &[(&'static str, &'static str)], chunks: &[&'static [u8]]) -> Reply {
    Reply {
        status,
        headers: headers.to_vec(),
        chunks: chunks.to_vec(),
        cancel: None,
    }
}

fn whole() -> Reply {
    reply(200, &[("ETag", "\"v1\"")], &[b"01234", b"56789"])
}

struct Chunks {
    chunks: VecDeque<&'static [u8]>,
    cancel: Option<CancelToken>,
}

impl HttpBody for Chunks {
    fn read(&mut self, buf: &mut [u8]) -> Result<usize, HttpError> {
        if let Some(cancel) = self.cancel.take() {
            cancel.cancel();
        }
        let Some(chunk) = self.chunks.pop_front() else {
            return Ok(0);
        };
        buf[..chunk.len()].copy_from_slice(chunk);
        Ok(chunk.len())
    }
}

#[derive(Default)]
struct Server {
    replies: Mutex<VecDeque<Reply>>,
    requests: Mutex<Vec<DownloadRequest>>,
}

impl Server {
    fn new(replies: Vec<Reply>) -> Self {
        Self {
            replies: Mutex::new(replies.into()),
            requests: Mutex::default(),
        }
    }

    fn requests(&self) -> Vec<DownloadRequest> {
        self.requests.lock().expect("requests").clone()
    }
}

impl ModelTransport for Server {
    fn get(
        &self,
        request: &DownloadRequest,
        _stall: Duration,
        cancel: &CancelToken,
    ) -> Result<HttpResponse, HttpError> {
        self.requests.lock().expect("requests").push(request.clone());
        let next = self.replies.lock().expect("replies").pop_front();
        let Some(next) = next else {
            // No reply left: the user cancels while the server is silent.
            cancel.cancel();
            return Err(HttpError::Canceled);
        };
        Ok(HttpResponse {
            status: next.status,
            headers: next
                .headers
                .iter()
                .map(|(n, v)| ((*n).to_owned(), (*v).to_owned()))
                .collect(),
            content_length: None,
            body: Box::new(Chunks {
                chunks: next.chunks.into(),
                cancel: next.cancel,
            }),
        })
    }
}

struct Disk(u64);

impl DiskSpace for Disk {
    fn available_bytes(&self, _folder: &Path) -> io::Result<u64> {
        Ok(self.0)
    }
}

const ROOMY: Disk = Disk(u64::MAX);

fn download(store: &ModelStore, server: &Server, cancel: &CancelToken) -> Result<PathBuf, ModelError> {
    let consent = DownloadConsent::given(&model());
    store.download("m", &consent, server, &ROOMY, cancel, &mut |_, _| {})
}

fn names(store: &ModelStore) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(store.folder())
        .expect("folder")
        .map(|e| e.expect("entry").file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

#[test]
fn a_download_puts_the_checked_file_in_place() {
    let root = TempRoot::new("ai-ok");
    let store = store(&root);
    let server = Server::new(vec![whole()]);
    let mut seen = Vec::new();
    let consent = DownloadConsent::given(&model());

    let path = store
        .download(
            "m",
            &consent,
            &server,
            &ROOMY,
            &CancelToken::new(),
            &mut |got, total| {
                seen.push((got, total));
            },
        )
        .expect("download");

    assert_eq!(std::fs::read(&path).expect("file"), DATA);
    assert_eq!(names(&store), ["m.onnx"]);
    assert_eq!(seen, [(5, 10), (10, 10)]);
    assert_eq!(
        server.requests(),
        [DownloadRequest {
            url: URL.into(),
            user_agent: models::USER_AGENT.into(),
            resume: None,
        }]
    );
    assert_eq!(store.verified_path("m", &CancelToken::new()).expect("verified"), path);
    // Installed already: nothing is asked again.
    assert_eq!(download(&store, &server, &CancelToken::new()).expect("again"), path);
    assert_eq!(server.requests().len(), 1);
}

#[test]
fn nothing_is_asked_without_consent_for_that_model() {
    let root = TempRoot::new("ai-consent");
    let store = store(&root);
    let server = Server::new(vec![whole()]);
    let mut other = model();
    other.id = "n".into();
    let consent = DownloadConsent::given(&other);

    let refused = store.download("m", &consent, &server, &ROOMY, &CancelToken::new(), &mut |_, _| {});
    assert!(matches!(refused, Err(ModelError::NoConsent)), "{refused:?}");
    let unknown = store.download("n", &consent, &server, &ROOMY, &CancelToken::new(), &mut |_, _| {});
    assert!(matches!(unknown, Err(ModelError::UnknownModel)), "{unknown:?}");
    assert!(server.requests().is_empty());
}

#[test]
fn a_wrong_hash_or_too_many_bytes_leave_nothing() {
    let root = TempRoot::new("ai-wrong");
    let store = store(&root);

    let server = Server::new(vec![reply(200, &[("ETag", "\"v1\"")], &[b"0123456780"])]);
    let result = download(&store, &server, &CancelToken::new());
    assert!(matches!(result, Err(ModelError::Damaged)), "{result:?}");
    assert!(names(&store).is_empty());

    let server = Server::new(vec![reply(200, &[("ETag", "\"v1\"")], &[b"0123456789", b"x"])]);
    let result = download(&store, &server, &CancelToken::new());
    assert!(matches!(result, Err(ModelError::TooLarge)), "{result:?}");
    assert!(names(&store).is_empty());
}

fn cut_short(store: &ModelStore) {
    let server = Server::new(vec![reply(200, &[("ETag", "\"v1\"")], &[b"0123"])]);
    let result = download(store, &server, &CancelToken::new());
    assert!(
        matches!(result, Err(ModelError::Incomplete { got: 4, expected: 10 })),
        "{result:?}"
    );
    assert_eq!(names(store), ["m.onnx.part", "m.onnx.part.etag"]);
}

#[test]
fn a_short_body_is_resumed_when_the_server_confirms_the_file() {
    let root = TempRoot::new("ai-resume");
    let store = store(&root);
    cut_short(&store);
    let server = Server::new(vec![reply(
        206,
        &[("ETag", "\"v1\""), ("Content-Range", "bytes 4-9/10")],
        &[b"456789"],
    )]);

    let path = download(&store, &server, &CancelToken::new()).expect("resumed");

    assert_eq!(std::fs::read(path).expect("file"), DATA);
    assert_eq!(names(&store), ["m.onnx"]);
    let asked = Resume {
        offset: 4,
        etag: "\"v1\"".into(),
    };
    assert_eq!(server.requests()[0].resume, Some(asked));
}

#[test]
fn an_unconfirmed_resume_starts_from_the_first_byte() {
    for (label, answer) in [
        (
            "ai-other-tag",
            reply(
                206,
                &[("ETag", "\"v2\""), ("Content-Range", "bytes 4-9/10")],
                &[b"xxxxxx"],
            ),
        ),
        (
            "ai-other-range",
            reply(
                206,
                &[("ETag", "\"v1\""), ("Content-Range", "bytes 4-9/11")],
                &[b"xxxxxx"],
            ),
        ),
        ("ai-unsatisfiable", reply(416, &[], &[])),
    ] {
        let root = TempRoot::new(label);
        let store = store(&root);
        cut_short(&store);
        let server = Server::new(vec![answer, whole()]);

        let path = download(&store, &server, &CancelToken::new()).expect(label);

        assert_eq!(std::fs::read(path).expect("file"), DATA, "{label}");
        assert_eq!(server.requests()[1].resume, None, "{label}");
    }
    // The server ignores the range and sends everything.
    let root = TempRoot::new("ai-ignored-range");
    let store = store(&root);
    cut_short(&store);
    let server = Server::new(vec![whole()]);
    let path = download(&store, &server, &CancelToken::new()).expect("whole");
    assert_eq!(std::fs::read(path).expect("file"), DATA);
    assert_eq!(server.requests().len(), 1);
}

#[test]
fn a_redirect_is_followed_only_to_a_listed_https_host() {
    let root = TempRoot::new("ai-redirect");
    let store = store(&root);
    let signed = "https://objects.githubusercontent.com/file?sig=1";
    let server = Server::new(vec![reply(302, &[("Location", signed)], &[]), whole()]);
    download(&store, &server, &CancelToken::new()).expect("followed");
    assert_eq!(server.requests()[1].url, signed);

    for location in [
        "https://example.com/file",
        "http://github.com/file",
        "https://github.com.example.com/file",
        "https://user@github.com/file",
        "https://github.com:444/file",
        "/file",
    ] {
        store.remove("m").expect("remove");
        let server = Server::new(vec![reply(302, &[("Location", location)], &[]), whole()]);
        let result = download(&store, &server, &CancelToken::new());
        assert!(
            matches!(result, Err(ModelError::RefusedAddress)),
            "{location}: {result:?}"
        );
        assert_eq!(server.requests().len(), 1, "{location}");
    }

    let loops = (0..6).map(|_| reply(302, &[("Location", URL)], &[])).collect();
    let server = Server::new(loops);
    let result = download(&store, &server, &CancelToken::new());
    assert!(matches!(result, Err(ModelError::TooManyRedirects)), "{result:?}");
}

#[test]
fn cancel_stops_at_each_point() {
    let root = TempRoot::new("ai-cancel");
    let store = store(&root);
    let canceled = CancelToken::new();
    canceled.cancel();

    let server = Server::new(vec![whole()]);
    let before = download(&store, &server, &canceled);
    assert!(matches!(before, Err(ModelError::Canceled)), "{before:?}");
    assert!(server.requests().is_empty());

    let server = Server::new(Vec::new());
    let waiting = download(&store, &server, &CancelToken::new());
    assert!(matches!(waiting, Err(ModelError::Canceled)), "{waiting:?}");

    let token = CancelToken::new();
    let mut slow = whole();
    slow.cancel = Some(token.clone());
    let during = download(&store, &Server::new(vec![slow]), &token);
    assert!(matches!(during, Err(ModelError::Canceled)), "{during:?}");
    assert_eq!(names(&store), ["m.onnx.part", "m.onnx.part.etag"]);

    // Canceled after the last byte: the next download only checks and renames what is there.
    store.remove("m").expect("remove");
    let token = CancelToken::new();
    let consent = DownloadConsent::given(&model());
    let after = store.download(
        "m",
        &consent,
        &Server::new(vec![whole()]),
        &ROOMY,
        &token,
        &mut |got, total| {
            if got == total {
                token.cancel();
            }
        },
    );
    assert!(matches!(after, Err(ModelError::Canceled)), "{after:?}");
    let server = Server::new(Vec::new());
    download(&store, &server, &CancelToken::new()).expect("finished");
    assert!(server.requests().is_empty());

    let state = store.state("m", &canceled);
    assert!(matches!(state, Err(ModelError::Canceled)), "{state:?}");
}

#[test]
fn a_full_disk_is_found_before_anything_is_asked() {
    let root = TempRoot::new("ai-full");
    let store = store(&root);
    let server = Server::new(vec![whole()]);
    let consent = DownloadConsent::given(&model());
    let disk = Disk(models::DISK_MARGIN + 9);

    let result = store.download("m", &consent, &server, &disk, &CancelToken::new(), &mut |_, _| {});

    assert!(matches!(result, Err(ModelError::DiskFull { .. })), "{result:?}");
    assert!(server.requests().is_empty());
    let source = root.join("brought.onnx");
    std::fs::write(&source, DATA).expect("source");
    let copied = store.install_from_file("m", &source, &disk, &CancelToken::new(), &mut |_, _| {});
    assert!(matches!(copied, Err(ModelError::DiskFull { .. })), "{copied:?}");
}

#[test]
fn a_brought_file_is_copied_and_checked() {
    let root = TempRoot::new("ai-install");
    let store = store(&root);
    let source = root.join("brought.onnx");
    let install = |cancel: &CancelToken| store.install_from_file("m", &source, &ROOMY, cancel, &mut |_, _| {});

    for wrong in [&b"0123456780"[..], b"012345678", b"0123456789x"] {
        std::fs::write(&source, wrong).expect("source");
        let result = install(&CancelToken::new());
        assert!(matches!(result, Err(ModelError::Damaged)), "{result:?}");
        assert!(names(&store).is_empty());
    }

    std::fs::write(&source, DATA).expect("source");
    let canceled = CancelToken::new();
    canceled.cancel();
    let result = install(&canceled);
    assert!(matches!(result, Err(ModelError::Canceled)), "{result:?}");

    let path = install(&CancelToken::new()).expect("installed");
    assert_eq!(std::fs::read(path).expect("file"), DATA);
    assert_eq!(std::fs::read(&source).expect("source stays"), DATA);
}

#[test]
fn a_changed_file_is_damaged_and_not_used() {
    let root = TempRoot::new("ai-damaged");
    let store = store(&root);
    let cancel = CancelToken::new();
    assert_eq!(store.state("m", &cancel).expect("state"), ModelState::Missing);

    std::fs::create_dir_all(store.folder()).expect("folder");
    std::fs::write(store.folder().join("m.onnx"), b"0123456780").expect("file");

    assert_eq!(store.state("m", &cancel).expect("state"), ModelState::Damaged);
    let used = store.verified_path("m", &cancel);
    assert!(matches!(used, Err(ModelError::Damaged)), "{used:?}");
    // A new download replaces it.
    download(&store, &Server::new(vec![whole()]), &cancel).expect("replaced");
    assert_eq!(store.state("m", &cancel).expect("state"), ModelState::Installed);
}

#[test]
fn remove_deletes_only_the_files_of_the_list() {
    let root = TempRoot::new("ai-remove");
    let store = store(&root);
    std::fs::create_dir_all(store.folder()).expect("folder");
    for name in ["m.onnx", "m.onnx.part", "m.onnx.part.etag", "m.onnx.copy", "other.onnx"] {
        std::fs::write(store.folder().join(name), b"x").expect("file");
    }

    store.remove("m").expect("remove");

    assert_eq!(names(&store), ["other.onnx"]);
    std::fs::create_dir(store.folder().join("m.onnx")).expect("folder in the way");
    let refused = store.remove("m");
    assert!(matches!(refused, Err(ModelError::NotPlain(_))), "{refused:?}");
    assert_eq!(names(&store), ["m.onnx", "other.onnx"]);
}

#[test]
fn remove_deletes_the_optimized_copies_of_the_model() {
    let root = TempRoot::new("ai-remove-copies");
    let store = store(&root);
    std::fs::create_dir_all(store.folder()).expect("folder");
    let digest = model().sha256.to_ascii_lowercase();
    let other = "0".repeat(64);
    let kept = [
        format!("{other}.ort-0a1b2c3d.cpu.opt.onnx"),
        format!("{digest}.ort-0a1b2c3d.cpu.txt"),
        format!("{digest}.opt.onnx"),
    ];
    let copies = [
        format!("{digest}.ort-0a1b2c3d.cpu.opt.onnx"),
        format!("{digest}.ort-0a1b2c3d.cpu.opt.sha256"),
        format!("{digest}.ort-99999999.dml1.opt.partial"),
    ];
    for name in kept.iter().chain(&copies) {
        std::fs::write(store.folder().join(name), b"x").expect("file");
    }

    store.remove("m").expect("remove");

    let mut left = kept.to_vec();
    left.sort();
    assert_eq!(names(&store), left);
}

#[test]
fn the_list_refuses_what_a_download_must_not_do() {
    models::builtin().expect("the shipped list is valid");
    type Change = fn(&mut ModelFile);
    let cases: [(Change, &str); 7] = [
        (|m| m.url = Some("http://github.com/a".into()), "url"),
        (|m| m.url = Some("https://example.com/a".into()), "url"),
        (|m| m.url = Some("https://github.com/a?b=1".into()), "url"),
        (|m| m.file = "..\\m.onnx".into(), "file"),
        (|m| m.file = "..".into(), "file"),
        (|m| m.file = "m.part".into(), "file"),
        (|m| m.sha256 = "ab".into(), "sha256"),
    ];
    for (change, field) in cases {
        let mut bad = model();
        change(&mut bad);
        let error = ModelStore::new(Path::new("unused"), vec![bad]).expect_err(field);
        assert_eq!(error, ListError::Field("m".into(), field));
    }
    let mut twin = model();
    twin.id = "n".into();
    twin.file = "M.ONNX".into();
    let error = ModelStore::new(Path::new("unused"), vec![model(), twin]).expect_err("same file");
    assert_eq!(error, ListError::Field("n".into(), "file"));
}

#[test]
fn a_model_without_an_address_is_never_asked_for() {
    let root = TempRoot::new("ai-no-address");
    let mut unpublished = model();
    unpublished.url = None;
    let store = ModelStore::new(root.path(), vec![unpublished]).expect("an address may be absent");
    let server = Server::new(vec![whole()]);

    let result = download(&store, &server, &CancelToken::new());

    assert!(matches!(result, Err(ModelError::NoAddress)), "{result:?}");
    assert!(server.requests().is_empty());
}

#[test]
fn the_shipped_list_has_every_model_and_where_it_is_published() {
    let shipped = models::builtin().expect("the shipped list is valid");
    let features: Vec<&str> = shipped.iter().map(|model| model.feature.as_str()).collect();
    assert_eq!(
        features,
        [
            "subject-mask",
            "segmentation",
            "erase",
            "raw-denoise",
            "face-detect",
            "face-embed",
            "upscale"
        ]
    );
    let zoo =
        "https://media.githubusercontent.com/media/opencv/opencv_zoo/f12e12798e8314f7c074a6656816c048dcc95b7a/models";
    for model in &shipped {
        let address = match model.feature.as_str() {
            "face-detect" => Some(format!("{zoo}/face_detection_yunet/{}", model.file)),
            "face-embed" => Some(format!("{zoo}/face_recognition_sface/{}", model.file)),
            // Not published: installed from a file the user makes (tools/models/README.md).
            "upscale" => None,
            _ => Some(format!(
                "https://github.com/ConanKLOP2/PhotoReview-rs/releases/download/ai-models-v1/{}",
                model.file
            )),
        };
        assert_eq!(model.url, address);
    }
}
