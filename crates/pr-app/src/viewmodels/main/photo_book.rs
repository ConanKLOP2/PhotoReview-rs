//! Rust-only, no C# counterpart: photo books. Its state, events and hooks; `features` calls them.
//!
//! A book is one PDF file: a cover with the title, then the photos in list order on the pages `templates::assign`
//! gives. It is made by the job of printing (`coordinators::print`) with a page plan of its own, so the question
//! about problem photos, the cancel and the publishing as a new file are those of printing. The options are the
//! object `book` of `output-settings.json`, read and written on workers.

use std::cell::RefCell;
use std::fmt;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::sync::mpsc;

use pr_core::abstractions::{FormField, FormFieldKind, FormLogic, FormState, FormValue, FormValues};
use pr_core::catalog::types::is_video_path;
use pr_core::library::json_store::JsonStore;
use pr_core::output::layout::{Fit, Layout, Margins, Page, PageSpec, PaperSize, Rect, TextAlign, TextRole, TextSlot};
use pr_core::output::templates::{BookPage, BookStyle, Template, assign, compose};
use pr_core::sync::CancelToken;
use pr_core::text::dotnet_path::get_file_name;
use pr_core::text::eq_ignore_case;
use serde_json::{Map, Value};

use super::features::FeatureEvent;
use super::selection::pictures_only;
use super::state::{ChangeSet, MainEvent, MainViewModel};
use crate::coordinators::print::{
    CaptionSource, CaptionWanted, Decision, PagePlan, PdfJob, PhotoProblem, PlannedPage, PrintBackend, PrintReport,
    PrintStop, QuestionForm, pdf_stem, picture_side, run_pdf,
};
use crate::coordinators::reduced_picture::PhotoToPrint;
use crate::coordinators::zoom_detail::catch_job;
use crate::input::feature_keys::FeatureKey;
use crate::localization::{book_texts as texts, print_texts, video_texts};
use crate::menus::model::{MenuItemKind, MenuItemModel};

const OPEN_ID: &str = "Feature.File.PhotoBook.Open";
const CANCEL_ID: &str = "Feature.PhotoBook.Cancel";
const WORKER: &str = "photo-book";
/// The most photos of one book.
const MAX_PHOTOS: usize = 500;
const TITLE_UNITS: usize = 100;
const PAPERS: [PaperSize; 4] = [PaperSize::A4, PaperSize::A5, PaperSize::Square20, PaperSize::Square30];
const STYLES: [(BookStyle, &str); 4] = [
    (BookStyle::Mixed, "mixed"),
    (BookStyle::One, "one"),
    (BookStyle::Two, "two"),
    (BookStyle::Four, "four"),
];
/// The resolutions, each with the megabytes a page is assumed to take.
const DPI: [(u32, usize); 2] = [(200, 1), (300, 2)];
const MARGIN_MM: f64 = 10.0;
const GUTTER_MM: f64 = 4.0;
const CAPTION_PT: f64 = 8.0;
/// One caption line, as the layout reserves it (1.2 times the size).
const CAPTION_LINE_MM: f64 = CAPTION_PT * 25.4 / 72.0 * 1.2;

const PAPER: &str = "paper";
const ORIENTATION: &str = "orientation";
const STYLE: &str = "style";
const TITLE: &str = "title";
const COVER: &str = "cover";
const CAPTIONS: &str = "captions";
const NUMBERS: &str = "pageNumbers";
const RESOLUTION: &str = "dpi";
const FOLDER: &str = "folder";
const NAME: &str = "name";
const INFO: &str = "info";
const HELP: &str = "help";

/// The object `book` of `output-settings.json`.
#[derive(Debug, Clone, PartialEq, Eq)]
struct BookSettings {
    paper: PaperSize,
    landscape: bool,
    style: BookStyle,
    /// The cover shows the photo on screen, else the first one.
    cover_current: bool,
    captions: bool,
    numbers: bool,
    dpi: u32,
    /// Where the last book went; empty: beside the first photo.
    folder: String,
}

impl Default for BookSettings {
    fn default() -> Self {
        Self {
            paper: PaperSize::A4,
            landscape: false,
            style: BookStyle::Mixed,
            cover_current: false,
            captions: false,
            numbers: true,
            dpi: DPI[1].0,
            folder: String::new(),
        }
    }
}

