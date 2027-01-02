//! Connects printing to what it needs from the services. Connecting builds and opens nothing but the read of the
//! settings: the exporter needs the loaded settings and the preview service, so it is made for the first page.

use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};

use pr_app::coordinators::metadata_index::ExifReaders;
use pr_app::coordinators::print::{
    CaptionFacts, CaptionSource, CaptionWanted, DrawError, DrawnPage, DrawnPhoto, PageComposer, PdfFile, PdfOutput,
    PrintBackend, PrintSettings, PrintStop, PrintStore, Printer, PrinterJob, Printers,
};
use pr_app::coordinators::reduced_picture::{PagePhotoSource, PagePicture, PhotoToPrint, ReducedPictureError};
use pr_app::misc::app_log::AppLog;
use pr_app::viewmodels::main::MainViewModel;
use pr_core::abstractions::{FileSystem, SourceReadPriority};
use pr_core::catalog::types::{JPEG_EXTENSIONS, extension_in, get_extension, is_raw_path};
use pr_core::io::physical::PhysicalFileSystem;
use pr_core::library::json_store::JsonStore;
use pr_core::metadata::{LabelNames, TextField, TextValues, export_sidecar_text, read_jpeg_xmp};
use pr_core::output::layout::{Page, Rect, TextRole};
use pr_core::sync::CancelToken;
use pr_imaging::metadata_reader::ExifRead;
use pr_imaging::pixels::PixelBuffer;
use pr_platform_win::output::compose::{ComposeError, compose};
use pr_platform_win::output::print_dialog::{PrinterChoice, PrinterSettings, show_print_dialog_on_active_window};
use pr_platform_win::output::print_spool::{GdiPrintTarget, PrintError, PrintTarget};
use pr_platform_win::wic::cache_image::encode_jpeg;
use pr_platform_win::wic::export::{ExportContent, ExportError, publish_new_file};
use serde_json::Value;

use crate::composition::page_source::PagePhotos;
use crate::composition::registry::{SharedServices, exif_readers};

/// The `version` of `output-settings.json`.
const VERSION: u64 = 1;
/// The object of that file that holds the print options.
const OBJECT: &str = "print";

struct FilePrintStore {
    store: JsonStore,
}

impl PrintStore for FilePrintStore {
    fn load(&self) -> PrintSettings {
        // Without a file nothing is locked or created at start-up.
        if !self.store.exists() {
            return PrintSettings::default();
        }
        // A damaged or newer file gives the defaults and is left as it is.
        self.store
            .read()
            .ok()
            .and_then(|fields| {
                fields
                    .get(OBJECT)
                    .and_then(Value::as_object)
                    .map(PrintSettings::from_fields)
            })
            .unwrap_or_default()
    }

    fn save(&self, value: &PrintSettings) -> io::Result<()> {
        self.store
            .update(|fields| {
                let mut object = fields
                    .get(OBJECT)
                    .and_then(Value::as_object)
                    .cloned()
                    .unwrap_or_default();
                value.write_fields(&mut object);
                fields.insert(OBJECT.to_owned(), Value::Object(object));
                Ok(true)
            })
            .map_err(io::Error::other)
    }
}

/// [`PagePhotos`] made at its first use. A failure is not remembered.
struct LazyPagePhotos {
    services: SharedServices,
    photos: OnceLock<PagePhotos>,
}

impl LazyPagePhotos {
    fn photos(&self) -> Result<&PagePhotos, ReducedPictureError> {
        if let Some(photos) = self.photos.get() {
            return Ok(photos);
        }
        let unavailable = |service: &str| {
            AppLog::global().error(&format!("print pictures not available: {service}"), None);
            ReducedPictureError::Unreadable(service.to_owned())
        };
        let exporter = self
            .services
            .jpeg_exporter()
            .map_err(|error| unavailable(error.service))?;
        let edits = self
            .services
            .edit_source()
            .map_err(|error| unavailable(error.service))?;
        Ok(self.photos.get_or_init(|| PagePhotos::new(exporter, edits)))
    }
}

impl PagePhotoSource for LazyPagePhotos {
    fn picture_sizes(
        &self,
        photo: &PhotoToPrint,
        sizes: &[i32],
        cancel: &CancelToken,
    ) -> Result<Vec<PagePicture>, ReducedPictureError> {
        self.photos()?.picture_sizes(photo, sizes, cancel)
    }
}

struct WicComposer;

