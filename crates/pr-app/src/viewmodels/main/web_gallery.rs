//! Rust-only, no C# counterpart: web galleries. Its state, events and hooks; `features` calls them.
//!
//! A gallery is a new folder under the chosen destination with `t\NNNN.jpg`, `p\NNNN.jpg` and `index.html`, written in
//! that order. The photos and their held looks are taken on the UI thread when the job starts; the settings
//! (`gallery` of `output-settings.json`), the sidecars and the pictures are read on workers. A job that is cancelled or
//! fails removes the files it wrote and then only the folders that are empty.

use std::fmt;
use std::io;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;

use pr_core::abstractions::{FileSystem, FormField, FormFieldKind, FormLogic, FormState, FormValue, FormValues};
use pr_core::file_actions::rename::RenameNamePolicy;
use pr_core::library::json_store::JsonStore;
use pr_core::metadata::{TextField, export_sidecar_text};
use pr_core::output::gallery::{GalleryItem, GalleryTexts, build};
use pr_core::sync::CancelToken;
use pr_core::text::dotnet_path::{get_file_name, get_file_name_without_extension};
use pr_core::text::eq_ignore_case;
use pr_imaging::pixels::PixelBuffer;
use serde_json::{Map, Value};

use super::features::FeatureEvent;
use super::selection::pictures_only;
use super::state::{ChangeSet, MainEvent, MainViewModel};
use crate::coordinators::reduced_picture::{
    PagePhotoSource, PagePicture, PhotoToPrint, ReducedPictureError, is_plain_jpeg,
};
use crate::coordinators::zoom_detail::catch_job;
use crate::input::feature_keys::FeatureKey;
use crate::localization::gallery_texts as texts;
use crate::localization::{is_vietnamese, video_texts};
use crate::menus::model::{MenuItemKind, MenuItemModel};

/// Start of every menu id of this feature.
const MENU_ID: &str = "Feature.WebGallery";
const WORKER: &str = "web-gallery";

/// The longer side of a thumbnail.
const THUMB_SIDE: i32 = 400;
/// The longer side of a large picture, by the index of the choice.
const LARGE_SIDES: [i32; 2] = [1600, 2048];
const TITLE_UNITS: usize = 100;
/// The names tried for the folder of a gallery: `name`, `name (2)`, ...
const FOLDER_ATTEMPTS: u32 = 1000;
/// The folder name of a title that leaves none.
const DEFAULT_FOLDER: &str = "Gallery";

/// The object `gallery` of `output-settings.json`.
#[derive(Debug, Clone, PartialEq, Eq)]
struct GallerySettings {
    destination: String,
    /// Index in [`LARGE_SIDES`].
    size: usize,
    captions: bool,
}

impl GallerySettings {
    /// A missing or wrong field takes its default.
    fn from_fields(fields: &Map<String, Value>) -> Self {
        let gallery = fields.get("gallery").and_then(Value::as_object);
        let field = |name: &str| gallery.and_then(|gallery| gallery.get(name));
        let side = field("largeSide").and_then(Value::as_i64);
        Self {
            destination: field("destination")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned(),
            size: LARGE_SIDES
                .iter()
                .position(|&known| Some(i64::from(known)) == side)
                .unwrap_or(0),
            captions: field("captions").and_then(Value::as_bool).unwrap_or(false),
        }
    }

    /// Fields it does not know stay.
    fn write_fields(&self, fields: &mut Map<String, Value>) {
        let mut gallery = fields
            .get("gallery")
            .and_then(Value::as_object)
            .cloned()
            .unwrap_or_default();
        gallery.insert("destination".to_owned(), self.destination.clone().into());
        gallery.insert("largeSide".to_owned(), large_side(self.size).into());
        gallery.insert("captions".to_owned(), self.captions.into());
        fields.insert("gallery".to_owned(), Value::Object(gallery));
    }
}

fn large_side(size: usize) -> i32 {
    LARGE_SIDES.get(size).copied().unwrap_or(LARGE_SIDES[0])
}

