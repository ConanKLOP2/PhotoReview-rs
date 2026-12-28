//! Printing: the form, the worker over fake pictures, composer, printer and PDF, and the job in the real view model.
//! Rust-only, no C# counterpart.

use crate::support;
use crate::video_refusals::show_videos;

use std::any::Any;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant};

use pr_app::coordinators::develop::{EditAnswer, EditHandle, EditLook, EditSource, ToneRenderer};
use pr_app::coordinators::print::{
    CaptionFacts, CaptionSource, CaptionWanted, Decision, DrawError, DrawnPage, DrawnPhoto, LayoutKind, Output,
    PageComposer, PdfFile, PdfOutput, PhotoProblem, PrintBackend, PrintForm, PrintJob, PrintReport, PrintSettings,
    PrintStop, PrintStore, Printer, PrinterJob, Printers, ProblemKind, QuestionForm, Target, run_print,
};
use pr_app::coordinators::reduced_picture::{PagePhotoSource, PagePicture, PhotoToPrint, ReducedPictureError};
use pr_app::localization::{print_texts, video_texts};
use pr_app::menus::model::MenuItemModel;
use pr_app::viewmodels::main::{SelectKind, WorkspaceStore};
use pr_core::abstractions::{FormLogic, FormValue, FormValues};
use pr_core::edit::recipe::EditRecipe;
use pr_core::edit::store::Fingerprint;
use pr_core::library::json_store::StoreError;
use pr_core::output::layout::{Page, PaperSize, Rect, TextRole};
use pr_core::settings::workspace_settings::{LayoutChoice, WorkspaceSettings};
use pr_core::sync::CancelToken;
use pr_imaging::decode_types::PlatformImage;
use pr_imaging::develop::RenderScale;
use pr_imaging::develop::render::LookError;
use pr_imaging::pixels::{PixelBuffer, PixelLayout};
use serde_json::{Map, json};
use support::main_env::MainEnv;
use support::preview_fakes::{TIMEOUT, lock};

type Log = Arc<Mutex<Vec<String>>>;

/// What was published: the path and the bytes of each file.
type Published = Arc<Mutex<Vec<(PathBuf, Vec<u8>)>>>;

/// Photos by file name: `missing` ones fail, `low` ones are too small to print sharp.
#[derive(Default)]
struct Pictures {
    missing: Vec<&'static str>,
    low: Vec<&'static str>,
    asked: Mutex<Vec<(PhotoToPrint, i32)>>,
}

impl Pictures {
    fn names(&self) -> Vec<String> {
        lock(&self.asked)
            .iter()
            .map(|(photo, _)| MainEnv::leaf(&photo.path))
            .collect()
    }
}

impl PagePhotoSource for Pictures {
    fn picture_sizes(
        &self,
        photo: &PhotoToPrint,
        sizes: &[i32],
        _cancel: &CancelToken,
    ) -> Result<Vec<PagePicture>, ReducedPictureError> {
        let name = MainEnv::leaf(&photo.path);
        lock(&self.asked).push((photo.clone(), sizes[0]));
        if self.missing.contains(&name.as_str()) {
            return Err(ReducedPictureError::Missing);
        }
        let (width, height) = if self.low.contains(&name.as_str()) {
            (300, 200)
        } else {
            (6000, 4000)
        };
        let pixels = PixelBuffer::allocate(4, 4, PixelLayout::Bgr32).expect("pixels");
        Ok(vec![PagePicture {
            pixels: Arc::new(pixels),
            preview_only: false,
            original_width: width,
            original_height: height,
        }])
    }
}

/// Reports what the pictures say; a picture narrower than 1000 pixels is below 150 dpi.
#[derive(Default)]
struct Composer {
    pages: Mutex<usize>,
    /// Cancels this token while drawing that page (from 1).
    cancel_at: Mutex<Option<(usize, CancelToken)>>,
    texts: Mutex<Vec<String>>,
}

