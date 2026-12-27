//! The cells of the film strip and the grid show stored edits of photos that were never opened. Rust-only, no C#
//! counterpart. A real edit store over temporary files, fake thumbnails and renderer, queued runners.

use crate::support;

use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use pr_app::coordinators::develop::{EditAnswer, EditHandle, EditLook, EditSource, StoreEditSource, ToneRenderer};
use pr_app::coordinators::metadata_index::PreloadGate;
use pr_app::coordinators::thumbnail_loader::{
    Effort, Loaded, Thumb, ThumbOrigin, ThumbRequest, ThumbnailLoader, ThumbnailSource,
};
use pr_app::viewmodels::main::WorkspaceStore;
use pr_core::abstractions::FileSystem;
use pr_core::edit::recipe::EditRecipe;
use pr_core::edit::store::{EditStore, Seen, identify};
use pr_core::io::physical::PhysicalFileSystem;
use pr_core::library::json_store::StoreError;
use pr_core::session::sha256_stream::{PortableSha256Provider, Sha256Provider, Sha256Stream};
use pr_core::settings::workspace_settings::WorkspaceSettings;
use pr_core::sync::CancelToken;
use pr_imaging::decode_types::PlatformImage;
use pr_imaging::develop::RenderScale;
use pr_imaging::develop::render::LookError;
use pr_imaging::pixels::{PixelBuffer, PixelLayout};
use pr_test_support::TempRoot;
use support::main_env::MainEnv;
use support::preview_fakes::lock;

/// Sides of a thumbnail as loaded and as drawn with an edit.
const PLAIN: i32 = 4;
const DRAWN: i32 = 2;
const NAMES: [&str; 8] = [
    "p0.jpg", "p1.jpg", "p2.jpg", "p3.jpg", "p4.jpg", "p5.jpg", "p6.jpg", "p7.jpg",
];
/// Cells far from the current photo, which the preload of its neighbour does not reach.
const ON_SCREEN: [usize; 3] = [4, 5, 6];
const AHEAD: [usize; 1] = [7];
/// The thread name of the job that looks up and draws edits.
const EDIT_JOB: &str = "PhotoReview.ThumbnailEdit";

struct Idle;

impl PreloadGate for Idle {
    fn wait_idle(&self, _timeout: Duration) -> bool {
        true
    }
}

struct Pictures;

impl ThumbnailSource for Pictures {
    fn load(&self, request: &ThumbRequest, _effort: Effort, _cancel: &CancelToken) -> Loaded {
        Loaded::Thumb(Thumb {
            pixels: Arc::new(PixelBuffer::allocate(PLAIN, PLAIN, PixelLayout::Bgr32).expect("pixels")),
            stat: request.stat,
            origin: ThumbOrigin::Preview,
        })
    }
}

/// Counts the photos that are hashed.
#[derive(Default)]
struct Hashes(AtomicUsize);

impl Sha256Provider for Hashes {
    fn start(&self) -> io::Result<Box<dyn Sha256Stream>> {
        self.0.fetch_add(1, Ordering::SeqCst);
        PortableSha256Provider.start()
    }
}

/// No photo has an edit; remembers who was asked.
#[derive(Default)]
struct Empty(Mutex<Vec<String>>);

impl EditSource for Empty {
    fn lookup(&self, photo: &str) -> EditAnswer {
        lock(&self.0).push(MainEnv::leaf(photo));
        EditAnswer::NoEditsAtAll
    }

    fn reset(&self) {}

    fn open(&self, _photo: &str) -> Result<EditHandle, String> {
        Err("not edited here".to_owned())
    }

    fn save(&self, _photo: &str, _handle: &EditHandle) -> Result<(), StoreError> {
        Ok(())
    }
}

/// No photo is changed by its edit; counts the cells asked.
#[derive(Default)]
struct Unedited(AtomicUsize);

impl EditSource for Unedited {
    fn lookup(&self, _photo: &str) -> EditAnswer {
        EditAnswer::Unchanged
    }