/// What a gallery needs from the system. Every call but [`Self::open_folder`] runs on a worker.
pub trait GalleryHost: Send + Sync {
    /// `pixels` as a JPEG.
    fn encode_jpeg(&self, pixels: &PixelBuffer) -> Result<Vec<u8>, String>;

    /// Writes `bytes` (a JPEG, or the page when `name` ends in `.html`) as the new file `name` in `folder`, which is
    /// created when missing but never its parent. Nothing is replaced.
    fn publish(&self, folder: &Path, name: &str, bytes: Vec<u8>, cancel: &CancelToken) -> Result<(), String>;

    /// Shows `folder` in the file manager.
    fn open_folder(&self, folder: &Path) -> io::Result<()>;
}

/// What the shell connects.
pub struct WebGalleryDeps {
    pub pages: Arc<dyn PagePhotoSource>,
    pub host: Arc<dyn GalleryHost>,
    /// `output-settings.json`.
    pub settings: Arc<JsonStore>,
}

impl fmt::Debug for WebGalleryDeps {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("WebGalleryDeps").finish_non_exhaustive()
    }
}

/// The command from the menu until the form is answered.
struct Pending {
    ticket: u64,
    epoch: i64,
    list: i32,
    selected: Vec<String>,
}

struct Job {
    ticket: u64,
    cancel: CancelToken,
    total: usize,
    /// Photos of collapsed stacks that were not taken.
    stacked: usize,
    /// Videos left out of the gallery.
    videos: usize,
}

#[derive(Debug, Default)]
pub(super) struct WebGalleryState {
    deps: Option<WebGalleryDeps>,
    pending: Option<Pending>,
    job: Option<Job>,
    ticket: u64,
    /// The folder of the last gallery made.
    made: Option<PathBuf>,
}

impl fmt::Debug for Pending {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Pending")
            .field("ticket", &self.ticket)
            .finish_non_exhaustive()
    }
}

impl fmt::Debug for Job {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Job")
            .field("ticket", &self.ticket)
            .field("total", &self.total)
            .finish_non_exhaustive()
    }
}

/// What a worker of this feature answered.
#[derive(Debug)]
pub enum WebGalleryEvent {
    Loaded { ticket: u64, settings: GalleryLoaded },
    Progress { ticket: u64, done: usize },
    Done { ticket: u64, outcome: GalleryOutcome },
}

/// The settings as read, opaque outside this module.
#[derive(Debug)]
pub struct GalleryLoaded(GallerySettings);

/// How a job ended.
#[derive(Debug)]
pub enum GalleryOutcome {
    Made {
        folder: PathBuf,
        photos: usize,
        skipped: usize,
        previews: usize,
    },
    Canceled,
    NoDestination,
    NoPhoto,
    /// The text comes from the system and may name files: it is shown, never logged.
    Failed(String),
}

/// `title` as the name of one folder.
fn folder_name(title: &str) -> String {
    let cleaned: String = title
        .chars()
        .map(|c| {
            if c.is_control() || "<>:\"/\\|?*".contains(c) {
                '_'
            } else {
                c
            }
        })
        .take(TITLE_UNITS)
        .collect();
    let name = cleaned.trim().trim_end_matches(['.', ' ']);
    if name.is_empty() {
        DEFAULT_FOLDER.to_owned()
    } else if RenameNamePolicy::is_reserved_device_name(name) {
        format!("_{name}")
    } else {
        name.to_owned()
    }
}

/// The options form.
struct GalleryForm {
    code: String,
    title: String,
    settings: GallerySettings,
}

impl FormLogic for GalleryForm {
    fn fields(&self) -> Vec<FormField> {
        let field = |id, label, kind| FormField {
            id,
            label,
            kind,
            tab_group: String::new(),
        };
        let code = &self.code;
        vec![
            field(
                "title",
                texts::title_label(code),
                FormFieldKind::Text { max: TITLE_UNITS },
            ),
            field("destination", texts::destination_label(code), FormFieldKind::Folder),
            field(
                "size",
                texts::size_label(code),
                FormFieldKind::Choice {
                    items: LARGE_SIDES.iter().map(|side| format!("{side} px")).collect(),
                },
            ),
            field("captions", texts::captions_label(code), FormFieldKind::Check),
        ]
    }