impl PageComposer for Composer {
    fn compose(
        &self,
        _sheet: Rect,
        page: &Page,
        _dpi: u32,
        pictures: &mut dyn FnMut(usize, i32) -> Result<PagePicture, ReducedPictureError>,
        texts: &dyn Fn(TextRole) -> Option<String>,
        _cancel: &CancelToken,
    ) -> Result<DrawnPage, DrawError> {
        let number = {
            let mut pages = lock(&self.pages);
            *pages += 1;
            *pages
        };
        if let Some((_, token)) = lock(&self.cancel_at).as_ref().filter(|(at, _)| *at == number) {
            token.cancel();
        }
        let mut photos: Vec<DrawnPhoto> = Vec::new();
        for slot in &page.images {
            if photos.iter().any(|drawn| drawn.photo == slot.photo) {
                continue;
            }
            let picture = pictures(slot.photo, 100);
            photos.push(DrawnPhoto {
                photo: slot.photo,
                preview_only: false,
                low_dpi: picture.as_ref().is_ok_and(|picture| picture.original_width < 1000),
                failed: picture.err(),
            });
        }
        lock(&self.texts).extend(page.texts.iter().filter_map(|slot| texts(slot.role)));
        Ok(DrawnPage {
            pixels: PixelBuffer::allocate(4, 4, PixelLayout::Bgr32).expect("page"),
            photos,
        })
    }

    fn jpeg(&self, _pixels: &PixelBuffer, quality: i32) -> Result<Vec<u8>, String> {
        assert_eq!(quality, 92);
        Ok(vec![0xFF, 0xD8, 0xFF, 0xD9])
    }
}

struct Job(Log);

impl PrinterJob for Job {
    fn start(&mut self, _title: &str) -> Result<(), PrintStop> {
        lock(&self.0).push("start".to_owned());
        Ok(())
    }

    fn page(&mut self, _page: &PixelBuffer) -> Result<(), PrintStop> {
        lock(&self.0).push("page".to_owned());
        Ok(())
    }

    fn finish(&mut self) -> Result<(), PrintStop> {
        lock(&self.0).push("finish".to_owned());
        Ok(())
    }

    fn abort(&mut self) {
        lock(&self.0).push("abort".to_owned());
    }
}

fn printer() -> Printer {
    Printer {
        name: "Fake".to_owned(),
        paper_mm: (210.0, 297.0),
        offset_mm: (4.0, 4.0),
        printable_mm: (202.0, 289.0),
        dpi: 600,
        handle: Arc::new(()) as Arc<dyn Any + Send + Sync>,
    }
}

#[derive(Default)]
struct FakePrinters {
    log: Log,
    chosen: Mutex<usize>,
}

impl Printers for FakePrinters {
    fn choose(&self) -> Result<Option<Printer>, String> {
        *lock(&self.chosen) += 1;
        Ok(Some(printer()))
    }

    fn open(&self, _printer: &Printer) -> Box<dyn PrinterJob> {
        Box::new(Job(Arc::clone(&self.log)))
    }
}

/// Keeps what was published; `taken` names are refused as existing files are.
#[derive(Default)]
struct FakePdf {
    taken: Vec<&'static str>,
    published: Published,
}

struct FakeFile {
    bytes: Vec<u8>,
    taken: Vec<&'static str>,
    published: Published,
}

impl PdfFile for FakeFile {
    fn writer(&mut self) -> &mut dyn Write {
        &mut self.bytes
    }

    fn publish(
        self: Box<Self>,
        folder: &Path,
        names: &dyn Fn(u32) -> Option<String>,
        _cancel: &CancelToken,
    ) -> Result<PathBuf, PrintStop> {
        let name = (1..100)
            .filter_map(names)
            .find(|name| !self.taken.contains(&name.as_str()))
            .ok_or_else(|| PrintStop::Failed("no free name".to_owned()))?;
        let path = folder.join(name);
        lock(&self.published).push((path.clone(), self.bytes));
        Ok(path)
    }
}

impl PdfOutput for FakePdf {
    fn create(&self) -> io::Result<Box<dyn PdfFile>> {
        Ok(Box::new(FakeFile {
            bytes: Vec::new(),
            taken: self.taken.clone(),
            published: Arc::clone(&self.published),
        }))
    }
}

struct Captions;

impl CaptionSource for Captions {
    fn facts(&self, _photo: &str, wanted: CaptionWanted) -> CaptionFacts {
        CaptionFacts {
            title: wanted.title.then(|| "Lake".to_owned()),
            ..CaptionFacts::default()
        }
    }
}

