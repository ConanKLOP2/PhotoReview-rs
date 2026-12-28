//! Rust-only (no C# counterpart): a print job, to a printer or to a PDF file.
//!
//! Here are the options and their form, the seams to Windows, and the worker: one page at a time, the pictures of a
//! page decoded once, arranged with their own shapes, drawn and sent. A photo that fails, is only the preview of a
//! RAW or prints below 150 dpi stops the job with a question before its page is sent. An answer to a question that
//! offered both choices stands for the rest of the job; one that could only leave photos out stands for the photos
//! that cannot be drawn. The printer job starts with the first page, so a cancel before it sends nothing.
//!
//! Which photos a page holds and how it is laid out is a `PagePlan`; a photo book runs the same job with its own.

use std::any::Any;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;

use pr_core::abstractions::{FormField, FormFieldKind, FormLogic, FormState, FormValue, FormValues};
use pr_core::output::layout::{
    Fit, Layout, LayoutError, MAX_CAPTION_LINES, MAX_CONTACT_COLUMNS, MAX_CONTACT_ROWS, Margins, PackagePreset, Page,
    PageSpec, PaperSize, Rect, TextRole, arrange,
};
use pr_core::output::pdf::{MAX_BYTES, PdfError, PdfWriter};
use pr_core::sync::CancelToken;
use pr_core::text::dotnet_path::get_file_name;
use pr_imaging::pixels::PixelBuffer;
use serde_json::{Map, Value};

use super::reduced_picture::{PagePhotoSource, PagePicture, PhotoToPrint, ReducedPictureError};
use crate::localization::print_texts as texts;

/// A printer is never given more than this.
pub const MAX_PRINTER_DPI: u32 = 360;
const PDF_JPEG_QUALITY: i32 = 92;
const PDF_DPI: [u32; 2] = [200, 300];
const MAX_MARGIN_MM: u32 = 50;
const DEFAULT_MARGIN_MM: u32 = 5;
/// A cropped picture needs more pixels than the longest side of its place.
const CROP_ROOM: f64 = 3.0;
/// The problems a question lists by name.
const LISTED_PROBLEMS: usize = 10;
const JOB_TITLE: &str = "PhotoReview";

/// Where the pages go.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Target {
    Printer,
    Pdf,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LayoutKind {
    Single,
    Contact,
    Package,
}

/// The options that are remembered (the object `print` of `output-settings.json`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PrintSettings {
    pub target: Target,
    pub paper: PaperSize,
    pub landscape: bool,
    pub layout: LayoutKind,
    pub columns: u32,
    pub rows: u32,
    pub preset: PackagePreset,
    pub margin_mm: u32,
    pub fill: bool,
    pub turn: bool,
    pub caption_name: bool,
    pub caption_date: bool,
    pub caption_title: bool,
    pub caption_text: bool,
    /// Of a PDF file.
    pub dpi: u32,
    /// Where the last PDF file went; empty: beside the photo.
    pub folder: String,
}

impl Default for PrintSettings {
    fn default() -> Self {
        Self {
            target: Target::Printer,
            paper: PaperSize::A4,
            landscape: false,
            layout: LayoutKind::Single,
            columns: 4,
            rows: 5,
            preset: PackagePreset::TwoOf13x18,
            margin_mm: DEFAULT_MARGIN_MM,
            fill: false,
            turn: true,
            caption_name: true,
            caption_date: false,
            caption_title: false,
            caption_text: false,
            dpi: PDF_DPI[1],
            folder: String::new(),
        }
    }
}

impl PrintSettings {
    /// From the fields of the stored object; a missing or wrong field takes its default.
    pub fn from_fields(fields: &Map<String, Value>) -> Self {
        let default = Self::default();
        let flag = |name: &str, default: bool| fields.get(name).and_then(Value::as_bool).unwrap_or(default);
        let number = |name: &str, min: u32, max: u32, default: u32| {
            fields
                .get(name)
                .and_then(Value::as_u64)
                .and_then(|value| u32::try_from(value).ok())
                .filter(|value| (min..=max).contains(value))
                .unwrap_or(default)
        };
        let text = |name: &str| fields.get(name).and_then(Value::as_str);
        Self {
            target: match text("target") {
                Some("pdf") => Target::Pdf,
                _ => default.target,
            },
            paper: text("paper")
                .and_then(|name| PaperSize::ALL.into_iter().find(|paper| paper.name() == name))
                .unwrap_or(default.paper),
            landscape: flag("landscape", default.landscape),
            layout: match text("layout") {
                Some("contact") => LayoutKind::Contact,
                Some("package") => LayoutKind::Package,
                _ => default.layout,
            },
            columns: number("columns", 1, MAX_CONTACT_COLUMNS, default.columns),
            rows: number("rows", 1, MAX_CONTACT_ROWS, default.rows),
            preset: fields
                .get("preset")
                .and_then(Value::as_u64)
                .and_then(|index| usize::try_from(index).ok())
                .and_then(|index| PackagePreset::ALL.get(index).copied())
                .unwrap_or(default.preset),
            margin_mm: number("marginMm", 0, MAX_MARGIN_MM, default.margin_mm),
            fill: flag("fill", default.fill),
            turn: flag("turn", default.turn),
            caption_name: flag("captionName", default.caption_name),
            caption_date: flag("captionDate", default.caption_date),
            caption_title: flag("captionTitle", default.caption_title),
            caption_text: flag("captionText", default.caption_text),
            dpi: text_dpi(fields).unwrap_or(default.dpi),
            folder: text("folder").map_or_else(String::new, str::to_owned),
        }
    }

