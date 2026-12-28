//! Web galleries in the real view model, over files under a `TempRoot` with fake pictures and a fake writer.
//! Rust-only, no C# counterpart.

use crate::support;
use crate::video_refusals::show_videos;

use std::io::{self, Write as _};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use pr_app::input::feature_keys::FeatureKey;
use pr_app::viewmodels::main::{SlideTimer, SlideshowSettings, SlideshowStore};

use pr_app::coordinators::develop::{EditAnswer, EditHandle, EditLook, EditSource, render_platform_image};
use pr_app::coordinators::reduced_picture::{PagePhotoSource, PagePicture, PhotoToPrint, ReducedPictureError};
use pr_app::localization::gallery_texts as texts;
use pr_app::localization::video_texts;
use pr_app::menus::model::MenuItemModel;
use pr_app::viewmodels::main::{GalleryHost, SelectKind, WebGalleryDeps, WorkspaceStore};
use pr_core::abstractions::{FormValue, FormValues};
use pr_core::edit::recipe::EditRecipe;
use pr_core::edit::store::Fingerprint;
use pr_core::io::physical::PhysicalFileSystem;
use pr_core::library::json_store::{JsonStore, StoreError};
use pr_core::settings::workspace_settings::{LayoutChoice, WorkspaceSettings};
use pr_core::sync::CancelToken;
use pr_imaging::pixels::{PixelBuffer, PixelLayout};
use serde_json::{Value, json};
use support::main_env::{EnvOptions, MainEnv};
use support::preview_fakes::lock;

const WORKER: &str = "web-gallery";
const CREATE: &str = "Feature.WebGallery.Create";
const OPEN: &str = "Feature.WebGallery.Open";

type PictureHook = Box<dyn FnMut(&str, &CancelToken) -> Option<ReducedPictureError> + Send>;

/// Pictures whose side is a hundredth of the size asked for.
#[derive(Default)]
struct Pages {
    asked: Mutex<Vec<(PhotoToPrint, Vec<i32>)>>,
    /// By file name: what happens instead of the pictures.
    hook: Mutex<Option<PictureHook>>,
    /// File names answered from a RAW's preview.
    previews: Mutex<Vec<&'static str>>,
}

impl PagePhotoSource for Pages {
    fn picture_sizes(
        &self,
        photo: &PhotoToPrint,
        sizes: &[i32],
        cancel: &CancelToken,
    ) -> Result<Vec<PagePicture>, ReducedPictureError> {
        lock(&self.asked).push((photo.clone(), sizes.to_vec()));
        let name = MainEnv::leaf(&photo.path);
        if let Some(error) = lock(&self.hook).as_mut().and_then(|hook| hook(&name, cancel)) {
            return Err(error);
        }
        let preview_only = lock(&self.previews).contains(&name.as_str());
        sizes
            .iter()
            .map(|&side| {
                let pixels = PixelBuffer::allocate(side / 100, 3, PixelLayout::Bgr32)
                    .map_err(|error| ReducedPictureError::Unreadable(error.to_string()))?;
                Ok(PagePicture {
                    pixels: Arc::new(pixels),
                    preview_only,
                    original_width: 6000,
                    original_height: 4000,
                })
            })
            .collect()
    }
}

#[derive(Default)]
struct Host {
    /// The file name whose write fails.
    full_at: Mutex<Option<&'static str>>,
    /// The JPEGs carry an EXIF segment.
    with_metadata: AtomicBool,
    opened: Mutex<Vec<PathBuf>>,
}

impl GalleryHost for Host {
    fn encode_jpeg(&self, pixels: &PixelBuffer) -> Result<Vec<u8>, String> {
        let marker = if self.with_metadata.load(Ordering::SeqCst) {
            0xE1
        } else {
            0xE0
        };
        let width = u8::try_from(pixels.width()).map_err(|error| error.to_string())?;
        Ok(vec![
            0xFF, 0xD8, 0xFF, marker, 0, 2, 0xFF, 0xDA, 0, 2, width, 0xFF, 0xD9,
        ])
    }

    fn publish(&self, folder: &Path, name: &str, bytes: Vec<u8>, _cancel: &CancelToken) -> Result<(), String> {
        if *lock(&self.full_at) == Some(name) {
            return Err("disk full".to_owned());
        }
        if !folder.is_dir() {
            std::fs::create_dir(folder).map_err(|error| error.to_string())?;
        }
        std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(folder.join(name))
            .and_then(|mut file| file.write_all(&bytes))
            .map_err(|error| error.to_string())
    }