struct Store(Mutex<PrintSettings>);

impl PrintStore for Store {
    fn load(&self) -> PrintSettings {
        lock(&self.0).clone()
    }

    fn save(&self, value: &PrintSettings) -> io::Result<()> {
        *lock(&self.0) = value.clone();
        Ok(())
    }
}

struct Fakes {
    pictures: Arc<Pictures>,
    composer: Arc<Composer>,
    printers: Arc<FakePrinters>,
    pdf: Arc<FakePdf>,
}

impl Fakes {
    fn new(pictures: Pictures, pdf: FakePdf) -> Self {
        Self {
            pictures: Arc::new(pictures),
            composer: Arc::new(Composer::default()),
            printers: Arc::new(FakePrinters::default()),
            pdf: Arc::new(pdf),
        }
    }

    fn backend(&self) -> PrintBackend {
        PrintBackend {
            pictures: self.pictures.clone(),
            composer: self.composer.clone(),
            printers: self.printers.clone(),
            pdf: self.pdf.clone(),
            captions: Arc::new(Captions),
        }
    }

    fn device(&self) -> Vec<String> {
        lock(&self.printers.log).clone()
    }
}

fn job(names: &[&str], settings: PrintSettings, output: Output) -> PrintJob {
    PrintJob {
        photos: names
            .iter()
            .map(|name| PhotoToPrint {
                path: (*name).to_owned(),
                held: None,
            })
            .collect(),
        settings,
        output,
    }
}

/// Runs `job`, answering every question with `answer`; returns the result and what was asked.
fn run(
    fakes: &Fakes,
    job: &PrintJob,
    cancel: &CancelToken,
    answer: Option<Decision>,
) -> (Result<PrintReport, PrintStop>, Vec<Vec<PhotoProblem>>) {
    let mut asked = Vec::new();
    let result = run_print(job, &fakes.backend(), cancel, &|_, _| {}, &mut |problems| {
        asked.push(problems);
        answer
    });
    (result, asked)
}

fn form(language: &str) -> PrintForm {
    PrintForm {
        language: language.to_owned(),
        settings: PrintSettings::default(),
        printer: None,
        photos: 1,
        sheet_photos: 45,
        folder: "out".to_owned(),
    }
}

fn pdf_values(form: &PrintForm) -> FormValues {
    let mut values = form.initial();
    values.set("output", FormValue::Choice(1));
    values
}

#[test]
fn each_layout_enables_its_own_fields() {
    let form = form("en");
    let mut values = pdf_values(&form);
    let own = [
        (0, ["fit", "turn"].as_slice()),
        (1, ["columns", "rows", "captionName", "captionDate"].as_slice()),
        (2, ["preset"].as_slice()),
    ];
    for (layout, _) in own {
        values.set("layout", FormValue::Choice(layout));
        let state = form.state(&values);
        for (other, fields) in own {
            for field in fields {
                assert_eq!(state.is_enabled(field), other == layout, "layout {layout}: {field}");
            }
        }
        for field in ["paper", "orientation", "folder", "name", "dpi", "margin"] {
            assert!(state.is_enabled(field), "{field}");
        }
    }

    values.set("output", FormValue::Choice(0));
    let state = form.state(&values);
    for field in ["paper", "orientation", "folder", "name", "dpi", "another"] {
        assert!(!state.is_enabled(field), "{field}");
    }
    assert_eq!(state.error, None);
}

#[test]
fn the_form_refuses_what_cannot_be_printed() {
    let form = form("en");
    let error = |change: &dyn Fn(&mut FormValues)| {
        let mut values = pdf_values(&form);
        change(&mut values);
        form.state(&values).error
    };
    assert_eq!(error(&|_| {}), None);
    let index = |paper: PaperSize| {
        let at = PaperSize::ALL.iter().position(|&known| known == paper);
        FormValue::Choice(at.expect("paper"))
    };
    assert_eq!(
        error(&|values| {
            values.set("paper", index(PaperSize::R10x15));
            values.set("margin", FormValue::Number(50));
        }),
        Some("The margins leave no room on the page.".to_owned())
    );
    assert_eq!(
        error(&|values| {
            values.set("paper", index(PaperSize::A5));
            values.set("layout", FormValue::Choice(2));
        }),
        Some("These prints do not fit on the paper.".to_owned())
    );
    assert_eq!(
        error(&|values| values.set("folder", FormValue::Text(String::new()))),
        Some("Choose a folder for the PDF file.".to_owned())
    );
    assert_eq!(
        error(&|values| values.set("name", FormValue::Text("a/b".to_owned()))),
        Some("Type a valid file name.".to_owned())
    );
}