    /// Puts the values into the fields of the stored object; fields it does not know stay.
    pub fn write_fields(&self, fields: &mut Map<String, Value>) {
        let target = match self.target {
            Target::Printer => "printer",
            Target::Pdf => "pdf",
        };
        let layout = match self.layout {
            LayoutKind::Single => "single",
            LayoutKind::Contact => "contact",
            LayoutKind::Package => "package",
        };
        let preset = preset_index(self.preset);
        for (name, value) in [
            ("target", Value::from(target)),
            ("paper", self.paper.name().into()),
            ("landscape", self.landscape.into()),
            ("layout", layout.into()),
            ("columns", self.columns.into()),
            ("rows", self.rows.into()),
            ("preset", preset.into()),
            ("marginMm", self.margin_mm.into()),
            ("fill", self.fill.into()),
            ("turn", self.turn.into()),
            ("captionName", self.caption_name.into()),
            ("captionDate", self.caption_date.into()),
            ("captionTitle", self.caption_title.into()),
            ("captionText", self.caption_text.into()),
            ("dpi", self.dpi.into()),
            ("folder", self.folder.clone().into()),
        ] {
            fields.insert(name.to_owned(), value);
        }
    }

    /// What the captions of a contact sheet read from a photo.
    pub fn wanted(&self) -> CaptionWanted {
        let contact = self.layout == LayoutKind::Contact;
        CaptionWanted {
            date: contact && self.caption_date,
            title: contact && self.caption_title,
            text: contact && self.caption_text,
        }
    }

    fn caption_count(&self) -> u32 {
        [
            self.caption_name,
            self.caption_date,
            self.caption_title,
            self.caption_text,
        ]
        .into_iter()
        .map(u32::from)
        .sum()
    }

    pub fn page_layout(&self) -> Layout {
        match self.layout {
            LayoutKind::Single => Layout::Single {
                fit: if self.fill { Fit::Fill } else { Fit::Fit },
                turn_to_page: self.turn,
            },
            LayoutKind::Contact => Layout::Contact {
                columns: self.columns,
                rows: self.rows,
                caption_lines: self.caption_count().min(MAX_CAPTION_LINES),
            },
            LayoutKind::Package => Layout::Package { preset: self.preset },
        }
    }

    /// Photos on one page.
    pub fn per_page(&self) -> usize {
        match self.layout {
            LayoutKind::Contact => {
                let cells = self.columns.clamp(1, MAX_CONTACT_COLUMNS) * self.rows.clamp(1, MAX_CONTACT_ROWS);
                usize::try_from(cells).unwrap_or(1)
            }
            LayoutKind::Single | LayoutKind::Package => 1,
        }
    }
}

fn text_dpi(fields: &Map<String, Value>) -> Option<u32> {
    let value = fields.get("dpi").and_then(Value::as_u64)?;
    PDF_DPI.into_iter().find(|&dpi| u64::from(dpi) == value)
}

fn preset_index(preset: PackagePreset) -> usize {
    PackagePreset::ALL
        .iter()
        .position(|&known| known == preset)
        .unwrap_or(0)
}

/// A printer the user chose in the dialog of Windows.
#[derive(Clone)]
pub struct Printer {
    pub name: String,
    /// The paper as its settings hold it, already turned.
    pub paper_mm: (f64, f64),
    /// Left and top edge the device cannot reach.
    pub offset_mm: (f64, f64),
    pub printable_mm: (f64, f64),
    pub dpi: u32,
    /// What [`Printers::open`] needs; only its maker reads it.
    pub handle: Arc<dyn Any + Send + Sync>,
}

impl std::fmt::Debug for Printer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Printer")
            .field("paper_mm", &self.paper_mm)
            .field("dpi", &self.dpi)
            .finish_non_exhaustive()
    }
}

/// Why a job ended without its pages.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PrintStop {
    Cancelled,
    Failed(String),
}

/// One job on a printer, used on the worker that opened it.
pub trait PrinterJob {
    fn start(&mut self, title: &str) -> Result<(), PrintStop>;
    fn page(&mut self, page: &PixelBuffer) -> Result<(), PrintStop>;
    fn finish(&mut self) -> Result<(), PrintStop>;
    fn abort(&mut self);
}

pub trait Printers: Send + Sync {
    /// Shows the print dialog; `None` when cancelled. Call it on the UI thread.
    fn choose(&self) -> Result<Option<Printer>, String>;
    fn open(&self, printer: &Printer) -> Box<dyn PrinterJob>;
}

/// A PDF file that is being written. Dropping it removes what is left of it.
pub trait PdfFile {
    fn writer(&mut self) -> &mut dyn Write;
    /// Publishes what was written as a new file of `folder`, under the first free name of `names`.
    fn publish(
        self: Box<Self>,
        folder: &Path,
        names: &dyn Fn(u32) -> Option<String>,
        cancel: &CancelToken,
    ) -> Result<PathBuf, PrintStop>;
}

pub trait PdfOutput: Send + Sync {
    fn create(&self) -> io::Result<Box<dyn PdfFile>>;
}

/// What became of one photo of a drawn page.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DrawnPhoto {
    /// Index in the list of the page.
    pub photo: usize,
    pub preview_only: bool,
    pub low_dpi: bool,
    pub failed: Option<ReducedPictureError>,
}

#[derive(Debug)]
pub struct DrawnPage {
    pub pixels: PixelBuffer,
    pub photos: Vec<DrawnPhoto>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DrawError {
    Canceled,
    /// The page is too large above this resolution.
    TooLarge {
        largest_dpi: u32,
    },
    Failed(String),
}

/// Draws pages; call it on a worker.
pub trait PageComposer: Send + Sync {
    fn compose(
        &self,
        sheet: Rect,
        page: &Page,
        dpi: u32,
        pictures: &mut dyn FnMut(usize, i32) -> Result<PagePicture, ReducedPictureError>,
        texts: &dyn Fn(TextRole) -> Option<String>,
        cancel: &CancelToken,
    ) -> Result<DrawnPage, DrawError>;