impl BookSettings {
    /// A missing or wrong field takes its default.
    fn from_fields(fields: &Map<String, Value>) -> Self {
        let default = Self::default();
        let book = fields.get("book").and_then(Value::as_object);
        let field = |name: &str| book.and_then(|book| book.get(name));
        let flag = |name: &str, default: bool| field(name).and_then(Value::as_bool).unwrap_or(default);
        let text = |name: &str| field(name).and_then(Value::as_str);
        let dpi = field("dpi").and_then(Value::as_u64);
        Self {
            paper: text("paper")
                .and_then(|name| PAPERS.into_iter().find(|paper| paper.name() == name))
                .unwrap_or(default.paper),
            landscape: flag("landscape", default.landscape),
            style: text("style")
                .and_then(|name| STYLES.into_iter().find(|(_, known)| *known == name))
                .map_or(default.style, |(style, _)| style),
            cover_current: flag("coverCurrent", default.cover_current),
            captions: flag("captions", default.captions),
            numbers: flag("pageNumbers", default.numbers),
            dpi: DPI
                .into_iter()
                .map(|(known, _)| known)
                .find(|&known| Some(u64::from(known)) == dpi)
                .unwrap_or(default.dpi),
            folder: text("folder").map_or_else(String::new, str::to_owned),
        }
    }

    /// Fields it does not know stay.
    fn write_fields(&self, fields: &mut Map<String, Value>) {
        let mut book = fields
            .get("book")
            .and_then(Value::as_object)
            .cloned()
            .unwrap_or_default();
        for (name, value) in [
            ("paper", Value::from(self.paper.name())),
            ("landscape", self.landscape.into()),
            ("style", STYLES[style_index(self.style)].1.into()),
            ("coverCurrent", self.cover_current.into()),
            ("captions", self.captions.into()),
            ("pageNumbers", self.numbers.into()),
            ("dpi", self.dpi.into()),
            ("folder", self.folder.clone().into()),
        ] {
            book.insert(name.to_owned(), value);
        }
        fields.insert("book".to_owned(), Value::Object(book));
    }

    fn spec(&self) -> PageSpec {
        PageSpec {
            landscape: self.landscape,
            margins: Margins::all(MARGIN_MM),
            gutter: GUTTER_MM,
            ..PageSpec::new(self.paper)
        }
    }
}

fn style_index(style: BookStyle) -> usize {
    STYLES.iter().position(|&(known, _)| known == style).unwrap_or(0)
}

/// The pages after the cover. `Mixed` depends on the shapes of the photos, which are not read for the form: it takes
/// its pattern for landscapes, three photos on two pages.
fn content_pages(style: BookStyle, photos: usize) -> usize {
    match style {
        BookStyle::One => photos,
        BookStyle::Two => photos.div_ceil(2),
        BookStyle::Four => assign(&vec![1.0; photos], style).len(),
        BookStyle::Mixed => photos.saturating_mul(2).div_ceil(3),
    }
}

/// The pages of one book. The first photo of the job is the cover.
struct BookPlan {
    spec: PageSpec,
    style: BookStyle,
    title: String,
    captions: bool,
    numbers: bool,
    /// The cover photo is on no other page.
    cover_counted: bool,
    /// The photos after the cover.
    photos: usize,
    cover_done: bool,
    /// The shapes seen so far of the photos after the cover.
    seen: Vec<f64>,
    /// Pages planned after the cover.
    planned: usize,
}

impl BookPlan {
    fn compose_one(
        &self,
        template: Template,
        take: usize,
        aspects: &[f64],
        counted: bool,
    ) -> Result<PlannedPage, PrintStop> {
        let broken = || PrintStop::Failed("the page cannot be laid out".to_owned());
        let shapes = aspects.get(..take).ok_or_else(broken)?;
        let local = [BookPage {
            template,
            photos: (0..take).collect(),
        }];
        let mut page = compose(&self.spec, shapes, &local)
            .map_err(|error| PrintStop::Failed(error.to_string()))?
            .pop()
            .ok_or_else(broken)?;
        if self.captions && template != Template::Cover {
            add_captions(&mut page);
        }
        Ok(PlannedPage {
            page: Some(page),
            take,
            counted,
            // The title would be lost with the cover picture.
            keep_without_photos: template == Template::Cover && !self.title.is_empty(),
        })
    }
}

/// Makes room for one line under each picture, inside the place the layout gave it.
fn add_captions(page: &mut Page) {
    for slot in &mut page.images {
        let place = slot.rect;
        let line = CAPTION_LINE_MM.min(place.h / 2.0);
        let height = place.h - line;
        let width = place.w * height / place.h;
        slot.rect = Rect {
            x: place.x + (place.w - width) / 2.0,
            y: place.y,
            w: width,
            h: height,
        };
        page.texts.push(TextSlot {
            rect: Rect {
                y: place.y + height,
                h: line,
                ..place
            },
            role: TextRole::Caption(slot.photo),
            size_pt: CAPTION_PT,
            align: TextAlign::Center,
        });
    }
}