#[test]
fn the_note_counts_the_pages_of_the_layout() {
    let form = form("vi");
    let mut values = pdf_values(&form);
    values.set("layout", FormValue::Choice(1));

    let state = form.state(&values);

    // 45 photos, 4 x 5 a page.
    let info = state
        .notes
        .iter()
        .find(|(id, _)| *id == "info")
        .map(|(_, text)| text.as_str());
    assert_eq!(info, Some("3 trang, 210 x 297 mm"));
    assert_eq!(form.accept_label(), "In");
    assert!(form.fields().iter().any(|field| field.label == "Bố cục"));
}

#[test]
fn the_settings_round_trip_and_keep_unknown_fields() {
    let settings = PrintSettings {
        target: Target::Pdf,
        paper: PaperSize::R13x18,
        landscape: true,
        layout: LayoutKind::Contact,
        columns: 6,
        rows: 7,
        margin_mm: 12,
        caption_title: true,
        dpi: 200,
        folder: "D:\\out".to_owned(),
        ..PrintSettings::default()
    };
    let mut fields = Map::new();
    fields.insert("later".to_owned(), json!(1));
    settings.write_fields(&mut fields);
    assert_eq!(fields.get("later"), Some(&json!(1)));
    assert_eq!(PrintSettings::from_fields(&fields), settings);

    let mut wrong = Map::new();
    wrong.insert("columns".to_owned(), json!(99));
    wrong.insert("dpi".to_owned(), json!(72));
    wrong.insert("paper".to_owned(), json!("B5"));
    assert_eq!(PrintSettings::from_fields(&wrong), PrintSettings::default());
}

#[test]
fn a_cancel_between_pages_aborts_the_printer_job() {
    let fakes = Fakes::new(Pictures::default(), FakePdf::default());
    let cancel = CancelToken::new();
    *lock(&fakes.composer.cancel_at) = Some((2, cancel.clone()));
    let job = job(
        &["a.jpg", "b.jpg", "c.jpg"],
        PrintSettings::default(),
        Output::Printer(printer()),
    );

    let (result, asked) = run(&fakes, &job, &cancel, None);

    assert_eq!(result, Err(PrintStop::Cancelled));
    assert!(asked.is_empty());
    assert_eq!(fakes.device(), ["start", "page", "abort"]);
    // A4 with 5 mm margins at the 360 dpi limit.
    assert_eq!(lock(&fakes.pictures.asked)[0].1, 4068);
}

#[test]
fn problem_photos_are_asked_about_once_and_left_out_or_printed() {
    let names = ["a.jpg", "b.jpg", "c.jpg"];
    for (answer, pages, left_out) in [(Decision::LeaveOut, 1, 2), (Decision::Include, 2, 1)] {
        let pictures = Pictures {
            low: vec!["b.jpg"],
            missing: vec!["c.jpg"],
            ..Pictures::default()
        };
        let fakes = Fakes::new(pictures, FakePdf::default());
        let job = job(&names, PrintSettings::default(), Output::Printer(printer()));

        let (result, asked) = run(&fakes, &job, &CancelToken::new(), Some(answer));

        let report = result.expect("printed");
        assert_eq!((report.pages, report.left_out), (pages, left_out), "{answer:?}");
        let low = PhotoProblem {
            name: "b.jpg".to_owned(),
            kind: ProblemKind::LowDpi,
        };
        assert_eq!(asked, [vec![low]]);
    }
}

