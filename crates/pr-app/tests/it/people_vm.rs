//! The People panel: consent, the scan, the names, the list of a person and the wipes. View model with fake models and
//! pictures; the photos, the face store and the collections are under a `TempRoot`. Rust-only, no C# counterpart.

use crate::support;

use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use pr_app::coordinators::ai::{
    AiAdapter, AiDevice, AiEngine, AiError, AiFeature, AiMemory, AiNoiseRequest, AiStage, AiStateStore, AiUnavailable,
};
use pr_app::coordinators::faces::{Face, FaceCrop, FaceEngine, FaceFollow, FacePictureError, FacePictures};
use pr_app::input::primitives::{PointD, RectD};
use pr_app::localization::face_texts;
use pr_app::viewmodels::main::{AiDeps, PeopleContent, PeopleDeps, PeopleView, WorkspaceStore};
use pr_app::workspace::builder::PanelBuilder;
use pr_app::workspace::interact::Outcome;
use pr_app::workspace::panels::{self, PanelAction, PanelKind, PanelSnapshot, ShellSnapshot, people};
use pr_app::workspace::scene::{ItemKind, WidgetId};
use pr_core::abstractions::FileSystem;
use pr_core::ai::models::{DiskSpace, DownloadRequest, ModelStore, ModelTransport};
use pr_core::edit::blob_store::{BlobKey, BlobStore};
use pr_core::faces::EMBEDDING_LEN;
use pr_core::faces::store::FaceStore;
use pr_core::instance::ownership::FolderOpenDecision;
use pr_core::io::physical::PhysicalFileSystem;
use pr_core::library::collections::CollectionStore;
use pr_core::settings::workspace_settings::{LayoutChoice, WorkspaceSettings};
use pr_core::sync::CancelToken;
use pr_core::updates::checker::{HttpError, HttpResponse};
use pr_imaging::ai::refine::Mask;
use pr_imaging::pixels::{PixelBuffer, PixelLayout};
use support::main_env::{MainEnv, RecordingOwnership};
use support::preview_fakes::lock;

const WRITE: &str = "people-write";

struct NoStore;

impl WorkspaceStore for NoStore {
    fn save(&self, _value: &WorkspaceSettings) -> io::Result<()> {
        Ok(())
    }
}

/// Only holds the place of the AI tools and says which models are there.
#[derive(Default)]
struct Tools {
    no_recogniser: AtomicBool,
}

impl AiEngine for Tools {
    fn availability(&self, feature: AiFeature, _: &CancelToken) -> Result<(), AiUnavailable> {
        if feature == AiFeature::FaceEmbed && self.no_recogniser.load(Ordering::SeqCst) {
            Err(AiUnavailable::NotInstalled)
        } else {
            Ok(())
        }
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

struct NoServer;

impl ModelTransport for NoServer {
    fn get(&self, _: &DownloadRequest, _: Duration, _: &CancelToken) -> Result<HttpResponse, HttpError> {
        Err(HttpError::Timeout)
    }
}

struct Roomy;

impl DiskSpace for Roomy {
    fn available_bytes(&self, _folder: &Path) -> io::Result<u64> {
        Ok(u64::MAX)
    }
}

/// Who is in each photo: `a.jpg` the first person, `b.jpg` both, `c.jpg` the second.
fn in_photo(name: &str) -> &'static [usize] {
    match name {
        "a.jpg" => &[0],
        "b.jpg" => &[0, 1],
        "c.jpg" => &[1],
        _ => &[],
    }
}

/// The pictures and both face models. A picture is known by the name of the last one loaded.
#[derive(Default)]
struct Models {
    current: Mutex<String>,
}

impl FacePictures for Models {
    fn load(&self, path: &str, _: &CancelToken) -> Result<Arc<PixelBuffer>, FacePictureError> {
        *lock(&self.current) = MainEnv::leaf(path);
        let mut picture = PixelBuffer::allocate(8, 8, PixelLayout::Bgr32).map_err(|_| FacePictureError::Unreadable)?;
        picture.bytes_mut().map_err(|_| FacePictureError::Unreadable)?.fill(128);
        Ok(Arc::new(picture))
    }
}

impl FaceEngine for Models {
    fn recogniser(&self, _: &CancelToken) -> Result<String, AiUnavailable> {
        Ok("sface".to_owned())
    }