    fn lookup_cell(&self, _photo: &str) -> EditAnswer {
        self.0.fetch_add(1, Ordering::SeqCst);
        EditAnswer::Unchanged
    }

    fn reset(&self) {}

    fn open(&self, _photo: &str) -> Result<EditHandle, String> {
        Err("not edited here".to_owned())
    }

    fn save(&self, _photo: &str, _handle: &EditHandle) -> Result<(), StoreError> {
        Ok(())
    }
}

/// A real store; counts the cells asked and the writes of their copies.
struct Watched {
    store: StoreEditSource,
    file: PathBuf,
    cells: AtomicUsize,
    /// Cell lookups that changed `edits.json`.
    lookup_writes: AtomicUsize,
    stores: AtomicUsize,
    /// When set, the next cell lookup says that it ran and waits to be let go.
    hold: Mutex<Option<(Sender<()>, Receiver<()>)>>,
}

impl Watched {
    fn new(root: &TempRoot) -> Self {
        let file = root.join("edits.json");
        Self {
            store: StoreEditSource::new(Arc::new(PhysicalFileSystem), file.clone(), Box::new(|_| None)),
            file,
            cells: AtomicUsize::new(0),
            lookup_writes: AtomicUsize::new(0),
            stores: AtomicUsize::new(0),
            hold: Mutex::default(),
        }
    }
}

impl EditSource for Watched {
    fn lookup(&self, photo: &str) -> EditAnswer {
        self.store.lookup(photo)
    }

    fn lookup_cell(&self, photo: &str) -> EditAnswer {
        self.cells.fetch_add(1, Ordering::SeqCst);
        let before = std::fs::read(&self.file).ok();
        let answer = self.store.lookup_cell(photo);
        if std::fs::read(&self.file).ok() != before {
            self.lookup_writes.fetch_add(1, Ordering::SeqCst);
        }
        let hold = lock(&self.hold).take();
        if let Some((ran, go)) = hold {
            ran.send(()).expect("the test waits");
            go.recv().expect("the test lets go");
        }
        answer
    }

    fn store_copies(&self) {
        self.stores.fetch_add(1, Ordering::SeqCst);
        self.store.store_copies();
    }

    fn reset(&self) {
        self.store.reset();
    }

    fn open(&self, photo: &str) -> Result<EditHandle, String> {
        self.store.open(photo)
    }

    fn save(&self, photo: &str, handle: &EditHandle) -> Result<(), StoreError> {
        self.store.save(photo, handle)
    }
}

/// The same answer for every photo.
struct Answers(EditAnswer);

impl EditSource for Answers {
    fn lookup(&self, _photo: &str) -> EditAnswer {
        self.0.clone()
    }

    fn reset(&self) {}

    fn open(&self, _photo: &str) -> Result<EditHandle, String> {
        Err("not edited here".to_owned())
    }

    fn save(&self, _photo: &str, _handle: &EditHandle) -> Result<(), StoreError> {
        Ok(())
    }
}

struct Unsaved;

impl WorkspaceStore for Unsaved {
    fn save(&self, _value: &WorkspaceSettings) -> io::Result<()> {
        Ok(())
    }
}

fn renderer() -> ToneRenderer {
    Arc::new(|_: &PlatformImage, _: &EditLook, _: RenderScale, _: &CancelToken| {
        Ok::<_, LookError>(
            PixelBuffer::allocate(DRAWN, DRAWN, PixelLayout::Bgr32)
                .ok()
                .map(|pixels| PlatformImage::Pixels(Arc::new(pixels))),
        )
    })
}