#[test]
fn leaving_out_an_undrawable_photo_still_asks_about_a_low_one() {
    let pictures = Pictures {
        missing: vec!["a.jpg"],
        low: vec!["b.jpg"],
        ..Pictures::default()
    };
    let fakes = Fakes::new(pictures, FakePdf::default());
    let job = job(
        &["a.jpg", "b.jpg", "c.jpg"],
        PrintSettings::default(),
        Output::Printer(printer()),
    );
    let mut asked = Vec::new();
    let result = run_print(
        &job,
        &fakes.backend(),
        &CancelToken::new(),
        &|_, _| {},
        &mut |problems| {
            asked.push(problems);
            Some(if asked.len() == 1 {
                Decision::LeaveOut
            } else {
                Decision::Include
            })
        },
    );

    let report = result.expect("printed");
    assert_eq!((report.pages, report.left_out), (2, 1));
    let problem = |name: &str, kind| {
        vec![PhotoProblem {
            name: name.to_owned(),
            kind,
        }]
    };
    assert_eq!(
        asked,
        [
            problem("a.jpg", ProblemKind::Missing),
            problem("b.jpg", ProblemKind::LowDpi)
        ]
    );
}

#[test]
fn a_second_undrawable_photo_is_not_asked_about_again() {
    let pictures = Pictures {
        missing: vec!["a.jpg", "b.jpg"],
        ..Pictures::default()
    };
    let fakes = Fakes::new(pictures, FakePdf::default());
    let job = job(
        &["a.jpg", "b.jpg", "c.jpg"],
        PrintSettings::default(),
        Output::Printer(printer()),
    );

    let (result, asked) = run(&fakes, &job, &CancelToken::new(), Some(Decision::LeaveOut));

    assert_eq!(result.map(|report| (report.pages, report.left_out)), Ok((1, 2)));
    assert_eq!(asked.len(), 1);
}

#[test]
fn another_printer_wanted_does_not_judge_the_paper_of_the_present_one() {
    let small = Printer {
        paper_mm: (148.0, 210.0),
        printable_mm: (140.0, 202.0),
        ..printer()
    };
    let form = PrintForm {
        printer: Some(small),
        ..form("en")
    };
    let mut values = form.initial();
    values.set("layout", FormValue::Choice(2));
    assert_eq!(
        form.state(&values).error,
        Some("These prints do not fit on the paper.".to_owned())
    );

    values.set("another", FormValue::Check(true));

    assert_eq!(form.state(&values).error, None);
}

#[test]
fn a_cancelled_question_before_the_first_page_starts_no_job() {
    let pictures = Pictures {
        missing: vec!["a.jpg"],
        ..Pictures::default()
    };
    let fakes = Fakes::new(pictures, FakePdf::default());
    let job = job(
        &["a.jpg", "b.jpg"],
        PrintSettings::default(),
        Output::Printer(printer()),
    );

    let (result, asked) = run(&fakes, &job, &CancelToken::new(), None);

    assert_eq!(result, Err(PrintStop::Cancelled));
    assert_eq!(asked.len(), 1);
    assert_eq!(fakes.device(), ["abort"]);
}

#[test]
fn the_question_offers_low_quality_only_when_something_can_be_drawn() {
    let items = |kind| {
        let form = QuestionForm {
            language: "en".to_owned(),
            problems: vec![PhotoProblem {
                name: "a.jpg".to_owned(),
                kind,
            }],
        };
        let fields = form.fields();
        let state = form.state(&form.initial());
        state.items_of(&fields[1]).len()
    };
    assert_eq!(items(ProblemKind::Missing), 1);
    assert_eq!(items(ProblemKind::PreviewOnly), 2);
    let answer = |index| QuestionForm::decision(&FormValues::default().with("answer", FormValue::Choice(index)));
    assert_eq!(answer(0), Decision::LeaveOut);
    assert_eq!(answer(1), Decision::Include);
}