impl PagePlan for BookPlan {
    fn side(&self, dpi: u32) -> Result<i32, PrintStop> {
        let whole = Layout::Single {
            fit: Fit::Fit,
            turn_to_page: false,
        };
        picture_side(&self.spec, whole, dpi).map_err(|error| PrintStop::Failed(error.to_string()))
    }

    fn total(&self) -> usize {
        content_pages(self.style, self.photos).saturating_add(1)
    }

    fn lookahead(&self) -> usize {
        match self.style {
            _ if !self.cover_done => 1,
            BookStyle::One => 1,
            BookStyle::Mixed | BookStyle::Two => 2,
            BookStyle::Four => 4,
        }
    }

    fn page(&mut self, next: usize, aspects: &[f64]) -> Result<PlannedPage, PrintStop> {
        let Some(start) = next.checked_sub(1) else {
            self.cover_done = true;
            return self.compose_one(Template::Cover, 1, aspects, self.cover_counted);
        };
        for (offset, &aspect) in aspects.iter().enumerate() {
            if start + offset >= self.seen.len() {
                self.seen.push(aspect);
            }
        }
        // A page depends on no photo past those looked ahead at, so it is the same as with all of them known.
        let pages = assign(&self.seen, self.style);
        let Some(page) = pages.get(self.planned) else {
            return Err(PrintStop::Failed("the page cannot be laid out".to_owned()));
        };
        self.planned += 1;
        self.compose_one(page.template, page.photos.len(), aspects, true)
    }

    /// The title of the photo, else its description, else its file name.
    fn captions(&self, source: &dyn CaptionSource, photos: &[PhotoToPrint]) -> Vec<String> {
        if !self.captions {
            return Vec::new();
        }
        let wanted = CaptionWanted {
            date: false,
            title: true,
            text: true,
        };
        photos
            .iter()
            .map(|photo| {
                let facts = source.facts(&photo.path, wanted);
                [facts.title, facts.text]
                    .into_iter()
                    .flatten()
                    .map(|text| text.split_whitespace().collect::<Vec<_>>().join(" "))
                    .find(|text| !text.is_empty())
                    .unwrap_or_else(|| get_file_name(&photo.path).to_owned())
            })
            .collect()
    }

    fn text(&self, role: TextRole, number: usize) -> Option<String> {
        match role {
            TextRole::Title => Some(self.title.clone()).filter(|title| !title.is_empty()),
            TextRole::PageNumber => self.numbers.then(|| number.to_string()),
            TextRole::Caption(_) => None,
        }
    }
}

/// The option form of one "Photo book..." command.
struct BookForm {
    code: String,
    settings: BookSettings,
    title: String,
    /// The folder offered when none is remembered.
    folder: String,
    photos: usize,
    /// A photo is on screen to be the cover.
    has_current: bool,
}

impl BookForm {
    fn read(&self, values: &FormValues) -> BookSettings {
        let base = &self.settings;
        BookSettings {
            paper: values
                .choice(PAPER)
                .and_then(|index| PAPERS.get(index).copied())
                .unwrap_or(base.paper),
            landscape: values.choice(ORIENTATION).map_or(base.landscape, |index| index == 1),
            style: values
                .choice(STYLE)
                .and_then(|index| STYLES.get(index))
                .map_or(base.style, |&(style, _)| style),
            cover_current: values.choice(COVER).map_or(base.cover_current, |index| index == 1),
            captions: values.check(CAPTIONS).unwrap_or(base.captions),
            numbers: values.check(NUMBERS).unwrap_or(base.numbers),
            dpi: values
                .choice(RESOLUTION)
                .and_then(|index| DPI.get(index))
                .map_or(base.dpi, |&(dpi, _)| dpi),
            folder: values.text(FOLDER).map_or_else(|| base.folder.clone(), str::to_owned),
        }
    }
}