    fn detect(&self, _: &PixelBuffer, _: &CancelToken) -> Result<Vec<Face>, AiError> {
        let name = lock(&self.current).clone();
        Ok(in_photo(&name)
            .iter()
            .enumerate()
            .map(|(at, &who)| {
                let x = i32::try_from(at).unwrap_or(0) * 4;
                Face {
                    rect: [x, 0, 4, 4],
                    points: [[x, 0]; 5],
                    crop: FaceCrop(vec![who as f32]),
                }
            })
            .collect())
    }

    fn embed(&self, crops: &[FaceCrop], _: &CancelToken) -> Result<Vec<[f32; EMBEDDING_LEN]>, AiError> {
        Ok(crops
            .iter()
            .map(|crop| {
                // One axis for each person: nobody is like anybody else.
                let mut values = [0.0; EMBEDDING_LEN];
                values[if crop.0.first() == Some(&0.0) { 0 } else { 1 }] = 1.0;
                values
            })
            .collect())
    }
}

struct Rig {
    env: MainEnv,
    store: Arc<FaceStore>,
    tools: Arc<Tools>,
    faces: PathBuf,
    album: String,
    photos: Vec<String>,
}

impl Rig {
    /// `album` with three photos, open in the workspace layout with the panel on screen. People is off.
    fn new() -> Self {
        let mut env = MainEnv::new();
        env.vm.set_workspace_store(
            Arc::new(NoStore),
            WorkspaceSettings {
                layout: LayoutChoice::Workspace,
                ..WorkspaceSettings::default()
            },
        );
        let files: Arc<dyn FileSystem> = Arc::new(PhysicalFileSystem);
        let faces = env.root.join("faces");
        let store = Arc::new(FaceStore::new(Arc::clone(&files), faces.clone()).with_lock_wait(Duration::from_secs(30)));
        let models = Arc::new(Models::default());
        let tools = Arc::new(Tools::default());
        let data = env.root.join("ai");
        env.vm.set_ai(AiDeps {
            engine: Arc::clone(&tools) as Arc<dyn AiEngine>,
            state: AiStateStore::new(Arc::clone(&files), data.join("ai-state.json")),
            store: Arc::new(ModelStore::new(&data, Vec::new()).expect("list")),
            blobs: Arc::new(BlobStore::new(Arc::clone(&files), data.join("edit-blobs"))),
            transport: Arc::new(NoServer),
            space: Arc::new(Roomy),
        });
        env.vm.set_face_follow(Arc::new(FaceFollow::new(Arc::clone(&store))));
        env.vm.set_face_engine(models.clone());
        env.vm.set_people(PeopleDeps {
            store: Arc::clone(&store),
            pictures: models,
            file_system: files,
        });
        let (album, photos) = env.images("album", &["a.jpg", "b.jpg", "c.jpg"]);
        env.open(&album);
        env.vm.want_panels(&[PanelKind::People]);
        env.settle();
        Self {
            env,
            store,
            tools,
            faces,
            album,
            photos,
        }
    }

    /// On, scanned: two persons with two photos each.
    fn scanned() -> Self {
        let mut rig = Self::new();
        rig.env.vm.turn_people_on();
        rig.env.settle();
        rig.env.vm.find_faces();
        rig.env.settle();
        rig
    }

    fn view(&self) -> PeopleView {
        self.env.vm.people_view().expect("people")
    }

    /// The person who is in `a.jpg`.
    fn first(&self) -> u32 {
        let in_a = |id: u32| {
            self.store
                .photos_of(id)
                .expect("photos")
                .iter()
                .any(|(_, name)| name == "a.jpg")
        };
        self.view()
            .tiles
            .iter()
            .map(|tile| tile.id)
            .find(|&id| in_a(id))
            .expect("person")
    }

    fn name(&mut self, id: u32, name: &str) {
        *lock(&self.env.dialog.text_answer) = Some(name.to_owned());
        self.env.vm.rename_person(id);
        self.env.settle();
    }

    fn show(&mut self, id: u32) {
        self.env.vm.show_person(id);
        self.env.settle();
        assert!(self.env.vm.is_list_view());
    }

    fn confirmations(&self) -> usize {
        lock(&self.env.dialog.confirmations).len()
    }