#[test]
fn a_taken_pdf_name_gets_a_number() {
    let pdf = FakePdf {
        taken: vec!["Trip.pdf"],
        ..FakePdf::default()
    };
    let fakes = Fakes::new(Pictures::default(), pdf);
    let output = Output::Pdf {
        folder: PathBuf::from("out"),
        stem: "Trip".to_owned(),
    };
    let job = job(&["a.jpg", "b.jpg"], PrintSettings::default(), output);

    let (result, _) = run(&fakes, &job, &CancelToken::new(), None);

    let report = result.expect("saved");
    let path = PathBuf::from("out").join("Trip (2).pdf");
    assert_eq!((report.pages, report.file), (2, Some(path.clone())));
    let published = lock(&fakes.pdf.published);
    assert_eq!(published[0].0, path);
    assert!(published[0].1.starts_with(b"%PDF"));
    assert!(published[0].1.ends_with(b"%%EOF\n"));
}

#[test]
fn a_pdf_without_a_page_is_not_published() {
    let pictures = Pictures {
        missing: vec!["a.jpg"],
        ..Pictures::default()
    };
    let fakes = Fakes::new(pictures, FakePdf::default());
    let output = Output::Pdf {
        folder: PathBuf::from("out"),
        stem: "Trip".to_owned(),
    };
    let job = job(&["a.jpg"], PrintSettings::default(), output);

    let (result, _) = run(&fakes, &job, &CancelToken::new(), Some(Decision::LeaveOut));

    assert_eq!(result.map(|report| report.pages), Ok(0));
    assert!(lock(&fakes.pdf.published).is_empty());
}

// ---- in the view model ----

struct NoWorkspaceStore;

impl WorkspaceStore for NoWorkspaceStore {
    fn save(&self, _value: &WorkspaceSettings) -> io::Result<()> {
        Ok(())
    }
}

struct Rig {
    env: MainEnv,
    fakes: Fakes,
    store: Arc<Store>,
    files: Vec<String>,
}

impl Rig {
    fn new() -> Self {
        Self::over(MainEnv::new())
    }

    fn over(env: MainEnv) -> Self {
        Self::with(env, Pictures::default())
    }

    fn with(env: MainEnv, pictures: Pictures) -> Self {
        Self::with_files(env, pictures, &["a.jpg", "b.jpg", "c.jpg"])
    }

    fn with_files(mut env: MainEnv, pictures: Pictures, names: &[&str]) -> Self {
        let fakes = Fakes::new(pictures, FakePdf::default());
        let store = Arc::new(Store(Mutex::new(PrintSettings::default())));
        env.vm.set_print_backend(fakes.backend(), store.clone());
        let (folder, files) = env.images("print", names);
        env.open(&folder);
        Self {
            env,
            fakes,
            store,
            files,
        }
    }

    /// Starts a job on the current photo, which is too small, and runs it on a thread of its own so that its question
    /// can be answered. The receiver gets one message when the worker has ended.
    fn print_low_on_a_thread() -> (Self, mpsc::Receiver<()>) {
        let pictures = Pictures {
            low: vec!["a.jpg"],
            ..Pictures::default()
        };
        let mut rig = Self::with(MainEnv::new(), pictures);
        rig.print(&|_| {});
        let job = rig.env.runner.take_tagged("print").expect("the queued job");
        let (ended, end) = mpsc::channel();
        std::thread::spawn(move || {
            job();
            let _ = ended.send(());
        });
        (rig, end)
    }

    /// Answers the form with its initial values changed by `change`, choosing the printer on the way.
    fn print(&mut self, change: &dyn Fn(&mut FormValues)) {
        let (_, mut next) = self.env.vm.begin_print();
        assert!(next.is_some(), "a form");
        while let Some(ask) = next {
            let mut values = ask.form().initial();
            change(&mut values);
            next = self.env.vm.finish_print(ask, Some(values)).1;
        }
    }

    fn menu_texts(&self) -> Vec<String> {
        fn walk(items: &[MenuItemModel], texts: &mut Vec<String>) {
            for item in items {
                texts.push(item.text.clone());
                walk(&item.children, texts);
            }
        }
        let mut texts = Vec::new();
        walk(&self.env.vm.feature_menu(), &mut texts);
        texts
    }

    fn printed(&self) -> Vec<String> {
        self.fakes.pictures.names()
    }
}