    fn initial(&self) -> FormValues {
        FormValues::default()
            .with("title", FormValue::Text(self.title.clone()))
            .with("destination", FormValue::Text(self.settings.destination.clone()))
            .with("size", FormValue::Choice(self.settings.size))
            .with("captions", FormValue::Check(self.settings.captions))
    }

    fn state(&self, values: &FormValues) -> FormState {
        let missing = values.text("destination").is_none_or(|folder| folder.trim().is_empty());
        FormState {
            error: missing.then(|| texts::choose_destination(&self.code)),
            ..FormState::default()
        }
    }

    fn accept_label(&self) -> String {
        texts::create(&self.code)
    }
}

/// The words of the page.
struct PageWords {
    close: String,
    next: String,
    previous: String,
    language: &'static str,
}

/// What the worker of a job takes along.
struct Work {
    pages: Arc<dyn PagePhotoSource>,
    host: Arc<dyn GalleryHost>,
    file_system: Arc<dyn FileSystem>,
    photos: Vec<PhotoToPrint>,
    title: String,
    destination: PathBuf,
    side: i32,
    captions: bool,
    words: PageWords,
    cancel: CancelToken,
}

/// Why a job stops before its page is written.
enum Stop {
    Canceled,
    Failed(String),
}

/// What a job wrote so far, so that it can be taken away again.
struct Written {
    folder: PathBuf,
    files: Vec<PathBuf>,
}

impl Written {
    fn publish(&mut self, work: &Work, folder: &str, name: &str, bytes: Vec<u8>) -> Result<(), Stop> {
        let folder = if folder.is_empty() {
            self.folder.clone()
        } else {
            self.folder.join(folder)
        };
        match work.host.publish(&folder, name, bytes, &work.cancel) {
            Ok(()) => {
                self.files.push(folder.join(name));
                Ok(())
            }
            Err(_) if work.cancel.is_canceled() => Err(Stop::Canceled),
            Err(reason) => Err(Stop::Failed(reason)),
        }
    }

    /// Removes the files of this job, then each of its folders that is empty.
    fn discard(&self, file_system: &dyn FileSystem) {
        for file in self.files.iter().rev() {
            // Best effort: what stays is reported by nothing but its presence.
            let _ = file_system.delete(file);
        }
        for folder in [self.folder.join("t"), self.folder.join("p"), self.folder.clone()] {
            file_system.try_delete_empty_directory(&folder);
        }
    }
}

/// Makes the new folder of a gallery; an existing file or folder is never taken.
fn new_folder(file_system: &dyn FileSystem, destination: &Path, name: &str) -> Result<PathBuf, String> {
    for attempt in 1..=FOLDER_ATTEMPTS {
        let folder = if attempt == 1 {
            destination.join(name)
        } else {
            destination.join(format!("{name} ({attempt})"))
        };
        if file_system.file_exists(&folder) || file_system.directory_exists(&folder) {
            continue;
        }
        return file_system
            .create_directory(&folder)
            .map(|()| folder)
            .map_err(|error| error.to_string());
    }
    Err(io::Error::from(io::ErrorKind::AlreadyExists).to_string())
}

/// The sidecar title, else its caption, else the file name.
fn caption_of(file_system: &dyn FileSystem, photo: &str) -> String {
    let sidecar = export_sidecar_text(file_system, photo).ok().flatten();
    sidecar
        .as_ref()
        .and_then(|values| {
            [TextField::Title, TextField::Caption]
                .into_iter()
                .find_map(|field| values.get(field).first())
                .cloned()
        })
        .unwrap_or_else(|| get_file_name_without_extension(photo).to_owned())
}