    fn open_folder(&self, folder: &Path) -> io::Result<()> {
        lock(&self.opened).push(folder.to_path_buf());
        Ok(())
    }
}

struct NoWorkspaceStore;

impl WorkspaceStore for NoWorkspaceStore {
    fn save(&self, _value: &WorkspaceSettings) -> io::Result<()> {
        Ok(())
    }
}

/// Edit mode reads this recipe.
struct Edits(EditRecipe);

impl EditSource for Edits {
    fn lookup(&self, _photo: &str) -> EditAnswer {
        EditAnswer::Unchanged
    }

    fn reset(&self) {}

    fn open(&self, _photo: &str) -> Result<EditHandle, String> {
        Ok(EditHandle {
            recipe: self.0.clone(),
            fingerprint: Fingerprint {
                hash: [0; 32],
                length: 1,
            },
        })
    }

    fn save(&self, _photo: &str, _handle: &EditHandle) -> Result<(), StoreError> {
        Ok(())
    }
}

/// `(title, field labels, OK caption)` of one form.
type FormSeen = (String, Vec<String>, String);

struct Rig {
    env: MainEnv,
    pages: Arc<Pages>,
    host: Arc<Host>,
    destination: PathBuf,
    settings: PathBuf,
    files: Vec<String>,
    forms: Arc<Mutex<Vec<FormSeen>>>,
}

impl Rig {
    fn new(names: &[&str]) -> Self {
        Self::with(names, false, None)
    }

    fn with(names: &[&str], vietnamese: bool, edits: Option<Arc<dyn EditSource>>) -> Self {
        let mut env = MainEnv::with_options(EnvOptions {
            vietnamese,
            settings: Box::new(|settings| settings.raw_support_enabled = false),
            ..EnvOptions::default()
        });
        if let Some(edits) = edits {
            env.vm.set_develop(edits, Arc::new(render_platform_image));
        }
        let pages = Arc::new(Pages::default());
        let host = Arc::new(Host::default());
        let destination = env.root.join("out");
        std::fs::create_dir(&destination).expect("destination");
        let settings = env.root.join("output-settings.json");
        env.vm.set_web_gallery(WebGalleryDeps {
            pages: pages.clone(),
            host: host.clone(),
            settings: Arc::new(JsonStore::new(Arc::new(PhysicalFileSystem), settings.clone(), 1)),
        });
        let (folder, files) = env.images("show", names);
        env.open(&folder);
        Self {
            env,
            pages,
            host,
            destination,
            settings,
            files,
            forms: Arc::default(),
        }
    }

    /// The next forms are accepted with this title and these choices.
    fn answer(&self, title: &str, size: usize, captions: bool) {
        let title = title.to_owned();
        let destination = self.destination.to_string_lossy().into_owned();
        let forms = Arc::clone(&self.forms);
        *lock(&self.env.dialog.on_form) = Some(Box::new(move |caption, logic| {
            let labels = logic.fields().into_iter().map(|field| field.label).collect();
            lock(&forms).push((caption.to_owned(), labels, logic.accept_label()));
            let values: FormValues = logic
                .initial()
                .with("title", FormValue::Text(title.clone()))
                .with("destination", FormValue::Text(destination.clone()))
                .with("size", FormValue::Choice(size))
                .with("captions", FormValue::Check(captions));
            assert_eq!(logic.state(&values).error, None);
            Some(values)
        }));
    }

    fn create(&mut self) {
        self.env.vm.apply_feature(CREATE);
        self.env.settle();
    }

    fn select(&mut self, others: &[usize]) {
        let settings = WorkspaceSettings {
            layout: LayoutChoice::Workspace,
            ..WorkspaceSettings::default()
        };
        self.env.vm.set_workspace_store(Arc::new(NoWorkspaceStore), settings);
        self.env.settle();
        for &other in others {
            let epoch = self.env.vm.folder_load_epoch();
            self.env.vm.select_photo(&self.files[other], epoch, SelectKind::Toggle);
            self.env.settle();
        }
        assert_eq!(self.env.vm.selected_count(), others.len() + 1);
    }

    fn page(&self, gallery: &str) -> String {
        std::fs::read_to_string(self.destination.join(gallery).join("index.html")).expect("index.html")
    }
}