/// Photos of different lengths in an open folder, on the first one.
fn open_album(env: &mut MainEnv, names: &[&str], source: Arc<dyn EditSource>, prepare: impl FnOnce(&[String])) {
    env.vm.set_develop(source, renderer());
    env.vm
        .set_edit_delay(Arc::new(|_: Duration, cancel: &CancelToken| !cancel.is_canceled()));
    let (folder, paths) = env.images("album", names);
    for (path, length) in paths.iter().zip(20_u8..) {
        std::fs::write(path, vec![length; usize::from(length)]).expect("a photo");
    }
    prepare(&paths);
    env.open(&folder);
    let runner = env.runner.clone();
    env.vm.set_thumbnails(Box::new(move |report| {
        ThumbnailLoader::new(Arc::new(Pictures), Arc::new(Idle), runner, 1 << 20, report).ok()
    }));
    env.vm.set_thumbnail_delay(Arc::new(|_: Duration| {}));
}

/// Tells the view model that the photos `visible` and `ahead` have cells.
fn want(env: &mut MainEnv, visible: &[usize], ahead: &[usize]) {
    let cells = |indexes: &[usize]| -> Vec<ThumbRequest> {
        indexes
            .iter()
            .map(|&index| {
                let path = env.vm.catalog().path_at(index).to_owned();
                // As from the catalog, so that a rewritten file gets another thumbnail.
                let stat = PhysicalFileSystem.get_file_stat(Path::new(&path));
                ThumbRequest { path, stat }
            })
            .collect()
    };
    let (visible, ahead) = (cells(visible), cells(ahead));
    env.vm.want_thumbnails(visible, ahead);
}

/// What the window does after a change, until nothing is left to do.
fn refresh_cells(env: &mut MainEnv, visible: &[usize], ahead: &[usize]) {
    for _ in 0..6 {
        want(env, visible, ahead);
        env.runner.run_all();
        env.pump();
    }
}

fn refresh(env: &mut MainEnv) {
    refresh_cells(env, &ON_SCREEN, &AHEAD);
}

/// Has the pictures of `visible` loaded, then leaves the job that looks up their edits queued.
fn queue_lookups(env: &mut MainEnv, visible: &[usize]) {
    want(env, visible, &[]);
    while let Some(job) = env.runner.position_not_in(&[EDIT_JOB]) {
        env.runner.run_at(job);
        env.pump();
    }
    assert_eq!(env.runner.count_of(EDIT_JOB), 0, "no picture was there to ask about");
    want(env, visible, &[]);
    assert_eq!(env.runner.count_of(EDIT_JOB), 1);
}

/// The mark and the side of the picture of the cell of photo `index`.
fn cell(env: &MainEnv, index: usize) -> (bool, i32) {
    let path = env.vm.catalog().path_at(index);
    let side = env.vm.thumbnail_of(path).expect("a thumbnail").width();
    (env.vm.photo_badge(path).edited, side)
}

fn toned(exposure: i32) -> EditRecipe {
    EditRecipe {
        exposure,
        ..EditRecipe::default()
    }
}

/// Stores `recipe` for the picture at `path`, as another window would.
fn store(root: &TempRoot, path: &str, recipe: &EditRecipe) {
    let identity = identify(&mut std::fs::File::open(path).expect("a photo")).expect("an identity");
    EditStore::new(Arc::new(PhysicalFileSystem), root.join("edits.json"))
        .save(path, identity.fingerprint, recipe)
        .expect("saved");
}

/// An env whose edits are in `root`, with those of `edited` stored before the folder opens.
fn with_book(root: &TempRoot, hashes: &Arc<Hashes>, edited: &[usize]) -> MainEnv {
    let mut env = MainEnv::new();
    let source = StoreEditSource::new(
        Arc::new(PhysicalFileSystem),
        root.join("edits.json"),
        Box::new(|_| None),
    )
    .with_sha256(Arc::clone(hashes) as Arc<dyn Sha256Provider>);
    open_album(&mut env, &NAMES, Arc::new(source), |paths| {
        for &index in edited {
            store(root, &paths[index], &toned(40));
        }
    });
    env
}