/// The files of one photo, both JPEGs without metadata.
struct Rendered {
    thumb: Vec<u8>,
    large: Vec<u8>,
    /// The large picture before it was encoded.
    picture: PagePicture,
}

/// `Ok(None)`: the photo is left out.
fn pictures_of(work: &Work, photo: &PhotoToPrint) -> Result<Option<Rendered>, Stop> {
    let made: Result<Option<Rendered>, ReducedPictureError> = catch_job(
        || {
            let pictures = work
                .pages
                .picture_sizes(photo, &[work.side, THUMB_SIDE], &work.cancel)?;
            let Ok([picture, small]) = <[PagePicture; 2]>::try_from(pictures) else {
                return Ok(None);
            };
            let encode = |picture: &PagePicture| -> Option<Vec<u8>> {
                let jpeg = work.host.encode_jpeg(&picture.pixels).ok()?;
                // What leaves here must not carry the metadata of the photo.
                is_plain_jpeg(&jpeg).then_some(jpeg)
            };
            let files = encode(&small).zip(encode(&picture));
            Ok(files.map(|(thumb, large)| Rendered { thumb, large, picture }))
        },
        |_| Ok(None),
    );
    match made {
        Ok(made) => Ok(made),
        Err(ReducedPictureError::Canceled) => Err(Stop::Canceled),
        Err(_) => Ok(None),
    }
}

fn write_gallery(work: &Work, written: &mut Written, progress: &dyn Fn(usize)) -> Result<GalleryOutcome, Stop> {
    let mut items = Vec::new();
    let mut skipped = 0;
    let mut previews = 0;
    for (index, photo) in work.photos.iter().enumerate() {
        if work.cancel.is_canceled() {
            return Err(Stop::Canceled);
        }
        if let Some(Rendered { thumb, large, picture }) = pictures_of(work, photo)? {
            let name = format!("{:04}.jpg", items.len() + 1);
            written.publish(work, "t", &name, thumb)?;
            written.publish(work, "p", &name, large)?;
            previews += usize::from(picture.preview_only);
            items.push(GalleryItem {
                thumb: format!("t/{name}"),
                picture: format!("p/{name}"),
                width: u32::try_from(picture.pixels.width()).unwrap_or(0),
                height: u32::try_from(picture.pixels.height()).unwrap_or(0),
                caption: work.captions.then(|| caption_of(&*work.file_system, &photo.path)),
            });
        } else {
            skipped += 1;
        }
        progress(index + 1);
    }
    if work.cancel.is_canceled() {
        return Err(Stop::Canceled);
    }
    if items.is_empty() {
        return Ok(GalleryOutcome::NoPhoto);
    }
    let words = &work.words;
    let page = build(
        &work.title,
        &items,
        &GalleryTexts {
            close: &words.close,
            next: &words.next,
            previous: &words.previous,
            language: words.language,
        },
    );
    written.publish(work, "", "index.html", page.into_bytes())?;
    Ok(GalleryOutcome::Made {
        folder: written.folder.clone(),
        photos: items.len(),
        skipped,
        previews,
    })
}

fn run_gallery(work: &Work, progress: &dyn Fn(usize)) -> GalleryOutcome {
    let file_system = &*work.file_system;
    if !file_system.directory_exists(&work.destination) {
        return GalleryOutcome::NoDestination;
    }
    if work.cancel.is_canceled() {
        return GalleryOutcome::Canceled;
    }
    let folder = match new_folder(file_system, &work.destination, &folder_name(&work.title)) {
        Ok(folder) => folder,
        Err(reason) => return GalleryOutcome::Failed(reason),
    };
    let mut written = Written {
        folder,
        files: Vec::new(),
    };
    let result = catch_job(
        || write_gallery(work, &mut written, progress),
        |text| Err(Stop::Failed(text)),
    );
    let outcome = match result {
        Ok(outcome) => outcome,
        Err(Stop::Canceled) => GalleryOutcome::Canceled,
        Err(Stop::Failed(reason)) => GalleryOutcome::Failed(reason),
    };
    if !matches!(outcome, GalleryOutcome::Made { .. }) {
        written.discard(file_system);
    }
    outcome
}