impl FormLogic for BookForm {
    fn fields(&self) -> Vec<FormField> {
        let code = self.code.as_str();
        let field = |id, label, kind| FormField {
            id,
            label,
            kind,
            tab_group: String::new(),
        };
        let choice = |items: Vec<String>| FormFieldKind::Choice { items };
        let resolutions = DPI.iter().map(|(dpi, _)| format!("{dpi} dpi")).collect();
        vec![
            field(PAPER, texts::paper(code), choice(texts::papers(code))),
            field(
                ORIENTATION,
                print_texts::orientation(code),
                choice(print_texts::orientations(code)),
            ),
            field(STYLE, texts::style(code), choice(texts::styles(code))),
            field(
                TITLE,
                texts::title_field(code),
                FormFieldKind::Text { max: TITLE_UNITS },
            ),
            field(COVER, texts::cover(code), choice(texts::covers(code))),
            field(CAPTIONS, texts::captions(code), FormFieldKind::Check),
            field(NUMBERS, texts::page_numbers(code), FormFieldKind::Check),
            field(RESOLUTION, texts::dpi(code), choice(resolutions)),
            field(FOLDER, print_texts::folder(code), FormFieldKind::Folder),
            field(
                NAME,
                print_texts::file_name(code),
                FormFieldKind::Text { max: TITLE_UNITS },
            ),
            field(INFO, String::new(), FormFieldKind::Note),
            field(HELP, texts::help(code), FormFieldKind::Note),
        ]
    }

    fn initial(&self) -> FormValues {
        let settings = &self.settings;
        let index = |at: bool| FormValue::Choice(usize::from(at));
        let paper = PAPERS.iter().position(|&paper| paper == settings.paper);
        let dpi = DPI.iter().position(|&(dpi, _)| dpi == settings.dpi);
        let folder = if settings.folder.is_empty() {
            self.folder.clone()
        } else {
            settings.folder.clone()
        };
        FormValues::default()
            .with(PAPER, FormValue::Choice(paper.unwrap_or(0)))
            .with(ORIENTATION, index(settings.landscape))
            .with(STYLE, FormValue::Choice(style_index(settings.style)))
            .with(TITLE, FormValue::Text(self.title.clone()))
            .with(COVER, index(settings.cover_current && self.has_current))
            .with(CAPTIONS, FormValue::Check(settings.captions))
            .with(NUMBERS, FormValue::Check(settings.numbers))
            .with(RESOLUTION, FormValue::Choice(dpi.unwrap_or(0)))
            .with(FOLDER, FormValue::Text(folder))
            .with(NAME, FormValue::Text(texts::default_name(&self.code)))
    }

    fn state(&self, values: &FormValues) -> FormState {
        let code = self.code.as_str();
        let settings = self.read(values);
        let mut disabled: Vec<&'static str> = Vec::new();
        if matches!(settings.paper, PaperSize::Square20 | PaperSize::Square30) {
            disabled.push(ORIENTATION);
        }
        if !self.has_current {
            disabled.push(COVER);
        }
        let pages = content_pages(settings.style, self.photos).saturating_add(1);
        let per_page = DPI
            .iter()
            .find(|(dpi, _)| *dpi == settings.dpi)
            .map_or(DPI[1].1, |&(_, megabytes)| megabytes);
        let megabytes = pages.saturating_mul(per_page);
        let info = texts::estimate(code, pages, megabytes, settings.style == BookStyle::Mixed);
        let error = if values.text(FOLDER).unwrap_or_default().is_empty() {
            Some(print_texts::folder_missing(code))
        } else {
            pdf_stem(values.text(NAME).unwrap_or_default())
                .is_none()
                .then(|| print_texts::name_invalid(code))
        };
        FormState {
            disabled,
            notes: vec![(INFO, info)],
            items: Vec::new(),
            error,
        }
    }

    fn accept_label(&self) -> String {
        texts::accept(&self.code)
    }
}

/// The command from the menu until the settings are read.
struct Pending {
    ticket: u64,
    epoch: i64,
    list: i32,
    selected: Vec<String>,
    /// The photo on screen.
    current: Option<String>,
}

struct Running {
    ticket: u64,
    cancel: CancelToken,
    dpi: u32,
    /// Where the worker waits for the answer; taking it ends the wait.
    answer: RefCell<Option<mpsc::Sender<Option<Decision>>>>,
    /// Videos left out of the book.
    videos: usize,
}

#[derive(Default)]
pub(super) struct PhotoBookState {
    /// `output-settings.json`.
    store: Option<Arc<JsonStore>>,
    /// The largest PDF file written.
    limit: u64,
    pending: Option<Pending>,
    running: Option<Running>,
    ticket: u64,
}

impl fmt::Debug for PhotoBookState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PhotoBookState")
            .field("connected", &self.store.is_some())
            .field("running", &self.running.is_some())
            .finish_non_exhaustive()
    }
}

/// The settings as read, opaque outside this module.
#[derive(Debug)]
pub struct BookLoaded(BookSettings);

