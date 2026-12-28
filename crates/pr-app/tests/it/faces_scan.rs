//! The face scan and the following of moved photos, with fake models and pictures. The store and the photo files are
//! under a `TempRoot`; no photo is decoded. Rust-only, no C# counterpart.

use crate::support;

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use pr_app::coordinators::ai::{
    AiAdapter, AiDevice, AiEngine, AiError, AiFeature, AiJobs, AiMemory, AiNoiseRequest, AiStage, AiStateStore,
    AiUnavailable,
};
use pr_app::coordinators::faces::{
    FACE_BATCH, Face, FaceCrop, FaceEngine, FaceFollow, FacePictureError, FacePictures, FaceProgress, FaceReport,
    FaceScanDeps, FaceScanEnd, FaceSummary, run_face_scan,
};
use pr_app::coordinators::metadata_index::PreloadGate;
use pr_core::abstractions::FileSystem;
use pr_core::edit::blob_store::BlobKey;
use pr_core::faces::EMBEDDING_LEN;
use pr_core::faces::store::FaceStore;
use pr_core::file_actions::rename::PathKeyMap;
use pr_core::io::physical::PhysicalFileSystem;
use pr_core::library::index::shard_file_name;
use pr_core::sync::CancelToken;
use pr_imaging::ai::refine::Mask;
use pr_imaging::pixels::{PixelBuffer, PixelLayout};
use pr_test_support::TempRoot;
use support::main_env::MainEnv;

fn lock<T>(value: &Mutex<T>) -> MutexGuard<'_, T> {
    value.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Only holds the place of the AI tools; no model of this trait is asked by a scan.
struct NoModels;

impl AiEngine for NoModels {
    fn availability(&self, _: AiFeature, _: &CancelToken) -> Result<(), AiUnavailable> {
        Ok(())
    }

    fn memory(&self) -> Option<AiMemory> {
        None
    }

    fn adapter(&self, _: &CancelToken) -> Option<AiAdapter> {
        None
    }

    fn subject(
        &self,
        _: &PixelBuffer,
        _: AiDevice,
        _: &CancelToken,
        _: &dyn Fn(AiStage),
    ) -> Result<Option<Mask>, AiError> {
        Err(AiError::Crashed)
    }

    fn sky(&self, _: &PixelBuffer, _: AiDevice, _: &CancelToken, _: &dyn Fn(AiStage)) -> Result<Option<Mask>, AiError> {
        Err(AiError::Crashed)
    }

    fn fill(
        &self,
        _: &PixelBuffer,
        _: &[u8],
        _: AiDevice,
        _: &CancelToken,
        _: &dyn Fn(AiStage),
    ) -> Result<PixelBuffer, AiError> {
        Err(AiError::Crashed)
    }

    fn noise(&self, _: &AiNoiseRequest, _: AiDevice, _: &CancelToken, _: &dyn Fn(AiStage)) -> Result<BlobKey, AiError> {
        Err(AiError::Crashed)
    }

    fn end_worker(&self) {}
}

type Hook = Box<dyn Fn(&str) + Send + Sync>;

/// The pictures and both models. A picture is known by the name of the last one loaded.
#[derive(Default)]
struct Models {
    /// "detect name" and "embed name", in order.
    calls: Mutex<Vec<String>>,
    current: Mutex<String>,
    /// Faces of a photo; one when not listed.
    faces: Mutex<HashMap<String, usize>>,
    unreadable: Mutex<HashSet<String>>,
    cloud: Mutex<HashSet<String>>,
    detect_fails: Mutex<HashSet<String>>,
    embed_fails: Mutex<HashSet<String>>,
    missing: Mutex<Option<AiUnavailable>>,
    /// Runs inside every detection.
    hook: Mutex<Option<Hook>>,
}