fn repaint() -> ChangeSet {
    ChangeSet {
        features: true,
        ..ChangeSet::default()
    }
}

fn menu_item(name: &str, text: String, enabled: bool) -> MenuItemModel {
    MenuItemModel {
        id: format!("{MENU_ID}.{name}"),
        kind: MenuItemKind::Command,
        automation_name: Some(text.clone()),
        text,
        shortcut_text: None,
        is_enabled: enabled,
        is_checked: false,
        children: Vec::new(),
    }
}

impl MainViewModel {
    /// Gives what galleries are made with; the menu entry shows from then on.
    pub fn set_web_gallery(&mut self, deps: WebGalleryDeps) {
        self.features.web_gallery.deps = Some(deps);
    }

    pub(super) fn web_gallery_idle(&self) -> bool {
        self.features.web_gallery.pending.is_none() && self.features.web_gallery.job.is_none()
    }

    /// A job runs that no other heavy job may run beside.
    pub(super) fn web_gallery_heavy(&self) -> bool {
        self.features.web_gallery.job.is_some()
    }

    /// Cancels the heavy job because the window closes; `web_gallery_heavy` stays true until it has cleaned up.
    pub(super) fn web_gallery_stop_job(&self) {
        if let Some(job) = &self.features.web_gallery.job {
            job.cancel.cancel();
        }
    }

    pub(super) fn web_gallery_menu(&self) -> Vec<MenuItemModel> {
        let state = &self.features.web_gallery;
        if state.deps.is_none() {
            return Vec::new();
        }
        let code = self.language();
        let enabled = self.has_images() && state.pending.is_none() && !self.other_heavy_job();
        let mut entries = vec![menu_item("Create", texts::menu(&code), enabled)];
        if state.made.is_some() {
            entries.push(menu_item("Open", texts::open_folder(&code), true));
        }
        entries
    }

    pub(super) fn web_gallery_action(&mut self, id: &str) -> ChangeSet {
        match id.strip_prefix(MENU_ID) {
            Some(".Create") => self.web_gallery_start(),
            Some(".Open") => self.web_gallery_open(),
            _ => ChangeSet::default(),
        }
    }

    pub(super) fn web_gallery_takes(&self, _key: FeatureKey) -> bool {
        false
    }

    pub(super) fn web_gallery_key(&mut self, _key: FeatureKey) -> ChangeSet {
        ChangeSet::default()
    }

    pub(super) fn web_gallery_event(&mut self, event: WebGalleryEvent) -> ChangeSet {
        match event {
            WebGalleryEvent::Loaded { ticket, settings } => self.web_gallery_ask(ticket, settings.0),
            WebGalleryEvent::Progress { ticket, done } => self.web_gallery_progress(ticket, done),
            WebGalleryEvent::Done { ticket, outcome } => self.web_gallery_done(ticket, outcome),
        }
    }

    pub(super) fn web_gallery_pumped(&mut self) -> ChangeSet {
        ChangeSet::default()
    }

    /// A job keeps the photos it took; only a command not answered yet is dropped.
    pub(super) fn web_gallery_source_left(&mut self) {
        self.features.web_gallery.pending = None;
    }

    pub(super) fn web_gallery_close(&mut self) {
        self.features.web_gallery.pending = None;
        self.web_gallery_stop_job();
    }

    /// Esc: true when this call stopped something.
    pub(super) fn web_gallery_cancel(&mut self) -> bool {
        if self.features.web_gallery.pending.take().is_some() {
            return true;
        }
        match &self.features.web_gallery.job {
            Some(job) if !job.cancel.is_canceled() => {
                job.cancel.cancel();
                true
            }
            _ => false,
        }
    }