impl PageComposer for WicComposer {
    fn compose(
        &self,
        sheet: Rect,
        page: &Page,
        dpi: u32,
        pictures: &mut dyn FnMut(usize, i32) -> Result<PagePicture, ReducedPictureError>,
        texts: &dyn Fn(TextRole) -> Option<String>,
        cancel: &CancelToken,
    ) -> Result<DrawnPage, DrawError> {
        let composed = compose(sheet, page, dpi, pictures, texts, cancel).map_err(|error| match error {
            ComposeError::Canceled => DrawError::Canceled,
            ComposeError::TooLarge { largest_dpi } => DrawError::TooLarge { largest_dpi },
            ComposeError::Draw(detail) => DrawError::Failed(detail),
        })?;
        Ok(DrawnPage {
            pixels: composed.pixels,
            photos: composed
                .photos
                .into_iter()
                .map(|report| DrawnPhoto {
                    photo: report.photo,
                    preview_only: report.preview_only,
                    low_dpi: report.low_dpi,
                    failed: report.failed,
                })
                .collect(),
        })
    }

    fn jpeg(&self, pixels: &PixelBuffer, quality: i32) -> Result<Vec<u8>, String> {
        let mut jpeg = Vec::new();
        encode_jpeg(pixels, &mut jpeg, quality).map_err(|error| error.to_string())?;
        Ok(jpeg)
    }
}

/// The dialog of Windows; its last choice is kept for the session.
#[derive(Default)]
struct WindowsPrinters {
    previous: Mutex<Option<PrinterSettings>>,
}

fn print_stop(error: PrintError) -> PrintStop {
    match error {
        PrintError::Cancelled => PrintStop::Cancelled,
        other => PrintStop::Failed(other.to_string()),
    }
}

struct GdiJob(Option<GdiPrintTarget>);

impl GdiJob {
    fn target(&mut self) -> Result<&mut GdiPrintTarget, PrintStop> {
        self.0
            .as_mut()
            .ok_or_else(|| PrintStop::Failed("the printer was not chosen here".to_owned()))
    }
}

impl PrinterJob for GdiJob {
    fn start(&mut self, title: &str) -> Result<(), PrintStop> {
        self.target()?.start(title).map_err(print_stop)
    }

    fn page(&mut self, page: &PixelBuffer) -> Result<(), PrintStop> {
        self.target()?.page(page).map_err(print_stop)
    }

    fn finish(&mut self) -> Result<(), PrintStop> {
        self.target()?.finish().map_err(print_stop)
    }

    fn abort(&mut self) {
        if let Some(target) = self.0.as_mut() {
            target.abort();
        }
    }
}

impl Printers for WindowsPrinters {
    fn choose(&self) -> Result<Option<Printer>, String> {
        let previous = self.previous.lock().unwrap_or_else(PoisonError::into_inner).clone();
        let choice = show_print_dialog_on_active_window(previous.as_ref()).map_err(|error| error.to_string())?;
        let Some(choice) = choice else {
            return Ok(None);
        };
        *self.previous.lock().unwrap_or_else(PoisonError::into_inner) = Some(choice.settings.clone());
        let geometry = choice.geometry;
        Ok(Some(Printer {
            name: choice.name.clone(),
            paper_mm: geometry.paper_mm(),
            offset_mm: geometry.offset_mm(),
            printable_mm: geometry.printable_mm(),
            dpi: u32::try_from(geometry.dpi_x.min(geometry.dpi_y)).unwrap_or(1),
            handle: Arc::new(choice),
        }))
    }

    fn open(&self, printer: &Printer) -> Box<dyn PrinterJob> {
        let choice = printer.handle.downcast_ref::<PrinterChoice>().cloned();
        Box::new(GdiJob(choice.map(GdiPrintTarget::new)))
    }
}

/// A PDF being written in the temporary folder; dropped, it is removed.
struct TempPdf {
    path: PathBuf,
    file: File,
}

impl Drop for TempPdf {
    fn drop(&mut self) {
        // Best effort: what stays is in the temporary folder.
        let _ = fs::remove_file(&self.path);
    }
}

/// The finished temporary file as what is published.
struct Written<'a> {
    path: &'a Path,
    length: u64,
}

impl ExportContent for Written<'_> {
    fn byte_len(&self) -> u64 {
        self.length
    }

    fn write_to(&self, out: &mut dyn Write) -> io::Result<()> {
        io::copy(&mut File::open(self.path)?, out).map(drop)
    }

    fn is_complete(&self) -> bool {
        self.length > 0
    }

    fn extension(&self) -> &'static str {
        "pdf"
    }
}

impl PdfFile for TempPdf {
    fn writer(&mut self) -> &mut dyn Write {
        &mut self.file
    }