#[test]
fn the_cells_show_stored_edits_of_photos_that_were_never_opened() {
    let root = TempRoot::new("thumb-edits");
    let hashes = Arc::new(Hashes::default());
    let mut env = with_book(&root, &hashes, &[5, 7]);

    refresh(&mut env);

    assert_eq!(cell(&env, 4), (false, PLAIN));
    assert_eq!(cell(&env, 5), (true, DRAWN));
    assert_eq!(cell(&env, 6), (false, PLAIN));
    assert_eq!(cell(&env, 7), (true, DRAWN), "the next screen");
    assert_eq!(
        hashes.0.load(Ordering::SeqCst),
        2,
        "only the photos in the book are read by content"
    );
}

#[test]
fn an_edit_removed_meanwhile_leaves_its_cell_after_the_next_save() {
    let root = TempRoot::new("thumb-edits");
    let hashes = Arc::new(Hashes::default());
    let mut env = with_book(&root, &hashes, &[5]);
    refresh(&mut env);
    assert_eq!(cell(&env, 5), (true, DRAWN));
    let path = env.vm.catalog().path_at(5).to_owned();

    store(&root, &path, &EditRecipe::default());
    env.vm.toggle_edit_mode();
    env.settle();
    env.vm.edit_adjust(1, false);
    env.settle();
    env.settle_until("the edit is saved and drawn", |env| {
        !env.vm.presenter().is_developing() && env.vm.is_idle()
    });
    refresh(&mut env);

    assert_eq!(cell(&env, 5), (false, PLAIN));
}

#[test]
fn a_cell_whose_file_was_replaced_is_asked_again() {
    let root = TempRoot::new("thumb-edits");
    let hashes = Arc::new(Hashes::default());
    let mut env = with_book(&root, &hashes, &[5]);
    refresh(&mut env);
    assert_eq!(cell(&env, 4), (false, PLAIN));
    let [replaced, edited] = [4, 5].map(|index| env.vm.catalog().path_at(index).to_owned());

    std::fs::copy(&edited, &replaced).expect("another picture at the path");
    refresh(&mut env);

    assert_eq!(cell(&env, 4), (true, DRAWN));
}

#[test]
fn a_photo_asked_about_again_is_not_read_again() {
    let root = TempRoot::new("thumb-edits");
    let [edited, other] = [("edited.jpg", 20_u8), ("other.jpg", 30)].map(|(name, length)| {
        let path = root.join(name);
        std::fs::write(&path, vec![length; usize::from(length)]).expect("a photo");
        path.to_string_lossy().into_owned()
    });
    store(&root, &edited, &toned(40));
    let book = EditStore::new(Arc::new(PhysicalFileSystem), root.join("edits.json"))
        .load()
        .expect("a book");
    for path in [edited, other] {
        let opened = AtomicUsize::new(0);
        let open = || {
            opened.fetch_add(1, Ordering::SeqCst);
            PhysicalFileSystem.open_read_shared(Path::new(&path), 1024)
        };
        let mut seen = Seen::default();
        let mut ask = || {
            book.match_seen(&path, &mut seen, &open, &|_| true, &PortableSha256Provider)
                .expect("looked")
                .found
        };
        let first = ask();
        assert_eq!(ask(), first);
        assert_eq!(opened.load(Ordering::SeqCst), 1, "{path}");
    }
}

#[test]
fn a_save_asks_the_cells_again_without_hashing_them_again() {
    let root = TempRoot::new("thumb-edits");
    let hashes = Arc::new(Hashes::default());
    let mut env = with_book(&root, &hashes, &[5]);
    refresh(&mut env);
    let before = hashes.0.load(Ordering::SeqCst);

    env.vm.toggle_edit_mode();
    env.settle();
    env.vm.edit_adjust(1, false);
    env.settle();
    env.settle_until("the edit is saved and drawn", |env| {
        !env.vm.presenter().is_developing() && env.vm.is_idle()
    });
    let saved = hashes.0.load(Ordering::SeqCst);
    refresh(&mut env);

    assert_eq!(cell(&env, 5), (true, DRAWN));
    assert!(saved > before, "the edited photo is read for the save");
    assert_eq!(hashes.0.load(Ordering::SeqCst), saved);
}