    /// Something is under way that a gallery must not start beside.
    fn web_gallery_refused(&self) -> bool {
        self.other_heavy_job() || self.batch_running() || self.selection_export_waits()
    }

    fn web_gallery_start(&mut self) -> ChangeSet {
        if self.is_closed || self.features.web_gallery.pending.is_some() || !self.has_images() {
            return ChangeSet::default();
        }
        let Some(store) = self
            .features
            .web_gallery
            .deps
            .as_ref()
            .map(|deps| Arc::clone(&deps.settings))
        else {
            return ChangeSet::default();
        };
        if self.web_gallery_refused() {
            return self.show_operation_busy();
        }
        // Keys wait to move on: the photo on screen is not certainly the one meant.
        if !self.deferred.is_empty() {
            return self.show_action_not_run();
        }
        self.features.web_gallery.ticket += 1;
        let ticket = self.features.web_gallery.ticket;
        self.features.web_gallery.pending = Some(Pending {
            ticket,
            epoch: self.folder_load_epoch,
            list: self.catalog.structural_version(),
            selected: self.selected_photos(),
        });
        let inbox = self.inbox.clone();
        self.runner.run(
            WORKER,
            Box::new(move || {
                // Without a file nothing is locked or created; a damaged or newer one gives the defaults.
                let fields =
                    catch_job(|| store.exists().then(|| store.read().ok()).flatten(), |_| None).unwrap_or_default();
                let settings = GalleryLoaded(GallerySettings::from_fields(&fields));
                let event = WebGalleryEvent::Loaded { ticket, settings };
                inbox.send(MainEvent::Feature(FeatureEvent::WebGallery(event)));
            }),
        );
        repaint()
    }

    /// Asks about the shown list when nothing is selected, then shows the form and starts the job.
    fn web_gallery_ask(&mut self, ticket: u64, settings: GallerySettings) -> ChangeSet {
        let Some(pending) = self
            .features
            .web_gallery
            .pending
            .take_if(|pending| pending.ticket == ticket)
        else {
            return ChangeSet::default();
        };
        // A slideshow ends before a dialog covers it.
        let mut changes = self.slideshow_interrupt();
        changes.merge(self.web_gallery_dialogs(&pending, settings));
        changes
    }

    fn web_gallery_dialogs(&mut self, pending: &Pending, settings: GallerySettings) -> ChangeSet {
        let ticket = pending.ticket;
        let code = self.language();
        let folder_before = self.clock.current_folder();
        let unchanged = |vm: &Self| {
            !vm.is_closed
                && vm.clock.current_folder() == folder_before
                && vm.batch_set_unchanged(pending.epoch, pending.list, &pending.selected)
        };
        if !unchanged(self) {
            return self.web_gallery_say(&texts::list_changed(&code), true);
        }
        if self.web_gallery_refused() || !self.deferred.is_empty() {
            return self.show_operation_busy();
        }
        let (entries, videos) = pictures_only(if pending.selected.is_empty() {
            self.catalog.paths().to_vec()
        } else {
            pending.selected.clone()
        });
        if entries.is_empty() && videos > 0 {
            return self.show_videos_skipped(videos);
        }
        if pending.selected.is_empty() {
            let question = texts::all_shown(&code, entries.len());
            if !self.dialog_service.show_confirmation(&texts::name(&code), &question) {
                return repaint();
            }
        }
        // The dialog ran a nested loop.
        if !unchanged(self) {
            return self.web_gallery_say(&texts::list_changed(&code), true);
        }
        let title = entries
            .first()
            .and_then(|path| Path::new(path).parent())
            .and_then(Path::file_name)
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default();
        let form = GalleryForm {
            code: code.clone(),
            title,
            settings: settings.clone(),
        };
        let Some(values) = self.dialog_service.show_form(&texts::name(&code), Rc::new(form)) else {
            return repaint();
        };
        if !unchanged(self) {
            return self.web_gallery_say(&texts::list_changed(&code), true);
        }
        if self.web_gallery_refused() {
            return self.show_operation_busy();
        }
        let chosen = GallerySettings {
            destination: values.text("destination").unwrap_or_default().trim().to_owned(),
            size: values.choice("size").unwrap_or(settings.size),
            captions: values.check("captions").unwrap_or(false),
        };
        if chosen.destination.is_empty() {
            return repaint();
        }
        let title = values.text("title").unwrap_or_default().trim().to_owned();
        self.web_gallery_run(ticket, &entries, videos, title, chosen)
    }