    fn publish(
        self: Box<Self>,
        folder: &Path,
        names: &dyn Fn(u32) -> Option<String>,
        cancel: &CancelToken,
    ) -> Result<PathBuf, PrintStop> {
        let failed = |error: io::Error| PrintStop::Failed(error.to_string());
        let length = self.file.metadata().map_err(failed)?.len();
        let content = Written {
            path: &self.path,
            length,
        };
        publish_new_file(&PhysicalFileSystem, folder, names, &content, cancel).map_err(|error| match error {
            ExportError::Canceled => PrintStop::Cancelled,
            other => PrintStop::Failed(other.to_string()),
        })
    }
}

struct TempPdfs;

impl PdfOutput for TempPdfs {
    fn create(&self) -> io::Result<Box<dyn PdfFile>> {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let name = format!(
            "PhotoReviewRs-print-{}-{}.tmp",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        );
        let path = std::env::temp_dir().join(name);
        let file = OpenOptions::new().write(true).create_new(true).open(&path)?;
        Ok(Box::new(TempPdf { path, file }))
    }
}

/// The date of the EXIF header, and the title and description of the sidecar, else of the JPEG.
struct PhotoCaptions {
    exif: ExifReaders,
    file_system: Arc<dyn FileSystem>,
}

impl PhotoCaptions {
    /// `yyyy-MM-dd HH:mm`, the camera's clock.
    fn date(&self, photo: &str) -> Option<String> {
        let reader = if extension_in(JPEG_EXTENSIONS, get_extension(photo)) {
            &self.exif.jpeg
        } else if is_raw_path(photo) {
            &self.exif.raw
        } else {
            &self.exif.other
        };
        let ExifRead::Found(summary) = reader.read_exif(photo, SourceReadPriority::Preload) else {
            return None;
        };
        let text = summary.date_taken?.to_json();
        Some(text.get(..16)?.replace('T', " "))
    }
}

impl CaptionSource for PhotoCaptions {
    fn facts(&self, photo: &str, wanted: CaptionWanted) -> CaptionFacts {
        let mut facts = CaptionFacts {
            date: wanted.date.then(|| self.date(photo)).flatten(),
            ..CaptionFacts::default()
        };
        if wanted.title || wanted.text {
            let files = &*self.file_system;
            let sidecar: TextValues = export_sidecar_text(files, photo).ok().flatten().unwrap_or_default();
            let inside = read_jpeg_xmp(files, photo, &LabelNames::default())
                .ok()
                .and_then(|xmp| xmp.text);
            let shown = |field: TextField| {
                let own = sidecar.get(field);
                let values = match &inside {
                    Some(inside) if own.is_empty() => inside.get(field),
                    _ => own,
                };
                (!values.is_empty()).then(|| values.join(", "))
            };
            facts.title = wanted.title.then(|| shown(TextField::Title)).flatten();
            facts.text = wanted.text.then(|| shown(TextField::Caption)).flatten();
        }
        facts
    }
}

/// Gives the view model the parts of printing and `output-settings.json` (read on a worker).
pub fn connect(view_model: &mut MainViewModel, services: &SharedServices) {
    let backend = PrintBackend {
        pictures: Arc::new(LazyPagePhotos {
            services: services.clone(),
            photos: OnceLock::new(),
        }),
        composer: Arc::new(WicComposer),
        printers: Arc::new(WindowsPrinters::default()),
        pdf: Arc::new(TempPdfs),
        captions: Arc::new(PhotoCaptions {
            exif: exif_readers(&services.decoder_deps()),
            file_system: services.file_system(),
        }),
    };
    view_model.set_print_backend(
        backend,
        Arc::new(FilePrintStore {
            store: JsonStore::new(
                Arc::new(PhysicalFileSystem),
                services.paths().output_settings_file(),
                VERSION,
            ),
        }),
    );
}

#[cfg(test)]
mod print_reason_tests {
    use pr_app::localization::print_texts;
    use pr_platform_win::output::print_spool::PrintError;

    /// `print_texts::reason` matches the sentences of [`PrintError`]: a changed sentence is found here.
    #[test]
    fn every_print_error_is_translated() {
        let errors = [
            PrintError::Dialog("x".to_owned()),
            PrintError::PrinterUnavailable("x".to_owned()),
            PrintError::BadDevice("x".to_owned()),
            PrintError::BadPage("x"),
            PrintError::Gdi {
                call: "StartDoc",
                detail: "x".to_owned(),
            },
            PrintError::NotOpen,
            PrintError::OutputExists("x".into()),
        ];
        for error in errors {
            let english = error.to_string();
            assert_ne!(print_texts::reason("vi", &english), english);
        }
    }
}