    fn back_in_the_folder(&self) -> bool {
        !self.env.vm.is_list_view()
            && self
                .env
                .vm
                .shown_folder()
                .is_some_and(|folder| folder.ends_with("album"))
    }

    fn snapshot(&self) -> PanelSnapshot {
        panels::read(PanelKind::People, &self.env.vm, &ShellSnapshot::default())
    }
}

#[test]
fn no_in_the_question_writes_nothing() {
    let mut rig = Rig::new();
    assert_eq!(rig.view().content, PeopleContent::Off);
    rig.env.dialog.confirm_answer.store(false, Ordering::SeqCst);

    rig.env.vm.turn_people_on();
    rig.env.settle();

    assert_eq!(rig.confirmations(), 1);
    assert_eq!(
        lock(&rig.env.dialog.confirmations)[0].1,
        face_texts::consent_question("en")
    );
    assert_eq!(rig.view().content, PeopleContent::Off);
    assert!(!rig.faces.exists());
}

#[test]
fn consent_scan_name_and_show_the_photos_of_a_person() {
    let mut rig = Rig::scanned();
    assert_eq!(rig.store.state().expect("state").consent_version, 1);
    let view = rig.view();
    assert_eq!(view.content, PeopleContent::On);
    assert_eq!(view.note, Some(face_texts::scanned("en", 3, 4)));
    let counts: Vec<usize> = view.tiles.iter().map(|tile| tile.photos).collect();
    assert_eq!(counts, [2, 2]);
    let anna = rig.first();

    rig.name(anna, "  Anna  ");
    // The named one comes first.
    assert_eq!(rig.view().tiles[0].id, anna);
    assert_eq!(rig.view().tiles[0].name, "Anna");

    rig.show(anna);
    assert_eq!(rig.env.vm.list_title().as_deref(), Some("Anna"));
    assert_eq!(rig.env.names(), ["a.jpg", "b.jpg"]);
    assert_eq!(rig.view().listed, Some(anna));

    rig.name(anna, "Bea");
    assert_eq!(rig.env.vm.list_title().as_deref(), Some("Bea"));

    rig.env.vm.leave_list_view();
    rig.env.settle();
    assert!(rig.back_in_the_folder());
}

#[test]
fn a_person_named_like_a_collection_is_another_list() {
    let mut rig = Rig::scanned();
    let file = rig.env.root.join("data").join("collections.json");
    let collections = Arc::new(CollectionStore::new(Arc::new(PhysicalFileSystem), file));
    collections.add("Anna", &rig.photos[2..]).expect("collection");
    rig.env.vm.set_collection_store(collections);
    let anna = rig.first();
    rig.name(anna, "Anna");

    rig.show(anna);
    rig.env.vm.run_list_again();
    rig.env.settle();
    assert_eq!(rig.env.names(), ["a.jpg", "b.jpg"]);

    rig.env.vm.open_collection_everywhere("Anna");
    rig.env.settle();
    assert_eq!(rig.env.names(), ["c.jpg"]);
    assert_eq!(rig.view().listed, None);
    rig.name(anna, "Bea");
    assert_eq!(rig.env.vm.list_title().as_deref(), Some("Anna"));
}

#[test]
fn a_moved_photo_stays_in_the_list_of_its_person() {
    let mut rig = Rig::scanned();
    let anna = rig.first();
    rig.show(anna);

    // The configured Move to `Sorted`, on `a.jpg`.
    rig.env.vm.run_action(0);
    rig.env.settle();
    rig.env.vm.run_list_again();
    rig.env.settle();

    let paths = rig.env.vm.catalog().paths();
    assert_eq!(paths.len(), 2);
    assert!(
        paths
            .iter()
            .any(|path| path.contains("Sorted") && path.ends_with("a.jpg"))
    );
}

#[test]
fn not_this_person_takes_the_photo_out_of_the_list() {
    let mut rig = Rig::scanned();
    let anna = rig.first();
    rig.show(anna);

    rig.env.vm.reject_current_face(anna);
    rig.env.settle();

    assert_eq!(rig.env.names(), ["b.jpg"]);
    let photos = rig
        .view()
        .tiles
        .iter()
        .find(|tile| tile.id == anna)
        .map(|tile| tile.photos);
    assert_eq!(photos, Some(1));
}

#[test]
fn merging_keeps_the_open_list_and_deleting_the_person_leaves_it() {
    let mut rig = Rig::scanned();
    let anna = rig.first();
    let other = rig
        .view()
        .tiles
        .iter()
        .map(|tile| tile.id)
        .find(|&id| id != anna)
        .expect("two");
    rig.name(other, "Cid");
    rig.show(anna);

    rig.env.vm.merge_people(other, anna);
    rig.env.settle();
    assert_eq!(rig.view().tiles.len(), 1);
    // b.jpg is of both and counts once.
    assert_eq!(rig.view().tiles[0].photos, 3);
    assert_eq!(rig.env.names(), ["a.jpg", "b.jpg", "c.jpg"]);
    assert_eq!(rig.view().listed, Some(other));
    assert_eq!(rig.env.vm.list_title().as_deref(), Some("Cid"));

    rig.env.vm.delete_person(other);
    rig.env.settle();
    assert!(rig.back_in_the_folder());
    assert!(rig.view().tiles.is_empty());
}

#[test]
fn merging_a_named_person_into_an_unnamed_one_keeps_the_name_on_the_list() {
    let mut rig = Rig::scanned();
    let anna = rig.first();
    let other = rig
        .view()
        .tiles
        .iter()
        .map(|tile| tile.id)
        .find(|&id| id != anna)
        .expect("two");
    rig.name(anna, "Anna");
    rig.show(anna);

    rig.env.vm.merge_people(other, anna);
    rig.env.settle();

    assert_eq!(rig.view().listed, Some(other));
    assert_eq!(rig.env.vm.list_title().as_deref(), Some("Anna"));
}

#[test]
fn a_list_asked_for_during_a_rename_has_the_new_name() {
    let mut rig = Rig::scanned();
    let anna = rig.first();
    *lock(&rig.env.dialog.text_answer) = Some("Anna".to_owned());

    rig.env.vm.rename_person(anna);
    rig.env.vm.show_person(anna);
    rig.env.settle();

    assert_eq!(rig.env.vm.list_title().as_deref(), Some("Anna"));
}

#[test]
fn turning_off_keeps_the_data_unless_asked_and_a_wipe_leaves_the_list() {
    let mut rig = Rig::scanned();
    let anna = rig.first();
    rig.env.dialog.confirm_answer.store(false, Ordering::SeqCst);
    rig.env.vm.turn_people_off();
    rig.env.settle();
    assert_eq!(rig.view().content, PeopleContent::Off);
    assert!(rig.view().tiles.is_empty());
    assert!(!rig.store.folder(&rig.album).expect("folder").is_empty());

    rig.env.dialog.confirm_answer.store(true, Ordering::SeqCst);
    rig.env.vm.turn_people_on();
    rig.env.settle();
    rig.show(anna);

    rig.env.vm.delete_all_faces();
    rig.env.settle();

    assert!(rig.back_in_the_folder());
    assert_eq!(rig.view().content, PeopleContent::Off);
    assert!(rig.store.people().expect("people").is_empty());
    assert!(rig.store.folder(&rig.album).expect("folder").is_empty());
}

#[test]
fn faces_left_on_disk_without_a_person_can_still_be_deleted() {
    let mut rig = Rig::scanned();
    let ids: Vec<u32> = rig.view().tiles.iter().map(|tile| tile.id).collect();
    for id in ids {
        rig.env.vm.delete_person(id);
        rig.env.settle();
    }
    rig.env.dialog.confirm_answer.store(false, Ordering::SeqCst);
    rig.env.vm.turn_people_off();
    rig.env.settle();
    assert_eq!(rig.view().content, PeopleContent::Off);
    assert!(!rig.store.folder(&rig.album).expect("folder").is_empty());

    let area = RectD {
        x: 0.0,
        y: 0.0,
        width: 200.0,
        height: 600.0,
    };
    for language in ["en", "vi"] {
        let mut out = PanelBuilder::new(PanelKind::People.owner(), area, language);
        panels::build(&rig.snapshot(), &mut out);
        let built = out.finish(false);
        assert!(
            built.items.iter().any(|item| item.id.index == people::DELETE_ALL),
            "{language}"
        );
    }
}

#[test]
fn of_two_persons_asked_for_the_later_one_is_shown() {
    let mut rig = Rig::scanned();
    let anna = rig.first();
    let other = rig
        .view()
        .tiles
        .iter()
        .map(|tile| tile.id)
        .find(|&id| id != anna)
        .expect("two");

    rig.env.vm.show_person(anna);
    rig.env.vm.show_person(other);
    rig.env.settle();

    assert_eq!(rig.view().listed, Some(other));
    assert_eq!(rig.env.names(), ["b.jpg", "c.jpg"]);
}

#[test]
fn a_person_deleted_while_their_photos_are_looked_up_does_not_open() {
    let mut rig = Rig::scanned();
    let anna = rig.first();

    rig.env.vm.show_person(anna);
    rig.env.vm.delete_person(anna);
    rig.env.settle();

    assert!(rig.back_in_the_folder());
    assert_eq!(rig.view().tiles.len(), 1);
}

#[test]
fn deleted_names_leave_the_title_of_a_list_that_cannot_be_left() {
    let mut rig = Rig::scanned();
    let anna = rig.first();
    let other = rig
        .view()
        .tiles
        .iter()
        .map(|tile| tile.id)
        .find(|&id| id != anna)
        .expect("two");
    rig.name(anna, "Anna");
    rig.name(other, "Cid");
    let (elsewhere, _) = rig.env.images("elsewhere", &["d.jpg"]);
    rig.env.open(&elsewhere);
    rig.env.settle();
    rig.show(anna);
    let ownership = RecordingOwnership::new();
    ownership.decide(&elsewhere, FolderOpenDecision::OwnedByOtherInstance);
    rig.env.vm.set_folder_ownership(Some(ownership));
    let unnamed = face_texts::unnamed("en");

    rig.env.vm.delete_person(anna);
    rig.env.settle();
    assert!(rig.env.vm.is_list_view());
    assert_eq!(rig.env.vm.list_title(), Some(unnamed.clone()));

    rig.show(other);
    rig.env.vm.delete_all_faces();
    rig.env.settle();
    assert!(rig.env.vm.is_list_view());
    assert_eq!(rig.env.vm.list_title(), Some(unnamed));
}

#[test]
fn a_wipe_while_the_scan_runs_leaves_nothing() {
    let mut rig = Rig::new();
    rig.env.vm.turn_people_on();
    rig.env.settle();
    rig.env.vm.find_faces();
    assert!(rig.env.vm.other_heavy_job());

    rig.env.vm.delete_all_faces();
    assert!(rig.env.runner.run_tagged(WRITE), "the wipe is a job of its own");
    rig.env.settle();

    assert!(!rig.env.vm.other_heavy_job());
    assert_eq!(rig.view().scan, None);
    assert!(rig.store.people().expect("people").is_empty());
    assert!(rig.store.folder(&rig.album).expect("folder").is_empty());
}

#[test]
fn stop_ends_the_scan_and_a_missing_model_is_named() {
    let mut rig = Rig::new();
    rig.env.vm.turn_people_on();
    rig.env.settle();
    rig.env.vm.find_faces();
    rig.env.vm.stop_face_scan();
    assert!(rig.view().scan.is_some_and(|scan| scan.stopping));
    rig.env.settle();
    assert!(rig.view().tiles.is_empty());

    rig.tools.no_recogniser.store(true, Ordering::SeqCst);
    rig.env.vm.find_faces();
    rig.env.settle();
    let missing = face_texts::missing_models("en", &[face_texts::recogniser("en")]);
    assert_eq!(rig.view().note, Some(missing));
}

#[test]
fn the_tiles_get_their_faces_when_asked_and_a_click_shows_the_photos() {
    let mut rig = Rig::scanned();
    let anna = rig.first();
    let PanelSnapshot::People(before) = rig.snapshot() else {
        panic!("the People panel");
    };
    assert_eq!(
        before.without_picture(0),
        Some(before.view.as_ref().expect("view").tiles[0].id)
    );
    let ids: Vec<u32> = rig.view().tiles.iter().map(|tile| tile.id).collect();

    rig.env.vm.want_face_crops(&ids);
    rig.env.settle();

    let PanelSnapshot::People(after) = rig.snapshot() else {
        panic!("the People panel");
    };
    assert!(after.cells.iter().all(|cell| cell.pixels.is_some()));
    assert_eq!(after.without_picture(0), None);
    assert!(rig.env.vm.face_picture(anna).is_some());
    let at = ids.iter().position(|&id| id == anna).expect("tile");
    let id = WidgetId {
        owner: PanelKind::People.owner(),
        index: u32::try_from(at).expect("few"),
    };
    let at = PointD { x: 0.0, y: 0.0 };
    let click = Outcome::Click {
        id,
        at,
        ctrl: false,
        shift: false,
    };
    let snapshot = PanelSnapshot::People(after);
    assert_eq!(
        panels::action(&click, None, &snapshot),
        Some(PanelAction::People(people::Action::Show(anna)))
    );
    assert_eq!(
        panels::action(&Outcome::Context { id, at }, None, &snapshot),
        Some(PanelAction::People(people::Action::Menu(Some((anna, false)))))
    );
}

#[test]
fn the_tiles_stay_inside_the_panel_with_long_names_in_both_languages() {
    let mut rig = Rig::scanned();
    let anna = rig.first();
    rig.name(anna, &"Nguyễn Thị Phương Thảo ".repeat(10));
    rig.env.vm.open_person_menu(Some((anna, false)));
    let area = RectD {
        x: 0.0,
        y: 0.0,
        width: 200.0,
        height: 600.0,
    };
    for language in ["en", "vi"] {
        let mut out = PanelBuilder::new(PanelKind::People.owner(), area, language);
        panels::build(&rig.snapshot(), &mut out);
        let built = out.finish(false);
        let faces = built
            .items
            .iter()
            .filter(|item| matches!(item.kind, ItemKind::Thumbnail { .. }))
            .count();
        assert_eq!(faces, 2, "{language}");
        for item in &built.items {
            assert!(
                item.rect.x >= 0.0 && item.rect.right() <= area.width,
                "{language} {item:?}"
            );
            assert!(item.rect.width > 0.0, "{language} {item:?}");
        }
        // No two items of one row of a tile cover each other.
        for (at, first) in built.items.iter().enumerate() {
            for second in &built.items[at + 1..] {
                let (a, b) = (first.rect, second.rect);
                let apart = a.right() <= b.x || b.right() <= a.x || a.bottom() <= b.y || b.bottom() <= a.y;
                assert!(apart, "{language} {first:?} {second:?}");
            }
        }
    }
}

/// The names of persons must not reach the assistant server or the photo analysis: their code does not know the faces.
#[test]
fn the_assistant_server_and_the_analysis_do_not_use_the_faces() {
    fn rust_files(folder: &Path, found: &mut Vec<PathBuf>) {
        for entry in std::fs::read_dir(folder).expect("folder").flatten() {
            let path = entry.path();
            if path.is_dir() {
                rust_files(&path, found);
            } else if path.extension().is_some_and(|extension| extension == "rs") {
                found.push(path);
            }
        }
    }
    let crates = Path::new(env!("CARGO_MANIFEST_DIR")).parent().expect("crates");
    let mut files = Vec::new();
    rust_files(&crates.join("pr-mcp").join("src"), &mut files);
    rust_files(&crates.join("pr-core").join("src").join("analysis"), &mut files);
    for folder in [
        "pr-app/src/coordinators",
        "pr-app/src/viewmodels/main",
        "pr-shell/src/composition",
    ] {
        let mut all = Vec::new();
        rust_files(&crates.join(folder), &mut all);
        files.extend(all.into_iter().filter(|path| {
            path.file_name()
                .is_some_and(|name| name.to_string_lossy().contains("analysis"))
        }));
    }
    assert!(files.len() > 5, "{files:?}");
    for file in files {
        let text = std::fs::read_to_string(&file).expect("source");
        for name in ["faces::", "FaceStore", "faces_dir"] {
            assert!(!text.contains(name), "{}: {name}", file.display());
        }
    }
}

#[test]
fn a_window_close_waits_for_a_name_to_be_written() {
    let mut rig = Rig::scanned();
    let id = rig.first();
    *lock(&rig.env.dialog.text_answer) = Some("Anna".to_owned());
    rig.env.vm.rename_person(id);

    assert!(rig.env.vm.defer_close_for_file_action());
    let closed = Arc::new(AtomicBool::new(false));
    let flag = Arc::clone(&closed);
    assert!(
        !rig.env
            .vm
            .when_file_action_idle(Box::new(move || flag.store(true, Ordering::SeqCst)))
    );
    assert!(!closed.load(Ordering::SeqCst));
    rig.env.settle();

    assert!(closed.load(Ordering::SeqCst));
}