impl FacePictures for Models {
    fn load(&self, path: &str, _: &CancelToken) -> Result<Arc<PixelBuffer>, FacePictureError> {
        let name = MainEnv::leaf(path);
        if lock(&self.cloud).contains(&name) {
            return Err(FacePictureError::CloudOnly);
        }
        if lock(&self.unreadable).contains(&name) {
            return Err(FacePictureError::Unreadable);
        }
        *lock(&self.current) = name;
        PixelBuffer::allocate(1, 1, PixelLayout::Bgr32)
            .map(Arc::new)
            .map_err(|_| FacePictureError::Unreadable)
    }
}

impl FaceEngine for Models {
    fn recogniser(&self, _: &CancelToken) -> Result<String, AiUnavailable> {
        lock(&self.missing).map_or_else(|| Ok("sface".to_owned()), Err)
    }

    fn detect(&self, _: &PixelBuffer, _: &CancelToken) -> Result<Vec<Face>, AiError> {
        let name = lock(&self.current).clone();
        lock(&self.calls).push(format!("detect {name}"));
        if let Some(hook) = lock(&self.hook).as_ref() {
            hook(&name);
        }
        if lock(&self.detect_fails).contains(&name) {
            return Err(AiError::Crashed);
        }
        let count = lock(&self.faces).get(&name).copied().unwrap_or(1);
        Ok((0..count)
            .map(|at| {
                let x = i32::try_from(at).unwrap_or(0) * 300;
                Face {
                    rect: [x, 0, 200, 200],
                    points: [[x, 0]; 5],
                    crop: FaceCrop(vec![at as f32]),
                }
            })
            .collect())
    }

    fn embed(&self, crops: &[FaceCrop], _: &CancelToken) -> Result<Vec<[f32; EMBEDDING_LEN]>, AiError> {
        let name = lock(&self.current).clone();
        lock(&self.calls).push(format!("embed {}", crops.len()));
        // The pictures of a batch are all loaded before its first embedding, so a failure is chosen by call.
        if lock(&self.embed_fails).remove(&name) {
            return Err(AiError::TimedOut);
        }
        Ok(crops
            .iter()
            .map(|_| {
                let mut values = [0.0; EMBEDDING_LEN];
                values[0] = 1.0;
                values
            })
            .collect())
    }
}

#[derive(Default)]
struct Gate {
    /// Waits that still find the preload busy.
    busy: Mutex<usize>,
    asked: AtomicUsize,
}

impl PreloadGate for Gate {
    fn wait_idle(&self, _: Duration) -> bool {
        self.asked.fetch_add(1, Ordering::SeqCst);
        let mut busy = lock(&self.busy);
        let idle = *busy == 0;
        *busy = busy.saturating_sub(1);
        idle
    }
}

struct Rig {
    models: Arc<Models>,
    gate: Arc<Gate>,
    store: Arc<FaceStore>,
    jobs: AiJobs,
    deps: FaceScanDeps,
    temp: TempRoot,
}

impl Rig {
    fn off(label: &str) -> Self {
        let temp = TempRoot::new(label);
        let files: Arc<dyn FileSystem> = Arc::new(PhysicalFileSystem);
        let store =
            Arc::new(FaceStore::new(Arc::clone(&files), temp.join("faces")).with_lock_wait(Duration::from_secs(30)));
        let models = Arc::new(Models::default());
        let gate = Arc::new(Gate::default());
        let state = AiStateStore::new(Arc::clone(&files), temp.join("ai-state.json"));
        let jobs = AiJobs::new(Arc::new(NoModels), state, Duration::from_secs(3600));
        let deps = FaceScanDeps {
            engine: models.clone(),
            pictures: models.clone(),
            store: Arc::clone(&store),
            file_system: files,
            gate: gate.clone(),
        };
        Self {
            models,
            gate,
            store,
            jobs,
            deps,
            temp,
        }
    }

    fn new(label: &str) -> Self {
        let rig = Self::off(label);
        rig.store.enable(1).expect("enable");
        rig
    }

    fn folder(&self) -> String {
        self.temp.join("album").to_string_lossy().into_owned()
    }