    fn jpeg(&self, pixels: &PixelBuffer, quality: i32) -> Result<Vec<u8>, String>;
}

/// The parts of a photo a caption can show.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct CaptionWanted {
    pub date: bool,
    pub title: bool,
    pub text: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CaptionFacts {
    pub date: Option<String>,
    pub title: Option<String>,
    pub text: Option<String>,
}

pub trait CaptionSource: Send + Sync {
    /// Reads only what is wanted; a part that cannot be read is absent. Call it on a worker.
    fn facts(&self, photo: &str, wanted: CaptionWanted) -> CaptionFacts;
}

/// What printing needs from the services.
#[derive(Clone)]
pub struct PrintBackend {
    pub pictures: Arc<dyn PagePhotoSource>,
    pub composer: Arc<dyn PageComposer>,
    pub printers: Arc<dyn Printers>,
    pub pdf: Arc<dyn PdfOutput>,
    pub captions: Arc<dyn CaptionSource>,
}

impl std::fmt::Debug for PrintBackend {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PrintBackend").finish_non_exhaustive()
    }
}

/// Where the options are kept. Both calls run on a worker.
pub trait PrintStore: Send + Sync {
    fn load(&self) -> PrintSettings;
    fn save(&self, value: &PrintSettings) -> io::Result<()>;
}

// ---- the form ----

/// The option form of one "Print..." command.
#[derive(Debug, Clone)]
pub struct PrintForm {
    pub language: String,
    /// The options it opens with.
    pub settings: PrintSettings,
    /// The printer chosen in this session.
    pub printer: Option<Printer>,
    /// Photos of a single or package job: the selection, else the current one.
    pub photos: usize,
    /// Photos of a contact sheet: the selection, else the shown list.
    pub sheet_photos: usize,
    /// The PDF folder offered when none is remembered.
    pub folder: String,
}

const OUTPUT: &str = "output";
const ANOTHER: &str = "another";
const PRINTER: &str = "printer";
const PAPER: &str = "paper";
const ORIENTATION: &str = "orientation";
const LAYOUT: &str = "layout";
const COLUMNS: &str = "columns";
const ROWS: &str = "rows";
const PRESET: &str = "preset";
const MARGIN: &str = "margin";
const FIT: &str = "fit";
const TURN: &str = "turn";
const CAPTION_NAME: &str = "captionName";
const CAPTION_DATE: &str = "captionDate";
const CAPTION_TITLE: &str = "captionTitle";
const CAPTION_TEXT: &str = "captionText";
const FOLDER: &str = "folder";
const NAME: &str = "name";
const DPI: &str = "dpi";
const INFO: &str = "info";

/// The name of the PDF file without `.pdf`, `None` when Windows would not take it.
pub fn pdf_stem(typed: &str) -> Option<String> {
    let typed = typed.trim();
    let stem = match typed.len().checked_sub(4).and_then(|at| typed.split_at_checked(at)) {
        Some((stem, extension)) if extension.eq_ignore_ascii_case(".pdf") => stem.trim_end(),
        _ => typed,
    };
    let bad = |c: char| c.is_control() || "\\/:*?\"<>|".contains(c);
    (!stem.is_empty() && !stem.ends_with('.') && !stem.contains(bad)).then(|| stem.to_owned())
}

/// The file name of each attempt to publish.
pub fn pdf_name(stem: &str, attempt: u32) -> String {
    if attempt <= 1 {
        format!("{stem}.pdf")
    } else {
        format!("{stem} ({attempt}).pdf")
    }
}

/// The page of the options on `printer`, else on the paper they name.
pub fn page_spec(settings: &PrintSettings, printer: Option<&Printer>) -> Result<PageSpec, LayoutError> {
    let margins = Margins::all(f64::from(settings.margin_mm));
    let Some(printer) = printer else {
        return Ok(PageSpec {
            landscape: settings.landscape,
            margins,
            ..PageSpec::new(settings.paper)
        });
    };
    let (width, height) = printer.paper_mm;
    let spec = PageSpec {
        width,
        height,
        landscape: false,
        margins,
        ..PageSpec::new(settings.paper)
    };
    spec.within(Rect {
        x: printer.offset_mm.0,
        y: printer.offset_mm.1,
        w: printer.printable_mm.0,
        h: printer.printable_mm.1,
    })
}

/// The longest side the pictures of a page are asked at; never less than a slot needs.
pub fn picture_side(spec: &PageSpec, layout: Layout, dpi: u32) -> Result<i32, LayoutError> {
    let area = spec.content()?;
    let mm = match layout {
        Layout::Single { fit, .. } => {
            let room = if fit == Fit::Fill { CROP_ROOM } else { 1.0 };
            area.w.max(area.h) * room
        }
        Layout::Contact { columns, rows, .. } => {
            (area.w / f64::from(columns.max(1))).max(area.h / f64::from(rows.max(1)))
        }
        Layout::Package { preset } => preset.print_mm().1 * CROP_ROOM,
    };
    // The cast saturates.
    Ok(((mm * f64::from(dpi) / 25.4).ceil() as i32).max(1))
}

fn layout_error(language: &str, error: &LayoutError) -> String {
    match error {
        LayoutError::MarginsTooLarge => texts::margins_too_large(language),
        LayoutError::PackageDoesNotFit { .. } => texts::package_does_not_fit(language),
        LayoutError::BadPage | LayoutError::NoPhotos | LayoutError::BadBookPage => texts::layout_failed(language),
    }
}