    fn web_gallery_run(
        &mut self,
        ticket: u64,
        entries: &[String],
        videos: usize,
        title: String,
        chosen: GallerySettings,
    ) -> ChangeSet {
        let Some((pages, host, store)) = self.features.web_gallery.deps.as_ref().map(|deps| {
            (
                Arc::clone(&deps.pages),
                Arc::clone(&deps.host),
                Arc::clone(&deps.settings),
            )
        }) else {
            return ChangeSet::default();
        };
        let current = self.catalog.current().map(|entry| entry.path().to_owned());
        let shown = self.presented_path_of_current_entry();
        let stacked = self.stacks_left(entries);
        let photos: Vec<PhotoToPrint> = entries
            .iter()
            .map(|entry| {
                // Of the current capture pair, the member on screen.
                let is_current = current.as_deref().is_some_and(|path| eq_ignore_case(path, entry));
                let path = shown.clone().filter(|_| is_current).unwrap_or_else(|| entry.clone());
                let held = self.held_look(&path);
                PhotoToPrint { path, held }
            })
            .collect();
        let code = self.language();
        let cancel = CancelToken::new();
        let total = photos.len();
        self.features.web_gallery.job = Some(Job {
            ticket,
            cancel: cancel.clone(),
            total,
            stacked,
            videos,
        });
        // The pictures are decoded anew: the memory is needed.
        self.presenter.release_raw_sensor();
        self.end_ai_worker();
        let work = Work {
            pages,
            host,
            file_system: Arc::clone(&self.file_system),
            photos,
            title,
            destination: PathBuf::from(&chosen.destination),
            side: large_side(chosen.size),
            captions: chosen.captions,
            words: PageWords {
                close: texts::close(&code),
                next: texts::next(&code),
                previous: texts::previous(&code),
                language: if is_vietnamese(&code) { "vi" } else { "en" },
            },
            cancel,
        };
        let inbox = self.inbox.clone();
        let log = Arc::clone(&self.log);
        self.runner.run(
            WORKER,
            Box::new(move || {
                let saved = store.update(|fields| {
                    chosen.write_fields(fields);
                    Ok(true)
                });
                if let Err(error) = saved {
                    log.info(&format!("The gallery settings were not saved: {error}"));
                }
                let progress = inbox.clone();
                let outcome = catch_job(
                    || {
                        run_gallery(&work, &|done| {
                            let event = WebGalleryEvent::Progress { ticket, done };
                            progress.send(MainEvent::Feature(FeatureEvent::WebGallery(event)));
                        })
                    },
                    GalleryOutcome::Failed,
                );
                let event = WebGalleryEvent::Done { ticket, outcome };
                inbox.send(MainEvent::Feature(FeatureEvent::WebGallery(event)));
            }),
        );
        let mut result = self.set_status_text(&texts::progress(&code, 0, total));
        result.merge(repaint());
        result
    }

    fn web_gallery_say(&mut self, text: &str, failure: bool) -> ChangeSet {
        let mut result = if failure {
            self.set_failure_status(text)
        } else {
            self.set_status_text(text)
        };
        result.merge(repaint());
        result
    }

    fn web_gallery_progress(&mut self, ticket: u64, done: usize) -> ChangeSet {
        let Some(total) = self
            .features
            .web_gallery
            .job
            .as_ref()
            .filter(|job| job.ticket == ticket && !job.cancel.is_canceled())
            .map(|job| job.total)
        else {
            return ChangeSet::default();
        };
        let text = texts::progress(&self.language(), done, total);
        self.set_status_text(&text)
    }