/// What a worker of this feature answered.
#[derive(Debug)]
pub enum PhotoBookEvent {
    Loaded {
        ticket: u64,
        settings: BookLoaded,
    },
    Page {
        ticket: u64,
        page: usize,
        total: usize,
    },
    Question {
        ticket: u64,
        problems: Vec<PhotoProblem>,
    },
    Done {
        ticket: u64,
        result: Result<PrintReport, PrintStop>,
        /// The file would have passed its size limit.
        full: bool,
    },
}

/// What the worker of a book takes along.
struct Work {
    backend: PrintBackend,
    photos: Vec<PhotoToPrint>,
    plan: BookPlan,
    sheet: Rect,
    dpi: u32,
    folder: PathBuf,
    stem: String,
    limit: u64,
}

fn repaint() -> ChangeSet {
    ChangeSet {
        features: true,
        ..ChangeSet::default()
    }
}

fn menu_item(id: &str, text: String) -> MenuItemModel {
    MenuItemModel {
        id: id.to_owned(),
        kind: MenuItemKind::Command,
        automation_name: Some(text.clone()),
        text,
        shortcut_text: None,
        is_enabled: true,
        is_checked: false,
        children: Vec::new(),
    }
}

impl MainViewModel {
    /// Gives photo books `output-settings.json` and the largest file they write; the rest they share with printing.
    pub fn set_photo_book(&mut self, store: Arc<JsonStore>, limit: u64) {
        self.features.photo_book.store = Some(store);
        self.features.photo_book.limit = limit;
    }

    pub(super) fn photo_book_idle(&self) -> bool {
        self.features.photo_book.pending.is_none() && self.features.photo_book.running.is_none()
    }

    /// A job runs that no other heavy job may run beside.
    pub(super) fn photo_book_heavy(&self) -> bool {
        self.features.photo_book.running.is_some()
    }

    /// Cancels the heavy job because the window closes; `photo_book_heavy` stays true until it has cleaned up.
    pub(super) fn photo_book_stop_job(&self) {
        if let Some(running) = &self.features.photo_book.running {
            running.cancel.cancel();
            running.answer.borrow_mut().take();
        }
    }

    pub(super) fn photo_book_menu(&self) -> Vec<MenuItemModel> {
        let state = &self.features.photo_book;
        if state.store.is_none() || self.print_backend().is_none() {
            return Vec::new();
        }
        if state.running.is_some() {
            vec![menu_item(CANCEL_ID, texts::menu_cancel(&self.language()))]
        } else if self.has_images() {
            vec![menu_item(OPEN_ID, texts::menu_create(&self.language()))]
        } else {
            Vec::new()
        }
    }

    pub(super) fn photo_book_action(&mut self, id: &str) -> ChangeSet {
        match id {
            OPEN_ID => self.photo_book_start(),
            CANCEL_ID => {
                self.photo_book_cancel();
                repaint()
            }
            _ => ChangeSet::default(),
        }
    }

    pub(super) fn photo_book_takes(&self, _key: FeatureKey) -> bool {
        false
    }

    pub(super) fn photo_book_key(&mut self, _key: FeatureKey) -> ChangeSet {
        ChangeSet::default()
    }

    pub(super) fn photo_book_event(&mut self, event: PhotoBookEvent) -> ChangeSet {
        match event {
            PhotoBookEvent::Loaded { ticket, settings } => self.photo_book_ask(ticket, settings.0),
            PhotoBookEvent::Page { ticket, page, total } => {
                if !self.photo_book_runs(ticket) {
                    return ChangeSet::default();
                }
                let text = texts::progress(&self.language(), page, total);
                self.set_status_text(&text)
            }
            PhotoBookEvent::Question { ticket, problems } => self.ask_about_photo_book(ticket, problems),
            PhotoBookEvent::Done { ticket, result, full } => self.finish_photo_book(ticket, result, full),
        }
    }

    pub(super) fn photo_book_pumped(&mut self) -> ChangeSet {
        ChangeSet::default()
    }

    /// A job keeps the photos it took; only a command not answered yet is dropped.
    pub(super) fn photo_book_source_left(&mut self) {
        self.features.photo_book.pending = None;
    }

    pub(super) fn photo_book_close(&mut self) {
        self.features.photo_book.pending = None;
        self.photo_book_stop_job();
    }

    /// Esc: true when this call stopped something.
    pub(super) fn photo_book_cancel(&mut self) -> bool {
        if self.features.photo_book.pending.take().is_some() {
            return true;
        }
        let running = self.features.photo_book.running.as_ref();
        if running.is_none_or(|running| running.cancel.is_canceled()) {
            return false;
        }
        self.photo_book_stop_job();
        true
    }

    /// The job `ticket` runs and was not cancelled.
    fn photo_book_runs(&self, ticket: u64) -> bool {
        let running = self.features.photo_book.running.as_ref();
        running.is_some_and(|running| running.ticket == ticket && !running.cancel.is_canceled())
    }