impl PrintForm {
    /// The options the values stand for.
    pub fn read(&self, values: &FormValues) -> PrintSettings {
        let base = &self.settings;
        let number = |id: &str, default: u32| {
            values
                .number(id)
                .and_then(|number| u32::try_from(number).ok())
                .unwrap_or(default)
        };
        let check = |id: &str, default: bool| values.check(id).unwrap_or(default);
        let target = match values.choice(OUTPUT) {
            Some(1) => Target::Pdf,
            Some(_) => Target::Printer,
            None => base.target,
        };
        PrintSettings {
            target,
            paper: values
                .choice(PAPER)
                .and_then(|index| PaperSize::ALL.get(index).copied())
                .unwrap_or(base.paper),
            landscape: values.choice(ORIENTATION).map_or(base.landscape, |index| index == 1),
            layout: match values.choice(LAYOUT) {
                Some(0) => LayoutKind::Single,
                Some(1) => LayoutKind::Contact,
                Some(2) => LayoutKind::Package,
                _ => base.layout,
            },
            columns: number(COLUMNS, base.columns),
            rows: number(ROWS, base.rows),
            preset: values
                .choice(PRESET)
                .and_then(|index| PackagePreset::ALL.get(index).copied())
                .unwrap_or(base.preset),
            margin_mm: number(MARGIN, base.margin_mm),
            fill: values.choice(FIT).map_or(base.fill, |index| index == 1),
            turn: check(TURN, base.turn),
            caption_name: check(CAPTION_NAME, base.caption_name),
            caption_date: check(CAPTION_DATE, base.caption_date),
            caption_title: check(CAPTION_TITLE, base.caption_title),
            caption_text: check(CAPTION_TEXT, base.caption_text),
            dpi: values
                .choice(DPI)
                .and_then(|index| PDF_DPI.get(index).copied())
                .unwrap_or(base.dpi),
            // A printer job has no folder: the one offered beside the photo is not remembered.
            folder: match values.text(FOLDER) {
                Some(folder) if target == Target::Pdf => folder.to_owned(),
                _ => base.folder.clone(),
            },
        }
    }

    /// The typed PDF name.
    pub fn name(values: &FormValues) -> Option<String> {
        pdf_stem(values.text(NAME).unwrap_or_default())
    }

    /// The printer dialog is wanted before the job.
    pub fn wants_printer(&self, values: &FormValues) -> bool {
        self.read(values).target == Target::Printer && (self.printer.is_none() || values.check(ANOTHER) == Some(true))
    }

    pub fn page_count(&self, settings: &PrintSettings) -> usize {
        let photos = match settings.layout {
            LayoutKind::Contact => self.sheet_photos,
            LayoutKind::Single | LayoutKind::Package => self.photos,
        };
        photos.div_ceil(settings.per_page())
    }
}

fn field(id: &'static str, label: String, kind: FormFieldKind) -> FormField {
    FormField {
        id,
        label,
        kind,
        tab_group: String::new(),
    }
}

impl FormLogic for PrintForm {
    fn fields(&self) -> Vec<FormField> {
        let code = self.language.as_str();
        let choice = |items: Vec<String>| FormFieldKind::Choice { items };
        let number = |min: u32, max: u32, unit: &str| FormFieldKind::Number {
            min: i64::from(min),
            max: i64::from(max),
            unit: unit.to_owned(),
        };
        let papers = PaperSize::ALL.iter().map(|paper| paper.name().to_owned()).collect();
        let dpi = PDF_DPI.iter().map(|dpi| format!("{dpi} dpi")).collect();
        vec![
            field(OUTPUT, texts::output(code), choice(texts::outputs(code))),
            field(ANOTHER, texts::choose_another(code), FormFieldKind::Check),
            field(PRINTER, String::new(), FormFieldKind::Note),
            field(PAPER, texts::paper(code), choice(papers)),
            field(ORIENTATION, texts::orientation(code), choice(texts::orientations(code))),
            field(LAYOUT, texts::layout(code), choice(texts::layouts(code))),
            field(COLUMNS, texts::columns(code), number(1, MAX_CONTACT_COLUMNS, "")),
            field(ROWS, texts::rows(code), number(1, MAX_CONTACT_ROWS, "")),
            field(PRESET, texts::preset(code), choice(texts::presets(code))),
            field(MARGIN, texts::margin(code), number(0, MAX_MARGIN_MM, "mm")),
            field(FIT, texts::fit(code), choice(texts::fits(code))),
            field(TURN, texts::turn(code), FormFieldKind::Check),
            field(CAPTION_NAME, texts::caption_name(code), FormFieldKind::Check),
            field(CAPTION_DATE, texts::caption_date(code), FormFieldKind::Check),
            field(CAPTION_TITLE, texts::caption_title(code), FormFieldKind::Check),
            field(CAPTION_TEXT, texts::caption_text(code), FormFieldKind::Check),
            field(FOLDER, texts::folder(code), FormFieldKind::Folder),
            field(NAME, texts::file_name(code), FormFieldKind::Text { max: 100 }),
            field(DPI, texts::dpi(code), choice(dpi)),
            field(INFO, String::new(), FormFieldKind::Note),
        ]
    }

    fn initial(&self) -> FormValues {
        let settings = &self.settings;
        let index = |at: bool| FormValue::Choice(usize::from(at));
        let number = |value: u32| FormValue::Number(i64::from(value));
        let paper = PaperSize::ALL.iter().position(|&paper| paper == settings.paper);
        let dpi = PDF_DPI.iter().position(|&dpi| dpi == settings.dpi);
        let layout = match settings.layout {
            LayoutKind::Single => 0,
            LayoutKind::Contact => 1,
            LayoutKind::Package => 2,
        };
        let folder = if settings.folder.is_empty() {
            self.folder.clone()
        } else {
            settings.folder.clone()
        };
        FormValues::default()
            .with(OUTPUT, index(settings.target == Target::Pdf))
            .with(ANOTHER, FormValue::Check(false))
            .with(PAPER, FormValue::Choice(paper.unwrap_or(0)))
            .with(ORIENTATION, index(settings.landscape))
            .with(LAYOUT, FormValue::Choice(layout))
            .with(COLUMNS, number(settings.columns))
            .with(ROWS, number(settings.rows))
            .with(PRESET, FormValue::Choice(preset_index(settings.preset)))
            .with(MARGIN, number(settings.margin_mm))
            .with(FIT, index(settings.fill))
            .with(TURN, FormValue::Check(settings.turn))
            .with(CAPTION_NAME, FormValue::Check(settings.caption_name))
            .with(CAPTION_DATE, FormValue::Check(settings.caption_date))
            .with(CAPTION_TITLE, FormValue::Check(settings.caption_title))
            .with(CAPTION_TEXT, FormValue::Check(settings.caption_text))
            .with(FOLDER, FormValue::Text(folder))
            .with(NAME, FormValue::Text("Print".to_owned()))
            .with(DPI, FormValue::Choice(dpi.unwrap_or(0)))
    }