#[test]
fn the_current_photo_is_printed_after_the_printer_was_chosen() {
    let mut rig = Rig::new();
    assert!(rig.menu_texts().contains(&"Print...".to_owned()));

    rig.print(&|_| {});
    assert!(rig.menu_texts().contains(&"Cancel printing".to_owned()));
    rig.env.settle();

    assert_eq!(*lock(&rig.fakes.printers.chosen), 1);
    assert_eq!(rig.printed(), ["a.jpg"]);
    assert_eq!(rig.fakes.device(), ["start", "page", "finish"]);
    assert_eq!(rig.env.vm.status_text(), "Sent 1 page to the printer.");
    assert!(rig.menu_texts().contains(&"Print...".to_owned()));

    // The second time the chosen printer is used without its dialog.
    rig.print(&|_| {});
    rig.env.settle();
    assert_eq!(*lock(&rig.fakes.printers.chosen), 1);
}

#[test]
fn the_menu_speaks_vietnamese() {
    let rig = Rig::new();
    rig.env.format.use_language(true);

    assert!(rig.menu_texts().contains(&"In...".to_owned()));
}

#[test]
fn the_selection_is_printed_in_place_of_the_current_photo() {
    let mut rig = Rig::new();
    // Photos are selected in the Workspace layout.
    let workspace = WorkspaceSettings {
        layout: LayoutChoice::Workspace,
        ..WorkspaceSettings::default()
    };
    rig.env.vm.set_workspace_store(Arc::new(NoWorkspaceStore), workspace);
    rig.env.settle();
    let epoch = rig.env.vm.folder_load_epoch();
    rig.env.vm.select_photo(&rig.files[2], epoch, SelectKind::Toggle);
    rig.env.settle();
    let selected: Vec<String> = rig
        .env
        .vm
        .selected_photos()
        .iter()
        .map(|path| MainEnv::leaf(path))
        .collect();
    assert_eq!(selected.len(), 2);

    rig.print(&|_| {});
    rig.env.settle();

    assert_eq!(rig.printed(), selected);
}

#[test]
fn a_video_of_the_selection_is_not_printed_and_is_counted() {
    let mut env = MainEnv::new();
    show_videos(&mut env);
    let mut rig = Rig::with_files(env, Pictures::default(), &["a.jpg", "b.mp4", "c.jpg"]);
    let workspace = WorkspaceSettings {
        layout: LayoutChoice::Workspace,
        ..WorkspaceSettings::default()
    };
    rig.env.vm.set_workspace_store(Arc::new(NoWorkspaceStore), workspace);
    rig.env.settle();
    for index in [1, 2] {
        let epoch = rig.env.vm.folder_load_epoch();
        rig.env.vm.select_photo(&rig.files[index], epoch, SelectKind::Toggle);
        rig.env.settle();
    }
    assert_eq!(rig.env.vm.selected_count(), 3);

    rig.print(&|_| {});
    rig.env.settle();

    assert_eq!(rig.printed(), ["a.jpg", "c.jpg"]);
    let expected = format!(
        "{} {}",
        print_texts::printed("en", 2, 0),
        video_texts::videos_skipped("en", 1)
    );
    assert_eq!(rig.env.vm.status_text(), expected);
}

#[test]
fn a_contact_sheet_without_a_selection_asks_before_taking_the_list() {
    let contact = |values: &mut FormValues| {
        values.set("layout", FormValue::Choice(1));
        values.set("captionTitle", FormValue::Check(true));
    };
    let mut rig = Rig::new();
    rig.env
        .dialog
        .confirm_answer
        .store(false, std::sync::atomic::Ordering::SeqCst);
    rig.print(&contact);
    rig.env.settle();
    assert!(rig.printed().is_empty());

    rig.env
        .dialog
        .confirm_answer
        .store(true, std::sync::atomic::Ordering::SeqCst);
    rig.print(&contact);
    rig.env.settle();

    assert_eq!(rig.printed(), ["a.jpg", "b.jpg", "c.jpg"]);
    assert_eq!(lock(&rig.env.dialog.confirmations).len(), 2);
    assert_eq!(lock(&rig.fakes.composer.texts)[0], "a.jpg\nLake");
}

