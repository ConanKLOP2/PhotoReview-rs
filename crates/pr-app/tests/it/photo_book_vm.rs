//! Photo books in the real view model over fake pictures, composer and PDF file. Rust-only, no C# counterpart.
//! The question about problem photos is the one of printing and is tested there.

use crate::support;
use crate::video_refusals::show_videos;

use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use pr_app::coordinators::print::{
    CaptionFacts, CaptionSource, CaptionWanted, DrawError, DrawnPage, DrawnPhoto, PageComposer, PdfFile, PdfOutput,
    PrintBackend, PrintSettings, PrintStop, PrintStore, Printer, PrinterJob, Printers,
};
use pr_app::coordinators::reduced_picture::{PagePhotoSource, PagePicture, PhotoToPrint, ReducedPictureError};
use pr_app::localization::video_texts;
use pr_app::viewmodels::main::{SelectKind, WorkspaceStore};
use pr_core::abstractions::{FormValue, FormValues};
use pr_core::io::physical::PhysicalFileSystem;
use pr_core::library::json_store::JsonStore;
use pr_core::output::layout::{Page, Rect, TextRole};
use pr_core::output::pdf::MAX_BYTES;
use pr_core::settings::workspace_settings::{LayoutChoice, WorkspaceSettings};
use pr_core::sync::CancelToken;
use pr_imaging::pixels::{PixelBuffer, PixelLayout};
use support::main_env::MainEnv;
use support::preview_fakes::lock;

const OPEN: &str = "Feature.File.PhotoBook.Open";
/// The tag of the workers of the feature.
const WORKER: &str = "photo-book";

/// Photos whose name starts with `p` are upright, the others wide; those starting with `x` cannot be read.
#[derive(Default)]
struct Pictures {
    asked: Mutex<Vec<String>>,
}

impl PagePhotoSource for Pictures {
    fn picture_sizes(
        &self,
        photo: &PhotoToPrint,
        _sizes: &[i32],
        _cancel: &CancelToken,
    ) -> Result<Vec<PagePicture>, ReducedPictureError> {
        let name = MainEnv::leaf(&photo.path);
        if name.starts_with('x') {
            lock(&self.asked).push(name);
            return Err(ReducedPictureError::Unreadable("broken".to_owned()));
        }
        let (width, height) = if name.starts_with('p') {
            (4000, 6000)
        } else {
            (6000, 4000)
        };
        lock(&self.asked).push(name);
        Ok(vec![PagePicture {
            pixels: Arc::new(PixelBuffer::allocate(4, 4, PixelLayout::Bgr32).expect("pixels")),
            preview_only: false,
            original_width: width,
            original_height: height,
        }])
    }
}

#[derive(Default)]
struct Composer {
    /// The texts of each page drawn.
    pages: Mutex<Vec<Vec<String>>>,
    /// Cancels the job while drawing this page (from 1).
    cancel_at: Mutex<Option<usize>>,
    /// Bytes added to each page's JPEG.
    padding: AtomicUsize,
}

impl PageComposer for Composer {
    fn compose(
        &self,
        _sheet: Rect,
        page: &Page,
        _dpi: u32,
        pictures: &mut dyn FnMut(usize, i32) -> Result<PagePicture, ReducedPictureError>,
        texts: &dyn Fn(TextRole) -> Option<String>,
        cancel: &CancelToken,
    ) -> Result<DrawnPage, DrawError> {
        let number = {
            let mut pages = lock(&self.pages);
            pages.push(page.texts.iter().filter_map(|slot| texts(slot.role)).collect());
            pages.len()
        };
        if *lock(&self.cancel_at) == Some(number) {
            cancel.cancel();
        }
        let photos = page
            .images
            .iter()
            .map(|slot| DrawnPhoto {
                photo: slot.photo,
                preview_only: false,
                low_dpi: false,
                failed: pictures(slot.photo, 100).err(),
            })
            .collect();
        Ok(DrawnPage {
            pixels: PixelBuffer::allocate(4, 4, PixelLayout::Bgr32).expect("page"),
            photos,
        })
    }