    fn state(&self, values: &FormValues) -> FormState {
        let code = self.language.as_str();
        let settings = self.read(values);
        let pdf = settings.target == Target::Pdf;
        // With another printer wanted, the paper of the present one says nothing.
        let another = values.check(ANOTHER) == Some(true);
        let printer = self.printer.as_ref().filter(|_| !pdf && !another);
        let mut disabled: Vec<&'static str> = Vec::new();
        if pdf || self.printer.is_none() {
            disabled.push(ANOTHER);
        }
        if !pdf {
            disabled.extend([PAPER, ORIENTATION, FOLDER, NAME, DPI]);
        }
        if settings.layout != LayoutKind::Contact {
            disabled.extend([COLUMNS, ROWS, CAPTION_NAME, CAPTION_DATE, CAPTION_TITLE, CAPTION_TEXT]);
        }
        if settings.layout != LayoutKind::Package {
            disabled.push(PRESET);
        }
        if settings.layout != LayoutKind::Single {
            disabled.extend([FIT, TURN]);
        }

        let about = match printer {
            Some(printer) => texts::printer_chosen(code, &printer.name, printer.paper_mm.0, printer.paper_mm.1),
            None if pdf => texts::pdf_chosen(code),
            None => texts::printer_later(code),
        };
        let pages = self.page_count(&settings);
        // Without a printer the paper is not known yet.
        let paper_known = pdf || printer.is_some();
        let mut error = None;
        let mut info = texts::pages(code, pages);
        if paper_known {
            let laid = page_spec(&settings, printer).and_then(|spec| {
                arrange(&spec, settings.page_layout(), &[1.0])?;
                spec.sheet()
            });
            match laid {
                Ok(sheet) => info = texts::pages_on_paper(code, pages, sheet.w, sheet.h),
                Err(failed) => error = Some(layout_error(code, &failed)),
            }
        }
        if pdf && error.is_none() {
            if values.text(FOLDER).unwrap_or_default().is_empty() {
                error = Some(texts::folder_missing(code));
            } else if Self::name(values).is_none() {
                error = Some(texts::name_invalid(code));
            }
        }
        FormState {
            disabled,
            notes: vec![(PRINTER, about), (INFO, info)],
            items: Vec::new(),
            error,
        }
    }

    fn accept_label(&self) -> String {
        texts::accept(&self.language)
    }
}

/// What the form was opened for.
#[derive(Debug, Clone)]
pub struct PrintAsk {
    pub logic: Rc<PrintForm>,
    /// The selection, in list order.
    pub selected: Vec<String>,
    /// The photo on screen.
    pub current: Option<String>,
    /// The shown list.
    pub shown: Arc<[String]>,
    pub folder_epoch: i64,
}

impl PrintAsk {
    pub fn title(&self) -> String {
        texts::title(&self.logic.language)
    }

    pub fn form(&self) -> Rc<dyn FormLogic> {
        Rc::<PrintForm>::clone(&self.logic)
    }
}

// ---- the question ----

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProblemKind {
    Missing,
    Unreadable,
    Edit,
    PreviewOnly,
    LowDpi,
}