    fn photos(&self, names: &[&str]) -> Vec<String> {
        let folder = self.temp.join("album");
        std::fs::create_dir_all(&folder).expect("folder");
        names
            .iter()
            .map(|name| {
                let path = folder.join(name);
                std::fs::write(&path, b"photo").expect("photo");
                path.to_string_lossy().into_owned()
            })
            .collect()
    }

    /// Two photos more than a batch.
    fn many(&self) -> Vec<String> {
        let names: Vec<String> = (0..FACE_BATCH + 2).map(|at| format!("p{at:02}.jpg")).collect();
        self.photos(&names.iter().map(String::as_str).collect::<Vec<_>>())
    }

    fn run_watched(&self, photos: &[String], progress: &dyn Fn(FaceProgress)) -> FaceReport {
        let reservation = self.jobs.reserve(AiFeature::FaceDetect).expect("the place is free");
        run_face_scan(&self.deps, reservation, photos, progress)
    }

    fn run(&self, photos: &[String]) -> FaceReport {
        self.run_watched(photos, &|_| {})
    }

    fn calls(&self) -> Vec<String> {
        std::mem::take(&mut *lock(&self.models.calls))
    }

    fn stored(&self) -> Vec<String> {
        let mut names: Vec<String> = self
            .store
            .folder(&self.folder())
            .expect("folder")
            .into_iter()
            .map(|photo| photo.name)
            .collect();
        names.sort();
        names
    }
}

#[test]
fn a_batch_is_detected_whole_before_it_is_recognised_and_written() {
    let rig = Rig::new("faces-batches");
    let photos = rig.many();
    lock(&rig.models.faces).insert("p01.jpg".to_owned(), 0);
    lock(&rig.models.faces).insert("p02.jpg".to_owned(), 3);
    let written_before_the_second_batch = Arc::new(AtomicUsize::new(0));
    let (seen, store, folder) = (
        written_before_the_second_batch.clone(),
        Arc::clone(&rig.store),
        rig.folder(),
    );
    *lock(&rig.models.hook) = Some(Box::new(move |name: &str| {
        if name == "p64.jpg" {
            seen.store(store.folder(&folder).expect("folder").len(), Ordering::SeqCst);
        }
    }));
    let progress = Mutex::new(Vec::new());

    let report = rig.run_watched(&photos, &|step| lock(&progress).push(step));

    assert_eq!(report.end, FaceScanEnd::Done);
    let summary = FaceSummary {
        scanned: 66,
        faces: 67,
        ..FaceSummary::default()
    };
    assert_eq!(report.summary, summary);
    let calls = rig.calls();
    let kinds: Vec<&str> = calls
        .iter()
        .map(|call| call.split(' ').next().unwrap_or_default())
        .collect();
    // The photo without faces is not given to the recogniser.
    let mut expected = vec!["detect"; 64];
    expected.extend(["embed"; 63]);
    expected.extend(["detect"; 2]);
    expected.extend(["embed"; 2]);
    assert_eq!(kinds, expected);
    assert_eq!(calls[65], "embed 3");
    assert_eq!(written_before_the_second_batch.load(Ordering::SeqCst), 64);
    assert_eq!(rig.stored().len(), 66);
    let progress = lock(&progress);
    assert_eq!(
        progress.first(),
        Some(&FaceProgress {
            done: 0,
            total: 66,
            faces: 0
        })
    );
    assert_eq!(
        progress.last(),
        Some(&FaceProgress {
            done: 66,
            total: 66,
            faces: 67
        })
    );
}

#[test]
fn a_photo_with_a_current_record_is_not_looked_at_again() {
    let rig = Rig::new("faces-current");
    let photos = rig.photos(&["a.jpg", "b.jpg"]);
    rig.run(&photos);
    rig.calls();

    let report = rig.run(&photos);
    assert_eq!(report.summary.current, 2);
    assert_eq!(report.summary.scanned, 0);
    assert!(rig.calls().is_empty());

    std::fs::write(&photos[1], b"changed photo").expect("change");
    let report = rig.run(&photos);
    assert_eq!((report.summary.current, report.summary.scanned), (1, 1));
    assert_eq!(rig.calls(), ["detect b.jpg", "embed 1"]);
}