/// Every file and folder under `root`, relative, with `/`, sorted.
fn tree(root: &Path) -> Vec<String> {
    let mut found = Vec::new();
    let mut folders = vec![root.to_path_buf()];
    while let Some(folder) = folders.pop() {
        for entry in std::fs::read_dir(&folder).expect("list") {
            let path = entry.expect("entry").path();
            let relative = path.strip_prefix(root).expect("under the root");
            found.push(relative.to_string_lossy().replace('\\', "/"));
            if path.is_dir() {
                folders.push(path);
            }
        }
    }
    found.sort();
    found
}

fn child<'a>(menu: &'a [MenuItemModel], id: &str) -> Option<&'a MenuItemModel> {
    menu.iter()
        .find_map(|item| (item.id == id).then_some(item).or_else(|| child(&item.children, id)))
}

#[test]
fn a_gallery_of_the_shown_photos_gets_a_new_folder_and_replaces_nothing() {
    let mut rig = Rig::new(&["a.jpg", "b.jpg"]);
    std::fs::create_dir(rig.destination.join("Trip")).expect("taken folder");
    std::fs::write(rig.destination.join("Trip").join("index.html"), "mine").expect("foreign file");
    assert!(child(&rig.env.vm.feature_menu(), OPEN).is_none());
    rig.answer("Trip", 1, false);

    rig.create();

    assert_eq!(
        *lock(&rig.env.dialog.confirmations),
        vec![(texts::name("en"), texts::all_shown("en", 2))]
    );
    assert_eq!(
        tree(&rig.destination),
        [
            "Trip",
            "Trip (2)",
            "Trip (2)/index.html",
            "Trip (2)/p",
            "Trip (2)/p/0001.jpg",
            "Trip (2)/p/0002.jpg",
            "Trip (2)/t",
            "Trip (2)/t/0001.jpg",
            "Trip (2)/t/0002.jpg",
            "Trip/index.html",
        ]
    );
    // Byte 10 of the fake JPEG is the width of the picture it was made from.
    for (file, width) in [("p/0001.jpg", 20), ("t/0001.jpg", 4)] {
        let bytes = std::fs::read(rig.destination.join("Trip (2)").join(file)).expect("picture");
        assert_eq!(bytes[10], width, "{file}");
    }
    assert_eq!(rig.page("Trip"), "mine");
    let page = rig.page("Trip (2)");
    assert!(page.contains("<a href=\"p/0002.jpg\"><img src=\"t/0002.jpg\" alt=\"2\" width=\"20\" height=\"3\""));
    assert!(!page.contains("<figcaption"));
    assert!(!page.contains("a.jpg"));
    let sizes: Vec<Vec<i32>> = lock(&rig.pages.asked).iter().map(|(_, sizes)| sizes.clone()).collect();
    assert_eq!(sizes, vec![vec![2048, 400]; 2]);
    assert_eq!(rig.env.vm.status_text(), texts::ready("en", 2, "Trip (2)"));
    let stored: Value = serde_json::from_str(&std::fs::read_to_string(&rig.settings).expect("settings")).expect("JSON");
    assert_eq!(
        stored["gallery"],
        json!({"destination": rig.destination.to_string_lossy(), "largeSide": 2048, "captions": false})
    );

    assert!(child(&rig.env.vm.feature_menu(), OPEN).is_some());
    rig.env.vm.apply_feature(OPEN);
    assert_eq!(*lock(&rig.host.opened), vec![rig.destination.join("Trip (2)")]);
}

#[test]
fn a_selection_is_taken_without_a_question_and_left_out_photos_are_counted() {
    let mut rig = Rig::new(&["a.jpg", "b.jpg", "c.jpg", "d.jpg"]);
    rig.select(&[1, 2]);
    *lock(&rig.pages.hook) = Some(Box::new(|name, _| {
        (name == "b.jpg").then(|| ReducedPictureError::Unreadable("broken".to_owned()))
    }));
    lock(&rig.pages.previews).push("c.jpg");
    rig.answer("Trip", 0, false);

    rig.create();

    assert!(lock(&rig.env.dialog.confirmations).is_empty());
    assert_eq!(
        tree(&rig.destination.join("Trip")),
        [
            "index.html",
            "p",
            "p/0001.jpg",
            "p/0002.jpg",
            "t",
            "t/0001.jpg",
            "t/0002.jpg"
        ]
    );
    let asked: Vec<String> = lock(&rig.pages.asked)
        .iter()
        .map(|(photo, _)| MainEnv::leaf(&photo.path))
        .collect();
    assert_eq!(asked, ["a.jpg", "b.jpg", "c.jpg"]);
    let expected = format!(
        "{} {} {}",
        texts::ready("en", 2, "Trip"),
        texts::skipped("en", 1),
        texts::from_preview("en", 1)
    );
    assert_eq!(rig.env.vm.status_text(), expected);
}