    /// Something is under way that a book must not start beside.
    fn photo_book_refused(&self) -> bool {
        self.other_heavy_job() || self.batch_running() || self.selection_export_waits()
    }

    fn photo_book_start(&mut self) -> ChangeSet {
        // No dialog over a window that is closing.
        if self.is_closed || self.close_deferred.get() || !self.has_images() {
            return ChangeSet::default();
        }
        if self.features.photo_book.pending.is_some() || self.print_backend().is_none() {
            return ChangeSet::default();
        }
        let Some(store) = self.features.photo_book.store.clone() else {
            return ChangeSet::default();
        };
        if self.photo_book_refused() {
            return self.show_operation_busy();
        }
        // Keys wait to move on: the photo on screen is not certainly the one meant.
        if !self.deferred.is_empty() {
            return self.show_action_not_run();
        }
        self.features.photo_book.ticket = self.features.photo_book.ticket.wrapping_add(1);
        let ticket = self.features.photo_book.ticket;
        self.features.photo_book.pending = Some(Pending {
            ticket,
            epoch: self.folder_load_epoch,
            list: self.catalog.structural_version(),
            selected: self.selected_photos(),
            current: self.export_source().filter(|path| !is_video_path(path)),
        });
        let inbox = self.inbox.clone();
        self.runner.run(
            WORKER,
            Box::new(move || {
                // Without a file nothing is locked or created; a damaged or newer one gives the defaults.
                let fields =
                    catch_job(|| store.exists().then(|| store.read().ok()).flatten(), |_| None).unwrap_or_default();
                let settings = BookLoaded(BookSettings::from_fields(&fields));
                let event = PhotoBookEvent::Loaded { ticket, settings };
                inbox.send(MainEvent::Feature(FeatureEvent::PhotoBook(event)));
            }),
        );
        repaint()
    }

    /// Asks which photos when that is not said, shows the form and starts the job. Every dialog runs a nested message
    /// loop, so everything is checked again after it.
    fn photo_book_ask(&mut self, ticket: u64, settings: BookSettings) -> ChangeSet {
        let Some(pending) = self
            .features
            .photo_book
            .pending
            .take_if(|pending| pending.ticket == ticket)
        else {
            return ChangeSet::default();
        };
        let code = self.language();
        let folder_before = self.clock.current_folder();
        let unchanged = |vm: &Self| {
            !vm.is_closed
                && !vm.close_deferred.get()
                && vm.clock.current_folder() == folder_before
                && vm.batch_set_unchanged(pending.epoch, pending.list, &pending.selected)
        };
        if !unchanged(self) {
            return self.set_failure_status(&texts::list_changed(&code));
        }
        if self.photo_book_refused() || !self.deferred.is_empty() {
            return self.show_operation_busy();
        }
        let (mut entries, videos) = pictures_only(if pending.selected.is_empty() {
            self.catalog.paths().to_vec()
        } else {
            pending.selected.clone()
        });
        if entries.is_empty() && videos > 0 {
            return self.show_videos_skipped(videos);
        }
        // A slideshow ends before a dialog covers it.
        let mut changes = self.slideshow_interrupt();
        let question = if entries.len() > MAX_PHOTOS {
            Some(texts::confirm_first(&code, entries.len(), MAX_PHOTOS))
        } else {
            pending
                .selected
                .is_empty()
                .then(|| texts::confirm_all(&code, entries.len()))
        };
        let title = texts::title(&code);
        if question.is_some_and(|question| !self.dialog_service.show_confirmation(&title, &question)) {
            changes.merge(repaint());
            return changes;
        }
        entries.truncate(MAX_PHOTOS);
        if !unchanged(self) {
            changes.merge(self.set_failure_status(&texts::list_changed(&code)));
            return changes;
        }
        let parent = entries.first().and_then(|path| Path::new(path).parent());
        let folder = parent.map(|folder| folder.to_string_lossy().into_owned());
        let folder_name = parent
            .and_then(Path::file_name)
            .map(|name| name.to_string_lossy().into_owned());
        let form = Rc::new(BookForm {
            code: code.clone(),
            settings,
            title: folder_name.unwrap_or_default(),
            folder: folder.unwrap_or_default(),
            photos: entries.len(),
            has_current: pending.current.is_some(),
        });
        let logic: Rc<dyn FormLogic> = Rc::<BookForm>::clone(&form);
        let Some(values) = self.dialog_service.show_form(&title, logic) else {
            changes.merge(repaint());
            return changes;
        };
        if !unchanged(self) {
            changes.merge(self.set_failure_status(&texts::list_changed(&code)));
        } else if self.photo_book_refused() || !self.deferred.is_empty() {
            changes.merge(self.show_operation_busy());
        } else {
            changes.merge(self.photo_book_run(ticket, &entries, videos, pending.current, &form, &values));
        }
        changes
    }