#[test]
fn a_raw_and_jpeg_pair_is_scanned_once_and_videos_not_at_all() {
    let rig = Rig::new("faces-pairs");
    let photos = rig.photos(&["a.CR2", "a.jpg", "b.cr2", "c.mp4"]);
    let mut list = photos.clone();
    list.push(photos[1].clone());

    let report = rig.run(&list);

    assert_eq!(report.summary.scanned, 2);
    assert_eq!(rig.stored(), ["a.jpg", "b.cr2"]);
}

#[test]
fn a_cancel_keeps_the_finished_batches() {
    let rig = Rig::new("faces-cancel");
    let photos = rig.many();
    let jobs = rig.jobs.clone();
    *lock(&rig.models.hook) = Some(Box::new(move |name: &str| {
        if name == "p64.jpg" {
            jobs.cancel();
        }
    }));

    let report = rig.run(&photos);

    assert_eq!(report.end, FaceScanEnd::Canceled);
    assert_eq!(report.summary.scanned, 64);
    assert_eq!(rig.stored().len(), 64);
    assert!(!rig.calls().contains(&"detect p65.jpg".to_owned()));
}

#[test]
fn faces_deleted_during_a_scan_are_not_written_again() {
    let rig = Rig::new("faces-epoch");
    let photos = rig.photos(&["a.jpg", "b.jpg"]);
    let store = Arc::clone(&rig.store);
    *lock(&rig.models.hook) = Some(Box::new(move |name: &str| {
        if name == "b.jpg" {
            store.delete_all().expect("delete");
            // On again: only the epoch tells the scan is of the time before.
            store.enable(1).expect("enable");
        }
    }));

    let report = rig.run(&photos);

    assert_eq!(report.end, FaceScanEnd::Disabled);
    assert_eq!(report.summary.scanned, 0);
    assert!(rig.stored().is_empty());
    assert!(rig.store.people().expect("people").is_empty());
}

#[test]
fn a_bad_photo_is_counted_and_the_scan_goes_on() {
    let rig = Rig::new("faces-bad");
    let photos = rig.photos(&["a.jpg", "b.jpg", "c.jpg", "d.jpg", "e.jpg"]);
    lock(&rig.models.unreadable).insert("a.jpg".to_owned());
    lock(&rig.models.detect_fails).insert("b.jpg".to_owned());
    lock(&rig.models.detect_fails).insert("d.jpg".to_owned());
    lock(&rig.models.cloud).insert("e.jpg".to_owned());

    let report = rig.run(&photos);

    assert_eq!(report.end, FaceScanEnd::Done);
    let summary = FaceSummary {
        scanned: 1,
        faces: 1,
        failed: 3,
        cloud_only: 1,
        current: 0,
    };
    assert_eq!(report.summary, summary);
    assert_eq!(rig.stored(), ["c.jpg"]);
}

#[test]
fn two_failures_of_a_model_in_a_row_stop_the_scan() {
    let rig = Rig::new("faces-detector-down");
    let photos = rig.photos(&["a.jpg", "b.jpg", "c.jpg"]);
    lock(&rig.models.detect_fails).extend(["a.jpg".to_owned(), "b.jpg".to_owned()]);
    let report = rig.run(&photos);
    assert_eq!(report.end, FaceScanEnd::Failed(AiError::Crashed));
    assert_eq!(rig.calls(), ["detect a.jpg", "detect b.jpg"]);
    assert!(rig.stored().is_empty());
}