#[test]
fn a_video_of_the_selection_is_left_out_of_the_gallery_and_counted() {
    let mut rig = Rig::new(&["a.jpg", "b.mp4", "c.jpg"]);
    show_videos(&mut rig.env);
    rig.select(&[1, 2]);
    rig.answer("Trip", 0, false);

    rig.create();

    let asked: Vec<String> = lock(&rig.pages.asked)
        .iter()
        .map(|(photo, _)| MainEnv::leaf(&photo.path))
        .collect();
    assert_eq!(asked, ["a.jpg", "c.jpg"]);
    let expected = format!(
        "{} {}",
        texts::ready("en", 2, "Trip"),
        video_texts::videos_skipped("en", 1)
    );
    assert_eq!(rig.env.vm.status_text(), expected);
}

#[test]
fn a_cancelled_job_removes_only_what_it_wrote() {
    let mut rig = Rig::new(&["a.jpg", "b.jpg", "c.jpg"]);
    let foreign = rig.destination.join("Trip").join("notes.txt");
    let written = foreign.clone();
    *lock(&rig.pages.hook) = Some(Box::new(move |name, cancel| {
        (name == "c.jpg").then(|| {
            std::fs::write(&written, "keep").expect("foreign file");
            cancel.cancel();
            ReducedPictureError::Canceled
        })
    }));
    rig.answer("Trip", 0, false);

    rig.create();

    assert_eq!(tree(&rig.destination), ["Trip", "Trip/notes.txt"]);
    assert_eq!(rig.env.vm.status_text(), texts::canceled("en"));
    assert!(child(&rig.env.vm.feature_menu(), OPEN).is_none());
}

#[test]
fn escape_stops_a_job_that_holds_the_heavy_slot() {
    let mut rig = Rig::new(&["a.jpg"]);
    rig.answer("Trip", 0, false);
    rig.env.vm.apply_feature(CREATE);
    // The settings are read, the form is answered and the job waits.
    assert!(rig.env.runner.run_tagged(WORKER));
    rig.env.pump();
    assert!(rig.env.vm.other_heavy_job());

    assert!(rig.env.vm.cancel_features());
    rig.env.settle();

    assert!(!rig.env.vm.other_heavy_job());
    assert!(tree(&rig.destination).is_empty());
    assert!(lock(&rig.pages.asked).is_empty());
    assert_eq!(rig.env.vm.status_text(), texts::canceled("en"));
}

#[test]
fn a_failed_write_leaves_nothing() {
    let mut rig = Rig::new(&["a.jpg", "b.jpg"]);
    *lock(&rig.host.full_at) = Some("index.html");
    rig.answer("Trip", 0, false);

    rig.create();

    assert!(tree(&rig.destination).is_empty());
    assert_eq!(rig.env.vm.status_text(), texts::failed("en", "disk full"));
}

#[test]
fn a_missing_destination_is_not_created() {
    let mut rig = Rig::new(&["a.jpg"]);
    rig.answer("Trip", 0, false);
    std::fs::remove_dir(&rig.destination).expect("remove the destination");

    rig.create();

    assert!(!rig.destination.exists());
    assert_eq!(rig.env.vm.status_text(), texts::no_destination("en"));
}

#[test]
fn a_picture_that_carries_metadata_is_never_written() {
    let mut rig = Rig::new(&["a.jpg"]);
    rig.host.with_metadata.store(true, Ordering::SeqCst);
    rig.answer("Trip", 0, false);

    rig.create();

    assert!(tree(&rig.destination).is_empty());
    assert_eq!(rig.env.vm.status_text(), texts::no_photo("en"));
}