#[test]
fn a_store_without_edits_is_asked_about_one_cell_only() {
    let mut env = MainEnv::new();
    let source = Arc::new(Empty::default());
    open_album(&mut env, &NAMES, Arc::clone(&source) as Arc<dyn EditSource>, |_| {});

    refresh(&mut env);

    let cells = lock(&source.0)
        .iter()
        .filter(|name| {
            ON_SCREEN
                .iter()
                .chain(&AHEAD)
                .any(|&index| NAMES[index] == name.as_str())
        })
        .count();
    assert_eq!(cells, 1);
}

#[test]
fn a_known_edit_is_drawn_before_any_cell_is_looked_up() {
    let root = TempRoot::new("thumb-edits");
    let source = Arc::new(Watched::new(&root));
    let mut env = MainEnv::new();
    open_album(&mut env, &NAMES, Arc::clone(&source) as Arc<dyn EditSource>, |paths| {
        store(&root, &paths[5], &toned(40));
    });
    let on_screen = [0, 4, 5, 6];
    refresh_cells(&mut env, &on_screen, &[]);

    env.vm.toggle_edit_mode();
    env.settle();
    env.vm.edit_adjust(1, false);
    env.settle();
    env.settle_until("the edit is saved and drawn", |env| {
        !env.vm.presenter().is_developing() && env.vm.is_idle()
    });
    assert_eq!(cell(&env, 0), (true, PLAIN));
    let asked = source.cells.load(Ordering::SeqCst);
    want(&mut env, &on_screen, &[]);
    assert!(env.runner.run_tagged(EDIT_JOB));
    env.pump();

    assert_eq!(cell(&env, 0), (true, DRAWN));
    assert_eq!(source.cells.load(Ordering::SeqCst), asked);
}

/// The cells one job asks about, of twenty unedited ones.
fn asked_by_one_job(save_cpu_and_ram: bool) -> usize {
    let names: Vec<String> = (0..21).map(|index| format!("q{index:02}.jpg")).collect();
    let names: Vec<&str> = names.iter().map(String::as_str).collect();
    let cells: Vec<usize> = (1..21).collect();
    let source = Arc::new(Unedited::default());
    let mut env = MainEnv::new();
    if save_cpu_and_ram {
        env.vm.set_workspace_store(
            Arc::new(Unsaved),
            WorkspaceSettings {
                save_cpu_and_ram,
                ..WorkspaceSettings::default()
            },
        );
    }
    open_album(&mut env, &names, Arc::clone(&source) as Arc<dyn EditSource>, |_| {});
    queue_lookups(&mut env, &cells);
    assert!(
        cells
            .iter()
            .all(|&index| env.vm.thumbnail_of(env.vm.catalog().path_at(index)).is_some())
    );
    assert_eq!(source.0.load(Ordering::SeqCst), 0);

    assert!(env.runner.run_tagged(EDIT_JOB));

    source.0.load(Ordering::SeqCst)
}

#[test]
fn one_job_looks_up_a_few_cells_only() {
    assert_eq!(asked_by_one_job(false), 16);
    assert_eq!(asked_by_one_job(true), 4);
}

#[test]
fn a_queued_job_looks_nothing_up_after_another_folder_opens() {
    let source = Arc::new(Unedited::default());
    let mut env = MainEnv::new();
    open_album(&mut env, &NAMES, Arc::clone(&source) as Arc<dyn EditSource>, |_| {});
    queue_lookups(&mut env, &ON_SCREEN);
    let (other, _) = env.images("other", &["a.jpg"]);

    env.vm.open_folder(&other, None).expect("opened");
    env.settle_holding("the other folder", &[EDIT_JOB], |_| false);
    env.vm.want_thumbnails(Vec::new(), Vec::new());
    assert!(env.runner.run_tagged(EDIT_JOB));

    assert_eq!(source.0.load(Ordering::SeqCst), 0);
}