    fn photo_book_run(
        &mut self,
        ticket: u64,
        entries: &[String],
        videos: usize,
        current: Option<String>,
        form: &BookForm,
        values: &FormValues,
    ) -> ChangeSet {
        let settings = form.read(values);
        let (Some(backend), Some(store), Some(stem)) = (
            self.print_backend(),
            self.features.photo_book.store.clone(),
            pdf_stem(values.text(NAME).unwrap_or_default()),
        ) else {
            return ChangeSet::default();
        };
        if settings.folder.is_empty() {
            return ChangeSet::default();
        }
        let title = values.text(TITLE).unwrap_or_default().trim().to_owned();
        let entry_shown = self.catalog.current().map(|entry| entry.path().to_owned());
        let shown = self.presented_path_of_current_entry();
        let photo = |path: String| PhotoToPrint {
            held: self.held_look(&path),
            path,
        };
        let content: Vec<PhotoToPrint> = entries
            .iter()
            .map(|entry| {
                // Of the current capture pair, the member on screen.
                let is_current = entry_shown.as_deref().is_some_and(|path| eq_ignore_case(path, entry));
                photo(shown.clone().filter(|_| is_current).unwrap_or_else(|| entry.clone()))
            })
            .collect();
        let chosen = current.filter(|_| settings.cover_current).map(photo);
        let Some(cover) = chosen.or_else(|| content.first().cloned()) else {
            return ChangeSet::default();
        };
        let spec = settings.spec();
        let sheet = match spec.sheet() {
            Ok(sheet) => sheet,
            Err(error) => return self.show_photo_book_failure(&error.to_string()),
        };
        let plan = BookPlan {
            spec,
            style: settings.style,
            title: title.clone(),
            captions: settings.captions,
            numbers: settings.numbers,
            cover_counted: !content.contains(&cover),
            photos: content.len(),
            cover_done: false,
            seen: Vec::with_capacity(content.len()),
            planned: 0,
        };
        let total = plan.total();
        let mut photos = Vec::with_capacity(content.len() + 1);
        photos.push(cover);
        photos.extend(content);
        let mut work = Work {
            backend,
            photos,
            plan,
            sheet,
            dpi: settings.dpi,
            folder: PathBuf::from(&settings.folder),
            stem,
            limit: self.features.photo_book.limit,
        };
        // The pictures are decoded anew: the memory is needed.
        self.presenter.release_raw_sensor();
        self.end_ai_worker();
        let cancel = CancelToken::new();
        let (answer, answers) = mpsc::channel();
        self.features.photo_book.running = Some(Running {
            ticket,
            cancel: cancel.clone(),
            dpi: settings.dpi,
            answer: RefCell::new(Some(answer)),
            videos,
        });
        let inbox = self.inbox.clone();
        let log = Arc::clone(&self.log);
        let window_thread = std::thread::current().id();
        self.runner.run(
            WORKER,
            Box::new(move || {
                let send = |event| inbox.send(MainEvent::Feature(FeatureEvent::PhotoBook(event)));
                let saved = store.update(|fields| {
                    settings.write_fields(fields);
                    Ok(true)
                });
                if let Err(error) = saved {
                    log.info(&format!("The photo book settings were not saved: {error}"));
                }
                let mut full = false;
                let result = catch_job(
                    || {
                        let job = PdfJob {
                            photos: &work.photos,
                            sheet: work.sheet,
                            dpi: work.dpi,
                            folder: &work.folder,
                            stem: &work.stem,
                            title: if title.is_empty() { &work.stem } else { &title },
                            limit: work.limit,
                        };
                        run_pdf(
                            &job,
                            &mut work.plan,
                            &work.backend,
                            &cancel,
                            &|page, total| send(PhotoBookEvent::Page { ticket, page, total }),
                            &mut |problems| {
                                // A job run on the window's own thread (no worker could start) cannot be answered.
                                if std::thread::current().id() == window_thread {
                                    return None;
                                }
                                send(PhotoBookEvent::Question { ticket, problems });
                                answers.recv().ok().flatten()
                            },
                            &mut full,
                        )
                    },
                    |text| Err(PrintStop::Failed(text)),
                );
                send(PhotoBookEvent::Done { ticket, result, full });
            }),
        );
        let code = self.language();
        let mut changes = self.set_status_text(&texts::progress(&code, 1, total));
        changes.merge(repaint());
        changes
    }