#[test]
fn captions_take_the_sidecar_title_and_else_the_file_name() {
    let mut rig = Rig::new(&["a.jpg", "b.jpg"]);
    let folder = Path::new(&rig.files[0]).parent().expect("folder").to_path_buf();
    // A JPEG shows a sidecar only beside its RAW.
    std::fs::write(folder.join("a.nef"), b"raw").expect("raw");
    let xmp = "<x:xmpmeta xmlns:x=\"adobe:ns:meta/\">\
               <rdf:RDF xmlns:rdf=\"http://www.w3.org/1999/02/22-rdf-syntax-ns#\">\
               <rdf:Description rdf:about=\"\" xmlns:dc=\"http://purl.org/dc/elements/1.1/\">\
               <dc:title><rdf:Alt><rdf:li xml:lang=\"x-default\">Sunset</rdf:li></rdf:Alt></dc:title>\
               </rdf:Description></rdf:RDF></x:xmpmeta>";
    std::fs::write(folder.join("a.xmp"), xmp).expect("sidecar");
    rig.answer("Trip", 0, true);

    rig.create();

    let page = rig.page("Trip");
    assert!(page.contains("<figcaption dir=\"auto\">Sunset</figcaption>"), "{page}");
    assert!(page.contains("<figcaption dir=\"auto\">b</figcaption>"), "{page}");
}

#[test]
fn the_look_the_window_holds_goes_to_the_pictures() {
    let recipe = EditRecipe {
        exposure: 100,
        ..EditRecipe::default()
    };
    let edits: Arc<dyn EditSource> = Arc::new(Edits(recipe.clone()));
    let mut rig = Rig::with(&["a.jpg"], false, Some(edits));
    rig.env.vm.toggle_edit_mode();
    rig.env.settle();
    rig.env.settle_until("the edit renders", |env| {
        !env.vm.presenter().is_developing() && env.vm.is_idle()
    });
    rig.env.vm.toggle_edit_mode();
    rig.env.settle();
    rig.answer("Trip", 0, false);

    rig.create();

    let asked = lock(&rig.pages.asked);
    assert_eq!(asked.len(), 1);
    assert_eq!(asked[0].0.held, Some(EditLook::of(&recipe)));
}

#[test]
fn the_menu_the_form_and_the_page_speak_both_languages() {
    for (vietnamese, code) in [(false, "en"), (true, "vi")] {
        let mut rig = Rig::with(&["a.jpg"], vietnamese, None);
        let menu = rig.env.vm.feature_menu();
        let item = child(&menu, CREATE).map(|item| (item.text.clone(), item.is_enabled));
        assert_eq!(item, Some((texts::menu(code), true)));
        rig.answer("Trip", 0, false);

        rig.create();

        let labels = vec![
            texts::title_label(code),
            texts::destination_label(code),
            texts::size_label(code),
            texts::captions_label(code),
        ];
        assert_eq!(
            *lock(&rig.forms),
            vec![(texts::name(code), labels, texts::create(code))]
        );
        let page = rig.page("Trip");
        assert!(page.contains(&format!("<html lang=\"{code}\">")));
        assert!(page.contains(&texts::close(code)));
    }
}

#[test]
fn a_refused_question_or_form_makes_nothing() {
    let mut rig = Rig::new(&["a.jpg"]);
    rig.env.dialog.confirm_answer.store(false, Ordering::SeqCst);
    rig.answer("Trip", 0, false);
    rig.create();
    assert!(lock(&rig.forms).is_empty());

    rig.env.dialog.confirm_answer.store(true, Ordering::SeqCst);
    *lock(&rig.env.dialog.on_form) = None;
    rig.create();

    assert_eq!(lock(&rig.env.dialog.confirmations).len(), 2);
    assert!(tree(&rig.destination).is_empty());
    assert!(!rig.settings.exists());
}

struct NoTimer;

impl SlideTimer for NoTimer {
    fn start(&self, _time: Duration, _fire: Box<dyn FnOnce() + Send>) -> Box<dyn Send> {
        Box::new(())
    }
}

struct SlideStore;

impl SlideshowStore for SlideStore {
    fn load(&self) -> SlideshowSettings {
        SlideshowSettings::default()
    }

    fn save(&self, _value: &SlideshowSettings) -> io::Result<()> {
        Ok(())
    }
}

fn start_slideshow(env: &mut MainEnv) {
    env.vm.set_slideshow_timer(Arc::new(NoTimer));
    env.vm.set_slideshow_store(Arc::new(SlideStore));
    env.settle();
    env.vm.apply_feature("Feature.Slideshow.Start");
    env.settle();
    assert!(env.vm.feature_keys().contains(FeatureKey::SlideStop));
}

#[test]
fn a_running_slideshow_ends_before_the_gallery_dialogs() {
    let mut rig = Rig::new(&["a.jpg", "b.jpg"]);
    start_slideshow(&mut rig.env);

    rig.create();

    assert!(!rig.env.vm.feature_keys().contains(FeatureKey::SlideStop));
}