    fn web_gallery_done(&mut self, ticket: u64, outcome: GalleryOutcome) -> ChangeSet {
        let Some(job) = self.features.web_gallery.job.take_if(|job| job.ticket == ticket) else {
            return ChangeSet::default();
        };
        let code = self.language();
        match outcome {
            GalleryOutcome::Made {
                folder,
                photos,
                skipped,
                previews,
            } => {
                let mut text = texts::ready(&code, photos, get_file_name(&folder.to_string_lossy()));
                for (count, sentence) in [
                    (skipped, texts::skipped as fn(&str, usize) -> String),
                    (previews, texts::from_preview),
                    (job.stacked, texts::stacked_left),
                    (job.videos, video_texts::videos_skipped),
                ] {
                    if count > 0 {
                        text.push(' ');
                        text.push_str(&sentence(&code, count));
                    }
                }
                self.features.web_gallery.made = Some(folder);
                self.web_gallery_say(&text, skipped > 0)
            }
            GalleryOutcome::Canceled => self.web_gallery_say(&texts::canceled(&code), false),
            GalleryOutcome::NoDestination => self.web_gallery_say(&texts::no_destination(&code), true),
            GalleryOutcome::NoPhoto => self.web_gallery_say(&texts::no_photo(&code), true),
            GalleryOutcome::Failed(reason) => self.web_gallery_say(&texts::failed(&code, &reason), true),
        }
    }

    fn web_gallery_open(&mut self) -> ChangeSet {
        let state = &self.features.web_gallery;
        let (Some(deps), Some(folder)) = (state.deps.as_ref(), state.made.as_ref()) else {
            return ChangeSet::default();
        };
        match deps.host.open_folder(folder) {
            Ok(()) => ChangeSet::default(),
            Err(error) => {
                let text = texts::open_failed(&self.language(), &error.to_string());
                self.set_failure_status(&text)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use serde_json::{Map, json};

    use super::{GallerySettings, folder_name};

    #[test]
    fn a_title_becomes_one_safe_folder_name() {
        for (title, expected) in [
            ("Trip 2026", "Trip 2026"),
            ("a<b>c:d\"e/f\\g|h?i*j", "a_b_c_d_e_f_g_h_i_j"),
            ("  Đám cưới  ", "Đám cưới"),
            ("end. . .", "end"),
            ("..", "Gallery"),
            (".", "Gallery"),
            ("   ", "Gallery"),
            ("", "Gallery"),
            ("../x", ".._x"),
            ("CON", "_CON"),
            ("com1.old", "_com1.old"),
            ("tab\there", "tab_here"),
        ] {
            assert_eq!(folder_name(title), expected, "{title:?}");
        }
        assert_eq!(folder_name(&"x".repeat(300)).len(), 100);
    }

    #[test]
    fn settings_default_on_wrong_fields_and_keep_unknown_ones() {
        let defaults = GallerySettings {
            destination: String::new(),
            size: 0,
            captions: false,
        };
        assert_eq!(GallerySettings::from_fields(&Map::new()), defaults);
        let wrong = json!({"gallery": {"destination": 3, "largeSide": 777, "captions": "yes"}});
        let wrong = wrong.as_object().cloned().unwrap_or_default();
        assert_eq!(GallerySettings::from_fields(&wrong), defaults);

        let file = json!({"print": {"a": 1}, "gallery": {"other": true}});
        let mut fields = file.as_object().cloned().unwrap_or_default();
        let chosen = GallerySettings {
            destination: "d".to_owned(),
            size: 1,
            captions: true,
        };
        chosen.write_fields(&mut fields);
        assert_eq!(
            serde_json::Value::Object(fields.clone()),
            json!({"print": {"a": 1},
                   "gallery": {"other": true, "destination": "d", "largeSide": 2048, "captions": true}})
        );
        assert_eq!(GallerySettings::from_fields(&fields), chosen);
    }
}