#[test]
fn a_photo_the_recogniser_fails_on_is_not_recorded() {
    let rig = Rig::new("faces-recogniser");
    let photos = rig.photos(&["a.jpg", "b.jpg"]);
    // The recogniser fails on its first call, which is when the last picture loaded is b.
    lock(&rig.models.embed_fails).insert("b.jpg".to_owned());

    let report = rig.run(&photos);

    assert_eq!(report.end, FaceScanEnd::Done);
    assert_eq!((report.summary.scanned, report.summary.failed), (1, 1));
    assert_eq!(rig.stored(), ["b.jpg"]);
}

#[test]
fn a_missing_model_is_said_before_any_photo() {
    let rig = Rig::new("faces-missing");
    let photos = rig.photos(&["a.jpg"]);
    *lock(&rig.models.missing) = Some(AiUnavailable::NotInstalled);

    let report = rig.run(&photos);

    assert_eq!(report.end, FaceScanEnd::Unavailable(AiUnavailable::NotInstalled));
    assert!(rig.calls().is_empty());
}

#[test]
fn a_store_that_is_off_is_left_without_files_and_no_model_runs() {
    let rig = Rig::off("faces-off");
    let photos = rig.photos(&["a.jpg"]);

    let report = rig.run(&photos);

    assert_eq!(report.end, FaceScanEnd::Disabled);
    assert!(rig.calls().is_empty());
    assert!(!rig.temp.join("faces").exists());
}

#[test]
fn the_place_of_the_ai_tools_is_held_until_the_scan_ends() {
    let rig = Rig::new("faces-place");
    let photos = rig.photos(&["a.jpg"]);
    let held = Arc::new(AtomicUsize::new(0));
    let (jobs, seen) = (rig.jobs.clone(), held.clone());
    *lock(&rig.models.hook) = Some(Box::new(move |_: &str| {
        if jobs.is_running() && jobs.reserve(AiFeature::Subject).is_none() {
            seen.fetch_add(1, Ordering::SeqCst);
        }
    }));

    rig.run(&photos);

    assert_eq!(held.load(Ordering::SeqCst), 1);
    assert!(!rig.jobs.is_running());
}

#[test]
fn every_photo_waits_for_the_preload() {
    let rig = Rig::new("faces-gate");
    let photos = rig.photos(&["a.jpg"]);
    *lock(&rig.gate.busy) = 3;

    let report = rig.run(&photos);

    assert_eq!(report.end, FaceScanEnd::Done);
    // Three busy waits, one before the detection and one before the recognition.
    assert_eq!(rig.gate.asked.load(Ordering::SeqCst), 5);
}

fn moves(pairs: &[(&Path, &Path)]) -> PathKeyMap {
    pairs
        .iter()
        .map(|(from, to)| (from.to_string_lossy().into_owned(), to.to_string_lossy().into_owned()))
        .collect()
}

#[test]
fn moves_noted_while_a_job_is_due_are_applied_by_that_job_in_order() {
    let rig = Rig::new("faces-follow-order");
    let photos = rig.photos(&["a.jpg"]);
    rig.run(&photos);
    let folder = rig.temp.join("album");
    let follow = FaceFollow::new(Arc::clone(&rig.store));

    assert!(follow.note(&moves(&[(&folder.join("a.jpg"), &folder.join("b.jpg"))])));
    assert!(!follow.note(&moves(&[(&folder.join("b.jpg"), &folder.join("c.jpg"))])));
    assert_eq!(rig.stored(), ["a.jpg"], "noting reads and writes nothing");
    follow.apply().expect("apply");

    assert_eq!(rig.stored(), ["c.jpg"]);
    assert!(follow.note(&moves(&[(&folder.join("c.jpg"), &folder.join("d.jpg"))])));
}

#[test]
fn following_with_the_store_off_makes_no_file() {
    let rig = Rig::off("faces-follow-off");
    let follow = FaceFollow::new(Arc::clone(&rig.store));
    let from: PathBuf = rig.temp.join("a.jpg");

    assert!(follow.note(&moves(&[(&from, &rig.temp.join("b.jpg"))])));
    follow.apply().expect("apply");

    assert!(!rig.temp.join("faces").exists());
}