    fn jpeg(&self, _pixels: &PixelBuffer, _quality: i32) -> Result<Vec<u8>, String> {
        let mut jpeg = vec![0xFF, 0xD8];
        jpeg.resize(2 + self.padding.load(Ordering::SeqCst), 0);
        jpeg.extend_from_slice(&[0xFF, 0xD9]);
        Ok(jpeg)
    }
}

/// The temporary files made and removed, and what was published.
#[derive(Default)]
struct Files {
    created: AtomicUsize,
    removed: AtomicUsize,
    published: Mutex<Vec<(PathBuf, Vec<u8>)>>,
}

struct Temporary {
    bytes: Vec<u8>,
    full_disk: bool,
    files: Arc<Files>,
}

impl Drop for Temporary {
    fn drop(&mut self) {
        self.files.removed.fetch_add(1, Ordering::SeqCst);
    }
}

impl Write for Temporary {
    fn write(&mut self, buffer: &[u8]) -> io::Result<usize> {
        if self.full_disk {
            return Err(io::Error::other("disk full"));
        }
        self.bytes.extend_from_slice(buffer);
        Ok(buffer.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl PdfFile for Temporary {
    fn writer(&mut self) -> &mut dyn Write {
        self
    }

    fn publish(
        self: Box<Self>,
        folder: &Path,
        names: &dyn Fn(u32) -> Option<String>,
        _cancel: &CancelToken,
    ) -> Result<PathBuf, PrintStop> {
        let name = names(1).ok_or_else(|| PrintStop::Failed("no name".to_owned()))?;
        let path = folder.join(name);
        lock(&self.files.published).push((path.clone(), self.bytes.clone()));
        Ok(path)
    }
}

struct Pdfs {
    full_disk: bool,
    files: Arc<Files>,
}

impl PdfOutput for Pdfs {
    fn create(&self) -> io::Result<Box<dyn PdfFile>> {
        self.files.created.fetch_add(1, Ordering::SeqCst);
        Ok(Box::new(Temporary {
            bytes: Vec::new(),
            full_disk: self.full_disk,
            files: Arc::clone(&self.files),
        }))
    }
}

struct NoPrinter;

impl PrinterJob for NoPrinter {
    fn start(&mut self, _title: &str) -> Result<(), PrintStop> {
        Ok(())
    }

    fn page(&mut self, _page: &PixelBuffer) -> Result<(), PrintStop> {
        Ok(())
    }

    fn finish(&mut self) -> Result<(), PrintStop> {
        Ok(())
    }

    fn abort(&mut self) {}
}

impl Printers for NoPrinter {
    fn choose(&self) -> Result<Option<Printer>, String> {
        Ok(None)
    }

    fn open(&self, _printer: &Printer) -> Box<dyn PrinterJob> {
        Box::new(NoPrinter)
    }
}

struct NoCaptions;

impl CaptionSource for NoCaptions {
    fn facts(&self, _photo: &str, _wanted: CaptionWanted) -> CaptionFacts {
        CaptionFacts::default()
    }
}

struct NoPrintStore;

impl PrintStore for NoPrintStore {
    fn load(&self) -> PrintSettings {
        PrintSettings::default()
    }

    fn save(&self, _value: &PrintSettings) -> io::Result<()> {
        Ok(())
    }
}

struct NoWorkspaceStore;

impl WorkspaceStore for NoWorkspaceStore {
    fn save(&self, _value: &WorkspaceSettings) -> io::Result<()> {
        Ok(())
    }
}

struct Rig {
    env: MainEnv,
    pictures: Arc<Pictures>,
    composer: Arc<Composer>,
    files: Arc<Files>,
    settings: PathBuf,
}

impl Rig {
    fn new(names: &[&str]) -> Self {
        Self::with(names, MAX_BYTES, false)
    }

    fn with(names: &[&str], limit: u64, full_disk: bool) -> Self {
        let mut env = MainEnv::new();
        let pictures = Arc::new(Pictures::default());
        let composer = Arc::new(Composer::default());
        let files = Arc::new(Files::default());
        let backend = PrintBackend {
            pictures: pictures.clone(),
            composer: composer.clone(),
            printers: Arc::new(NoPrinter),
            pdf: Arc::new(Pdfs {
                full_disk,
                files: Arc::clone(&files),
            }),
            captions: Arc::new(NoCaptions),
        };
        env.vm.set_print_backend(backend, Arc::new(NoPrintStore));
        let settings = env.root.join("output-settings.json");
        let store = JsonStore::new(Arc::new(PhysicalFileSystem), settings.clone(), 1);
        env.vm.set_photo_book(Arc::new(store), limit);
        let (folder, _) = env.images("book", names);
        env.open(&folder);
        Self {
            env,
            pictures,
            composer,
            files,
            settings,
        }
    }

    /// Runs the command, answering its form with the initial values changed by `change`.
    fn make(&mut self, change: impl Fn(&mut FormValues) + Send + 'static) {
        *lock(&self.env.dialog.on_form) = Some(Box::new(move |_, logic| {
            let mut values = logic.initial();
            change(&mut values);
            Some(values)
        }));
        self.env.vm.apply_feature(OPEN);
        self.env.settle();
    }

    /// As [`Self::make`] for a job that asks about a photo: it needs a thread of its own, as the worker waits for
    /// the answer of the window's thread.
    fn make_answering(&mut self, title: &str) {
        let title = title.to_owned();
        *lock(&self.env.dialog.on_form) = Some(Box::new(move |_, logic| {
            let mut values = logic.initial();
            // The form about the photos has no such field.
            if values.text("title").is_some() {
                values.set("title", FormValue::Text(title.clone()));
                values.set("style", FormValue::Choice(1));
            }
            Some(values)
        }));
        self.env.vm.apply_feature(OPEN);
        assert!(self.env.runner.run_tagged(WORKER), "the settings are read");
        self.env.pump();
        let job = self.env.runner.take_tagged(WORKER).expect("the job");
        let worker = std::thread::spawn(job);
        self.env.settle();
        worker.join().expect("the job ends");
    }

    fn published(&self) -> Vec<String> {
        lock(&self.files.published)
            .iter()
            .map(|(path, _)| MainEnv::leaf(&path.to_string_lossy()))
            .collect()
    }

    fn temporaries(&self) -> (usize, usize) {
        (
            self.files.created.load(Ordering::SeqCst),
            self.files.removed.load(Ordering::SeqCst),
        )
    }
}

fn texts(page: &[&str]) -> Vec<String> {
    page.iter().map(|&text| text.to_owned()).collect()
}

#[test]
fn the_photos_follow_the_cover_on_the_pages_of_the_mixed_layout() {
    let mut rig = Rig::new(&["a.jpg", "b.jpg", "c.jpg", "p1.jpg", "p2.jpg"]);

    rig.make(|values| {
        values.set("title", FormValue::Text("Trip".to_owned()));
        values.set("captions", FormValue::Check(true));
    });

    // The first landscape alone, the next two stacked, the two portraits side by side.
    assert_eq!(
        *lock(&rig.composer.pages),
        [
            texts(&["Trip"]),
            texts(&["2", "a.jpg"]),
            texts(&["3", "b.jpg", "c.jpg"]),
            texts(&["4", "p1.jpg", "p2.jpg"]),
        ]
    );
    // The first photo is on the cover too, and decoded once.
    assert_eq!(
        *lock(&rig.pictures.asked),
        ["a.jpg", "b.jpg", "c.jpg", "p1.jpg", "p2.jpg"]
    );
    assert_eq!(rig.published(), ["Photo book.pdf"]);
    assert!(lock(&rig.files.published)[0].1.starts_with(b"%PDF"));
    assert_eq!(rig.env.vm.status_text(), "PDF saved: Photo book.pdf.");
    let saved = std::fs::read_to_string(&rig.settings).expect("settings");
    let saved: serde_json::Value = serde_json::from_str(&saved).expect("json");
    assert_eq!(saved["book"]["captions"], serde_json::Value::Bool(true));
    assert_eq!(saved["book"]["style"], "mixed");
}

#[test]
fn a_video_of_the_selection_is_left_out_of_the_book_and_counted() {
    let mut rig = Rig::new(&["a.jpg", "b.mp4", "c.jpg"]);
    show_videos(&mut rig.env);
    let workspace = WorkspaceSettings {
        layout: LayoutChoice::Workspace,
        ..WorkspaceSettings::default()
    };
    rig.env.vm.set_workspace_store(Arc::new(NoWorkspaceStore), workspace);
    rig.env.settle();
    let paths = rig.env.vm.catalog().paths().to_vec();
    for path in &paths[1..] {
        let epoch = rig.env.vm.folder_load_epoch();
        rig.env.vm.select_photo(path, epoch, SelectKind::Toggle);
        rig.env.settle();
    }
    assert_eq!(rig.env.vm.selected_count(), 3);

    rig.make(|_| {});

    assert_eq!(*lock(&rig.pictures.asked), ["a.jpg", "c.jpg"]);
    let expected = format!("PDF saved: Photo book.pdf. {}", video_texts::videos_skipped("en", 1));
    assert_eq!(rig.env.vm.status_text(), expected);
}

#[test]
fn one_photo_makes_a_cover_and_a_page_without_numbers() {
    let mut rig = Rig::new(&["a.jpg"]);

    rig.make(|values| {
        values.set("title", FormValue::Text(String::new()));
        values.set("pageNumbers", FormValue::Check(false));
    });

    assert_eq!(*lock(&rig.composer.pages), [Vec::<String>::new(), Vec::new()]);
    assert_eq!(rig.published(), ["Photo book.pdf"]);
}

#[test]
fn the_cover_can_be_the_photo_on_screen() {
    let mut rig = Rig::new(&["a.jpg", "b.jpg", "c.jpg"]);
    rig.env.vm.next();
    rig.env.settle();

    // One photo a page, so that only the cover looks at another photo first.
    rig.make(|values| {
        values.set("style", FormValue::Choice(1));
        values.set("cover", FormValue::Choice(1));
    });

    assert_eq!(*lock(&rig.pictures.asked), ["b.jpg", "a.jpg", "b.jpg", "c.jpg"]);
    assert_eq!(lock(&rig.composer.pages).len(), 4);
}

#[test]
fn the_note_estimates_the_pages_and_the_size_in_both_languages() {
    for (vietnamese, mixed, one) in [
        (
            false,
            "About 3 pages, about 6 MB (estimate)",
            "4 pages, about 4 MB (estimate)",
        ),
        (
            true,
            "Khoảng 3 trang, khoảng 6 MB (ước tính)",
            "4 trang, khoảng 4 MB (ước tính)",
        ),
    ] {
        let mut rig = Rig::new(&["a.jpg", "b.jpg", "c.jpg"]);
        rig.env.format.use_language(vietnamese);
        let notes = Arc::new(Mutex::new(Vec::new()));
        let seen = Arc::clone(&notes);
        *lock(&rig.env.dialog.on_form) = Some(Box::new(move |_, logic| {
            let mut values = logic.initial();
            let note = |values: &FormValues| {
                let state = logic.state(values);
                let info = state.notes.iter().find(|(id, _)| *id == "info");
                (info.map(|(_, text)| text.clone()), state.is_enabled("orientation"))
            };
            lock(&seen).push(note(&values));
            values.set("style", FormValue::Choice(1));
            values.set("dpi", FormValue::Choice(0));
            values.set("paper", FormValue::Choice(2));
            lock(&seen).push(note(&values));
            None
        }));

        rig.env.vm.apply_feature(OPEN);
        rig.env.settle();

        assert_eq!(
            *lock(&notes),
            [(Some(mixed.to_owned()), true), (Some(one.to_owned()), false)]
        );
        assert_eq!(rig.temporaries(), (0, 0));
    }
}

#[test]
fn without_a_selection_the_list_is_asked_about_first() {
    let mut rig = Rig::new(&["a.jpg", "b.jpg"]);
    rig.env.dialog.confirm_answer.store(false, Ordering::SeqCst);

    rig.make(|_| {});

    assert_eq!(lock(&rig.env.dialog.confirmations).len(), 1);
    assert!(lock(&rig.env.dialog.forms).is_empty());
    assert_eq!(rig.temporaries(), (0, 0));
}

#[test]
fn a_cancel_removes_the_temporary_file_and_publishes_nothing() {
    let mut rig = Rig::new(&["a.jpg", "b.jpg", "c.jpg"]);
    *lock(&rig.composer.cancel_at) = Some(2);

    rig.make(|_| {});

    assert_eq!(rig.temporaries(), (1, 1));
    assert!(rig.published().is_empty());
    assert_eq!(rig.env.vm.status_text(), "Photo book cancelled.");
}

#[test]
fn a_book_past_the_size_limit_advises_a_lower_resolution() {
    let mut rig = Rig::with(&["a.jpg"], 100, false);

    rig.make(|_| {});

    assert_eq!(rig.temporaries(), (1, 1));
    assert!(rig.published().is_empty());
    assert_eq!(
        rig.env.vm.status_text(),
        "The PDF would be larger than 2 GB. Choose 200 dpi."
    );
}

#[test]
fn a_page_past_the_size_limit_advises_a_lower_resolution() {
    // The file starts within the limit; the first page does not fit.
    let mut rig = Rig::with(&["a.jpg"], 50_000, false);
    rig.composer.padding.store(100_000, Ordering::SeqCst);

    rig.make(|_| {});

    assert_eq!(lock(&rig.composer.pages).len(), 1);
    assert_eq!(rig.temporaries(), (1, 1));
    assert!(rig.published().is_empty());
    assert_eq!(
        rig.env.vm.status_text(),
        "The PDF would be larger than 2 GB. Choose 200 dpi."
    );
}

#[test]
fn a_cover_whose_photo_cannot_be_read_keeps_its_title() {
    let mut rig = Rig::new(&["x.jpg", "y.jpg"]);

    rig.make_answering("Trip");

    // The page of x alone is drawn but not written, so the page of y takes its number.
    assert_eq!(
        *lock(&rig.composer.pages),
        [texts(&["Trip"]), texts(&["2"]), texts(&["2"])]
    );
    assert_eq!(rig.published(), ["Photo book.pdf"]);
    assert_eq!(
        rig.env.vm.status_text(),
        "PDF saved: Photo book.pdf. Photos left out: 1."
    );
    let pdf = String::from_utf8_lossy(&lock(&rig.files.published)[0].1).into_owned();
    assert!(pdf.contains("/Type /Pages /Count 2 "));
}

#[test]
fn a_title_alone_is_not_a_book() {
    let mut rig = Rig::new(&["x.jpg"]);

    rig.make_answering("Trip");

    assert_eq!(rig.temporaries(), (1, 1));
    assert!(rig.published().is_empty());
    assert_eq!(rig.env.vm.status_text(), "No photo could be put in the book.");
}

#[test]
fn a_full_disk_is_told_and_leaves_no_file() {
    let mut rig = Rig::with(&["a.jpg"], MAX_BYTES, true);

    rig.make(|_| {});

    assert_eq!(rig.temporaries(), (1, 1));
    assert!(rig.published().is_empty());
    assert_eq!(rig.env.vm.status_text(), "The photo book failed: disk full");
}