#[test]
fn a_queued_job_looks_nothing_up_after_the_window_closes() {
    let source = Arc::new(Unedited::default());
    let mut env = MainEnv::new();
    open_album(&mut env, &NAMES, Arc::clone(&source) as Arc<dyn EditSource>, |_| {});
    queue_lookups(&mut env, &ON_SCREEN);

    env.vm.close_session();
    assert!(env.runner.run_tagged(EDIT_JOB));

    assert_eq!(source.0.load(Ordering::SeqCst), 0);
}

#[test]
fn a_cell_passes_for_edited_only_when_an_edit_is_known_to_be_there() {
    for (answer, edited) in [(EditAnswer::Unloadable, true), (EditAnswer::Unreadable, false)] {
        let mut env = MainEnv::new();
        open_album(&mut env, &NAMES, Arc::new(Answers(answer)), |_| {});

        refresh(&mut env);

        assert_eq!(cell(&env, 4), (edited, PLAIN));
    }
}

/// The cells whose photos are copies of one that is gone.
const COPIES: [usize; 4] = [4, 5, 6, 7];

/// An env on photos of which [`COPIES`] are one edited picture whose file is not there any more, as after its folder was
/// renamed outside the app; their lookup job is queued.
fn with_copies(root: &TempRoot, source: &Arc<Watched>) -> MainEnv {
    let mut env = MainEnv::new();
    open_album(&mut env, &NAMES, Arc::clone(source) as Arc<dyn EditSource>, |paths| {
        let original = root.join("original.jpg").to_string_lossy().into_owned();
        for path in COPIES.iter().map(|&index| &paths[index]).chain([&original]) {
            std::fs::write(path, [7_u8; 40]).expect("a photo");
        }
        store(root, &original, &toned(40));
        std::fs::remove_file(&original).expect("moved away");
    });
    queue_lookups(&mut env, &COPIES);
    env
}

/// Which of [`COPIES`] have an entry of their own.
fn entered(root: &TempRoot, env: &MainEnv) -> Vec<usize> {
    let book = EditStore::new(Arc::new(PhysicalFileSystem), root.join("edits.json"))
        .load()
        .expect("a book");
    COPIES
        .into_iter()
        .filter(|&index| {
            book.entry(env.vm.catalog().path_at(index))
                .is_some_and(|entry| entry.recipe == toned(40))
        })
        .collect()
}

#[test]
fn the_copies_of_one_job_are_written_once_after_its_lookups() {
    let root = TempRoot::new("thumb-edits");
    let source = Arc::new(Watched::new(&root));
    let mut env = with_copies(&root, &source);
    assert_eq!(entered(&root, &env), Vec::<usize>::new());

    assert!(env.runner.run_tagged(EDIT_JOB));
    env.pump();

    assert_eq!(source.cells.load(Ordering::SeqCst), COPIES.len());
    assert_eq!(source.lookup_writes.load(Ordering::SeqCst), 0);
    assert_eq!(source.stores.load(Ordering::SeqCst), 1);
    assert_eq!(entered(&root, &env), COPIES);
    for index in COPIES {
        assert_eq!(cell(&env, index), (true, DRAWN));
    }
}

#[test]
fn a_job_stopped_in_the_middle_still_writes_what_it_found() {
    let root = TempRoot::new("thumb-edits");
    let source = Arc::new(Watched::new(&root));
    let mut env = with_copies(&root, &source);
    let (ran, has_run) = channel();
    let (let_go, go) = channel();
    *lock(&source.hold) = Some((ran, go));
    let runner = env.runner.clone();
    let held = Arc::clone(&source);
    let job = std::thread::spawn(move || {
        let ran = runner.run_tagged(EDIT_JOB);
        // A job without a lookup lets the wait below fail instead of hang.
        lock(&held.hold).take();
        ran
    });
    has_run.recv().expect("the first lookup");

    env.vm.close_session();
    let_go.send(()).expect("the job waits");

    assert!(job.join().expect("the job"));
    assert_eq!(source.cells.load(Ordering::SeqCst), 1);
    assert_eq!(source.stores.load(Ordering::SeqCst), 1);
    assert_eq!(entered(&root, &env), [COPIES[0]]);
}