/// Puts a folder where the lock file of the store in `dir` is, so that no write can take it.
fn block_store(dir: &Path) {
    std::fs::remove_file(dir.join("faces.lock")).expect("lock file");
    std::fs::create_dir(dir.join("faces.lock")).expect("block");
}

#[test]
fn moves_that_could_not_be_written_are_applied_first_by_the_next_job() {
    let rig = Rig::new("faces-follow-busy");
    let photos = rig.photos(&["a.jpg"]);
    rig.run(&photos);
    let folder = rig.temp.join("album");
    let follow = FaceFollow::new(Arc::clone(&rig.store));
    block_store(&rig.temp.join("faces"));

    assert!(follow.note(&moves(&[(&folder.join("a.jpg"), &folder.join("b.jpg"))])));
    follow.apply().expect_err("the store cannot be locked");
    assert!(follow.is_outstanding());
    assert_eq!(rig.stored(), ["a.jpg"]);

    std::fs::remove_dir(rig.temp.join("faces").join("faces.lock")).expect("unblock");
    assert!(
        follow.note(&moves(&[(&folder.join("b.jpg"), &folder.join("c.jpg"))])),
        "the failed job gave up its claim"
    );
    follow.apply().expect("apply");

    assert_eq!(rig.stored(), ["c.jpg"]);
    assert!(!follow.is_outstanding());
}

#[test]
fn a_move_from_a_damaged_folder_is_given_up_and_the_others_are_applied() {
    let rig = Rig::new("faces-follow-damaged");
    let photos = rig.photos(&["a.jpg"]);
    rig.run(&photos);
    let folder = rig.temp.join("album");
    let other = rig.temp.join("other");
    let shard = rig.temp.join("faces").join(shard_file_name(&other.to_string_lossy()));
    std::fs::write(&shard, b"not json").expect("damage");
    let follow = FaceFollow::new(Arc::clone(&rig.store));

    assert!(follow.note(&moves(&[(&folder.join("a.jpg"), &folder.join("b.jpg"))])));
    assert!(!follow.note(&moves(&[(&other.join("x.jpg"), &other.join("y.jpg"))])));
    assert!(!follow.note(&moves(&[(&folder.join("b.jpg"), &folder.join("c.jpg"))])));
    follow.apply().expect_err("one step is given up");

    assert_eq!(rig.stored(), ["c.jpg"]);
    assert!(!follow.is_outstanding());
}

/// The configured action of `MainEnv` that moves.
const MOVE_ACTION: i32 = 0;

/// A window on an album of two photos whose faces are stored.
struct Window {
    env: MainEnv,
    folder: PathBuf,
    store: Arc<FaceStore>,
}

impl Window {
    fn new() -> Self {
        let mut env = MainEnv::new();
        let dir = env.root.join("data").join("faces");
        let store = Arc::new(FaceStore::new(Arc::new(PhysicalFileSystem), dir));
        store.enable(1).expect("enable");
        env.vm.set_face_follow(Arc::new(FaceFollow::new(Arc::clone(&store))));
        let (folder, _) = env.images("album", &["a.jpg", "b.jpg"]);
        env.open(&folder);
        let paths = env.vm.catalog().paths().to_vec();
        let folder = Path::new(&paths[0]).parent().expect("folder").to_path_buf();

        let models = Arc::new(Models::default());
        let files: Arc<dyn FileSystem> = Arc::new(PhysicalFileSystem);
        let state = AiStateStore::new(Arc::clone(&files), env.root.join("data").join("ai-state.json"));
        let jobs = AiJobs::new(Arc::new(NoModels), state, Duration::from_secs(3600));
        let deps = FaceScanDeps {
            engine: models.clone(),
            pictures: models,
            store: Arc::clone(&store),
            file_system: files,
            gate: Arc::new(Gate::default()),
        };
        let reservation = jobs.reserve(AiFeature::FaceDetect).expect("free");
        let report = run_face_scan(&deps, reservation, &paths, &|_| {});
        assert_eq!(report.summary.scanned, 2);
        Self { env, folder, store }
    }