#[test]
fn escape_stops_a_job_that_has_not_started() {
    let mut rig = Rig::new();
    rig.print(&|_| {});

    assert!(rig.env.vm.cancel_features());
    assert!(!rig.env.vm.cancel_features());
    rig.env.settle();

    assert!(rig.printed().is_empty());
    assert_eq!(rig.fakes.device(), ["abort"]);
    assert_eq!(rig.env.vm.status_text(), "Printing cancelled.");
}

#[test]
fn a_printer_job_leaves_the_pdf_folder_empty() {
    let mut rig = Rig::new();

    rig.print(&|values| values.set("margin", FormValue::Number(7)));
    rig.env.settle();

    let saved = rig.store.load();
    assert_eq!((saved.margin_mm, saved.folder.as_str()), (7, ""));
}

#[test]
fn a_pdf_goes_to_the_offered_folder_which_is_then_remembered() {
    let mut rig = Rig::new();
    let folder = Path::new(&rig.files[0]).parent().expect("folder").to_owned();

    rig.print(&|values| values.set("output", FormValue::Choice(1)));
    rig.env.settle();

    let published: Vec<PathBuf> = lock(&rig.fakes.pdf.published)
        .iter()
        .map(|(path, _)| path.clone())
        .collect();
    assert_eq!(published, [folder.join("Print.pdf")]);
    assert_eq!(Path::new(&rig.store.load().folder), folder);
    assert_eq!(*lock(&rig.fakes.printers.chosen), 0);
}

#[test]
fn the_answer_to_the_question_reaches_the_waiting_job() {
    let (mut rig, end) = Rig::print_low_on_a_thread();
    *lock(&rig.env.dialog.form_answer) = Some(FormValues::default().with("answer", FormValue::Choice(1)));

    rig.env.settle();

    end.recv_timeout(TIMEOUT).expect("the worker ended");
    assert_eq!(lock(&rig.env.dialog.forms).len(), 1);
    assert_eq!(rig.fakes.device(), ["start", "page", "finish"]);
    assert_eq!(rig.env.vm.status_text(), "Sent 1 page to the printer.");
}

#[test]
fn escape_ends_the_wait_of_a_job_for_its_answer() {
    let (mut rig, end) = Rig::print_low_on_a_thread();
    // The page number and then the question; nothing is pumped, so the worker is left without an answer.
    let deadline = Instant::now() + TIMEOUT;
    while rig.env.inbox.len() < 2 {
        assert!(Instant::now() < deadline, "no question");
        std::thread::yield_now();
    }

    assert!(rig.env.vm.cancel_features());

    end.recv_timeout(TIMEOUT).expect("the worker ended");
    rig.env.settle();
    assert!(lock(&rig.env.dialog.forms).is_empty());
    assert_eq!(rig.fakes.device(), ["abort"]);
    assert_eq!(rig.env.vm.status_text(), "Printing cancelled.");
}

struct Edits;

impl EditSource for Edits {
    fn lookup(&self, _photo: &str) -> EditAnswer {
        EditAnswer::Unchanged
    }

    fn reset(&self) {}

    fn open(&self, _photo: &str) -> Result<EditHandle, String> {
        Ok(EditHandle {
            recipe: EditRecipe::default(),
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

#[test]
fn a_slider_value_not_yet_saved_is_printed() {
    let mut env = MainEnv::new();
    let renderer: ToneRenderer = Arc::new(|_: &PlatformImage, look: &EditLook, _: RenderScale, _: &CancelToken| {
        Ok::<_, LookError>(Some(PlatformImage::Opaque(Arc::new(look.tone))))
    });
    env.vm.set_develop(Arc::new(Edits), renderer);
    env.vm
        .set_edit_delay(Arc::new(|_: Duration, cancel: &CancelToken| !cancel.is_canceled()));
    let mut rig = Rig::over(env);
    rig.env.vm.toggle_edit_mode();
    rig.env.settle();
    rig.env.settle_until("the edit renders", |env| {
        !env.vm.presenter().is_developing() && env.vm.is_idle()
    });

    rig.env.vm.edit_adjust(1, false);
    rig.print(&|_| {});
    rig.env.settle();

    let expected = EditLook::of(&EditRecipe {
        exposure: 10,
        ..EditRecipe::default()
    });
    assert_eq!(lock(&rig.fakes.pictures.asked)[0].0.held, Some(expected));
}