impl ProblemKind {
    /// The photo could be drawn after all.
    pub fn printable(self) -> bool {
        matches!(self, Self::PreviewOnly | Self::LowDpi)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PhotoProblem {
    /// The file name, without its folder.
    pub name: String,
    pub kind: ProblemKind,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Decision {
    /// The problem photos are not drawn.
    LeaveOut,
    /// What can be drawn is drawn.
    Include,
}

const ANSWER: &str = "answer";
const LIST: &str = "list";

/// The one question of a job.
#[derive(Debug, Clone)]
pub struct QuestionForm {
    pub language: String,
    pub problems: Vec<PhotoProblem>,
}

impl QuestionForm {
    /// What the accepted values say.
    pub fn decision(values: &FormValues) -> Decision {
        if values.choice(ANSWER) == Some(1) {
            Decision::Include
        } else {
            Decision::LeaveOut
        }
    }

    fn list(&self) -> String {
        let code = self.language.as_str();
        let mut lines: Vec<String> = self
            .problems
            .iter()
            .take(LISTED_PROBLEMS)
            .map(|problem| {
                let why = match problem.kind {
                    ProblemKind::Missing => texts::problem_missing(code),
                    ProblemKind::Unreadable => texts::problem_unreadable(code),
                    ProblemKind::Edit => texts::problem_edit(code),
                    ProblemKind::PreviewOnly => texts::problem_preview(code),
                    ProblemKind::LowDpi => texts::problem_low(code),
                };
                format!("{}: {why}", problem.name)
            })
            .collect();
        if self.problems.len() > LISTED_PROBLEMS {
            lines.push(texts::more(code, self.problems.len() - LISTED_PROBLEMS));
        }
        lines.push(texts::question_later(code));
        lines.join("\n")
    }
}

impl FormLogic for QuestionForm {
    fn fields(&self) -> Vec<FormField> {
        let code = self.language.as_str();
        let mut items = vec![texts::without_them(code)];
        if self.problems.iter().any(|problem| problem.kind.printable()) {
            items.push(texts::with_low_quality(code));
        }
        vec![
            field(LIST, self.list(), FormFieldKind::Note),
            field(ANSWER, texts::question_choice(code), FormFieldKind::Choice { items }),
        ]
    }

    fn initial(&self) -> FormValues {
        FormValues::default().with(ANSWER, FormValue::Choice(0))
    }

    fn state(&self, _values: &FormValues) -> FormState {
        FormState::default()
    }

    fn accept_label(&self) -> String {
        texts::continue_label(&self.language)
    }
}

// ---- the worker ----

#[derive(Debug, Clone)]
pub enum Output {
    Printer(Printer),
    /// A new file `stem` of `folder`.
    Pdf {
        folder: PathBuf,
        stem: String,
    },
}

#[derive(Debug, Clone)]
pub struct PrintJob {
    pub photos: Vec<PhotoToPrint>,
    pub settings: PrintSettings,
    pub output: Output,
}

/// What a finished job made.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PrintReport {
    pub pages: usize,
    /// Photos that are on no page.
    pub left_out: usize,
    /// The published PDF file.
    pub file: Option<PathBuf>,
}

/// Asks the user; `None` cancels the job.
pub type Ask<'a> = dyn FnMut(Vec<PhotoProblem>) -> Option<Decision> + 'a;
/// Sends one page of the given size.
type SendPage<'a> = dyn FnMut(&PixelBuffer, Rect) -> Result<(), PrintStop> + 'a;

/// Which photos are on the next page of a job and how it is laid out: what printing and a photo book do differently.
pub(crate) trait PagePlan {
    /// The longest side the pictures are asked at.
    fn side(&self, dpi: u32) -> Result<i32, PrintStop>;
    /// The pages of the job; an estimate where only the pictures tell.
    fn total(&self) -> usize;
    /// How many photos from the next one it has to see before it can lay a page out.
    fn lookahead(&self) -> usize;
    /// The page that starts at photo `next`; `aspects` are those of the photos it saw.
    fn page(&mut self, next: usize, aspects: &[f64]) -> Result<PlannedPage, PrintStop>;
    /// The captions of the photos of a page, by their index on it; empty without captions.
    fn captions(&self, source: &dyn CaptionSource, photos: &[PhotoToPrint]) -> Vec<String>;
    /// The text of a title or page number slot of page `number` (from 1).
    fn text(&self, role: TextRole, number: usize) -> Option<String>;
}

pub(crate) struct PlannedPage {
    /// `None`: nothing is drawn for these photos.
    pub page: Option<Page>,
    /// The photos it takes; its slots name them from 0.
    pub take: usize,
    /// A photo of this page that is not drawn counts as left out.
    pub counted: bool,
    /// The page is sent even when none of its photos is drawn: it says something of its own. A job whose sent
    /// pages show no photo at all makes nothing.
    pub keep_without_photos: bool,
}

/// The pages of a print job.
struct PrintPlan<'a> {
    settings: &'a PrintSettings,
    spec: PageSpec,
    layout: Layout,
    total: usize,
}

impl<'a> PrintPlan<'a> {
    fn new(job: &'a PrintJob, printer: Option<&Printer>) -> Result<(Self, Rect), PrintStop> {
        let settings = &job.settings;
        let spec = page_spec(settings, printer).map_err(failed)?;
        let sheet = spec.sheet().map_err(failed)?;
        let plan = Self {
            settings,
            spec,
            layout: settings.page_layout(),
            total: job.photos.len().div_ceil(settings.per_page()),
        };
        Ok((plan, sheet))
    }
}

impl PagePlan for PrintPlan<'_> {
    fn side(&self, dpi: u32) -> Result<i32, PrintStop> {
        picture_side(&self.spec, self.layout, dpi).map_err(failed)
    }

    fn total(&self) -> usize {
        self.total
    }

    fn lookahead(&self) -> usize {
        self.settings.per_page()
    }

    fn page(&mut self, _next: usize, aspects: &[f64]) -> Result<PlannedPage, PrintStop> {
        let pages = arrange(&self.spec, self.layout, aspects).map_err(failed)?;
        Ok(PlannedPage {
            page: pages.into_iter().next(),
            take: aspects.len(),
            counted: true,
            keep_without_photos: false,
        })
    }

    fn captions(&self, source: &dyn CaptionSource, photos: &[PhotoToPrint]) -> Vec<String> {
        if self.settings.layout != LayoutKind::Contact {
            return Vec::new();
        }
        let wanted = self.settings.wanted();
        photos
            .iter()
            .map(|photo| {
                let facts = source.facts(&photo.path, wanted);
                caption(self.settings, get_file_name(&photo.path), &facts)
            })
            .collect()
    }

    fn text(&self, _role: TextRole, _number: usize) -> Option<String> {
        None
    }
}

/// Runs the job. `progress` gets the page that is being made and the number of pages.
pub fn run_print(
    job: &PrintJob,
    backend: &PrintBackend,
    cancel: &CancelToken,
    progress: &dyn Fn(usize, usize),
    ask: &mut Ask<'_>,
) -> Result<PrintReport, PrintStop> {
    match &job.output {
        Output::Printer(printer) => {
            let mut device = backend.printers.open(printer);
            let mut started = false;
            let dpi = printer.dpi.clamp(1, MAX_PRINTER_DPI);
            let made = PrintPlan::new(job, Some(printer)).and_then(|(mut plan, sheet)| {
                make_pages(
                    &job.photos,
                    &mut plan,
                    sheet,
                    dpi,
                    backend,
                    cancel,
                    progress,
                    ask,
                    &mut |pixels, _| {
                        if !started {
                            device.start(JOB_TITLE)?;
                            started = true;
                        }
                        device.page(pixels)
                    },
                )
            });
            let ended = made.and_then(|report| {
                if started {
                    check(cancel)?;
                    device.finish()?;
                }
                Ok(report)
            });
            if ended.is_err() {
                device.abort();
            }
            ended
        }
        Output::Pdf { folder, stem } => {
            let (mut plan, sheet) = PrintPlan::new(job, None)?;
            let pdf = PdfJob {
                photos: &job.photos,
                sheet,
                dpi: job.settings.dpi,
                folder,
                stem,
                title: stem,
                limit: MAX_BYTES,
            };
            run_pdf(&pdf, &mut plan, backend, cancel, progress, ask, &mut false)
        }
    }
}