    /// The names with a record in the album, or in its `Sorted` folder.
    fn stored(&self, sorted: bool) -> Vec<String> {
        let folder = if sorted {
            self.folder.join("Sorted")
        } else {
            self.folder.clone()
        };
        let mut names: Vec<String> = self
            .store
            .folder(&folder.to_string_lossy())
            .expect("folder")
            .into_iter()
            .map(|photo| photo.name)
            .collect();
        names.sort();
        names
    }
}

#[test]
fn the_faces_follow_a_move_and_its_undo() {
    let mut window = Window::new();

    window.env.vm.run_action(MOVE_ACTION);
    window.env.settle();

    assert_eq!(window.stored(false), ["b.jpg"]);
    assert_eq!(window.stored(true), ["a.jpg"]);

    window.env.vm.undo();
    window.env.settle();

    assert_eq!(window.stored(false), ["a.jpg", "b.jpg"]);
    assert!(window.stored(true).is_empty());
}

#[test]
fn the_faces_follow_a_rename_and_its_undo() {
    let mut window = Window::new();

    window.env.vm.rename_current("z");
    window.env.settle();

    assert_eq!(window.stored(false), ["b.jpg", "z.jpg"]);

    window.env.vm.undo();
    window.env.settle();

    assert_eq!(window.stored(false), ["a.jpg", "b.jpg"]);
}

/// Asks for the close of the window as the host does; true once the window may go.
fn close(window: &mut Window) -> Arc<AtomicBool> {
    assert!(window.env.vm.defer_close_for_file_action());
    let closed = Arc::new(AtomicBool::new(false));
    let flag = Arc::clone(&closed);
    assert!(
        !window
            .env
            .vm
            .when_file_action_idle(Box::new(move || flag.store(true, Ordering::SeqCst)))
    );
    closed
}

#[test]
fn a_window_close_waits_until_the_faces_have_followed() {
    let mut window = Window::new();
    window.env.vm.run_action(MOVE_ACTION);
    window.env.settle_holding("the move", &["face-follow"], |_| false);
    // The job of the move never runs, as when the process ends first.
    drop(window.env.runner.take_tagged("face-follow").expect("queued"));
    assert!(window.stored(true).is_empty());

    let closed = close(&mut window);
    assert!(!closed.load(Ordering::SeqCst));
    window.env.settle();

    assert!(closed.load(Ordering::SeqCst));
    assert_eq!(window.stored(true), ["a.jpg"]);
}

#[test]
fn a_window_close_during_a_move_waits_for_the_faces() {
    let mut window = Window::new();
    window.env.vm.run_action(MOVE_ACTION);

    let closed = close(&mut window);
    window
        .env
        .settle_holding("the close to follow", &["face-follow"], |env| {
            env.runner.count_of("face-follow") == 2
        });
    assert_eq!(window.env.runner.count_of("face-follow"), 2);
    // The job of the move never runs, as when the process ends first.
    drop(window.env.runner.take_tagged("face-follow").expect("queued"));
    assert!(!closed.load(Ordering::SeqCst));
    assert!(window.stored(true).is_empty());
    window.env.settle();

    assert!(closed.load(Ordering::SeqCst));
    assert_eq!(window.stored(true), ["a.jpg"]);
}

#[test]
fn a_store_that_stays_blocked_does_not_keep_the_window_open() {
    let mut window = Window::new();
    block_store(&window.env.root.join("data").join("faces"));
    window.env.vm.run_action(MOVE_ACTION);
    window.env.settle();

    let closed = close(&mut window);
    window.env.settle();

    assert!(closed.load(Ordering::SeqCst));
    assert_eq!(window.stored(false), ["a.jpg", "b.jpg"]);
}