    fn ask_about_photo_book(&mut self, ticket: u64, problems: Vec<PhotoProblem>) -> ChangeSet {
        if !self.photo_book_runs(ticket) {
            return ChangeSet::default();
        }
        let code = self.language();
        let changes = self.slideshow_interrupt();
        let form = QuestionForm {
            language: code.clone(),
            problems,
        };
        let answer = self
            .dialog_service
            .show_form(&print_texts::question_title(&code), Rc::new(form))
            .map(|values| QuestionForm::decision(&values));
        // The window may have closed or Esc stopped the job while the question was open.
        let running = self.features.photo_book.running.as_ref();
        if let Some(running) = running.filter(|running| running.ticket == ticket) {
            if answer.is_none() {
                running.cancel.cancel();
            }
            if let Some(sender) = running.answer.borrow().as_ref() {
                // A worker that is gone takes no answer.
                let _ = sender.send(answer);
            }
        }
        changes
    }

    fn finish_photo_book(&mut self, ticket: u64, result: Result<PrintReport, PrintStop>, full: bool) -> ChangeSet {
        let Some(running) = self
            .features
            .photo_book
            .running
            .take_if(|running| running.ticket == ticket)
        else {
            return ChangeSet::default();
        };
        let code = self.language();
        let mut changes = match result {
            Ok(report) => match &report.file {
                Some(file) => {
                    let file = file.to_string_lossy();
                    let mut text = print_texts::saved(&code, get_file_name(&file), report.left_out);
                    if running.videos > 0 {
                        text.push(' ');
                        text.push_str(&video_texts::videos_skipped(&code, running.videos));
                    }
                    self.set_status_text(&text)
                }
                None => self.set_failure_status(&texts::nothing_made(&code)),
            },
            Err(PrintStop::Cancelled) => self.set_status_text(&texts::cancelled(&code)),
            Err(PrintStop::Failed(_)) if full => self.set_failure_status(&texts::too_large(&code, running.dpi)),
            Err(PrintStop::Failed(detail)) => self.show_photo_book_failure(&detail),
        };
        changes.merge(repaint());
        changes
    }

    fn show_photo_book_failure(&mut self, detail: &str) -> ChangeSet {
        // The detail may name files: it is shown, not logged.
        self.log.error("The photo book failed", None);
        let text = texts::failed(&self.language(), detail);
        self.set_failure_status(&text)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_page_count_follows_the_layout() {
        let counts = |style| [1, 2, 5, 9].map(|photos| content_pages(style, photos));
        assert_eq!(counts(BookStyle::One), [1, 2, 5, 9]);
        assert_eq!(counts(BookStyle::Two), [1, 1, 3, 5]);
        assert_eq!(counts(BookStyle::Four), [1, 1, 2, 3]);
        assert_eq!(counts(BookStyle::Mixed), [1, 2, 4, 6]);
    }

    #[test]
    fn a_caption_takes_its_line_from_the_place_of_the_picture() {
        let spec = BookSettings::default().spec();
        let pages = [BookPage {
            template: Template::One,
            photos: vec![0],
        }];
        let mut page = compose(&spec, &[1.5], &pages).expect("layout").remove(0);
        let before = page.images[0].rect;

        add_captions(&mut page);

        let after = page.images[0].rect;
        let caption = page.texts.last().expect("caption");
        assert_eq!(caption.role, TextRole::Caption(0));
        assert!((after.h - (before.h - CAPTION_LINE_MM)).abs() < 1e-9);
        assert!((after.w / after.h - before.w / before.h).abs() < 1e-9);
        assert!((caption.rect.y - (after.y + after.h)).abs() < 1e-9);
        assert!((caption.rect.y + caption.rect.h - (before.y + before.h)).abs() < 1e-9);
    }

    #[test]
    fn the_settings_round_trip_and_keep_unknown_fields() {
        let settings = BookSettings {
            paper: PaperSize::Square30,
            landscape: true,
            style: BookStyle::Four,
            cover_current: true,
            captions: true,
            numbers: false,
            dpi: 200,
            folder: "out".to_owned(),
        };
        let mut fields = Map::new();
        fields.insert("print".to_owned(), Value::from(1));
        settings.write_fields(&mut fields);
        assert_eq!(fields.get("print"), Some(&Value::from(1)));
        assert_eq!(BookSettings::from_fields(&fields), settings);
        assert_eq!(BookSettings::from_fields(&Map::new()), BookSettings::default());
    }
}