/// The PDF file a job makes.
pub(crate) struct PdfJob<'a> {
    pub photos: &'a [PhotoToPrint],
    pub sheet: Rect,
    pub dpi: u32,
    pub folder: &'a Path,
    pub stem: &'a str,
    pub title: &'a str,
    /// The largest file written.
    pub limit: u64,
}

/// Writes the pages to a temporary file and publishes it as a new file; a job without a page publishes none.
/// `full` is set when the job stopped because the file would pass its size limit.
pub(crate) fn run_pdf(
    job: &PdfJob<'_>,
    plan: &mut dyn PagePlan,
    backend: &PrintBackend,
    cancel: &CancelToken,
    progress: &dyn Fn(usize, usize),
    ask: &mut Ask<'_>,
    full: &mut bool,
) -> Result<PrintReport, PrintStop> {
    let mut file = backend.pdf.create().map_err(failed)?;
    let mut report = {
        let mut writer = PdfWriter::begin_with_limit(file.writer(), job.title, job.limit)
            .map_err(|error| pdf_failed(&error, full))?;
        let report = make_pages(
            job.photos,
            plan,
            job.sheet,
            job.dpi,
            backend,
            cancel,
            progress,
            ask,
            &mut |pixels, sheet| {
                let jpeg = backend
                    .composer
                    .jpeg(pixels, PDF_JPEG_QUALITY)
                    .map_err(PrintStop::Failed)?;
                let width = u32::try_from(pixels.width()).unwrap_or(0);
                let height = u32::try_from(pixels.height()).unwrap_or(0);
                writer
                    .page(sheet.w, sheet.h, &jpeg, width, height)
                    .map_err(|error| pdf_failed(&error, full))
            },
        )?;
        if report.pages == 0 {
            return Ok(report);
        }
        writer.finish().map_err(failed)?;
        report
    };
    check(cancel)?;
    let path = file.publish(job.folder, &|attempt| Some(pdf_name(job.stem, attempt)), cancel)?;
    report.file = Some(path);
    Ok(report)
}

fn pdf_failed(error: &PdfError, full: &mut bool) -> PrintStop {
    *full |= matches!(error, PdfError::TooLarge);
    failed(error)
}

fn failed(error: impl std::fmt::Display) -> PrintStop {
    PrintStop::Failed(error.to_string())
}

fn check(cancel: &CancelToken) -> Result<(), PrintStop> {
    if cancel.is_canceled() {
        Err(PrintStop::Cancelled)
    } else {
        Ok(())
    }
}

fn kind_of(drawn: &DrawnPhoto) -> Option<ProblemKind> {
    match &drawn.failed {
        Some(ReducedPictureError::Missing) => Some(ProblemKind::Missing),
        Some(ReducedPictureError::EditUnreadable | ReducedPictureError::EditNotDrawable(_)) => Some(ProblemKind::Edit),
        Some(ReducedPictureError::Unreadable(_) | ReducedPictureError::Canceled) => Some(ProblemKind::Unreadable),
        None if drawn.preview_only => Some(ProblemKind::PreviewOnly),
        None if drawn.low_dpi => Some(ProblemKind::LowDpi),
        None => None,
    }
}

/// The lines under a picture of a contact sheet; at most [`MAX_CAPTION_LINES`], the name and the date sharing one
/// when all four are wanted.
pub fn caption(settings: &PrintSettings, name: &str, facts: &CaptionFacts) -> String {
    let one_line = |text: &Option<String>, wanted: bool| {
        text.as_deref()
            .filter(|_| wanted)
            .map(|text| text.split_whitespace().collect::<Vec<_>>().join(" "))
            .filter(|text| !text.is_empty())
    };
    let mut lines: Vec<String> = [
        settings.caption_name.then(|| name.to_owned()),
        one_line(&facts.date, settings.caption_date),
        one_line(&facts.title, settings.caption_title),
        one_line(&facts.text, settings.caption_text),
    ]
    .into_iter()
    .flatten()
    .collect();
    if lines.len() > MAX_CAPTION_LINES as usize {
        let second = lines.remove(1);
        lines[0] = format!("{}, {second}", lines[0]);
    }
    lines.join("\n")
}

#[allow(clippy::too_many_arguments)] // The parts of one job; a struct would only rename them.
fn make_pages(
    all: &[PhotoToPrint],
    plan: &mut dyn PagePlan,
    sheet: Rect,
    dpi: u32,
    backend: &PrintBackend,
    cancel: &CancelToken,
    progress: &dyn Fn(usize, usize),
    ask: &mut Ask<'_>,
    send: &mut SendPage<'_>,
) -> Result<PrintReport, PrintStop> {
    let mut dpi = dpi.max(1);
    let mut decision = None;
    // The user agreed to go on without photos that cannot be drawn; nothing else was offered then.
    let mut without_undrawable = false;
    let mut report = PrintReport::default();
    let mut pictured = false;
    // The pictures made for the photos from `next` on.
    let mut loaded = Vec::new();
    // A photo that comes again right after itself (the cover of a book) is decoded once.
    let mut again_next: Option<Result<PagePicture, ReducedPictureError>> = None;
    let mut next = 0;
    let mut number = 0;
    while next < all.len() {
        check(cancel)?;
        number += 1;
        progress(number, plan.total().max(number));
        let side = plan.side(dpi)?;
        let wanted = plan.lookahead().clamp(1, all.len() - next);
        while loaded.len() < wanted {
            check(cancel)?;
            let at = next + loaded.len();
            let Some(photo) = all.get(at) else {
                break;
            };
            let picture = match again_next.take() {
                Some(picture) => picture,
                None => backend.pictures.picture(photo, side, cancel),
            };
            if matches!(picture, Err(ReducedPictureError::Canceled)) {
                return Err(PrintStop::Cancelled);
            }
            if all.get(at + 1).is_some_and(|following| following == photo) {
                again_next = Some(picture.clone());
            }
            loaded.push(picture);
        }
        let aspects: Vec<f64> = loaded
            .iter()
            .map(|picture| match picture {
                Ok(picture) => f64::from(picture.original_width) / f64::from(picture.original_height.max(1)),
                Err(_) => 1.0,
            })
            .collect();
        let planned = plan.page(next, &aspects)?;
        let take = planned.take.clamp(1, loaded.len().max(1));
        let pictures: Vec<_> = loaded.drain(..take.min(loaded.len())).collect();
        let photos = all.get(next..next + pictures.len()).unwrap_or_default();
        next += take;
        let Some(page) = planned.page else {
            continue;
        };
        let captions = plan.captions(&*backend.captions, photos);

        let mut left = vec![false; photos.len()];
        let drawn = loop {
            let drawn = backend.composer.compose(
                sheet,
                &page,
                dpi,
                &mut |index, _| match pictures.get(index) {
                    Some(picture) if left.get(index) == Some(&false) => picture.clone(),
                    _ => Err(ReducedPictureError::Missing),
                },
                &|role| match role {
                    TextRole::Caption(index) if left.get(index) == Some(&false) => captions.get(index).cloned(),
                    TextRole::Caption(_) => None,
                    TextRole::Title | TextRole::PageNumber => plan.text(role, report.pages + 1),
                },
                cancel,
            );
            let drawn = match drawn {
                Ok(drawn) => drawn,
                Err(DrawError::Canceled) => return Err(PrintStop::Cancelled),
                Err(DrawError::TooLarge { largest_dpi }) if largest_dpi < dpi => {
                    dpi = largest_dpi.max(1);
                    continue;
                }
                Err(DrawError::TooLarge { .. }) => {
                    return Err(PrintStop::Failed("the page is too large".to_owned()));
                }
                Err(DrawError::Failed(detail)) => return Err(PrintStop::Failed(detail)),
            };
            let problems: Vec<(usize, ProblemKind)> = drawn
                .photos
                .iter()
                .filter(|photo| left.get(photo.photo) == Some(&false))
                .filter_map(|photo| kind_of(photo).map(|kind| (photo.photo, kind)))
                .collect();
            if problems.is_empty() {
                break drawn;
            }
            let printable = problems.iter().any(|(_, kind)| kind.printable());
            let answer = match decision {
                Some(answer) => answer,
                None if without_undrawable && !printable => Decision::LeaveOut,
                None => {
                    let listed = problems
                        .iter()
                        .filter_map(|&(index, kind)| {
                            let photo = photos.get(index)?;
                            Some(PhotoProblem {
                                name: get_file_name(&photo.path).to_owned(),
                                kind,
                            })
                        })
                        .collect();
                    let answer = ask(listed).ok_or(PrintStop::Cancelled)?;
                    check(cancel)?;
                    if printable {
                        decision = Some(answer);
                    } else {
                        without_undrawable = true;
                    }
                    answer
                }
            };
            let mut again = false;
            if answer == Decision::LeaveOut {
                for &(index, kind) in &problems {
                    if let Some(slot) = left.get_mut(index).filter(|_| kind.printable()) {
                        *slot = true;
                        again = true;
                    }
                }
            }
            if !again {
                break drawn;
            }
        };

        // A photo that was left out reports as failed too.
        let missing = drawn.photos.iter().filter(|photo| photo.failed.is_some()).count();
        if planned.counted {
            report.left_out += missing;
        }
        let shows_photo = missing < drawn.photos.len();
        if shows_photo || planned.keep_without_photos {
            check(cancel)?;
            send(&drawn.pixels, sheet)?;
            report.pages += 1;
            pictured |= shows_photo;
        }
    }
    // A title alone is not a book.
    if !pictured {
        report.pages = 0;
    }
    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_pdf_name_loses_its_extension_and_refuses_what_windows_refuses() {
        assert_eq!(pdf_stem(" Trip.PDF "), Some("Trip".to_owned()));
        assert_eq!(pdf_stem("Ảnh"), Some("Ảnh".to_owned()));
        for bad in ["", "  ", ".pdf", "a/b", "a\\b", "a:b", "a?", "end."] {
            assert_eq!(pdf_stem(bad), None, "{bad:?}");
        }
        assert_eq!(pdf_name("Trip", 1), "Trip.pdf");
        assert_eq!(pdf_name("Trip", 3), "Trip (3).pdf");
    }

    #[test]
    fn four_caption_parts_fit_three_lines() {
        let settings = PrintSettings {
            layout: LayoutKind::Contact,
            caption_date: true,
            caption_title: true,
            caption_text: true,
            ..PrintSettings::default()
        };
        let facts = CaptionFacts {
            date: Some("2026-01-02 03:04".to_owned()),
            title: Some("Lake".to_owned()),
            text: Some("Two\nlines".to_owned()),
        };
        assert_eq!(
            caption(&settings, "a.jpg", &facts),
            "a.jpg, 2026-01-02 03:04\nLake\nTwo lines"
        );
        assert_eq!(caption(&settings, "a.jpg", &CaptionFacts::default()), "a.jpg");
    }

    #[test]
    fn the_picture_side_covers_the_largest_slot_at_the_resolution() {
        let spec = PageSpec::new(PaperSize::A4);
        let side = |layout| picture_side(&spec, layout, 300);
        let single = Layout::Single {
            fit: Fit::Fit,
            turn_to_page: true,
        };
        assert_eq!(side(single), Ok(3390));
        let contact = Layout::Contact {
            columns: 4,
            rows: 5,
            caption_lines: 1,
        };
        assert_eq!(side(contact), Ok(678));
        let package = Layout::Package {
            preset: PackagePreset::TwoOf13x18,
        };
        assert_eq!(side(package), Ok(6378));
    }
}
